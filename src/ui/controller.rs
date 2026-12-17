//! 业务逻辑：规则模型、代理/站点进程控制、配置持久化、定时刷新。

use crate::core::config::{
    AppConfig, Host, Rule, Site, SiteRule, listen_spec, plan_listen_addrs,
};
use crate::core::stats::Stats;
use crate::core::update::{self, UpdateState};
use crate::daemon::{self, Command};
use crate::ui::view::{self, View};
use rust_i18n::t;
use rust_i18n::set_locale;
use fltk::{
    app, button::Button, enums::{CallbackTrigger, Event}, frame::Frame, group::Pack, group::Scroll,
    input::Input, prelude::*,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc::UnboundedSender;

thread_local! {
    /// 当前显示的页签：0=镜像站点（默认） 1=代理模式
    static CURRENT_TAB: Cell<usize> = Cell::new(0);
    /// 两种模式各自的运行状态：图标按「任一在跑」点亮
    static PROXY_RUNNING: Cell<bool> = Cell::new(false);
    static SITES_RUNNING: Cell<bool> = Cell::new(false);
    /// 站点列表里正在编辑规则的站点 id（0 = 没选中）
    static SELECTED_SITE: Cell<u64> = Cell::new(0);
    /// 浮窗里正在显示的站点 id（0 = 浮窗关着）
    static POPUP_SITE: Cell<u64> = Cell::new(0);
    /// 是否手动配置本地地址：false（默认）= 本地地址列收起，启动时自动分配端口
    static MANUAL_ADDR: Cell<bool> = Cell::new(false);
    /// 上次渲染到更新图标上的内容：没变就不重刷，避免轮询时反复重绘
    static UPDATE_RENDER_KEY: RefCell<String> = const { RefCell::new(String::new()) };
    /// 上次渲染到更新弹窗里的内容
    static UPDATE_DIALOG_KEY: RefCell<String> = const { RefCell::new(String::new()) };
    /// 更新提示弹窗是否开着（和站点规则弹窗共用同一层蒙版）
    static UPDATE_POPUP: Cell<bool> = const { Cell::new(false) };
    /// 已经自动弹过窗的版本号：同一个版本只自动提示一次
    static PROMPTED_VERSION: RefCell<String> = const { RefCell::new(String::new()) };
}

/// 一行规则：id 做稳定标识（删除后索引会错位，id 不会）
pub struct RuleRow {
    pub id: u64,
    pub rule: Rule,
    pub widget: fltk::group::Flex,
    pub inputs: [Input; 4],
    pub arrow: Frame,
    pub del_btn: fltk::button::Button,
}

pub type Model = Rc<RefCell<Vec<RuleRow>>>;

/// 一行镜像站点：id 做稳定标识
pub struct SiteRow {
    pub id: u64,
    pub site: Site,
    pub widget: fltk::group::Flex,
    pub inputs: [Input; 3],
    pub enable: fltk::button::CheckButton,
    pub insecure: fltk::button::CheckButton,
    pub rules_btn: fltk::button::Button,
    pub open_btn: fltk::button::Button,
    pub del_btn: fltk::button::Button,
    /// 本地地址那一格的只读形态：自动模式下灰字显示分配到的端口
    pub addr_hint: Frame,
}

pub type SiteModel = Rc<RefCell<Vec<SiteRow>>>;

/// 一行站点规则：只属于「当前选中站点」，编辑直接写回站点模型
pub struct SiteRuleRow {
    pub id: u64,
    pub widget: fltk::group::Flex,
    pub inputs: [Input; 3],
    pub arrow: Frame,
    pub del_btn: fltk::button::Button,
    /// 这条规则在所属站点 rules 里的下标（删掉前面的行后由剩余行各自更新）
    pub pos: Rc<Cell<usize>>,
}

pub type SiteRuleModel = Rc<RefCell<Vec<SiteRuleRow>>>;

/// 一个运行中的实例：(命令通道, 生效配置指纹)。
/// 代理和站点各持一个 —— 两种模式完全独立启停，互不影响
type RunSlot = Rc<RefCell<Option<(UnboundedSender<Command>, String)>>>;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn new_model() -> Model {
    Rc::new(RefCell::new(Vec::new()))
}

pub fn new_run_slot() -> RunSlot {
    Rc::new(RefCell::new(None))
}

pub fn new_site_model() -> SiteModel {
    Rc::new(RefCell::new(Vec::new()))
}

pub fn new_site_rule_model() -> SiteRuleModel {
    Rc::new(RefCell::new(Vec::new()))
}

/// 当前是否手动配置本地地址（关着 = 列表里不显示这一列，端口自动分配）
pub fn manual_addr() -> bool {
    MANUAL_ADDR.with(|c| c.get())
}

pub fn set_manual_addr(on: bool) {
    MANUAL_ADDR.with(|c| c.set(on));
}

/// 切换「手动配置本地地址」：本地地址那一格在输入框和灰字之间切换。
/// 两种形态占同一格宽度，所以列不会错位
pub fn apply_manual_addr(v: &View, model: &SiteModel, manual: bool) {
    set_manual_addr(manual);
    view::set_addr_column(&v.site_col_header_frames, manual);
    for e in model.borrow().iter() {
        let mut listen = e.inputs[1].clone();
        let mut hint = e.addr_hint.clone();
        view::swap_addr_form(&mut listen, &mut hint, manual);
    }
    refresh_addr_hints(model);
    app::redraw();
}

/// 灰字那一格的文案跟着模型走：还没分配就说「自动分配」，分配到了显示真实地址
fn refresh_addr_hints(model: &SiteModel) {
    for e in model.borrow().iter() {
        let mut hint = e.addr_hint.clone();
        hint.set_label(&view::addr_hint_text(&e.site.listen_addr));
    }
    app::redraw();
}

pub fn sites_of(model: &SiteModel) -> Vec<Site> {
    model.borrow().iter().map(|e| e.site.clone()).collect()
}

/// 代理模式的重启指纹：只有监听地址变了才需要重启，规则改走热更新
pub fn proxy_signature(c: &AppConfig) -> String {
    c.proxy_listen.clone()
}

/// 镜像站点的重启指纹：站点结构（启用/名称/监听/上游/校验）变了要重绑端口；
/// 只改站点内嵌规则时走热更新，连接不会断
pub fn sites_signature(c: &AppConfig) -> String {
    sites_signature_of(&c.sites)
}

/// 同 `sites_signature`，但直接吃站点列表 —— 自动模式下配置里存的是空地址，
/// 拿它算指纹会跟正在跑的实例对不上，得用内存里已绑定的那份
pub fn sites_signature_of(sites: &[Site]) -> String {
    let mut s = String::new();
    for site in sites.iter().filter(|s| s.enable) {
        s.push_str(&format!(
            "{}|{}|{}|{};",
            site.listen_addr, site.upstream, site.insecure, site.name
        ));
    }
    s
}

/// 用系统默认浏览器打开本地站点地址
pub fn open_url(url: &str) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

/// 浏览器该访问的地址：地址留空/只填端口时补齐，监听 0.0.0.0 时换成回环
fn browser_url(raw: &str) -> String {
    let spec = listen_spec(raw);
    let host_port = match spec.rsplit_once(':') {
        Some((host, port))
            if host.is_empty() || host == "0.0.0.0" || host == "::" || host == "[::]" =>
        {
            format!("127.0.0.1:{port}")
        }
        _ => spec,
    };
    format!("http://{host_port}")
}

pub fn rules_of(model: &Model) -> Vec<Rule> {
    model.borrow().iter().map(|e| e.rule.clone()).collect()
}

/// 追加一行规则（增量，不做整表重建——重建会在鼠标按住时删控件导致卡死）
pub fn add_rule(pack: &Pack, model: &Model, rule: Rule) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let idx = model.borrow().len() as i32;
    let mut w = view::add_rule_row_widgets(pack, view::current_pal(), idx, &rule);

    // 编辑写模型（按 id 定位，删除后不错位）
    for (inp, field) in [
        (&w.m_addr, 0),
        (&w.m_prefix, 1),
        (&w.f_addr, 2),
        (&w.f_prefix, 3),
    ] {
        let m = model.clone();
        let mut inp = inp.clone();
        inp.set_trigger(CallbackTrigger::Changed);
        inp.set_callback(move |i| model_set(&m, id, field, &i.value()));
    }

    // 删除：delete_widget 是 FLTK 官方的安全延迟删除，鼠标按住时也不会崩
    {
        let m = model.clone();
        let pack = pack.clone();
        w.del_btn.set_callback(move |_| {
            let entry = {
                let mut m = m.borrow_mut();
                m.iter().position(|e| e.id == id).map(|pos| m.remove(pos))
            };
            let Some(entry) = entry else { return };
            // delete_widget 是延迟删除：先藏起来，否则本轮绘制还会把它算进 Pack 的排版
            let mut doomed = entry.widget;
            doomed.hide();
            app::delete_widget(doomed);
            // 剩余行的位置交给 Pack 下一轮 draw 重排：这里手动 set_pos 会把行摆到滚动视图外面，
            // 删完滚动列表就剩一大片空白，得靠再滚一下才复位
            resize_pack(&pack, &m);
        });
    }

    model.borrow_mut().push(RuleRow {
        id,
        rule,
        widget: w.row,
        inputs: [w.m_addr, w.m_prefix, w.f_addr, w.f_prefix],
        arrow: w.arrow,
        del_btn: w.del_btn,
    });
}

/// field: 0=match_addr 1=match_prefix 2=fwd_addr 3=fwd_prefix
fn model_set(model: &Model, id: u64, field: usize, val: &str) {
    let mut m = model.borrow_mut();
    let Some(entry) = m.iter_mut().find(|e| e.id == id) else {
        return;
    };
    let rule = &mut entry.rule;
    match field {
        0 => rule.matcher.addr = val.to_string(),
        1 => rule.matcher.path_prefix = val.to_string(),
        2 => rule.forward.addr = val.to_string(),
        _ => rule.forward.path_prefix = val.to_string(),
    }
}

/// pack 的父容器就是它所在的滚动区（行 Pack 都直接建在 Scroll 里，见 view::build）
fn parent_scroll(pack: &Pack) -> Option<Scroll> {
    let parent = pack.parent()?;
    // SAFETY: 三个行列表的 Pack 父级都是 Fl_Scroll，指针类型由 view::build 保证
    Some(unsafe { Scroll::from_widget_ptr(parent.as_widget_ptr()) })
}

/// 行变少后把滚动位置收回到有效范围：Fl_Scroll 不会自己把子控件挪回来，
/// 停在旧的偏移上就只剩一大片空白（用户得再滚一下才复位）
fn clamp_scroll(pack: &Pack, content_h: i32) {
    let Some(mut sc) = parent_scroll(pack) else { return };
    let max = (content_h - sc.h()).max(0);
    let y = sc.yposition();
    if y > max {
        sc.scroll_to(sc.xposition(), max);
    }
}

/// 新加的行一定在列表末尾：滚到底，让刚出现的那一条落在视野里
/// （列表比可视区短时 max=0，等于不滚）
fn scroll_to_end(pack: &Pack) {
    let Some(mut sc) = parent_scroll(pack) else { return };
    let max = (pack.h() - sc.h()).max(0);
    if sc.yposition() != max {
        sc.scroll_to(sc.xposition(), max);
        sc.redraw();
    }
}

/// 行列表的实际内容高度：n 行 + 行间空隙（Pack 自己也是这么算的）
fn content_h(n: i32, row_h: i32, gap: i32) -> i32 {
    if n <= 0 { 0 } else { n * (row_h + gap) - gap }
}

pub fn resize_pack(pack: &Pack, model: &Model) {
    let n = model.borrow().len() as i32;
    let mut pack = pack.clone();
    pack.set_size(view::ROW_W, n * (view::ROW_H + view::ROW_GAP));
    // 行变少后滚动位置要收回到有效范围，否则视口里只剩一大片空白
    clamp_scroll(&pack, content_h(n, view::ROW_H, view::ROW_GAP));
    // pack 缩小后，被删行残留像素在 pack 新边界外，需要全量重绘
    app::redraw();
}

/// 追加一行站点（与规则行同样的增量策略）
pub fn add_site(
    v: &View,
    pack: &Pack,
    model: &SiteModel,
    site_rule_model: &SiteRuleModel,
    site: Site,
) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let idx = model.borrow().len() as i32;
    let w = view::add_site_row_widgets(pack, view::current_pal(), idx, &site, manual_addr());

    // field: 0=name 1=listen_addr 2=upstream
    for (inp, field) in [(&w.name, 0), (&w.listen, 1), (&w.upstream, 2)] {
        let m = model.clone();
        let v2 = v.clone_ref();
        let mut inp = inp.clone();
        inp.set_trigger(CallbackTrigger::Changed);
        inp.set_callback(move |i| {
            site_set(&m, id, field, &i.value());
            // 改了名字，规则区标题里的站点名要跟着变
            if selected_site() == id {
                refresh_site_selection(&v2, &m);
            }
        });
    }
    // 点行内任意位置都算选中这个站点：空白区走行的 callback，
    // 输入框靠焦点轮询（点进去就聚焦），复选框/按钮在这里顺手带走
    for (cb, insecure) in [(&w.enable, false), (&w.insecure, true)] {
        let m = model.clone();
        let v2 = v.clone_ref();
        let rm = site_rule_model.clone();
        let mut cb = cb.clone();
        let open_btn = w.open_btn.clone();
        cb.set_callback(move |c| {
            let enabled = {
                let mut m = m.borrow_mut();
                let Some(e) = m.iter_mut().find(|e| e.id == id) else {
                    return;
                };
                if insecure {
                    e.site.insecure = c.is_checked();
                } else {
                    e.site.enable = c.is_checked();
                }
                e.site.enable
            };
            // 没启用的站点根本没有本地端口，别让「打开」可点
            set_open_enabled(&open_btn, enabled);
            select_site(&v2, &m, &rm, Some(id));
            focus_site_input(&m, id);
        });
    }
    {
        // 本站转发规则：点「配置」弹出居中弹窗
        let m = model.clone();
        let rm = site_rule_model.clone();
        let v2 = v.clone_ref();
        let mut b = w.rules_btn.clone();
        b.set_callback(move |_| open_site_rules_popup(&v2, &m, &rm, id));
    }
    {
        // 打开时现读模型，改了地址不用重建行
        let m = model.clone();
        let v2 = v.clone_ref();
        let rm = site_rule_model.clone();
        let mut b = w.open_btn.clone();
        b.set_callback(move |_| {
            let addr = m
                .borrow()
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.site.listen_addr.clone());
            select_site(&v2, &m, &rm, Some(id));
            match addr {
                // 留空的地址要等启动时才分配，这时候还没得打开
                Some(addr) if !addr.trim().is_empty() => open_url(&browser_url(&addr)),
                _ => tracing::warn!("{}", t!("log.site_open_need_start")),
            }
        });
    }
    {
        let m = model.clone();
        let pack = pack.clone();
        let v2 = v.clone_ref();
        let site_rule_model = site_rule_model.clone();
        let mut b = w.del_btn.clone();
        b.set_callback(move |_| {
            let (removed, pos) = {
                let mut m = m.borrow_mut();
                let Some(pos) = m.iter().position(|e| e.id == id) else {
                    return;
                };
                let entry = m.remove(pos);
                (entry.widget, pos)
            };
            // 延迟删除期间先藏起来，避免这一轮绘制仍按旧行数排版（重排交给 Pack 的 draw）
            let mut doomed = removed;
            doomed.hide();
            app::delete_widget(doomed);
            resize_site_pack(&pack, &m);
            // 删掉的正是正在编辑的站点时，顺位选同位置那条（没了就选末尾，全删光则清空规则区）
            let next = if selected_site() == id {
                let m2 = m.borrow();
                m2.get(pos.min(m2.len().saturating_sub(1))).map(|e| e.id)
            } else {
                Some(selected_site())
            };
            // 删掉的站点正开着规则浮窗，浮窗也得跟着关
            if popup_site() == id {
                close_site_rules_popup(&v2);
            }
            select_site(&v2, &m, &site_rule_model, next);
        });
    }

    // 列间的点击垫：点在行内空隙上也能选中 (FLTK 的 Group 不处理 FL_PUSH，行容器的 callback 收不到)
    for g in &w.gaps {
        let v2 = v.clone_ref();
        let m = model.clone();
        let rm = site_rule_model.clone();
        let mut g = g.clone();
        g.set_callback(move |_| {
            select_site(&v2, &m, &rm, Some(id));
            focus_site_input(&m, id);
        });
    }

    model.borrow_mut().push(SiteRow {
        id,
        site: site.clone(),
        widget: w.row,
        inputs: [w.name, w.listen, w.upstream],
        enable: w.enable,
        insecure: w.insecure,
        rules_btn: w.rules_btn,
        open_btn: w.open_btn.clone(),
        del_btn: w.del_btn,
        addr_hint: w.addr_hint,
    });
    // 初始状态：没启用或没启动的站点「打开」不可点
    set_open_enabled(&w.open_btn, site.enable);
}

/// 点了行的空白处之后，把光标送进「离鼠标最近的那列输入框」，落地就能直接打字。
/// 点的是输入框本身时不用管 —— 焦点本来就跟着鼠标走了。
fn focus_site_input(site_model: &SiteModel, id: u64) {
    let px = app::event_x();
    let m = site_model.borrow();
    let Some(e) = m.iter().find(|e| e.id == id) else {
        return;
    };
    let mut pick = e.inputs[0].clone();
    let mut best = i32::MAX;
    for inp in e.inputs.iter() {
        // 自动模式下本地地址列是收起的，别把光标送进看不见的框
        if !inp.visible() {
            continue;
        }
        let d = (px - (inp.x() + inp.w() / 2)).abs();
        if d < best {
            best = d;
            pick = inp.clone();
        }
    }
    pick.take_focus().ok();
}

fn site_set(model: &SiteModel, id: u64, field: usize, val: &str) {
    let mut m = model.borrow_mut();
    let Some(entry) = m.iter_mut().find(|e| e.id == id) else {
        return;
    };
    match field {
        0 => entry.site.name = val.to_string(),
        1 => {
            entry.site.listen_addr = val.to_string();
            // 自动模式下这一格是灰字，手填了也要跟着显示
            let text = view::addr_hint_text(val);
            entry.addr_hint.clone().set_label(&text);
        }
        _ => entry.site.upstream = val.to_string(),
    }
}

pub fn resize_site_pack(pack: &Pack, model: &SiteModel) {
    let n = model.borrow().len() as i32;
    let mut pack = pack.clone();
    pack.set_size(view::SITE_ROW_W, n * (view::SITE_ROW_H + view::SITE_ROW_GAP));
    clamp_scroll(&pack, content_h(n, view::SITE_ROW_H, view::SITE_ROW_GAP));
    app::redraw();
}

/// 启动前把每个启用站点的本地地址落实成一个真能绑的地址：
/// 留空 = 自动分配（127.0.0.1 + 系统挑的空闲端口，天然避开被保留的端口段），
/// 手填了但此刻绑不上（被占用 / 被系统保留段占着）也自动换一个 ——
/// 否则一个站点失败会让人以为整个功能坏了。改动写回模型和输入框，返回是否改过
fn ensure_site_addrs(model: &SiteModel) -> bool {
    let rows: Vec<(usize, String)> = model
        .borrow()
        .iter()
        .enumerate()
        .filter(|(_, e)| e.site.enable)
        .map(|(idx, e)| (idx, e.site.listen_addr.clone()))
        .collect();
    let raw: Vec<String> = rows.iter().map(|(_, addr)| addr.clone()).collect();
    let plan = plan_listen_addrs(&raw);
    if plan.is_empty() {
        return false;
    }
    let mut m = model.borrow_mut();
    for (pos, addr, reason) in plan {
        let Some(&(idx, _)) = rows.get(pos) else { continue };
        let Some(e) = m.get_mut(idx) else { continue };
        match reason {
            None => tracing::info!("{}", t!("log.site_addr_auto", name = e.site.name, addr = addr)),
            Some(reason) => tracing::warn!(
                "{}",
                t!(
                    "log.site_addr_replaced",
                    name = e.site.name,
                    addr = e.site.listen_addr.trim(),
                    reason = reason,
                    new_addr = addr
                )
            ),
        }
        e.site.listen_addr = addr.clone();
        e.inputs[1].clone().set_value(&addr);
        e.addr_hint.clone().set_label(&view::addr_hint_text(&addr));
    }
    true
}

// ---- 站点内嵌规则：只显示「当前选中站点」的规则，编辑直接写回站点模型 ----

/// 站点模型里第 idx 个站点的 id（下拉框选中项 → 站点）
pub fn site_id_at(model: &SiteModel, idx: usize) -> Option<u64> {
    model.borrow().get(idx).map(|e| e.id)
}

/// 重建站点规则区（切换站点、增删站点后调用）
pub fn load_site_rules(
    pack: &Pack,
    model: &SiteRuleModel,
    site_model: &SiteModel,
    site_id: Option<u64>,
) {
    clear_site_rule_rows(pack, model);
    let Some(site_id) = site_id else { return };
    let rules = site_model
        .borrow()
        .iter()
        .find(|e| e.id == site_id)
        .map(|e| e.site.rules.clone())
        .unwrap_or_default();
    for (i, rule) in rules.into_iter().enumerate() {
        push_site_rule_row(pack, model, site_model, site_id, i, rule);
    }
    resize_site_rule_pack(pack, model);
}

fn clear_site_rule_rows(pack: &Pack, model: &SiteRuleModel) {
    let rows: Vec<SiteRuleRow> = model.borrow_mut().drain(..).collect();
    for row in rows {
        let mut w = row.widget;
        w.hide(); // delete_widget 是延迟删除，先藏起来免得和新行重叠
        app::delete_widget(w);
    }
    resize_site_rule_pack(pack, model);
}

/// 追加一条站点规则（写进站点模型 + 生成一行控件）
pub fn add_site_rule(pack: &Pack, model: &SiteRuleModel, site_model: &SiteModel, site_id: u64) {
    let rule = SiteRule::default();
    let idx = {
        let mut sm = site_model.borrow_mut();
        let Some(entry) = sm.iter_mut().find(|e| e.id == site_id) else {
            return;
        };
        entry.site.rules.push(rule.clone());
        entry.site.rules.len() - 1
    };
    push_site_rule_row(pack, model, site_model, site_id, idx, rule);
    resize_site_rule_pack(pack, model);
    // 新规则在末尾，滚到底让人一眼看见
    scroll_to_end(pack);
}

fn push_site_rule_row(
    pack: &Pack,
    model: &SiteRuleModel,
    site_model: &SiteModel,
    site_id: u64,
    idx: usize,
    rule: SiteRule,
) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let idx_y = model.borrow().len() as i32;
    let w = view::add_site_rule_row_widgets(pack, view::current_pal(), idx_y, &rule);
    let pos = Rc::new(Cell::new(idx));

    // field: 0=path_prefix 1=forward_addr 2=forward_prefix
    for (inp, field) in [(&w.prefix, 0), (&w.addr, 1), (&w.fwd_prefix, 2)] {
        let sm = site_model.clone();
        let pos = pos.clone();
        let mut inp = inp.clone();
        inp.set_trigger(CallbackTrigger::Changed);
        inp.set_callback(move |i| {
            let val = i.value();
            let p = pos.get();
            if let Some(entry) = sm.borrow_mut().iter_mut().find(|e| e.id == site_id) {
                if let Some(r) = entry.site.rules.get_mut(p) {
                    match field {
                        0 => r.path_prefix = val,
                        1 => r.forward_addr = val,
                        _ => r.forward_prefix = val,
                    }
                }
            }
        });
    }

    {
        let sm = site_model.clone();
        let m = model.clone();
        let pack = pack.clone();
        let pos = pos.clone();
        let mut b = w.del_btn.clone();
        b.set_callback(move |_| {
            let p = pos.get();
            if let Some(entry) = sm.borrow_mut().iter_mut().find(|e| e.id == site_id) {
                if p < entry.site.rules.len() {
                    entry.site.rules.remove(p);
                }
            }
            let entry = {
                let mut m = m.borrow_mut();
                m.iter().position(|e| e.id == id).map(|i| m.remove(i))
            };
            let Some(entry) = entry else { return };
            // 延迟删除期间先藏起来，这一轮绘制才不会按旧行数排版
            let mut doomed = entry.widget;
            doomed.hide();
            app::delete_widget(doomed);
            // 位置交给 Pack 重排；这里只修「被删那条之后的规则都前移一位」的下标
            {
                let m = m.borrow();
                for e in m.iter() {
                    let cur = e.pos.get();
                    if cur > p {
                        e.pos.set(cur - 1);
                    }
                }
            }
            resize_site_rule_pack(&pack, &m);
        });
    }

    model.borrow_mut().push(SiteRuleRow {
        id,
        widget: w.row,
        inputs: [w.prefix, w.addr, w.fwd_prefix],
        arrow: w.arrow,
        del_btn: w.del_btn,
        pos,
    });
}

pub fn resize_site_rule_pack(pack: &Pack, model: &SiteRuleModel) {
    let n = model.borrow().len() as i32;
    let mut pack = pack.clone();
    pack.set_size(
        view::SITE_RULE_ROW_W,
        n * (view::SITE_RULE_ROW_H + view::SITE_RULE_ROW_GAP),
    );
    clamp_scroll(&pack, content_h(n, view::SITE_RULE_ROW_H, view::SITE_RULE_ROW_GAP));
    app::redraw();
}

/// 浮窗里正在显示的站点 id
pub fn popup_site() -> u64 {
    POPUP_SITE.with(|c| c.get())
}

/// 打开某个站点的「本站转发规则」弹窗：先把它切成正在编辑的站点，再亮出蒙版层。
/// 弹窗是主窗口内的覆盖层（居中 + 圆角卡片），不占主窗口高度，也不会被别的窗口压住
pub fn open_site_rules_popup(
    v: &View,
    site_model: &SiteModel,
    rule_model: &SiteRuleModel,
    id: u64,
) {
    select_site(v, site_model, rule_model, Some(id));
    // 与更新提示弹窗互斥：打开规则弹窗时收起更新弹窗，蒙版层留给规则弹窗
    UPDATE_POPUP.with(|c| c.set(false));
    v.update_root.clone().hide();
    v.overlay.clone().show();
    v.rules_root.clone().show();
    // 首次显示之后 Scroll 才有真实高度，这时才轮到 pack 定尺寸
    v.rules_root.clone().layout();
    resize_site_rule_pack(&v.site_rule_pack, rule_model);
    // 焦点挪进弹窗：留在底下的站点输入框会继续闪光标，一重绘就在卡片上戳个洞
    focus_first_site_rule(rule_model, &v.rules_close_btn);
    POPUP_SITE.with(|c| c.set(id));
    start_overlay_keepalive();
    app::redraw();
}

thread_local! {
    /// 「弹窗保持在最上层」的定时器是否已在跑（避免重复叠加）
    static OVERLAY_KEEPALIVE: Cell<bool> = const { Cell::new(false) };
}

/// 弹窗是窗口内的覆盖层，FLTK 并不知道谁压在谁上面：底下任何控件局部重绘
/// （光标闪烁、统计刷新、列表布局收尾）都会在蒙版和卡片上戳个洞。
/// 所以弹窗开着时按 0.3s 整窗重绘一次兜底 —— 整窗重绘会先把底层画一遍再画蒙版，
/// 顺序总是对的，也不会出现蒙版叠加两层越压越黑
fn start_overlay_keepalive() {
    if OVERLAY_KEEPALIVE.with(|c| c.replace(true)) {
        return;
    }
    app::add_timeout3(0.3, |h| {
        if !overlay_open() {
            OVERLAY_KEEPALIVE.with(|c| c.set(false));
            return;
        }
        app::redraw();
        app::repeat_timeout3(0.3, h);
    });
}

/// 把焦点交给弹窗里的第一条规则（没有规则就交给 ✕）
fn focus_first_site_rule(rule_model: &SiteRuleModel, close_btn: &Button) {
    let first = rule_model
        .borrow()
        .first()
        .map(|e| e.inputs[0].clone());
    match first {
        Some(mut inp) => {
            inp.take_focus().ok();
        }
        None => {
            let mut b = close_btn.clone();
            b.take_focus().ok();
        }
    }
}

/// 关掉规则弹窗（点 ✕、切页签、删掉正在配置的站点）
/// 不提供「点蒙版空白处关闭」：弹窗里有正在编辑的规则，误点外部就把窗关掉太容易丢数据
pub fn close_site_rules_popup(v: &View) {
    v.rules_root.clone().hide();
    POPUP_SITE.with(|c| c.set(0));
    // 更新弹窗还开着时蒙版层要留着
    if !update_popup_open() {
        v.overlay.clone().hide();
    }
    app::redraw();
}

/// 启停状态 → 控件可用性
fn set_enabled<W: WidgetExt + Clone>(w: &W, on: bool) {
    let mut w = w.clone();
    if on {
        w.activate();
    } else {
        w.deactivate();
    }
}

/// 主按钮：除了吞点击，还要换配色（accent 没有非激活变体，不禁用外观就等于没禁用）
fn set_primary_enabled(b: &Button, on: bool) {
    set_enabled(b, on);
    let pal = view::current_pal();
    let mut b = b.clone();
    if on {
        view::style_primary_btn(&mut b, pal);
    } else {
        view::style_primary_btn_disabled(&mut b, pal);
    }
}

/// 「打开」要同时满足两个条件：站点已启用、站点正在跑。
///
/// 本地端口是启动时才分配（或者启动时才发现手填的端口用不了被换掉），
/// 没启动的时候打开的一定是过期地址，所以干脆让它不可点，并在 tooltip 里说明原因
fn set_open_enabled(b: &fltk::button::Button, site_enable: bool) {
    let running = SITES_RUNNING.with(|c| c.get());
    set_enabled(b, site_enable && running);
    let mut b = b.clone();
    if !site_enable {
        b.set_tooltip(&t!("site_open_need_enable"));
    } else if !running {
        b.set_tooltip(&t!("site_open_need_start"));
    } else {
        b.set_tooltip("");
    }
}

/// 跑起来之后列表只读：边跑边改会让人以为改动已经生效，实际进程里还是旧配置。
/// 停掉之后自动恢复可编辑（「打开」按钮不在此列 —— 站点在跑时正是用它）
pub fn refresh_editability(
    v: &View,
    model: &Model,
    site_model: &SiteModel,
    site_rule_model: &SiteRuleModel,
) {
    let proxy_on = PROXY_RUNNING.with(|c| c.get());
    let sites_on = SITES_RUNNING.with(|c| c.get());

    // 代理页：监听地址、系统代理、规则行、添加/保存
    set_enabled(&v.listen_input, !proxy_on);
    set_enabled(&v.auto_proxy, !proxy_on);
    set_enabled(&v.add_btn, !proxy_on);
    set_primary_enabled(&v.save_btn, !proxy_on);
    for e in model.borrow().iter() {
        for i in e.inputs.iter() {
            set_enabled(i, !proxy_on);
        }
        set_enabled(&e.del_btn, !proxy_on);
    }

    // 本地镜像页：站点行 + 弹窗里的规则行
    set_enabled(&v.add_site_btn, !sites_on);
    set_enabled(&v.manual_addr, !sites_on);
    set_primary_enabled(&v.site_save_btn, !sites_on);
    set_primary_enabled(&v.site_page_save_btn, !sites_on);
    set_enabled(&v.add_site_rule_btn, !sites_on);
    for e in site_model.borrow().iter() {
        for i in e.inputs.iter() {
            set_enabled(i, !sites_on);
        }
        set_enabled(&e.enable, !sites_on);
        set_enabled(&e.insecure, !sites_on);
        set_enabled(&e.del_btn, !sites_on);
        // 「打开」只看这个站点是否启用、是否在跑：没启用/没启动都没有可用的本地端口
        set_open_enabled(&e.open_btn, e.site.enable);
        // 「配置」不锁：站点在跑时也能点开看看规则，只是弹窗里全都不可改
    }
    apply_site_rule_editable(site_rule_model);
}

/// 弹窗里的规则行：每次换站点都会重建，所以选中之后要按当前运行状态再刷一遍
fn apply_site_rule_editable(rule_model: &SiteRuleModel) {
    let on = !SITES_RUNNING.with(|c| c.get());
    for e in rule_model.borrow().iter() {
        for i in e.inputs.iter() {
            set_enabled(i, on);
        }
        set_enabled(&e.del_btn, on);
    }
}

/// 切换页签：两个页面叠放在 page_area 里，只显示当前页。
/// ponytail: 不能用 Flex 的 fixed=0 隐藏 —— 子控件会被压扁但仍然绘制在容器顶部
pub fn show_tab(v: &View, idx: usize) {
    let area = v.page_area.clone();
    // FLTK 的坐标是相对窗口的绝对值，页面要摆到 page_area 的位置上
    let (x, y, w, h) = (area.x(), area.y(), area.w(), area.h());
    let mut proxy = v.page_proxy.clone();
    let mut site = v.page_site.clone();
    proxy.resize(x, y, w, h);
    site.resize(x, y, w, h);
    if idx == 0 {
        proxy.hide();
        site.show();
    } else {
        site.hide();
        proxy.show();
    }
    proxy.layout();
    site.layout();
    // 规则浮窗属于站点页，切走就收起来
    if popup_site() != 0 {
        close_site_rules_popup(v);
    }
    CURRENT_TAB.with(|c| c.set(idx));
    view::refresh_tab_btns(&mut v.tab_btns.clone(), idx, view::current_pal());
    app::redraw();
}

pub fn current_tab() -> usize {
    CURRENT_TAB.with(|c| c.get())
}

/// 任务栏图标 + 界面左上角图标随状态切换：任一模式在跑 = 换色版
fn refresh_icon(win: &mut fltk::window::Window, frame: &mut Frame) {
    let running = PROXY_RUNNING.with(|c| c.get()) || SITES_RUNNING.with(|c| c.get());
    let data: &[u8] = if running {
        include_bytes!("../../assets/app-icon-running-64.png")
    } else {
        include_bytes!("../../assets/app-icon-64.png")
    };
    if let Ok(img) = fltk::image::PngImage::from_data(data) {
        win.set_icon(Some(img));
    }
    if let Ok(mut img) = fltk::image::PngImage::from_data(data) {
        img.scale(20, 20, true, true);
        frame.set_image(Some(img));
        frame.redraw();
    }
}

/// 站点在标题里显示的名字：有名称用名称，没名称用序号 + 本地地址
fn site_label(idx: usize, site: &Site) -> String {
    if site.name.trim().is_empty() {
        format!("{}  {}", idx + 1, site.listen_addr)
    } else {
        site.name.clone()
    }
}

/// 站点列表里「正在编辑规则」的那个站点 id（0 = 没选中）
pub fn selected_site() -> u64 {
    SELECTED_SITE.with(|c| c.get())
}

/// 选中一个站点：高亮该行、标题带上站点名、规则区换成它自己的规则。
/// 规则本来每条站点各存一份，这里只是切换显示哪一份。
pub fn select_site(v: &View, site_model: &SiteModel, rule_model: &SiteRuleModel, id: Option<u64>) {
    // 传进来的 id 可能刚被删掉，回落到「没有选中」
    let id = id
        .filter(|id| site_model.borrow().iter().any(|e| e.id == *id))
        .unwrap_or(0);
    // 已经是选中的站点就什么都不做：点击会反复触发，别每次都重建规则行（会丢输入焦点）
    if id == selected_site() {
        return;
    }
    SELECTED_SITE.with(|c| c.set(id));
    refresh_site_selection(v, site_model);
    load_site_rules(
        &v.site_rule_pack,
        rule_model,
        site_model,
        (id != 0).then_some(id),
    );
    // 换站点会重建规则行：运行中要保持只读
    apply_site_rule_editable(rule_model);
}

/// 按当前选中态重刷站点行底色和规则区标题（切主题、切语言、增删站点后都要走这里）
pub fn refresh_site_selection(v: &View, site_model: &SiteModel) {
    let pal = view::current_pal();
    let sel = selected_site();
    let mut name = None;
    for (idx, e) in site_model.borrow().iter().enumerate() {
        let on = sel != 0 && e.id == sel;
        e.widget.clone().set_color(if on { pal.row_sel } else { pal.card });
        if on {
            name = Some(site_label(idx, &e.site));
        }
    }
    let mut cap = v.site_rule_cap.clone();
    cap.set_label(&match name {
        Some(n) => format!("{}  ·  {}", t!("site_rules_title"), n),
        None => t!("site_rules_title").to_string(),
    });
    cap.redraw();
    app::redraw();
}

/// 点站点行即切换「正在编辑的站点」。
/// ponytail: FLTK 没有事件冒泡，行里的 Input 会把 FL_PUSH 全吃掉，
/// 而 app::add_handler 只在「没人处理的事件」时才回调，靠不住。
/// 这里分三路收尾：行 Flex 自己的 callback（点空白）、各控件的现成回调（点复选框/按钮）、
/// 定时看焦点（点输入框，输入框一聚焦就说明用户要编这个站点）。
pub fn start_site_row_watch(v: &View, site_model: &SiteModel, site_rule_model: &SiteRuleModel) {
    let v = v.clone_ref();
    let sm = site_model.clone();
    let rm = site_rule_model.clone();
    app::add_timeout3(0.08, move |h| {
        if current_tab() == 0 && v.page_site.clone().visible() {
            let fp = app::focus().map(|w| w.as_widget_ptr() as usize).unwrap_or(0);
            if fp != 0 {
                let hit = sm.borrow().iter().find_map(|e| {
                    // 只认行里的输入框：复选框/按钮有各自的回调
                    e.inputs
                        .iter()
                        .any(|i| i.as_widget_ptr() as usize == fp)
                        .then_some(e.id)
                });
                if let Some(id) = hit {
                    if id != selected_site() {
                        select_site(&v, &sm, &rm, Some(id));
                    }
                }
            }
        }
        app::repeat_timeout3(0.08, h);
    });
}


/// 接线所有按钮回调
pub fn wire(
    v: &mut View,
    model: &Model,
    site_model: &SiteModel,
    site_rule_model: &SiteRuleModel,
    proxy_slot: &RunSlot,
    sites_slot: &RunSlot,
    stats: &Arc<Stats>,
) {
    // 页签切换
    for idx in 0..v.tab_btns.len() {
        let v2 = v.clone_ref();
        v.tab_btns[idx].set_callback(move |_| show_tab(&v2, idx));
    }

    // 蒙版层：只负责吃掉落到卡片上的点击。卡片是普通 Group，没被子控件吃掉的
    // FL_PUSH 会继续往下走，漏到蒙版后面的站点列表里（行选中、输入框聚焦）。
    // 这里不再做「点空白关窗」：弹窗里有正在编辑的规则，误点一下就把窗关掉太容易丢数据，
    // 关闭统一走右上角 ✕。返回 true 只表示吞掉事件 —— Frame 不吃事件、也不会重绘，
    // 所以点卡片上的空白处不会有任何视觉变化
    {
        let mut mask = v.mask.clone();
        mask.handle(move |_, ev| {
            matches!(
                ev,
                Event::Push
                    | Event::Released
                    | Event::Enter
                    | Event::Leave
                    | Event::Move
                    | Event::MouseWheel
            )
        });
    }

    // 代理模式启停：只动代理端口，镜像站点不受影响
    {
        let proxy_slot = proxy_slot.clone();
        let model = model.clone();
        let stats = stats.clone();
        let listen_input = v.listen_input.clone();
        let auto_proxy = v.auto_proxy.clone();
        let mut status = v.proxy_status.clone();
        let mut icon_win = v.win.clone();
        let mut titlebar_icon = v.icon.clone();
        let v2 = v.clone_ref();
        let sm = site_model.clone();
        let rm = site_rule_model.clone();
        v.proxy_start_btn.set_callback(move |b| {
            let mut slot = proxy_slot.borrow_mut();
            if let Some((tx, _)) = slot.take() {
                let _ = tx.send(Command::Shutdown);
                if auto_proxy.is_checked() {
                    match sysproxy::disable() {
                        Ok(()) => tracing::info!("{}", t!("log.sys_proxy_off")),
                        Err(e) => tracing::error!("{}", t!("log.sys_proxy_off_fail", e = e.to_string())),
                    }
                }
                PROXY_RUNNING.with(|c| c.set(false));
                status.set_label(&t!("status_stopped"));
                status.set_label_color(view::current_pal().subtext);
                b.set_label(&t!("start"));
            } else {
                let mut config = AppConfig::init().unwrap_or_default();
                config.proxy_listen = listen_input.value();
                config.proxy_rules = rules_of(&model);
                let addr = config.proxy_listen.clone();
                *slot = Some((
                    daemon::spawn_proxy(config.clone(), stats.clone()),
                    proxy_signature(&config),
                ));
                if auto_proxy.is_checked() {
                    match sysproxy::enable(&addr) {
                        Ok(()) => tracing::info!("{}", t!("log.sys_proxy_on", addr = addr)),
                        Err(e) => tracing::error!("{}", t!("log.sys_proxy_on_fail", e = e.to_string())),
                    }
                }
                PROXY_RUNNING.with(|c| c.set(true));
                status.set_label(&t!("status_running"));
                status.set_label_color(view::current_pal().ok);
                b.set_label(&t!("stop"));
            }
            refresh_icon(&mut icon_win, &mut titlebar_icon);
            // 跑起来后列表只读，停下来恢复
            refresh_editability(&v2, &model, &sm, &rm);
        });
    }

    // 镜像站点启停：只动站点端口，代理模式不受影响
    {
        let sites_slot = sites_slot.clone();
        let site_model = site_model.clone();
        let stats = stats.clone();
        let mut status = v.site_status.clone();
        let mut icon_win = v.win.clone();
        let mut titlebar_icon = v.icon.clone();
        let v2 = v.clone_ref();
        let pm = model.clone();
        let rm = site_rule_model.clone();
        v.site_start_btn.set_callback(move |b| {
            let mut slot = sites_slot.borrow_mut();
            if let Some((tx, _)) = slot.take() {
                let _ = tx.send(Command::Shutdown);
                SITES_RUNNING.with(|c| c.set(false));
                status.set_label(&t!("status_stopped"));
                status.set_label_color(view::current_pal().subtext);
                b.set_label(&t!("start"));
                // 自动模式：端口是这次运行临时分配的，停下来就清掉，
                // 免得列表里还挂着上次的端口、看着像下次也用它
                if !manual_addr() {
                    for e in site_model.borrow_mut().iter_mut() {
                        e.site.listen_addr.clear();
                        let mut inp = e.inputs[1].clone();
                        inp.set_value("");
                        e.addr_hint.clone().set_label(&view::addr_hint_text(""));
                    }
                }
            } else {
                // 本地地址留空/不可用的先落实成可用端口，再拿结果去起监听
                ensure_site_addrs(&site_model);
                let enabled: Vec<Site> = site_model
                    .borrow()
                    .iter()
                    .filter(|e| e.site.enable)
                    .map(|e| e.site.clone())
                    .collect();
                if enabled.is_empty() {
                    tracing::warn!("{}", t!("log.no_site_enabled"));
                    return;
                }
                let mut config = AppConfig::init().unwrap_or_default();
                config.sites = sites_of(&site_model);
                *slot = Some((
                    daemon::spawn_sites(enabled, stats.clone()),
                    sites_signature(&config),
                ));
                SITES_RUNNING.with(|c| c.set(true));
                status.set_label(&t!("status_running"));
                status.set_label_color(view::current_pal().ok);
                b.set_label(&t!("stop"));
            }
            refresh_icon(&mut icon_win, &mut titlebar_icon);
            // 跑起来后列表只读，停下来恢复
            refresh_editability(&v2, &pm, &site_model, &rm);
        });
    }

    // 系统代理复选框：状态持久化
    {
        let auto_proxy = v.auto_proxy.clone();
        v.auto_proxy.set_callback(move |_| {
            let mut config = AppConfig::init().unwrap_or_default();
            config.auto_proxy = auto_proxy.is_checked();
            if let Err(e) = config.save() {
                tracing::error!("{}", t!("log.save_pref_fail", e = e.to_string()));
            }
        });
    }

    // 两页共用的「界面当前状态 → 配置」快照
    let collect_config: Rc<dyn Fn() -> AppConfig> = Rc::new({
        let model = model.clone();
        let site_model = site_model.clone();
        let listen_input = v.listen_input.clone();
        let auto_proxy = v.auto_proxy.clone();
        move || {
            let mut config = AppConfig::init().unwrap_or_default();
            config.proxy_listen = listen_input.value();
            config.proxy_rules = rules_of(&model);
            config.sites = sites_of(&site_model);
            config.auto_proxy = auto_proxy.is_checked();
            config.manual_local_addr = manual_addr();
            config
        }
    });

    // 「手动配置本地地址」开关：收起/展开本地地址列，状态存配置
    {
        let v2 = v.clone_ref();
        let site_model = site_model.clone();
        v.manual_addr.set_callback(move |c| {
            let manual = c.is_checked();
            apply_manual_addr(&v2, &site_model, manual);
            let mut config = AppConfig::init().unwrap_or_default();
            if config.manual_local_addr != manual {
                config.manual_local_addr = manual;
                if let Err(e) = config.save() {
                    tracing::error!("{}", t!("log.save_pref_fail", e = e.to_string()));
                }
            }
        });
    }

    // 添加代理规则
    {
        let model = model.clone();
        let pack = v.rows_pack.clone();
        v.add_btn.set_callback(move |_| {
            add_rule(
                &pack,
                &model,
                Rule {
                    matcher: Host {
                        addr: String::new(),
                        path_prefix: "/".to_string(),
                    },
                    forward: Host {
                        addr: String::new(),
                        path_prefix: String::new(),
                    },
                },
            );
            resize_pack(&pack, &model);
            scroll_to_end(&pack);
        });
    }

    // 添加站点
    {
        let v2 = v.clone_ref();
        let site_model = site_model.clone();
        let site_rule_model = site_rule_model.clone();
        let pack = v.site_pack.clone();
        v.add_site_btn.set_callback(move |_| {
            let mut site = Site::default();
            site.enable = true;
            // 本地地址留空：启动时自动分配可用端口（不用再按序号硬编 8088+n）
            site.listen_addr = String::new();
            add_site(&v2, &pack, &site_model, &site_rule_model, site);
            resize_site_pack(&pack, &site_model);
            scroll_to_end(&pack);
            // 新加的站点直接选中，方便马上配它的规则
            let id = site_model.borrow().last().map(|e| e.id);
            select_site(&v2, &site_model, &site_rule_model, id);
        });
    }

    // 本站转发规则浮窗的关闭按钮
    {
        let v2 = v.clone_ref();
        v.rules_close_btn.set_callback(move |_| close_site_rules_popup(&v2));
    }

    // 给当前选中的站点添加一条转发规则
    {
        let v2 = v.clone_ref();
        let site_model = site_model.clone();
        let site_rule_model = site_rule_model.clone();
        v.add_site_rule_btn.set_callback(move |_| {
            let sel = selected_site();
            if sel == 0 {
                tracing::warn!("{}", t!("log.no_site_selected"));
                return;
            }
            add_site_rule(&v2.site_rule_pack, &site_rule_model, &site_model, sel);
        });
    }

    // 代理页：保存并生效（只影响代理模式）
    {
        let collect_config = collect_config.clone();
        let proxy_slot = proxy_slot.clone();
        let stats = stats.clone();
        v.save_btn.set_callback(move |_| {
            let config = collect_config();
            if let Err(e) = config.save() {
                tracing::error!("{}", t!("log.save_fail", e = e.to_string()));
                return;
            }
            tracing::info!("{}", t!("log.saved"));
            let mut slot = proxy_slot.borrow_mut();
            let Some((tx, sig)) = slot.as_mut() else { return };
            if *sig == proxy_signature(&config) {
                let _ = tx.send(Command::SetProxyRules(config.proxy_rules.clone()));
            } else {
                tracing::info!("{}", t!("log.addr_changed_restart"));
                let _ = tx.send(Command::Shutdown);
                *slot = Some((
                    daemon::spawn_proxy(config.clone(), stats.clone()),
                    proxy_signature(&config),
                ));
            }
        });
    }

    // 站点页：保存并生效（只影响本地镜像）。页底和规则弹窗里各有一个按钮，
    // 两边都走同一段逻辑 —— 在弹窗里改完规则不必先关窗再回页底保存
    {
        let collect_config = collect_config.clone();
        let sites_slot = sites_slot.clone();
        let stats = stats.clone();
        let mut page_save = v.site_page_save_btn.clone();
        let mut dialog_save = v.site_save_btn.clone();
        let install = |btn: &mut Button| {
            let collect_config = collect_config.clone();
            let sites_slot = sites_slot.clone();
            let stats = stats.clone();
            btn.set_callback(move |_| {
                // 保存不碰本地地址：自动模式下留空就存空，端口等「启动」时再分配。
                // 内存里的地址是这次运行已经绑上的，不能落盘 —— 否则下次启动会固定用那个端口
                let mut config = collect_config();
                let live: Vec<Site> = config.sites.iter().filter(|s| s.enable).cloned().collect();
                if !manual_addr() {
                    for s in &mut config.sites {
                        s.listen_addr.clear();
                    }
                }
                if let Err(e) = config.save() {
                    tracing::error!("{}", t!("log.save_fail", e = e.to_string()));
                    return;
                }
                tracing::info!("{}", t!("log.saved"));
                let mut slot = sites_slot.borrow_mut();
                let Some((tx, sig)) = slot.as_mut() else { return };
                // 跟正在跑的实例比对用内存态（已绑定的端口），配置里自动模式是空的
                let live_sig = sites_signature_of(&live);
                if *sig == live_sig {
                    let _ = tx.send(Command::SetSiteRules(live));
                } else {
                    tracing::info!("{}", t!("log.addr_changed_restart"));
                    let _ = tx.send(Command::Shutdown);
                    *slot = Some((daemon::spawn_sites(live, stats.clone()), live_sig));
                }
            });
        };
        install(&mut page_save);
        install(&mut dialog_save);
    }

    // 关窗（✕ 按钮 / 任务栏右键关闭）与自动更新重启共用：恢复系统代理后退出
    let cleanup: Rc<dyn Fn()> = Rc::new({
        let proxy_slot = proxy_slot.clone();
        let auto_proxy = v.auto_proxy.clone();
        move || {
            // 只有代理模式真的起来过，才可能被我们改过系统代理
            if proxy_slot.borrow().is_some() && auto_proxy.is_checked() {
                match sysproxy::disable() {
                    Ok(()) => tracing::info!("{}", t!("log.sys_proxy_off")),
                    Err(e) => tracing::error!("{}", t!("log.sys_proxy_off_fail", e = e.to_string())),
                }
            }
        }
    });
    {
        let c = cleanup.clone();
        v.close_btn.set_callback(move |_| {
            c();
            app::quit();
        });
        let c = cleanup.clone();
        v.win.set_callback(move |_| {
            c();
            app::quit();
        });
    }

    // 标题栏更新图标：有新版本时弹出提示窗，其余情况手动检查一次
    {
        let v2 = v.clone_ref();
        v.update_btn.clone().set_callback(move |_| match update::snapshot() {
            UpdateState::Available { .. } | UpdateState::DownloadFailed { .. } => {
                if !update_popup_open() {
                    open_update_dialog(&v2);
                }
            }
            state if state.busy() => {}
            _ => update::check_async(true),
        });
    }
    // 更新提示弹窗：立即更新 / 稍后 / ✕
    {
        v.update_now_btn.clone().set_callback(|_| match update::snapshot() {
            UpdateState::Available { tag, version }
            | UpdateState::DownloadFailed { tag, version, .. } => {
                update::download_async(tag, version);
            }
            _ => {}
        });
        let v2 = v.clone_ref();
        v.update_later_btn
            .clone()
            .set_callback(move |_| close_update_dialog(&v2));
        let v2 = v.clone_ref();
        v.update_close_btn
            .clone()
            .set_callback(move |_| close_update_dialog(&v2));
    }
    start_update_watch(v, cleanup);

    // GitHub 按钮：用系统默认浏览器打开仓库主页
    v.gh_btn.clone().set_callback(|_| open_url(env!("CARGO_PKG_REPOSITORY")));

    // 主题分段控件：立即切换 + 持久化
    for idx in 0..v.theme_btns.len() {
        let v2 = v.clone_ref();
        let model = model.clone();
        let site_model = site_model.clone();
        let site_rule_model = site_rule_model.clone();
        v.theme_btns[idx].set_callback(move |_| {
            let theme = ["system", "dark", "light"][idx];
            view::set_theme_sel(idx);
            let dark = match theme {
                "dark" => true,
                "light" => false,
                _ => matches!(dark_light::detect(), Ok(dark_light::Mode::Dark)),
            };
            apply_theme(&v2, &model, &site_model, &site_rule_model, dark);
            let mut config = AppConfig::init().unwrap_or_default();
            if config.theme != theme {
                config.theme = theme.to_string();
                if let Err(e) = config.save() {
                    tracing::error!("{}", t!("log.save_theme_fail", e = e.to_string()));
                }
            }
            tracing::info!("{}", t!("log.theme_switched"));
        });
    }

    // 语言切换：zh↔en 互切，存配置，全量重刷文案
    {
        let model = model.clone();
        let site_model = site_model.clone();
        let site_rule_model = site_rule_model.clone();
        let proxy_slot = proxy_slot.clone();
        let sites_slot = sites_slot.clone();
        let stats = stats.clone();
        let v2 = v.clone_ref();
        v.lang_btn.set_callback(move |_| {
            let next = if &*rust_i18n::locale() == "zh" { "en" } else { "zh" };
            set_locale(next);
            let proxy_running = proxy_slot.borrow().is_some();
            let sites_running = sites_slot.borrow().is_some();
            refresh_i18n(
                &v2,
                &model,
                &site_model,
                &site_rule_model,
                proxy_running,
                sites_running,
                &stats.snapshot(),
            );
            let mut config = AppConfig::init().unwrap_or_default();
            if config.language != next {
                config.language = next.to_string();
                if let Err(e) = config.save() {
                    tracing::error!("{}", t!("log.save_lang_fail", e = e.to_string()));
                }
            }
        });
    }
}

/// 蒙版层是否开着（站点规则弹窗或更新提示弹窗）
pub fn overlay_open() -> bool {
    popup_site() != 0 || UPDATE_POPUP.with(|c| c.get())
}

/// 更新提示弹窗是否开着
pub fn update_popup_open() -> bool {
    UPDATE_POPUP.with(|c| c.get())
}

/// 弹出「发现新版本」提示窗（复用蒙版层，与站点规则弹窗互斥）
pub fn open_update_dialog(v: &View) {
    if popup_site() != 0 {
        close_site_rules_popup(v);
    }
    UPDATE_POPUP.with(|c| c.set(true));
    v.rules_root.clone().hide();
    v.overlay.clone().show();
    v.update_root.clone().show();
    UPDATE_DIALOG_KEY.with(|k| k.borrow_mut().clear());
    render_update_ui(v);
    start_overlay_keepalive();
    app::redraw();
}

/// 关掉更新提示弹窗（「稍后」/ ✕）
pub fn close_update_dialog(v: &View) {
    if !UPDATE_POPUP.with(|c| c.get()) {
        return;
    }
    UPDATE_POPUP.with(|c| c.set(false));
    v.update_root.clone().hide();
    if popup_site() == 0 {
        v.overlay.clone().hide();
    } else {
        v.rules_root.clone().show();
    }
    app::redraw();
}

/// 更新图标的 tooltip 文案
fn update_tooltip(state: &UpdateState) -> String {
    match state {
        UpdateState::Checking => t!("update_checking").to_string(),
        UpdateState::UpToDate => {
            t!("update_tooltip_uptodate", version = update::CURRENT_VERSION).to_string()
        }
        UpdateState::Available { version, .. } | UpdateState::DownloadFailed { version, .. } => {
            t!("update_tooltip_available", version = version.as_str()).to_string()
        }
        UpdateState::Downloading { version, .. } => {
            t!("update_tooltip_downloading", version = version.as_str()).to_string()
        }
        UpdateState::Ready { .. } => t!("update_tooltip_installing").to_string(),
        UpdateState::Failed { message } => message.clone(),
        UpdateState::Idle => t!("update_tooltip_check").to_string(),
    }
}

/// 下载进度文案：知道总大小就显示百分比和已下载/总大小；收到数据但不知道总大小说「正在下载…」；
/// 还没收到响应头时说「正在连接下载服务器…」，避免看起来像卡住或进度倒退
fn update_progress_text(got: u64, total: Option<u64>) -> String {
    match total {
        Some(total) if total > 0 => {
            let pct = (got.min(total) * 100 / total) as u32;
            let got_s = format_bytes(got);
            let total_s = format_bytes(total);
            t!(
                "update_downloading",
                pct = pct,
                got = got_s.as_str(),
                total = total_s.as_str()
            )
            .to_string()
        }
        _ if got > 0 => t!("update_downloading_unknown").to_string(),
        _ => t!("update_downloading_connecting").to_string(),
    }
}

/// 字节数转可读文本（B / KB / MB）
fn format_bytes(n: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let v = n as f64;
    if v >= MB {
        format!("{:.1} MB", v / MB)
    } else if v >= KB {
        format!("{:.0} KB", v / KB)
    } else {
        format!("{n} B")
    }
}

/// 按当前更新状态刷标题栏图标和（开着的）提示弹窗；内容没变时跳过重绘
fn render_update_ui(v: &View) {
    let state = update::snapshot();
    let highlight = matches!(
        state,
        UpdateState::Available { .. }
            | UpdateState::DownloadFailed { .. }
            | UpdateState::Downloading { .. }
            | UpdateState::Ready { .. }
    );
    let tooltip = update_tooltip(&state);
    let icon_key = format!("{}|{highlight}|{tooltip}", &*rust_i18n::locale());
    let icon_changed = UPDATE_RENDER_KEY.with(|k| {
        let mut k = k.borrow_mut();
        if *k == icon_key {
            false
        } else {
            *k = icon_key.clone();
            true
        }
    });
    if icon_changed {
        view::set_update_highlight(highlight);
        let mut b = v.update_btn.clone();
        b.set_tooltip(&tooltip);
        b.redraw();
    }
    // 发现新版本：同一个版本只自动弹一次窗（点「稍后」关掉后靠标题栏图标再打开）
    if let UpdateState::Available { version, .. } = &state {
        let first = PROMPTED_VERSION.with(|p| {
            let mut p = p.borrow_mut();
            if *p == *version {
                false
            } else {
                *p = version.clone();
                true
            }
        });
        if first && !update_popup_open() {
            open_update_dialog(v);
            return;
        }
    }
    if update_popup_open() {
        render_update_dialog(v, &state);
    }
}

/// 更新弹窗里的动态内容（标题 / 说明 / 进度 / 按钮状态）
fn render_update_dialog(v: &View, state: &UpdateState) {
    let pal = view::current_pal();
    let version = match state {
        UpdateState::Available { version, .. }
        | UpdateState::DownloadFailed { version, .. }
        | UpdateState::Downloading { version, .. }
        | UpdateState::Ready { version } => version.as_str(),
        _ => "",
    };
    let title = t!("update_dialog_title", version = version).to_string();
    let msg = t!(
        "update_dialog_msg",
        current = update::CURRENT_VERSION,
        version = version
    )
    .to_string();
    let (status, status_color) = match state {
        UpdateState::Available { .. } => (t!("update_dialog_ready").to_string(), pal.subtext),
        UpdateState::Downloading { got, total, .. } => {
            (update_progress_text(*got, *total), pal.accent)
        }
        UpdateState::Ready { .. } => (t!("update_installing").to_string(), pal.accent),
        UpdateState::DownloadFailed { message, .. } => (
            t!("update_download_fail_short", e = message.as_str()).to_string(),
            pal.danger,
        ),
        UpdateState::Failed { message } => (message.clone(), pal.danger),
        _ => (String::new(), pal.subtext),
    };
    let retry = matches!(state, UpdateState::DownloadFailed { .. });
    let now_label = if retry {
        t!("update_retry")
    } else {
        t!("update_now")
    }
    .to_string();
    // 下载中 / 等待重启 / 重启失败时不允许关闭或重试，避免半途打断
    let busy = state.busy() || matches!(state, UpdateState::Failed { .. });
    let downloading = matches!(state, UpdateState::Downloading { .. });
    // 进度条比例：未下载时为 -2（不画），刚发起还没响应头为 -3（只画轨道），
    // 收到数据但总量未知为 -1（滑动动画），已知为 0..=1
    let frac = match state {
        UpdateState::Downloading { got, total, .. } => match total {
            Some(total) if *total > 0 => (*got as f32 / *total as f32).clamp(0.0, 1.0),
            _ if *got > 0 => -1.0,
            _ => -3.0,
        },
        _ => -2.0,
    };
    let key = format!(
        "{}|{title}|{msg}|{status}|{status_color:?}|{now_label}|{busy}",
        &*rust_i18n::locale()
    );
    let changed = UPDATE_DIALOG_KEY.with(|k| {
        let mut k = k.borrow_mut();
        if *k == key {
            false
        } else {
            *k = key.clone();
            true
        }
    });
    if changed {
        v.update_title.clone().set_label(&title);
        v.update_msg.clone().set_label(&msg);
        {
            let mut s = v.update_status.clone();
            s.set_label(&status);
            s.set_label_color(status_color);
        }
        v.update_now_btn.clone().set_label(&now_label);
        set_primary_enabled(&v.update_now_btn, !busy);
        set_enabled(&v.update_later_btn, !busy);
        set_enabled(&v.update_close_btn, !busy);
    }
    if changed || downloading {
        view::set_update_progress(frac);
        v.update_progress.clone().redraw();
    }
}

/// 主题 / 语言切换后强制重刷更新图标与弹窗（配色和文案都跟着变）
pub fn refresh_update_btn(v: &View) {
    UPDATE_RENDER_KEY.with(|k| k.borrow_mut().clear());
    UPDATE_DIALOG_KEY.with(|k| k.borrow_mut().clear());
    render_update_ui(v);
}

/// 更新状态轮询：刷新图标和弹窗；下载并替换完成后恢复系统代理、启动新版本并退出当前进程
pub fn start_update_watch(v: &View, cleanup: Rc<dyn Fn()>) {
    let v2 = v.clone_ref();
    app::add_timeout3(0.3, move |h| {
        render_update_ui(&v2);
        if let Some(version) = update::take_ready() {
            tracing::info!("{}", t!("log.update_restarting", version = version));
            cleanup();
            // 旧进程还没退出就要拉起新进程，先放掉单实例互斥量，否则新进程会把自己当第二实例退出
            crate::libs::single_instance::release();
            if let Err(e) = update::spawn_restarted() {
                // 新进程没起来：当前进程继续跑，把互斥量拿回来
                crate::libs::single_instance::activate_existing();
                let message = format!("{e:#}");
                tracing::error!("{}", t!("log.update_restart_fail", e = message));
                update::mark_failed(message);
            } else {
                app::quit();
                return;
            }
        }
        app::repeat_timeout3(0.3, h);
    });
}

/// 输入框光标闪烁（FLTK 光标设计上不闪，自己实现）
/// 注意：三处输入框都要收进来 —— 代理页监听/规则行、站点行、站点规则行，
/// 漏掉哪一处，那一处的光标就一直是根不动的实线
pub fn start_cursor_blink(
    model: Model,
    site_model: SiteModel,
    site_rule_model: SiteRuleModel,
    listen_input: Input,
) {
    let mut visible = true;
    app::add_timeout3(0.53, move |h| {
        let pal = view::current_pal();
        visible = !visible;
        let m = model.borrow();
        let sm = site_model.borrow();
        let sr = site_rule_model.borrow();
        let fp = app::focus().map(|w| w.as_widget_ptr() as usize).unwrap_or(0);
        // 弹窗开着时，卡片外的输入框不能逐帧重绘：重绘只画输入框自己、不画蒙版，
        // 那块地方就从「压暗」跳回原亮度、直接画到卡片上，0.3s 的整窗重绘再盖回去
        // —— 频率对不上，看到的就是整框一亮一暗地闪。
        // 所以这时卡片外的输入框只把光标藏成背景色（不 redraw，跟着整窗重绘生效），
        // 卡片内的规则行照常闪：它们重绘落在白卡上，不留痕迹
        let popup_open = overlay_open();
        // can_redraw=false：弹窗开着且这个输入框在卡片外，只藏光标、不重绘
        let blink = |mut inp: Input, can_redraw: bool| {
            let focused = inp.as_widget_ptr() as usize == fp;
            let want = if can_redraw {
                if focused && !visible {
                    pal.input_bg
                } else {
                    pal.text
                }
            } else {
                pal.input_bg
            };
            if inp.cursor_color() != want {
                inp.set_cursor_color(want);
                if can_redraw {
                    inp.redraw();
                }
            }
        };
        for inp in sr.iter().flat_map(|e| e.inputs.iter().cloned()) {
            blink(inp, true);
        }
        // 只触摸当前仍在模型里的输入框，删除后的行天然跳过，无悬垂指针
        let outside = m
            .iter()
            .flat_map(|e| e.inputs.iter().cloned())
            .chain(sm.iter().flat_map(|e| e.inputs.iter().cloned()))
            .chain([listen_input.clone()]);
        for inp in outside {
            blink(inp, !popup_open);
        }
        app::repeat_timeout3(0.53, h);
    });
}

/// 系统代理设置
pub mod sysproxy {
    /// 启动时设置系统 SOCKS5 代理
    pub fn enable(addr: &str) -> anyhow::Result<()> {
        set(addr, true)
    }

    /// 停止时取消系统代理
    pub fn disable() -> anyhow::Result<()> {
        set("", false)
    }

    /// 程序启动时调用一次：清掉上次意外退出残留的系统代理
    /// （能确认指纹是我们写的那套才动手；正常退出由 disable 恢复原配置）
    pub fn cleanup_leftover() {
        #[cfg(target_os = "windows")]
        if let Err(e) = cleanup_leftover_win() {
            tracing::warn!("清理残留系统代理失败: {e}");
        }
        // macOS/Linux 无独立指纹可判（用户可能真的在用回环 socks 代理），
        // 依赖 set() 启用时对即将写入地址的精确比对，不在启动时盲清
    }

    #[cfg(target_os = "windows")]
    fn cleanup_leftover_win() -> anyhow::Result<()> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let run = |args: &[&str]| {
            std::process::Command::new("reg")
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .output()
        };
        let mut content = String::new();
        for name in ["ProxyEnable", "ProxyServer", "ProxyOverride"] {
            let out = run(&["query", KEY, "/v", name])?;
            if out.status.success() {
                if let Some(v) = read_value(&out, name) {
                    content.push_str(&format!("{name}={v}\n"));
                    continue;
                }
            }
            content.push_str(&format!("{name}=\n"));
        }
        if is_self_leftover(&content) {
            tracing::info!("检测到上次退出残留的系统代理，直接清除");
            // BACKUP 为空 → set 走“关闭代理”分支并通知系统刷新
            set("", false)?;
        }
        Ok(())
    }

/// 原代理配置备份（进程被杀才会丢；残留场景由 is_self_leftover 兜底识别，见 set）
/// 内容格式各平台自定义（key=value 行）
static BACKUP: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(target_os = "windows")]
    const KEY: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings";

    /// 我们写入的代理豁免串，也是识别自残留的指纹之一
    #[cfg(target_os = "windows")]
    pub(super) const OVERRIDE: &str = "localhost;127.*;<local>";

    #[cfg(target_os = "windows")]
    fn set(addr: &str, on: bool) -> anyhow::Result<()> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let run = |args: &[&str]| {
            std::process::Command::new("reg")
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .output()
        };

        if on {
            // 备份原代理配置到内存（用户可能本来就有代理，如 Clash）
            backup(&run)?;
            // 上次意外退出没清掉的残留就是我们自己写的那套：不是“原配置”，
            // 不备份，停止时直接关闭代理，避免把死代理“还原”回去
            let stale = BACKUP.lock().unwrap().as_deref().is_some_and(is_self_leftover);
            if stale {
                *BACKUP.lock().unwrap() = None;
                tracing::info!("检测到上次退出残留的系统代理，停止时将直接清除");
            }
            run(&["add", KEY, "/v", "ProxyEnable", "/t", "REG_DWORD", "/d", "1", "/f"])?;
            // HTTP 代理（daemon 同时支持 SOCKS5 和 HTTP 代理协议）
            run(&["add", KEY, "/v", "ProxyServer", "/t", "REG_SZ", "/d", &addr, "/f"])?;
            // 只豁免本机回环；内网网段（如 192.168.*）恰恰是调试目标，不能豁免
            run(&["add", KEY, "/v", "ProxyOverride", "/t", "REG_SZ", "/d", OVERRIDE, "/f"])?;
        } else if BACKUP.lock().unwrap().is_some() {
            // 恢复备份的原配置
            restore(&run)?;
        } else {
            run(&["add", KEY, "/v", "ProxyEnable", "/t", "REG_DWORD", "/d", "0", "/f"])?;
        }

        // 通知运行中的程序（浏览器等）代理设置已变
        #[link(name = "wininet")]
        unsafe extern "C" {
            fn InternetSetOptionW(h: isize, opt: u32, buf: *const u8, len: u32) -> i32;
        }
        unsafe {
            InternetSetOptionW(0, 39, std::ptr::null(), 0); // SETTINGS_CHANGED
            InternetSetOptionW(0, 37, std::ptr::null(), 0); // REFRESH
        }
        Ok(())
    }

    /// 读一个注册表值；不存在返回 None
    #[cfg(target_os = "windows")]
    fn read_value(out: &std::process::Output, name: &str) -> Option<String> {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix(name) {
                let rest = rest.trim_start();
                if let Some((_, value)) = rest.split_once(|c: char| c.is_whitespace()) {
                    // REG_SZ    value / REG_DWORD    0x1
                    let value = value.trim_start();
                    let value = value.strip_prefix("0x").unwrap_or(value);
                    return Some(value.to_string());
                }
            }
        }
        None
    }

    #[cfg(target_os = "windows")]
    fn backup(run: &dyn Fn(&[&str]) -> std::io::Result<std::process::Output>) -> anyhow::Result<()> {
        let mut content = String::new();
        for name in ["ProxyEnable", "ProxyServer", "ProxyOverride"] {
            let out = run(&["query", KEY, "/v", name])?;
            if out.status.success() {
                if let Some(v) = read_value(&out, name) {
                    content.push_str(&format!("{name}={v}\n"));
                    continue;
                }
            }
            content.push_str(&format!("{name}=\n")); // 原本不存在
        }
        *BACKUP.lock().unwrap() = Some(content);
        Ok(())
    }

    #[cfg(target_os = "windows")]
    fn restore(run: &dyn Fn(&[&str]) -> std::io::Result<std::process::Output>) -> anyhow::Result<()> {
        let content = BACKUP.lock().unwrap().take().unwrap_or_default();
        for line in content.lines() {
            let Some((name, value)) = line.split_once('=') else { continue };
            if value.is_empty() {
                // 原本不存在：删掉我们写入的值
                let _ = run(&["delete", KEY, "/v", name, "/f"]);
            } else if name == "ProxyEnable" {
                run(&["add", KEY, "/v", name, "/t", "REG_DWORD", "/d", value, "/f"])?;
            } else {
                run(&["add", KEY, "/v", name, "/t", "REG_SZ", "/d", value, "/f"])?;
            }
        }
        Ok(())
    }

    /// 备份内容是否恰是本程序上次意外退出留下的残留（自己写的那套）
    /// 指纹：ProxyEnable=1 + ProxyOverride 是我们的豁免串 + ProxyServer 指向本机回环
    /// （用户真实代理恰好也是回环地址且豁免串完全相同才误判，代价只是停用一次，可重开）
    #[cfg(target_os = "windows")]
    pub(super) fn is_self_leftover(content: &str) -> bool {
        let (mut enable, mut server, mut over) = (String::new(), String::new(), String::new());
        for line in content.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k {
                    "ProxyEnable" => enable = v.to_string(),
                    "ProxyServer" => server = v.to_string(),
                    "ProxyOverride" => over = v.to_string(),
                    _ => {}
                }
            }
        }
        enable == "1"
            && over == OVERRIDE
            && (server.starts_with("127.0.0.1:") || server.starts_with("localhost:"))
    }

    #[cfg(target_os = "macos")]
    fn set(addr: &str, on: bool) -> anyhow::Result<()> {
        let sh = |args: &[&str]| std::process::Command::new("networksetup").args(args).output();
        let get = |args: &[&str]| -> anyhow::Result<String> {
            let out = sh(args)?;
            Ok(String::from_utf8_lossy(&out.stdout).to_string())
        };
        if on {
            let (host, port) = addr.rsplit_once(':').unwrap_or((addr, "1080"));
            // 备份当前 socks 代理状态
            let info = get(&["-getsocksfirewallproxy", "Wi-Fi"])?;
            let mut b = String::new();
            for line in info.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    let k = k.trim();
                    if matches!(k, "Enabled" | "Server" | "Port") {
                        b.push_str(&format!("{}={}\n", k.to_lowercase(), v.trim()));
                    }
                }
            }
            // 上次意外退出留下的残留（正是本程序写的 server/port）不当原配置，停止时直接 off
            let server_line = format!("server={host}\n");
            let port_line = format!("port={port}\n");
            let stale = b.contains("enabled=Yes\n")
                && b.contains(server_line.as_str())
                && b.contains(port_line.as_str());
            *BACKUP.lock().unwrap() = if stale { None } else { Some(b) };

            sh(&["-setsocksfirewallproxy", "Wi-Fi", host, port])?;
            sh(&["-setsocksfirewallproxystate", "Wi-Fi", "on"])?;
        } else if let Some(b) = BACKUP.lock().unwrap().take() {
            // 恢复原配置
            let mut enabled = "off".to_string();
            let mut server = String::new();
            let mut port = String::new();
            for line in b.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "enabled" => enabled = if v == "Yes" { "on".into() } else { "off".into() },
                        "server" => server = v.to_string(),
                        "port" => port = v.to_string(),
                        _ => {}
                    }
                }
            }
            if enabled == "on" && !server.is_empty() {
                sh(&["-setsocksfirewallproxy", "Wi-Fi", &server, &port])?;
            }
            sh(&["-setsocksfirewallproxystate", "Wi-Fi", &enabled])?;
        } else {
            sh(&["-setsocksfirewallproxystate", "Wi-Fi", "off"])?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn set(addr: &str, on: bool) -> anyhow::Result<()> {
        let sh = |args: &[&str]| std::process::Command::new("gsettings").args(args).output();
        let get = |schema: &str, key: &str| -> String {
            sh(&["get", schema, key])
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string())
                .unwrap_or_default()
        };
        if on {
            let (host, port) = addr.rsplit_once(':').unwrap_or((addr, "1080"));
            // 备份当前 GNOME 代理配置
            let mode = get("org.gnome.system.proxy", "mode");
            let b = format!(
                "mode={}\nhost={}\nport={}\n",
                mode,
                get("org.gnome.system.proxy.socks", "host"),
                get("org.gnome.system.proxy.socks", "port"),
            );
            // 上次意外退出留下的残留（正是本程序写的 host/port）不当原配置，停止时直接 none
            let host_line = format!("host={host}\n");
            let port_line = format!("port={port}\n");
            let stale = mode == "manual"
                && b.contains(host_line.as_str())
                && b.contains(port_line.as_str());
            *BACKUP.lock().unwrap() = if stale { None } else { Some(b) };

            sh(&["set", "org.gnome.system.proxy.socks", "host", host])?;
            sh(&["set", "org.gnome.system.proxy.socks", "port", port])?;
            sh(&["set", "org.gnome.system.proxy", "mode", "manual"])?;
        } else if let Some(b) = BACKUP.lock().unwrap().take() {
            // 恢复原配置
            let mut mode = "none".to_string();
            let mut host = String::new();
            let mut port = String::new();
            for line in b.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    match k {
                        "mode" => mode = v.to_string(),
                        "host" => host = v.to_string(),
                        "port" => port = v.to_string(),
                        _ => {}
                    }
                }
            }
            if !host.is_empty() {
                sh(&["set", "org.gnome.system.proxy.socks", "host", &host])?;
                sh(&["set", "org.gnome.system.proxy.socks", "port", &port])?;
            }
            sh(&["set", "org.gnome.system.proxy", "mode", &mode])?;
        } else {
            sh(&["set", "org.gnome.system.proxy", "mode", "none"])?;
        }
        Ok(())
    }
}

/// 运行中切换主题：全量重刷所有控件配色
pub fn apply_theme(
    v: &View,
    model: &Model,
    site_model: &SiteModel,
    site_rule_model: &SiteRuleModel,
    dark: bool,
) {
    // 先重刷全局色与框型（复选框框体/勾选、输入框等系统件都依赖它）
    let pal = crate::ui::apply_global_style(dark);
    view::set_current_pal(pal);
    let sel = view::current_theme_sel();

    v.win.clone().set_color(pal.border);
    v.col.clone().set_color(pal.bg);
    v.title_bar.clone().set_color(pal.bg);
    v.title.clone().set_label_color(pal.text);
    v.version.clone().set_label_color(pal.subtext);
    // 卡片
    for c in [
        &v.header,
        &v.stats_card,
        &v.log_card,
        &v.proxy_bar,
        &v.site_bar,
        &v.rules_card,
        &v.sites_card,
        &v.site_rules_card,
    ] {
        c.clone().set_color(pal.card);
    }    // 页面容器本身是窗口底色
    v.page_area.clone().set_color(pal.bg);
    // 规则弹窗：蒙版层铺满整窗，卡片跟着主题走
    v.mask.clone().set_color(pal.bg);
    v.rules_root.clone().set_color(pal.card);
    v.rules_head.clone().set_color(pal.card);
    {
        let mut rc = v.rules_close_btn.clone();
        rc.set_color(pal.card);
        rc.set_label_color(pal.subtext);
        rc.redraw();
    }
    // 更新提示弹窗（与规则弹窗共用蒙版层）
    v.update_root.clone().set_color(pal.card);
    v.update_title.clone().set_label_color(pal.text);
    v.update_msg.clone().set_label_color(pal.text);
    v.update_status.clone().set_label_color(pal.subtext);
    {
        let mut rc = v.update_close_btn.clone();
        rc.set_color(pal.card);
        rc.set_label_color(pal.subtext);
        rc.redraw();
    }
    view::style_ghost_btn(&mut v.update_later_btn.clone(), pal);
    view::style_primary_btn(&mut v.update_now_btn.clone(), pal);
    v.update_progress.clone().redraw();    for c in [&v.page_proxy, &v.page_site] {
        c.clone().set_color(pal.bg);
    }
    // 状态灯颜色跟随各自的运行状态
    v.proxy_status.clone().set_label_color(if PROXY_RUNNING.with(|c| c.get()) {
        pal.ok
    } else {
        pal.subtext
    });
    v.site_status.clone().set_label_color(if SITES_RUNNING.with(|c| c.get()) {
        pal.ok
    } else {
        pal.subtext
    });
    // 标题栏按钮恢复常态色（hover 配色事件里现读 current_pal，不用管）
    for b in [&v.min_btn, &v.close_btn, &v.gh_btn, &v.update_btn] {
        let mut b = b.clone();
        b.set_color(pal.bg);
        b.set_label_color(pal.subtext);
        b.redraw();
    }
    // GitHub 图标自绘时按 current_pal 现算，这里只要触发重绘
    v.gh_btn.clone().redraw();
    // 页签 + 主题分段控件
    view::refresh_tab_btns(&mut v.tab_btns.clone(), current_tab(), pal);
    v.tab_bar.clone().set_color(pal.seg_bg);
    v.seg.clone().set_color(pal.seg_bg);
    view::refresh_theme_btns(&mut v.theme_btns.clone(), sel, pal);
    view::style_ghost_btn(&mut v.lang_btn.clone(), pal);
    refresh_update_btn(v);
    // 统计栏
    for f in &v.stats {
        f.clone().set_label_color(pal.subtext);
    }
    // 代理模式页
    v.addr_label.clone().set_label_color(pal.subtext);
    view::style_input(&mut v.listen_input.clone(), pal);
    view::style_primary_btn(&mut v.proxy_start_btn.clone(), pal);
    {
        let mut ap = v.auto_proxy.clone();
        ap.set_label_color(pal.text);
        ap.set_color(pal.input_bg);
        ap.set_selection_color(pal.accent);
    }
    v.rule_cap.clone().set_label_color(pal.text);
    for f in &v.col_header_frames {
        f.clone().set_label_color(pal.subtext);
    }
    view::style_ghost_btn(&mut v.add_btn.clone(), pal);
    view::style_primary_btn(&mut v.save_btn.clone(), pal);
    for e in model.borrow().iter() {
        e.widget.clone().set_color(pal.card);
        for inp in &e.inputs {
            view::style_input(&mut inp.clone(), pal);
        }
        e.arrow.clone().set_label_color(pal.subtext);
        let mut d = e.del_btn.clone();
        d.set_color(pal.input_bg);
        d.set_label_color(pal.danger);
    }
    // 镜像站点页
    v.site_hint.clone().set_label_color(pal.subtext);
    view::style_primary_btn(&mut v.site_start_btn.clone(), pal);
    v.site_cap.clone().set_label_color(pal.text);
    for f in &v.site_col_header_frames {
        f.clone().set_label_color(pal.subtext);
    }
    view::style_ghost_btn(&mut v.add_site_btn.clone(), pal);
    for e in site_model.borrow().iter() {
        for inp in &e.inputs {
            view::style_input(&mut inp.clone(), pal);
        }
        for mut cb in [e.enable.clone(), e.insecure.clone()] {
            cb.set_label_color(pal.subtext);
            cb.set_color(pal.input_bg);
            cb.set_selection_color(pal.accent);
        }
        view::style_ghost_btn(&mut e.rules_btn.clone(), pal);
        view::style_ghost_btn(&mut e.open_btn.clone(), pal);
        let mut d = e.del_btn.clone();
        d.set_color(pal.input_bg);
        d.set_label_color(pal.danger);
    }
    v.site_rule_cap.clone().set_label_color(pal.text);
    for f in &v.site_rule_header_frames {
        f.clone().set_label_color(pal.subtext);
    }
    view::style_ghost_btn(&mut v.add_site_rule_btn.clone(), pal);
    view::style_primary_btn(&mut v.site_save_btn.clone(), pal);
    view::style_primary_btn(&mut v.site_page_save_btn.clone(), pal);
    for e in site_rule_model.borrow().iter() {
        e.widget.clone().set_color(pal.card);
        for inp in &e.inputs {
            view::style_input(&mut inp.clone(), pal);
        }
        e.arrow.clone().set_label_color(pal.subtext);
        let mut d = e.del_btn.clone();
        d.set_color(pal.input_bg);
        d.set_label_color(pal.danger);
    }
    // 滚动条
    for s in [&v.scroll, &v.site_scroll, &v.site_rule_scroll] {
        view::style_scroll(&mut s.clone(), pal);
    }
    // 站点行的选中底色 + 规则区标题（跟着调色板走，别漏）
    refresh_site_selection(v, site_model);
    // 日志区
    v.log_cap.clone().set_label_color(pal.text);
    let mut ld = v.log_disp.clone();
    ld.set_color(pal.input_bg);
    ld.set_text_color(pal.text);
    // 日志自带的滚动条也按列表同款刷（否则还是系统默认的宽条）
    view::style_text_scrollbars(&v.log_disp, pal);
    // 上面把主按钮重刷回主色了，运行中的锁定态得再盖一次，否则禁用按钮看着还能点
    refresh_editability(v, model, site_model, site_rule_model);
    app::redraw();
}

/// 运行中切换语言：重刷所有静态文案 + 当前动态文案
fn refresh_i18n(
    v: &View,
    model: &Model,
    site_model: &SiteModel,
    site_rule_model: &SiteRuleModel,
    proxy_running: bool,
    sites_running: bool,
    s: &crate::core::stats::StatsSnapshot,
) {
    v.win.clone().set_label(&t!("app_title"));
    v.title.clone().set_label(&t!("app_title"));
    // 页签
    for (b, key) in v.tab_btns.iter().zip(["tab_sites", "tab_proxy"]) {
        b.clone().set_label(&t!(key));
    }
    view::refresh_tab_btns(&mut v.tab_btns.clone(), current_tab(), view::current_pal());
    // 代理模式页
    v.addr_label.clone().set_label(&t!("listen_addr"));
    v.proxy_start_btn
        .clone()
        .set_label(&t!(if proxy_running { "stop" } else { "start" }));
    v.proxy_status
        .clone()
        .set_label(&t!(if proxy_running { "status_running" } else { "status_stopped" }));
    v.auto_proxy.clone().set_label(&t!("sys_proxy"));
    v.rule_cap.clone().set_label(&t!("rules_title"));
    for (f, key) in v.col_header_frames.iter().zip([
        "col_match_addr",
        "col_match_prefix",
        "",
        "col_fwd_addr",
        "col_fwd_prefix",
    ]) {
        if !key.is_empty() {
            f.clone().set_label(&t!(key));
        }
    }
    v.add_btn.clone().set_label(&t!("add_rule"));
    v.save_btn.clone().set_label(&t!("save_apply"));
    for e in model.borrow().iter() {
        e.del_btn.clone().set_label(&t!("rule_delete"));
    }
    // 镜像站点页
    v.site_hint.clone().set_label(&t!("site_hint"));
    v.site_start_btn
        .clone()
        .set_label(&t!(if sites_running { "stop" } else { "start" }));
    v.site_status
        .clone()
        .set_label(&t!(if sites_running { "status_running" } else { "status_stopped" }));
    v.site_cap.clone().set_label(&t!("sites_title"));
    for (f, key) in v.site_col_header_frames.iter().zip([
        "col_enable",
        "col_site_name",
        "col_site_listen",
        "col_site_upstream",
        "col_site_insecure",
        "",
    ]) {
        if !key.is_empty() {
            f.clone().set_label(&t!(key));
        }
    }
    // 本地地址列的表头随「手动/自动」换文案，灰字也要按新语言重刷
    view::set_addr_column(&v.site_col_header_frames, manual_addr());
    refresh_addr_hints(site_model);
    v.add_site_btn.clone().set_label(&t!("add_site"));
    v.manual_addr.clone().set_label(&t!("site_manual_addr"));
    v.manual_addr.clone().set_tooltip(&t!("site_manual_addr_tip"));
    for e in site_model.borrow().iter() {
        e.rules_btn.clone().set_label(&t!("site_rule_cfg"));
        e.open_btn.clone().set_label(&t!("site_open"));
        // tooltip 也是文案，换语言要重刷
        set_open_enabled(&e.open_btn, e.site.enable);
        e.del_btn.clone().set_label(&t!("rule_delete"));
        e.insecure.clone().set_label(&t!("site_insecure"));
    }
    // 站点规则区
    for (f, key) in v.site_rule_header_frames.iter().zip([
        "col_rule_prefix",
        "",
        "col_rule_forward",
        "col_rule_fwd_prefix",
        "",
    ]) {
        if !key.is_empty() {
            f.clone().set_label(&t!(key));
        }
    }
    v.add_site_rule_btn.clone().set_label(&t!("add_rule"));
    v.site_save_btn.clone().set_label(&t!("save_apply"));
    v.site_page_save_btn.clone().set_label(&t!("save_apply"));
    for e in site_rule_model.borrow().iter() {
        e.del_btn.clone().set_label(&t!("rule_delete"));
    }
    // 标题里带站点名，随语言重刷
    refresh_site_selection(v, site_model);
    // 主题 / 语言
    for (b, key) in v.theme_btns.iter().zip(["theme_system", "theme_dark", "theme_light"]) {
        b.clone().set_label(&t!(key));
    }
    view::refresh_theme_btns(&mut v.theme_btns.clone(), view::current_theme_sel(), view::current_pal());
    v.lang_btn.clone().set_label(&t!("lang_switch"));
    refresh_update_btn(v);
    // 统计栏
    let stats = [(&v.stats[0], "stats_active", format!("{}", s.active)), (&v.stats[1], "stats_total", format!("{}", s.total))];
    for (f, key, val) in stats {
        f.clone().set_label(&format!("{}  {}", t!(key), val));
    }
    v.stats[2].clone().set_label(&format!("{}  {}", t!("stats_up"), fmt_bytes(s.bytes_up)));
    v.stats[3].clone().set_label(&format!("{}  {}", t!("stats_down"), fmt_bytes(s.bytes_down)));
    v.log_cap.clone().set_label(&t!("log_title"));
    app::redraw();
}

/// 统计栏每秒刷新
pub fn start_stats_timer(stats: Arc<Stats>, frames: [Frame; 4]) {
    let [mut active, mut total, mut up, mut down] = frames;
    app::add_timeout3(1.0, move |h| {
        let s = stats.snapshot();
        active.set_label(&format!("{}  {}", t!("stats_active"), s.active));
        total.set_label(&format!("{}  {}", t!("stats_total"), s.total));
        up.set_label(&format!("{}  {}", t!("stats_up"), fmt_bytes(s.bytes_up)));
        down.set_label(&format!("{}  {}", t!("stats_down"), fmt_bytes(s.bytes_down)));
        app::repeat_timeout3(1.0, h);
    });
}

fn fmt_bytes(n: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if n >= GB {
        format!("{:.1} GB", n as f64 / GB as f64)
    } else if n >= MB {
        format!("{:.1} MB", n as f64 / MB as f64)
    } else if n >= KB {
        format!("{:.1} KB", n as f64 / KB as f64)
    } else {
        format!("{n} B")
    }
}

#[cfg(all(test, windows))]
mod sysproxy_tests {
    use super::sysproxy;

    // 会真实修改系统代理，默认不跑：cargo test -- --ignored sysproxy
    #[test]
    #[cfg(target_os = "windows")]
    fn self_leftover_detection() {
        let leftover = |server: &str| {
            format!("ProxyEnable=1\nProxyServer={server}\nProxyOverride={}\n", sysproxy::OVERRIDE)
        };
        // 上次意外退出留下的：指向我们监听的回环地址 + 我们的豁免串
        assert!(sysproxy::is_self_leftover(&leftover("127.0.0.1:1080")));
        assert!(sysproxy::is_self_leftover(&leftover("localhost:1080")));
        // 用户真实代理：非回环地址
        assert!(!sysproxy::is_self_leftover(&leftover("192.168.120.177:7890")));
        // 用户真实代理：回环但豁免串不同（如 Clash）
        assert!(!sysproxy::is_self_leftover("ProxyEnable=1\nProxyServer=127.0.0.1:7890\nProxyOverride=<local>\n"));
        // 原本没开代理
        assert!(!sysproxy::is_self_leftover("ProxyEnable=0\nProxyServer=\nProxyOverride=\n"));
    }

    #[test]
    #[ignore = "真实修改系统代理"]
    fn backup_restore_roundtrip() {
        // 启用前原值
        let before = reg_query("ProxyServer");
        sysproxy::enable("127.0.0.1:9999").unwrap();
        assert_eq!(reg_query("ProxyServer").as_deref(), Some("127.0.0.1:9999"));
        assert_eq!(reg_query("ProxyEnable").as_deref(), Some("1"));
        sysproxy::disable().unwrap();
        assert_eq!(reg_query("ProxyServer"), before);
    }

    fn reg_query(name: &str) -> Option<String> {
        let out = std::process::Command::new("reg")
            .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings", "/v", name])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .find(|l| l.trim_start().starts_with(name))
            .and_then(|l| l.split_whitespace().last())
            .map(|s| s.strip_prefix("0x").unwrap_or(s).to_string())
    }
}
