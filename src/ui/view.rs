//! 纯 UI：配色、样式、控件构建。不含任何业务逻辑。

use crate::core::config::{AppConfig, Rule, Site, SiteRule, listen_spec};
use rust_i18n::t;
use fltk::enums::{Align, Color, ColorDepth, Event, FrameType};
use fltk::app;
use fltk::group::{Flex, Group, Pack, PackType, Scroll};
use fltk::image::RgbImage;
use fltk::text::{TextBuffer, TextDisplay};
use fltk::{button::{Button, CheckButton}, frame::Frame, input::Input, prelude::*, valuator::Scrollbar, window::Window};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    static CURRENT_PAL: Cell<Palette> = Cell::new(palette(false));
    static THEME_SEL: Cell<usize> = Cell::new(0);
    /// 更新图标是否高亮（发现新版本 / 下载中 / 等待重启）
    static UPDATE_HIGHLIGHT: Cell<bool> = Cell::new(false);
    /// 下载进度条比例：0..=1 为已知进度，-1 为总量未知（滑动动画），-2 为未在下载（不画），-3 为刚发起还没收到响应（只画轨道）
    static UPDATE_PROGRESS: Cell<f32> = const { Cell::new(-2.0) };
}

/// 更新图标高亮开关（由逻辑层按更新状态设置）
pub fn set_update_highlight(on: bool) {
    UPDATE_HIGHLIGHT.with(|c| c.set(on));
}

/// 下载进度比例：0..=1 已知进度；-1 总量未知（滑动动画）；-2 未在下载（不绘制）；-3 连接中（只画轨道）
pub fn set_update_progress(frac: f32) {
    UPDATE_PROGRESS.with(|c| c.set(frac));
}

/// 进度条框体：圆角轨道 + 主色进度填充（总量未知时画一段往返滑动的色块）
pub fn draw_update_progress(x: i32, y: i32, w: i32, h: i32, _c: Color) {
    if w <= 0 || h <= 0 {
        return;
    }
    let frac = UPDATE_PROGRESS.with(|c| c.get());
    // -2：没在下载，什么都不画
    if (-2.5..=-1.5).contains(&frac) {
        return;
    }
    let pal = current_pal();
    let r = h / 2;
    fltk::draw::set_draw_color(pal.seg_bg);
    fltk::draw::draw_rounded_rectf(x, y, w, h, r);
    if frac < -1.5 {
        // 刚发起下载、还没拿到响应头：只画空轨道，不画会跳动的进度块，
        // 否则会被当成「已经下了一截，然后又从头开始」
        return;
    }
    if frac < 0.0 {
        // 已经收到数据但不知道总大小（chunked）：一段高亮块来回滑动，表明还在下载而不是卡住了
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f32();
        let chunk = ((w as f32) * 0.28).clamp(h as f32, w as f32) as i32;
        let span = (w - chunk).max(0) as f32;
        let phase = (now / 1.2).fract();
        let t = if phase < 0.5 { phase * 2.0 } else { (1.0 - phase) * 2.0 };
        let fx = x + (span * t).round() as i32;
        fltk::draw::set_draw_color(pal.accent);
        fltk::draw::draw_rounded_rectf(fx, y, chunk, h, r.min(chunk / 2).max(1));
    } else {
        let fw = ((w as f32) * frac.clamp(0.0, 1.0)).round() as i32;
        if fw > 0 {
            fltk::draw::set_draw_color(pal.accent);
            fltk::draw::draw_rounded_rectf(x, y, fw, h, r.min(fw / 2).max(1));
        }
    }
}

/// 当前配色（事件回调里现读，支持运行中切换主题）
pub fn current_pal() -> Palette {
    CURRENT_PAL.with(|p| p.get())
}

pub fn set_current_pal(pal: Palette) {
    CURRENT_PAL.with(|p| p.set(pal));
}

pub fn current_theme_sel() -> usize {
    THEME_SEL.with(|s| s.get())
}

pub fn set_theme_sel(sel: usize) {
    THEME_SEL.with(|s| s.set(sel));
}

pub const ROW_H: i32 = 40;
pub const ROW_GAP: i32 = 8;
/// 行内容宽：边距4*2 + 列宽190+110+24+190+110+52 + 间距10*5
pub const ROW_CONTENT_W: i32 = 4 + 190 + 10 + 110 + 10 + 24 + 10 + 190 + 10 + 110 + 10 + 52 + 4;
/// Pack 宽度（略宽于行，留呼吸空间）
pub const ROW_W: i32 = ROW_CONTENT_W + 10;

/// 站点行与规则行同高：两页控件尺寸一致，视觉上才是一套东西
pub const SITE_ROW_H: i32 = ROW_H;
pub const SITE_ROW_GAP: i32 = ROW_GAP;
/// 站点行内容宽：边距4*2 + 启用26 + 名称120 + 本地120 + 上游190 + 跳过校验90 + 按钮(52*3 + 间隙6*2) + 点击垫10*5
pub const SITE_ROW_CONTENT_W: i32 =
    4 + 26 + 10 + 120 + 10 + 120 + 10 + 190 + 10 + 90 + 10 + 168 + 4;
pub const SITE_ROW_W: i32 = SITE_ROW_CONTENT_W + 10;

/// 本地地址列：宽度。自动模式下这格是灰字只读，显示分配到的端口
pub const SITE_LISTEN_W: i32 = 120;
/// 上游地址列
pub const SITE_UPSTREAM_W: i32 = 190;

/// 站点内嵌规则行：前缀 → 转发地址 + 转发前缀
pub const SITE_RULE_ROW_H: i32 = ROW_H;
pub const SITE_RULE_ROW_GAP: i32 = ROW_GAP;
/// 边距4*2 + 前缀110 + 箭头24 + 转发190 + 转发前缀110 + 删除52 + 间距10*4
pub const SITE_RULE_ROW_CONTENT_W: i32 =
    4 + 110 + 10 + 24 + 10 + 190 + 10 + 110 + 10 + 52 + 4;
pub const SITE_RULE_ROW_W: i32 = SITE_RULE_ROW_CONTENT_W + 10;

/// 「本站转发规则」弹窗尺寸。宽 = 规则行宽 + 8 滚动条 + 16 卡片内边距(8*2) + 24 弹窗外边距(12*2)，
/// 保证表格正好铺满卡片；高固定，切站点时弹窗不跳
pub const DIALOG_W: i32 = SITE_RULE_ROW_W + 8 + 16 + 24;
pub const DIALOG_H: i32 = 380;

/// 「发现新版本」弹窗尺寸：比规则弹窗小一圈，居中浮在蒙版上
pub const UPDATE_DIALOG_W: i32 = 460;
pub const UPDATE_DIALOG_H: i32 = 240;

/// 主窗口尺寸：宽度要容下最宽的站点行（6 列 + 三个行按钮）且留出滚动条空间
pub const WIN_W: i32 = 860;
pub const WIN_H: i32 = 820;

/// 扁平化配色
#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,       // 窗口底色
    pub card: Color,     // 卡片
    pub text: Color,     // 主文本
    pub subtext: Color,  // 次要文本
    pub input_bg: Color, // 输入框
    pub seg_bg: Color,   // 分段控件（页签/主题）的槽底色
    pub row_sel: Color,  // 选中的站点行底色（规则区正在编辑谁）
    pub check_bg: Color, // 复选框框体（FLTK 用全局 FL_BACKGROUND2_COLOR 画，也影响勾的取色）
    pub accent: Color,   // 主按钮
    pub accent_hover: Color, // 主按钮悬浮
    pub hover_bg: Color, // 行内按钮/分段控件悬浮底色
    pub danger: Color,   // 删除
    pub ok: Color,       // 运行状态
    pub border: Color,   // 窗口边框
    pub field_border: Color, // 输入框/复选框描边（比 border 重一档，浅底上要看得见）
    pub field_hover: Color,  // 输入框/复选框/滚动条滑块悬浮时的描边
}

pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: Color::from_hex(0x111827),
            card: Color::from_hex(0x1f2937),
            text: Color::from_hex(0xf9fafb),
            subtext: Color::from_hex(0x9ca3af),
            input_bg: Color::from_hex(0x374151),
            seg_bg: Color::from_hex(0x111827),
            row_sel: Color::from_hex(0x1e3a5f),
            // 勾选色要过 fl_contrast(accent, check_bg) 这一关：对比不足会被换成白色，
            // 所以框体取足够深的色，蓝勾才留得住（阈值 99，accent 亮度约 121）
            check_bg: Color::from_hex(0x0a1018),
            accent: Color::from_hex(0x3b82f6),
            accent_hover: Color::from_hex(0x60a5fa),
            hover_bg: Color::from_hex(0x4b5563),
            danger: Color::from_hex(0xef4444),
            ok: Color::from_hex(0x34d399),
            border: Color::from_hex(0x374151),
            field_border: Color::from_hex(0x6b7280),
            field_hover: Color::from_hex(0x9ca3af),
        }
    } else {
        Palette {
            bg: Color::from_hex(0xf3f4f6),
            card: Color::from_hex(0xffffff),
            text: Color::from_hex(0x111827),
            subtext: Color::from_hex(0x6b7280),
            input_bg: Color::from_hex(0xf3f4f6),
            seg_bg: Color::from_hex(0xf3f4f6),
            row_sel: Color::from_hex(0xeff6ff),
            check_bg: Color::from_hex(0xf3f4f6),
            accent: Color::from_hex(0x2563eb),
            accent_hover: Color::from_hex(0x3b82f6),
            hover_bg: Color::from_hex(0xe5e7eb),
            danger: Color::from_hex(0xdc2626),
            ok: Color::from_hex(0x059669),
            border: Color::from_hex(0xe5e7eb),
            field_border: Color::from_hex(0xd1d5db),
            field_hover: Color::from_hex(0x9ca3af),
        }
    }
}

/// 全局圆角半径（RFlatBox 的绘制被重写为小圆角）
const CORNER_R: i32 = 6;

/// 自定义小圆角绘制，注册到 app::set_frame_type_cb
pub fn draw_flat_round(x: i32, y: i32, w: i32, h: i32, c: Color) {
    fltk::draw::set_draw_color(c);
    fltk::draw::draw_rounded_rectf(x, y, w, h, CORNER_R);
}

/// 微圆角（复选框等小控件用）：借用从未使用的 DownBox 框型
const CORNER_R_SMALL: i32 = 2;

/// 复选框框体：填充 + 1px 描边（不描边的话空格子在浅底上等于隐形）
pub fn draw_flat_round_small(x: i32, y: i32, w: i32, h: i32, c: Color) {
    fltk::draw::set_draw_color(c);
    fltk::draw::draw_rounded_rectf(x, y, w, h, CORNER_R_SMALL);
    fltk::draw::set_draw_color(current_pal().field_border);
    fltk::draw::draw_rounded_rect(x, y, w, h, CORNER_R_SMALL);
}

/// 输入框框体：填充 + 1px 圆角描边。
/// 单独占一个框型（RoundUpBox 本项目没别处用），不能改 RFlatBox ——
/// 卡片、按钮、页签都走 RFlatBox，一加描边全窗都是线
pub fn draw_input_round(x: i32, y: i32, w: i32, h: i32, c: Color) {
    fltk::draw::set_draw_color(c);
    fltk::draw::draw_rounded_rectf(x, y, w, h, CORNER_R);
    fltk::draw::set_draw_color(current_pal().field_border);
    fltk::draw::draw_rounded_rect(x, y, w, h, CORNER_R);
}

/// 行内按钮框体：填充 + 1px 圆角描边（与输入框同一档描边，行内看起来才是一套）
pub fn draw_btn_round(x: i32, y: i32, w: i32, h: i32, c: Color) {
    fltk::draw::set_draw_color(c);
    fltk::draw::draw_rounded_rectf(x, y, w, h, CORNER_R);
    fltk::draw::set_draw_color(current_pal().field_border);
    fltk::draw::draw_rounded_rect(x, y, w, h, CORNER_R);
}

/// 弹窗圆角：比控件圆角大一圈，蒙版之上才看得出是一张浮起来的卡片
const DIALOG_R: i32 = 12;

/// 弹窗卡片：圆角填充 + 1px 描边（圆角外露出的就是压暗后的背景）
pub fn draw_dialog_card(x: i32, y: i32, w: i32, h: i32, c: Color) {
    fltk::draw::set_draw_color(c);
    fltk::draw::draw_rounded_rectf(x, y, w, h, DIALOG_R);
    fltk::draw::set_draw_color(current_pal().border);
    fltk::draw::draw_rounded_rect(x, y, w, h, DIALOG_R);
}

thread_local! {
    /// 蒙版用的半透明黑位图。FLTK 的普通色块没有透明度，只有图片绘制会做 alpha 混合，
    /// 所以蒙版靠「画一张半透明图」实现，而不是画纯色矩形。
    /// ponytail: 按窗口尺寸缓存整张图（860x820 约 2.8MB），比每帧拼 1x1 缩放稳，
    /// 因为 FLTK 缩放绘制走的是最近邻取样，1x1 拉伸在部分平台直接什么都不画
    static MASK_IMG: std::cell::RefCell<Option<(i32, i32, RgbImage)>> =
        const { std::cell::RefCell::new(None) };
}

/// 蒙版层：铺满整窗的半透明黑，把底下的界面压暗
pub fn draw_mask(x: i32, y: i32, w: i32, h: i32, _c: Color) {
    if w <= 0 || h <= 0 {
        return;
    }
    // 位图故意比目标区域宽 1 像素：FLTK 的图片绘制在「1:1 不缩放」时走 SetDIBitsToDevice，
    // 半透明位图会被画成一片噪点（100% 缩放时能看见），缩放过 1px 走 StretchDIBits 才干净。
    // 所以永远给一个 1px 的缩放比，视觉上看不出差别
    let (iw, ih) = (w + 1, h);
    MASK_IMG.with(|cell| {
        let mut slot = cell.borrow_mut();
        let stale = !matches!(&*slot, Some((cw, ch, _)) if *cw == iw && *ch == ih);
        if stale {
            let mut buf = vec![0u8; iw as usize * ih as usize * 4];
            for px in buf.chunks_exact_mut(4) {
                px[3] = MASK_ALPHA;
            }
            let img = RgbImage::new(&buf, iw, ih, ColorDepth::Rgba8).expect("蒙版位图");
            *slot = Some((iw, ih, img));
        }
        if let Some((_, _, img)) = slot.as_mut() {
            img.draw(x, y, w, h);
        }
    });
}

/// 蒙版黑的不透明度（0-255）
const MASK_ALPHA: u8 = 0x6b;



fn style_card<G: GroupExt>(g: &mut G, pal: Palette) {
    g.set_frame(FrameType::RFlatBox);
    g.set_color(pal.card);
}

pub(crate) fn style_input(inp: &mut Input, pal: Palette) {
    inp.set_frame(FrameType::RoundUpBox);
    inp.set_color(pal.input_bg);
    inp.set_text_color(pal.text);
    inp.set_text_size(14);
    // 悬浮时在原描边上再描一圈悬浮色（FLTK 画完输入框之后再叠上去，不动它自己的文字/光标绘制）
    inp.draw(|inp| {
        if !inp.active() {
            note_disabled_hover(inp);
            return;
        }
        if mouse_over(inp) {
            fltk::draw::set_draw_color(current_pal().field_hover);
            fltk::draw::draw_rounded_rect(inp.x(), inp.y(), inp.w(), inp.h(), CORNER_R);
        }
    });
}

/// 按钮悬浮时的高亮方式
#[derive(Clone, Copy, PartialEq)]
enum Hover {
    /// 主按钮（主色底）：底色亮一档
    Primary,
    /// 行内按钮（浅底描边）：底色深一档，文字不变
    Ghost,
    /// 分段控件项：选中项底色亮一档，未选中项浮出一块浅底
    Seg,
}

/// 给按钮装悬浮反馈：鼠标在按钮上时换一套高亮配色，按下时再深一档；禁用时褪成灰底灰字。
///
/// 不在 Enter/Leave 里改配色 —— FLTK 的这两个事件不是可靠的「鼠标进出」信号：焦点变化、
/// 窗口激活都会重发 Enter，Leave 还会发给早就不在鼠标下的控件，按事件存状态会残留高亮。
/// 改成接管绘制，画的时候按当前鼠标位置和调色板现算；Enter/Leave 只用来触发一次重绘。
/// 静止配色仍由调用方/主题刷新通过 set_color/set_label_color 决定（弹窗的 ✕ 是卡片底色、
/// 分段控件的选中项是主色底），这里只在悬浮和禁用时盖上去。
///
/// 禁用态必须自己画：接管绘制后 FLTK 那套 `fl_inactive` 褪色不再生效，
/// 不补的话禁用按钮和能点的一模一样，只有鼠标放上去没反应这一个区别。
fn attach_hover(b: &mut Button, kind: Hover) {
    b.super_draw(false);
    b.draw(move |b| {
        let pal = current_pal();
        note_disabled_hover(b);
        let rest_bg = b.color();
        let rest_fg = b.label_color();
        let frame = b.frame();
        let hot = b.active() && mouse_over(b);
        let down = hot && b.value();
        let (frame, bg, fg) = if !b.active() {
            // 主按钮褪成灰底灰字（accent 没有非激活变体）；行内按钮底色不变，只把文字压灰
            let bg = if kind == Hover::Primary { pal.input_bg } else { rest_bg };
            (frame, bg, pal.subtext)
        } else {
            match (kind, hot) {
                (_, false) => (frame, rest_bg, rest_fg),
                (Hover::Primary, true) => (frame, if down { pal.accent } else { pal.accent_hover }, Color::White),
                (Hover::Ghost, true) => (frame, if down { pal.field_border } else { pal.hover_bg }, rest_fg),
                // 选中项是主色底，和主按钮一样亮一档；未选中项原本没有框，悬浮才浮出一块底
                (Hover::Seg, true) if rest_bg == pal.accent => {
                    (frame, if down { pal.accent } else { pal.accent_hover }, Color::White)
                }
                (Hover::Seg, true) => (FrameType::RFlatBox, pal.hover_bg, pal.text),
            }
        };
        if frame != FrameType::NoBox {
            fltk::draw::draw_box(frame, b.x(), b.y(), b.w(), b.h(), bg);
        }
        fltk::draw::set_font(b.label_font(), b.label_size());
        fltk::draw::set_draw_color(fg);
        fltk::draw::draw_text2(&b.label(), b.x(), b.y(), b.w(), b.h(), b.align());
    });
    b.handle(|b, ev| {
        if matches!(ev, Event::Enter | Event::Leave) {
            b.redraw();
        }
        false
    });
    ensure_hover_watch();
}

thread_local! {
    /// 上一次看到的光标物理坐标：变了就整窗重绘，让悬浮反馈跟着光标走
    static HOVER_POS: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    /// 蒙版层根组（站点规则弹窗 / 更新提示弹窗的容器）
    static OVERLAY_ROOT: std::cell::RefCell<Option<Group>> = const { std::cell::RefCell::new(None) };
}

/// 启动悬浮跟踪：配色在 draw 里按光标位置现算，不存状态；这里只在光标位置变化、
/// 且变化前后有一端落在本程序窗口里时整窗重绘（光标移出窗口也要重绘一次，撤掉悬浮态）。
fn ensure_hover_watch() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    app::add_timeout3(0.05, |h| {
        let pos = cursor_phys();
        HOVER_POS.with(|p| {
            let prev = p.replace(pos);
            if prev != pos && (cursor_over_app(prev) || cursor_over_app(pos)) {
                // 先清零再重绘：禁用控件的 draw 会重新登记，重绘完就知道光标下有没有禁用控件
                refresh_scrollbar_hover();
                DISABLED_HOVER.with(|c| c.set(false));
                app::redraw();
                app::flush();
                let no = DISABLED_HOVER.with(|c| c.get());
                if CURSOR_NO.with(|c| c.replace(no)) != no {
                    apply_disabled_cursor();
                }
            }
        });
        app::repeat_timeout3(0.05, h);
    });
}

/// 让窗口重新走一遍 WM_SETCURSOR，窗口过程会按 DISABLED_HOVER 决定要不要换成禁止光标
#[cfg(target_os = "windows")]
fn apply_disabled_cursor() {
    #[link(name = "user32")]
    unsafe extern "C" {
        fn PostMessageW(h: isize, msg: u32, wp: usize, lp: isize) -> i32;
    }
    const WM_SETCURSOR: u32 = 0x0020;
    let hwnd = MAIN_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    // lParam 低 16 位是命中测试结果，1 = HTCLIENT
    unsafe { PostMessageW(hwnd, WM_SETCURSOR, hwnd as usize, 1) };
}

/// 非 Windows 平台没有 IDC_NO 这种光标，不做处理
#[cfg(not(target_os = "windows"))]
fn apply_disabled_cursor() {}

/// 光标是否落在本程序的任一窗口里
fn cursor_over_app(p: (i32, i32)) -> bool {
    let Some(wins) = app::windows() else {
        return false;
    };
    wins.iter().any(|w| {
        window_phys_rect(w).is_some_and(|(x, y, ww, hh)| {
            p.0 >= x && p.0 < x + ww && p.1 >= y && p.1 < y + hh
        })
    })
}

pub(crate) fn style_primary_btn(b: &mut Button, pal: Palette) {
    b.set_frame(FrameType::RFlatBox);
    b.set_down_frame(FrameType::RFlatBox);
    b.set_color(pal.accent);
    b.set_label_color(Color::White);
    b.set_label_size(14);
    b.visible_focus(false); // 焦点虚线框丑，但全局关掉会导致输入框光标不闪
    attach_hover(b, Hover::Primary);
}

/// 主按钮的禁用静止色：禁用外观由 attach_hover 的绘制逻辑按 active() 现算，
/// 这里把控件自身的颜色也同步成灰底灰字，别处读 b.color() 时才不会拿到主色
pub(crate) fn style_primary_btn_disabled(b: &mut Button, pal: Palette) {
    b.set_color(pal.input_bg);
    b.set_label_color(pal.subtext);
}

pub(crate) fn style_ghost_btn(b: &mut Button, pal: Palette) {
    // 行内小按钮（配置/打开/添加）也带 1px 描边：纯填充在浅底白卡上几乎没有边界，
    // 看不出是按钮。框型见 mod.rs 里 BorderBox 的注册
    b.set_frame(FrameType::BorderBox);
    b.set_down_frame(FrameType::BorderBox);
    b.set_color(pal.input_bg);
    b.set_label_color(pal.text);
    b.visible_focus(false);
    attach_hover(b, Hover::Ghost);
}

/// 行内「删除」按钮：与 ghost 按钮同框，只把文字换成危险色
pub(crate) fn style_danger_btn(b: &mut Button, pal: Palette) {
    style_ghost_btn(b, pal);
    b.set_label_color(pal.danger);
}

/// 复选框统一字号：FLTK 的框大小直接取 labelsize，调大才会跟着变大
pub const CHECK_LABEL_SIZE: i32 = 15;

/// 复选框：框体走 DownBox（已被全局重写成微圆角平底），勾选色用主色
pub(crate) fn style_check(b: &mut CheckButton, pal: Palette, label_size: i32) {
    b.set_down_frame(FrameType::DownBox);
    b.set_color(pal.input_bg);
    b.set_selection_color(pal.accent);
    b.set_label_color(pal.text);
    b.set_label_size(label_size);
    b.visible_focus(false);
    // 悬浮时给勾选框描一圈悬浮色：框的几何照抄 Fl_Light_Button::draw ——
    // 边长取 labelsize（上限 25），相对控件左上角 (2, (h - 边长) / 2)
    b.draw(|b| {
        if !b.active() {
            note_disabled_hover(b);
            return;
        }
        if !mouse_over(b) {
            return;
        }
        let side = b.label_size().min(25);
        let (bx, by) = (b.x() + 2, b.y() + (b.h() - side) / 2);
        fltk::draw::set_draw_color(current_pal().field_hover);
        fltk::draw::draw_rounded_rect(bx, by, side, side, CORNER_R_SMALL);
    });
}

fn caption(text: &str, pal: Palette) -> Frame {
    let mut f = Frame::default().with_label(text);
    f.set_label_color(pal.text);
    f.set_label_size(16);
    f.set_align(Align::Left | Align::Inside);
    f
}

/// 主窗口所有需要被逻辑层操作的控件句柄
pub struct View {
    pub win: Window,
    pub col: Flex,
    pub title_bar: Flex,
    pub icon: Frame,
    pub title: Frame,
    /// 标题栏右侧的版本号（跟着 Cargo.toml 走）
    pub version: Frame,
    /// 顶栏：页签 + 主题 + 语言（两种模式共用）
    pub header: Flex,
    pub tab_bar: Flex,
    pub tab_btns: Vec<Button>,
    pub seg: Flex,
    pub theme_btns: Vec<Button>,
    pub lang_btn: Button,
    /// 更新按钮：启动自动检查 GitHub Release，有新版本时点击下载替换并重启
    pub update_btn: Button,
    /// 页面容器：代理页和站点页绝对定位叠放，靠 hide/show 切换
    pub page_area: Group,
    pub page_proxy: Flex,
    pub page_site: Flex,
    // ---- 代理模式页 ----
    pub proxy_bar: Flex,
    pub addr_label: Frame,
    pub listen_input: Input,
    pub proxy_start_btn: Button,
    pub proxy_status: Frame,
    pub auto_proxy: CheckButton,
    pub rules_card: Flex,
    pub rule_cap: Frame,
    pub col_header_frames: Vec<Frame>,
    pub scroll: Scroll,
    pub rows_pack: Pack,
    pub add_btn: Button,
    pub save_btn: Button,
    // ---- 镜像站点页 ----
    pub site_bar: Flex,
    pub site_hint: Frame,
    pub site_start_btn: Button,
    pub site_status: Frame,
    pub sites_card: Flex,
    pub site_cap: Frame,
    pub site_header: Flex,
    pub site_col_header_frames: Vec<Frame>,
    pub site_scroll: Scroll,
    pub site_pack: Pack,
    /// 「手动配置本地地址」开关：关着时本地地址列整列收起
    pub manual_addr: CheckButton,
    pub add_site_btn: Button,
    /// 站点页底部的「保存并生效」：站点行（名称/端口/上游/启用）改完直接存，
    /// 不用先点「配置」进弹窗再保存
    pub site_page_save_btn: Button,
    // ---- 本站转发规则弹窗（点站点行「配置」弹出的蒙版层） ----
    pub overlay: Group,
    pub mask: Frame,
    pub rules_root: Flex,
    pub rules_head: Flex,
    pub rules_close_btn: Button,
    pub site_rules_card: Flex,
    pub site_rule_cap: Frame,
    pub site_rule_header_frames: Vec<Frame>,
    pub site_rule_scroll: Scroll,
    pub site_rule_pack: Pack,
    pub add_site_rule_btn: Button,
    pub site_save_btn: Button,
    // ---- 更新提示弹窗（与站点规则弹窗共用同一层蒙版，二者互斥显示） ----
    pub update_root: Flex,
    pub update_title: Frame,
    pub update_close_btn: Button,
    pub update_msg: Frame,
    pub update_status: Frame,
    /// 下载进度条（仅下载中显示，固定占位避免弹窗跳动）
    pub update_progress: Frame,
    pub update_now_btn: Button,
    pub update_later_btn: Button,
    // ---- 两页共用 ----
    pub stats_card: Flex,
    pub stats: [Frame; 4],
    pub log_card: Flex,
    pub log_cap: Frame,
    pub log_disp: TextDisplay,
    pub log_buf: TextBuffer,
    pub close_btn: Button,
    pub min_btn: Button,
    pub gh_btn: Button,
}

impl View {
    /// 控件句柄克隆（fltk 句柄是廉价引用），供回调里持有
    pub fn clone_ref(&self) -> View {
        View {
            win: self.win.clone(),
            col: self.col.clone(),
            title_bar: self.title_bar.clone(),
            icon: self.icon.clone(),
            title: self.title.clone(),
            version: self.version.clone(),
            header: self.header.clone(),
            tab_bar: self.tab_bar.clone(),
            tab_btns: self.tab_btns.clone(),
            seg: self.seg.clone(),
            theme_btns: self.theme_btns.clone(),
            lang_btn: self.lang_btn.clone(),
            update_btn: self.update_btn.clone(),
            page_area: self.page_area.clone(),
            page_proxy: self.page_proxy.clone(),
            page_site: self.page_site.clone(),
            proxy_bar: self.proxy_bar.clone(),
            addr_label: self.addr_label.clone(),
            listen_input: self.listen_input.clone(),
            proxy_start_btn: self.proxy_start_btn.clone(),
            proxy_status: self.proxy_status.clone(),
            auto_proxy: self.auto_proxy.clone(),
            rules_card: self.rules_card.clone(),
            rule_cap: self.rule_cap.clone(),
            col_header_frames: self.col_header_frames.clone(),
            scroll: self.scroll.clone(),
            rows_pack: self.rows_pack.clone(),
            add_btn: self.add_btn.clone(),
            save_btn: self.save_btn.clone(),
            site_bar: self.site_bar.clone(),
            site_hint: self.site_hint.clone(),
            site_start_btn: self.site_start_btn.clone(),
            site_status: self.site_status.clone(),
            sites_card: self.sites_card.clone(),
            site_cap: self.site_cap.clone(),
            site_header: self.site_header.clone(),
            site_col_header_frames: self.site_col_header_frames.clone(),
            site_scroll: self.site_scroll.clone(),
            site_pack: self.site_pack.clone(),
            manual_addr: self.manual_addr.clone(),
            add_site_btn: self.add_site_btn.clone(),
            site_page_save_btn: self.site_page_save_btn.clone(),
            overlay: self.overlay.clone(),
            mask: self.mask.clone(),
            rules_root: self.rules_root.clone(),
            rules_head: self.rules_head.clone(),
            rules_close_btn: self.rules_close_btn.clone(),
            site_rules_card: self.site_rules_card.clone(),
            site_rule_cap: self.site_rule_cap.clone(),
            site_rule_header_frames: self.site_rule_header_frames.clone(),
            site_rule_scroll: self.site_rule_scroll.clone(),
            site_rule_pack: self.site_rule_pack.clone(),
            add_site_rule_btn: self.add_site_rule_btn.clone(),
            site_save_btn: self.site_save_btn.clone(),
            update_root: self.update_root.clone(),
            update_title: self.update_title.clone(),
            update_close_btn: self.update_close_btn.clone(),
            update_msg: self.update_msg.clone(),
            update_status: self.update_status.clone(),
            update_progress: self.update_progress.clone(),
            update_now_btn: self.update_now_btn.clone(),
            update_later_btn: self.update_later_btn.clone(),
            stats_card: self.stats_card.clone(),
            stats: self.stats.clone(),
            log_card: self.log_card.clone(),
            log_cap: self.log_cap.clone(),
            log_disp: self.log_disp.clone(),
            log_buf: self.log_buf.clone(),
            close_btn: self.close_btn.clone(),
            min_btn: self.min_btn.clone(),
            gh_btn: self.gh_btn.clone(),
        }
    }
}

/// 主题初始选中项：0=跟随系统 1=深色 2=浅色
pub fn theme_index(config: &AppConfig) -> usize {
    match config.theme.as_str() {
        "dark" => 1,
        "light" => 2,
        _ => 0,
    }
}

/// GitHub 标记（simple-icons 的 24×24 路径），随主题配色重新填充
const GITHUB_MARK: &str = "M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12";

/// 检查更新图标（Material Icons 的 refresh 路径），随主题配色重新填充
const UPDATE_MARK: &str = "M17.65 6.35C16.2 4.9 14.21 4 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08c-.82 2.33-3.04 4-5.65 4-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z";

/// 图标在按钮里的边长（逻辑像素）：和 `—`/`✕` 的视觉高度对齐
const GH_ICON: i32 = 15;

/// 生成指定颜色的图标（fltk 1.5 没有 svg feature，但 SvgImage 本身可用）
/// 必须 scale 到目标尺寸：不带 svg feature 时 `draw(x, y, w, h)` 不会缩放，会按原始 24 单位画并裁掉
fn icon_svg(mark: &str, color: Color) -> Option<fltk::image::SvgImage> {
    let svg = format!(
        r#"<svg viewBox="0 0 24 24" xmlns="http://www.w3.org/2000/svg"><path fill="{}" d="{mark}"/></svg>"#,
        color.to_hex_str()
    );
    let mut img = fltk::image::SvgImage::from_data(&svg).ok()?;
    img.scale(GH_ICON, GH_ICON, false, true);
    Some(img)
}

/// 图标缓存：自绘时按当前配色取用，换主题后自动重新生成。
/// `(生成图标用的颜色, 图标)` —— 颜色不同说明主题变了，得重画一份新的
type IconSlot = std::cell::RefCell<(Color, Option<fltk::image::SvgImage>)>;
type IconCache = std::rc::Rc<IconSlot>;

/// 图标按钮自己画：底板 + 正中的图标。
/// 不用 widget 自带的 image：FLTK 把「图 + 空标签」当成图上文下整体居中，图标会被顶到
/// 上半格；而且这条绘制路径还会在按钮上方留下残影。
fn draw_icon(b: &mut Button, cache: &IconSlot, mark: &str, bg: Color, fg: Color) {
    let (x, y, w, h) = (b.x(), b.y(), b.w(), b.h());
    fltk::draw::draw_box(b.frame(), x, y, w, h, bg);
    let mut slot = cache.borrow_mut();
    if slot.0 != fg || slot.1.is_none() {
        slot.0 = fg;
        slot.1 = icon_svg(mark, fg);
    }
    if let Some(img) = slot.1.as_mut() {
        // +1 再除：向上取整半像素，和右边 `—`/`✕` 的视觉中线对齐
        let (ix, iy) = (x + (w - GH_ICON) / 2, y + (h - GH_ICON + 1) / 2);
        img.draw(ix, iy, GH_ICON, GH_ICON);
    }
}

fn draw_icon_btn(b: &mut Button, cache: &IconSlot) {
    let pal = current_pal();
    let (bg, fg) = chrome_colors(pal, b.active() && mouse_over(b), false);
    draw_icon(b, cache, GITHUB_MARK, bg, fg);
}

/// 更新图标：平时灰图标，发现新版本 / 下载中 / 等待重启时换主色提醒
fn draw_update_icon_btn(b: &mut Button, cache: &IconSlot) {
    let pal = current_pal();
    let (bg, fg) = chrome_colors(pal, b.active() && mouse_over(b), false);
    let fg = if UPDATE_HIGHLIGHT.with(|c| c.get()) { pal.accent } else { fg };
    draw_icon(b, cache, UPDATE_MARK, bg, fg);
}

/// 标题栏按钮配色：平时透明底灰字，悬浮时换成描边色底 + 正文色文字（关闭键是危险色底白字）
fn chrome_colors(pal: Palette, hot: bool, danger: bool) -> (Color, Color) {
    if !hot {
        (pal.bg, pal.subtext)
    } else if danger {
        (pal.danger, Color::White)
    } else {
        (pal.border, pal.text)
    }
}

/// 标题栏按钮：ghost 静止态 + hover 变色，点击转发给 callback。
/// hover 配色和普通按钮一样在 draw 里按光标位置现算，不靠 Enter/Leave 存状态。
fn chrome_btn(label: &str, danger_hover: bool) -> Button {
    let mut b = Button::default().with_label(label);
    b.set_frame(FrameType::RFlatBox);
    b.set_label_size(12);
    b.visible_focus(false);
    let pal = current_pal();
    b.set_color(pal.bg);
    b.set_label_color(pal.subtext);
    b.super_draw(false);
    b.draw(move |b| {
        let pal = current_pal();
        let (bg, fg) = chrome_colors(pal, b.active() && mouse_over(b), danger_hover);
        fltk::draw::draw_box(b.frame(), b.x(), b.y(), b.w(), b.h(), bg);
        fltk::draw::set_font(b.label_font(), b.label_size());
        fltk::draw::set_draw_color(fg);
        fltk::draw::draw_text2(&b.label(), b.x(), b.y(), b.w(), b.h(), b.align());
    });
    b.handle(|b, ev| match ev {
        Event::Released => {
            b.do_callback();
            true
        }
        Event::Push => true,
        Event::Enter | Event::Leave => {
            b.redraw();
            true
        }
        _ => false,
    });
    ensure_hover_watch();
    b
}

/// 无边框窗口的拖动条：按下记位置，拖动移动窗口
///
/// 位移按物理像素算，不用 FLTK 的根坐标：那是逻辑值，跨不同 DPI 的显示器时换算基准
/// 会跟着换，拿它算位移窗口会跳，甚至会跟鼠标脱节。
fn attach_drag<W: WidgetBase>(w: &mut W, win: &Window) {
    let mut win = win.clone();
    let mut last = (0, 0);
    w.handle(move |_, ev| match ev {
        Event::Push => {
            last = cursor_phys();
            true
        }
        Event::Drag => {
            let cur = cursor_phys();
            move_window_phys(&mut win, cur.0 - last.0, cur.1 - last.1);
            last = cur;
            true
        }
        _ => false,
    });
}

/// 鼠标当前的物理坐标（不随显示器缩放变化）
#[cfg(target_os = "windows")]
fn cursor_phys() -> (i32, i32) {
    #[link(name = "user32")]
    unsafe extern "C" {
        fn GetCursorPos(p: *mut [i32; 2]) -> i32;
    }
    let mut p = [0i32; 2];
    unsafe { GetCursorPos(&mut p) };
    (p[0], p[1])
}

/// 非 Windows 平台没有物理/逻辑之分，直接用 FLTK 的根坐标
#[cfg(not(target_os = "windows"))]
fn cursor_phys() -> (i32, i32) {
    (app::event_x_root(), app::event_y_root())
}

/// 按物理像素平移窗口，尺寸不动
#[cfg(target_os = "windows")]
fn move_window_phys(win: &mut Window, dx: i32, dy: i32) {
    #[link(name = "user32")]
    unsafe extern "C" {
        fn GetWindowRect(h: isize, r: *mut [i32; 4]) -> i32;
        fn SetWindowPos(h: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    }
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    let hwnd = win.raw_handle() as isize;
    if hwnd == 0 || (dx == 0 && dy == 0) {
        return;
    }
    let mut r = [0i32; 4];
    unsafe { GetWindowRect(hwnd, &mut r) };
    unsafe { SetWindowPos(hwnd, 0, r[0] + dx, r[1] + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

/// 非 Windows 平台直接走 FLTK 自己的移动
#[cfg(not(target_os = "windows"))]
fn move_window_phys(win: &mut Window, dx: i32, dy: i32) {
    win.set_pos(win.x() + dx, win.y() + dy);
}

/// 光标是否压在控件上。
///
/// 不用 FLTK 的 belowmouse / Enter-Leave：实测鼠标直接跳进窗口、或窗口重新激活时，分组
/// 的命中测试会漏掉按钮（belowmouse 停在顶层窗口上），悬浮态时有时无；鼠标直接移出窗口
/// 时按钮也收不到 Leave，高亮会留在画面上。这里直接拿 Win32 的真实光标坐标比控件矩形。
fn mouse_over<W: WidgetExt>(w: &W) -> bool {
    cursor_on(w) && !hidden_by_overlay(w)
}

/// 光标是否压在这个控件的可见区域上（不看蒙版层）
fn cursor_on<W: WidgetExt>(w: &W) -> bool {
    let Some((x, y, ww, hh)) = widget_screen_rect(w) else {
        return false;
    };
    let (cx, cy) = cursor_phys();
    let (cx, cy) = (cx as f32, cy as f32);
    cx >= x && cx < x + ww && cy >= y && cy < y + hh
}

thread_local! {
    /// 本轮绘制里是否有禁用的控件压在光标下：决定窗口光标显不显示「禁止」
    static DISABLED_HOVER: Cell<bool> = const { Cell::new(false) };
    /// 上一次真正应用到窗口上的「禁止光标」状态，只在变化时去刷光标
    static CURSOR_NO: Cell<bool> = const { Cell::new(false) };
}

/// 绘制时登记「光标正压在这个禁用控件上」。
///
/// FLTK 没有「禁止」光标（Cursor 枚举里压根没有这一项），所以只能自己记一个标志，
/// 由悬浮轮询在整窗重绘之后读出来，再让窗口过程在 WM_SETCURSOR 里换成 IDC_NO。
fn note_disabled_hover<W: WidgetExt>(w: &W) {
    if w.active() {
        return;
    }
    if mouse_over(w) {
        DISABLED_HOVER.with(|c| c.set(true));
    }
}

/// 控件的可见矩形（窗口坐标系，与 FLTK 1.4 的 x()/y() 同一基准）。
///
/// 沿父链逐级取交集：滚动区里被裁掉的行仍然占着原来的坐标，只按控件自身矩形判定
/// 会把「滚到视口外」的按钮/输入框当成压在光标下面。
fn visible_rect<W: WidgetExt>(w: &W) -> (i32, i32, i32, i32) {
    let (mut x, mut y, mut ww, mut hh) = (w.x(), w.y(), w.w(), w.h());
    let Some(win) = w.window() else {
        return (x, y, ww, hh);
    };
    let winp = win.as_widget_ptr();
    let mut cur = w.parent();
    while let Some(p) = cur {
        if p.as_widget_ptr() == winp {
            break;
        }
        // FLTK 1.4 的控件坐标已经是窗口坐标，直接和父控件矩形求交
        let l = x.max(p.x());
        let t = y.max(p.y());
        let r = (x + ww).min(p.x() + p.w());
        let b = (y + hh).min(p.y() + p.h());
        x = l;
        y = t;
        ww = (r - l).max(0);
        hh = (b - t).max(0);
        if ww == 0 || hh == 0 {
            break;
        }
        cur = p.parent();
    }
    (x, y, ww, hh)
}

/// 蒙版层开着、而控件不在蒙版层里：被压暗的那一层不响应悬浮，
/// 否则鼠标划过蒙版会把底下的按钮点亮
fn hidden_by_overlay<W: WidgetExt>(w: &W) -> bool {
    OVERLAY_ROOT.with(|cell| {
        let borrow = cell.borrow();
        let Some(ov) = borrow.as_ref() else {
            return false;
        };
        if !ov.visible() {
            return false;
        }
        let ovp = ov.as_widget_ptr();
        let mut cur = w.parent();
        while let Some(p) = cur {
            if p.as_widget_ptr() == ovp {
                return false;
            }
            cur = p.parent();
        }
        true
    })
}

/// 控件在屏幕上的物理矩形（左、上、宽、高）
#[cfg(target_os = "windows")]
fn widget_screen_rect<W: WidgetExt>(w: &W) -> Option<(f32, f32, f32, f32)> {
    let win = w.window()?;
    let (wx, wy, ww, wh) = window_phys_rect(&*win)?;
    if win.w() <= 0 || win.h() <= 0 {
        return None;
    }
    // 窗口逻辑尺寸和物理尺寸的比值就是这块屏当前的缩放，控件的逻辑坐标乘上去即物理坐标
    let sx = ww as f32 / win.w() as f32;
    let sy = wh as f32 / win.h() as f32;
    let (vx, vy, vw, vh) = visible_rect(w);
    Some((
        wx as f32 + vx as f32 * sx,
        wy as f32 + vy as f32 * sy,
        vw as f32 * sx,
        vh as f32 * sy,
    ))
}

/// 非 Windows 平台没有物理/逻辑之分，FLTK 的根坐标就是屏幕坐标
#[cfg(not(target_os = "windows"))]
fn widget_screen_rect<W: WidgetExt>(w: &W) -> Option<(f32, f32, f32, f32)> {
    let win = w.window()?;
    let (vx, vy, vw, vh) = visible_rect(w);
    // 控件的 x()/y() 是窗口坐标，加上窗口自己的根坐标才是屏幕坐标
    Some((
        (win.x_root() + vx) as f32,
        (win.y_root() + vy) as f32,
        vw as f32,
        vh as f32,
    ))
}

/// 窗口的物理矩形（左、上、宽、高）
#[cfg(target_os = "windows")]
fn window_phys_rect<W: WindowExt + ?Sized>(win: &W) -> Option<(i32, i32, i32, i32)> {
    #[link(name = "user32")]
    unsafe extern "C" {
        fn GetWindowRect(h: isize, r: *mut [i32; 4]) -> i32;
    }
    let hwnd = win.raw_handle() as isize;
    if hwnd == 0 {
        return None;
    }
    let mut r = [0i32; 4];
    unsafe { GetWindowRect(hwnd, &mut r) };
    Some((r[0], r[1], r[2] - r[0], r[3] - r[1]))
}

/// 非 Windows 平台没有物理/逻辑之分
#[cfg(not(target_os = "windows"))]
fn window_phys_rect<W: WindowExt + ?Sized>(win: &W) -> Option<(i32, i32, i32, i32)> {
    Some((win.x_root(), win.y_root(), win.w(), win.h()))
}

/// 扁平滚动条：细条 + 平槽隐形 + 圆角滑块
pub(crate) fn style_scroll(scroll: &mut Scroll, pal: Palette) {
    scroll.set_frame(FrameType::NoBox);
    scroll.set_color(pal.card);
    //（FLTK 首尾箭头按钮和滑块共用配色，8px 下只剩两个不可见的微点）
    scroll.set_scrollbar_size(8);
    for mut sb in [scroll.scrollbar(), scroll.hscrollbar()] {
        style_plain_scrollbar(&mut sb, pal);
    }
    // 只在鼠标真的压在本列表上时才让滚轮生效：
    // Fl_Group 会把没人认领的滚轮事件转发给所有兄弟控件，于是日志区一滚就把站点列表带走了。
    // 注意必须先 super_handle_first(false) —— fltk-rs 默认让 FLTK 内建 handle 先执行，
    // 内建那一跑列表就已经滚了，事后在闭包里吞事件根本来不及
    scroll.super_handle_first(false);
    scroll.handle(|s, ev| ev == Event::MouseWheel && !mouse_over(s));
}

// 滑块颜色就是 selection_color：悬浮时把它换成悬浮色（见 refresh_scrollbar_hover）
thread_local! {
    /// 所有扁平滚动条。日志区那两条是 Fl_Text_Display 的内部子控件，拿不到派生句柄，
    /// 挂不了绘制钩子，所以统一在悬浮轮询里按光标位置刷 selection_color
    static SCROLLBARS: std::cell::RefCell<Vec<Scrollbar>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 单条滚动条的统一外观（列表 Scroll 和日志 TextDisplay 共用，风格才不会两套）
pub(crate) fn style_plain_scrollbar(sb: &mut Scrollbar, pal: Palette) {
    sb.set_frame(FrameType::FlatBox);
    sb.set_color(pal.card);
    sb.set_selection_color(pal.border);
    // 滑块走专门注册的框型（见 draw_scroll_thumb）：同一框型也被 FLTK 拿去画两端那个
    // 8x8 的箭头按钮，所以那里按尺寸直接不画，滚轮条就只剩一根圆头滑块
    sb.set_slider_frame(FrameType::RoundedBox);
    // 箭头图案是按 labelcolor 画的，跟槽底同色就看不见了
    sb.set_label_color(pal.card);
    SCROLLBARS.with(|list| {
        let mut list = list.borrow_mut();
        let ptr = sb.as_widget_ptr();
        if !list.iter().any(|s| s.as_widget_ptr() == ptr) {
            list.push(sb.clone());
        }
    });
}

/// 按光标位置刷所有滚动条的滑块色：悬浮时换悬浮色，其余恢复静止色
fn refresh_scrollbar_hover() {
    let pal = current_pal();
    SCROLLBARS.with(|list| {
        for mut sb in list.borrow_mut().iter().cloned() {
            let want = if sb.active() && mouse_over(&sb) { pal.field_hover } else { pal.border };
            if sb.selection_color() != want {
                sb.set_selection_color(want);
            }
        }
    });
}

/// 滚动条滑块：圆头细条；两端箭头按钮用的是同一个框型（尺寸只有 8x8），直接跳过不画
pub fn draw_scroll_thumb(x: i32, y: i32, w: i32, h: i32, c: Color) {
    // 两端箭头按钮正好是「滚动条粗细 × 滚动条粗细」的正方形，滑块则是长条（最短也有粗细的一半），
    // 所以按正方形判定跳过 —— 滚动条就只剩一根圆头滑块
    if w == h {
        return;
    }
    fltk::draw::set_draw_color(c);
    // 半径比半宽小 1：半宽正好等于半径时两条弧在正中相接，FLTK 会在弧顶留一个像素缺口，
    // 放大看就是滑块两头的小尖角
    let r = ((w.min(h) / 2) - 1).max(1);
    fltk::draw::draw_rounded_rectf(x, y, w, h, r);
}

/// 日志区是 Fl_Text_Display，自带两条 Fl_Scrollbar 子控件（FLTK 不把它们公开给 fltk-rs），
/// 只能按 Group 取出子控件来刷配色，否则日志滚动条还是系统默认的宽条箭头样式
pub(crate) fn style_text_scrollbars(disp: &TextDisplay, pal: Palette) {
    // SAFETY: Fl_Text_Display 是 Fl_Group 的子类，子控件就是两条 Fl_Scrollbar；
    // 只读 children 列表并用 widget 指针重建 Scrollbar 句柄，与 parent_scroll 同一套路
    let g = unsafe { Group::from_widget_ptr(disp.as_widget_ptr()) };
    for i in 0..g.children() {
        let Some(ch) = g.child(i) else { continue };
        let mut sb = unsafe { Scrollbar::from_widget_ptr(ch.as_widget_ptr()) };
        style_plain_scrollbar(&mut sb, pal);
    }
}

/// 列宽定义：(locale key, 宽度)
const RULE_COLS: [(&str, i32); 5] = [
    ("col_match_addr", 190),
    ("col_match_prefix", 110),
    ("", 24),
    ("col_fwd_addr", 190),
    ("col_fwd_prefix", 110),
];
const SITE_COLS: [(&str, i32); 6] = [
    ("col_enable", 26),
    ("col_site_name", 120),
    ("col_site_listen", 120),
    ("col_site_upstream", 190),
    ("col_site_insecure", 90),
    ("", 168),
];
const SITE_RULE_COLS: [(&str, i32); 5] = [
    ("col_rule_prefix", 110),
    ("", 24),
    ("col_rule_forward", 190),
    ("col_rule_fwd_prefix", 110),
    ("", 52),
];

/// 表头行：与下方输入框逐列对齐（同几何参数：margin 4 / pad 10 / 固定列宽）
fn header_row(cols: &[(&str, i32)], pal: Palette) -> (Flex, Vec<Frame>) {
    let mut row = Flex::default().row();
    row.set_margin(4);
    row.set_pad(10);
    let mut frames = Vec::new();
    for &(key, w) in cols {
        let mut f = Frame::default();
        if !key.is_empty() {
            f.set_label(&t!(key));
        }
        f.set_label_color(pal.subtext);
        f.set_label_size(12);
        f.set_align(Align::Left | Align::Inside);
        row.fixed(&f, w);
        frames.push(f);
    }
    row.end();
    (row, frames)
}

/// 本地地址列的两种形态：手动模式是可编辑输入框，自动模式是灰字只读。
/// 表头文案跟着换，两种形态占用同一格宽度，列不会错位
pub fn set_addr_column(frames: &[Frame], manual: bool) {
    if frames.len() < 4 {
        return;
    }
    let mut listen = frames[2].clone();
    listen.set_label(&t!(if manual {
        "col_site_listen"
    } else {
        "col_site_listen_auto"
    }));
    listen.set_label_color(current_pal().subtext);
}

/// 本地地址那一格的两种形态（输入框 / 只读灰字）共用一格，按模式互斥显示。
///
/// Fl_Flex 不给隐藏的子控件排位置（隐藏的那个一直停在 0,0），所以切换前先把当前
/// 可见那一方的几何抄给另一方 —— 否则刚显示出来的输入框会落在窗口左上角，
/// 看起来「勾了手动配置却输不进去」
pub fn swap_addr_form(listen: &mut Input, hint: &mut Frame, manual: bool) {
    if manual {
        let (x, y, w, h) = (hint.x(), hint.y(), hint.w(), hint.h());
        listen.resize(x, y, w, h);
        hint.hide();
        listen.show();
    } else {
        let (x, y, w, h) = (listen.x(), listen.y(), listen.w(), listen.h());
        hint.resize(x, y, w, h);
        listen.hide();
        hint.show();
    }
}

/// 构建整个窗口（不 show，由调用方决定时机）
pub fn build(config: &AppConfig, pal: Palette) -> View {
    let mut win = Window::default().with_size(WIN_W, WIN_H).center_screen();
    win.set_label(&t!("app_title"));
    win.set_border(false); // 无边框
    // 窗口/任务栏图标（内嵌，无外部文件依赖）
    if let Ok(icon) = fltk::image::PngImage::from_data(include_bytes!("../../assets/app-icon-64.png")) {
        win.set_icon(Some(icon));
    }
    // 窗口底色当边框用，内容区内缩 1px 形成浅色边框
    win.set_color(pal.border);

    // ---- 标题栏：贴顶独立一行（无边框窗口：拖动移动 + 关闭） ----
    let mut title_bar = Flex::new(1, 1, WIN_W - 2, 32, None).row();
    title_bar.set_frame(FrameType::FlatBox);
    title_bar.set_color(pal.bg);
    title_bar.set_margin(2);
    // 标题栏图标（Frame 不会自动缩放，手动缩到 16px）
    let mut icon = Frame::default();
    if let Ok(mut img) = fltk::image::PngImage::from_data(include_bytes!("../../assets/app-icon-64.png")) {
        img.scale(20, 20, true, true);
        icon.set_image(Some(img));
        icon.set_frame(FrameType::NoBox);
    }
    title_bar.fixed(&icon, 26);
    let mut title = Frame::default().with_label(&t!("app_title"));
    title.set_label_size(16);
    title.set_label_color(pal.text);
    title.set_align(Align::Left | Align::Inside);
    let mut filler = Frame::default();
    // 版本号跟着 Cargo.toml 走（发版时不用再改 UI 文案）：放在右侧按钮组左边，灰字
    let mut version = Frame::default().with_label(&format!("v{}", env!("CARGO_PKG_VERSION")));
    version.set_label_size(12);
    version.set_label_color(pal.subtext);
    version.set_align(Align::Right | Align::Inside);
    title_bar.fixed(&version, 60);
    // 检查更新：版本号旁边的图标按钮（启动后自动检查一次，有新版本时弹窗提示）
    let mut update_btn = chrome_btn("", false);
    update_btn.set_tooltip(&t!("update_tooltip_check"));
    let update_cache: IconCache = std::rc::Rc::new(std::cell::RefCell::new((Color::Black, None)));
    update_btn.draw(move |b| draw_update_icon_btn(b, &update_cache));
    title_bar.fixed(&update_btn, 32);
    // GitHub 仓库：图标按钮（地址取自 Cargo.toml 的 repository），点击用系统浏览器打开
    let mut gh_btn = chrome_btn("", false);
    gh_btn.set_tooltip(env!("CARGO_PKG_REPOSITORY"));
    let cache: IconCache = std::rc::Rc::new(std::cell::RefCell::new((Color::Black, None)));
    gh_btn.draw(move |b| draw_icon_btn(b, &cache));
    title_bar.fixed(&gh_btn, 32);
    // 最小化 / 关闭：ghost 风格，hover 才显色
    let mut min_btn = chrome_btn("—", false);
    title_bar.fixed(&min_btn, 32);
    let close_btn = chrome_btn("✕", true);
    title_bar.fixed(&close_btn, 32);
    title_bar.end();
    // 拖动挂在标题栏的每个非按钮控件上（FLTK 事件不向父级冒泡）
    attach_drag(&mut title_bar, &win);
    attach_drag(&mut title, &win);
    attach_drag(&mut version, &win);
    attach_drag(&mut filler, &win);
    {
        let mut w = win.clone();
        min_btn.set_callback(move |_| w.iconize());
    }
    // close_btn 的回调由 controller 接线（关窗前要清理系统代理）

    // ---- 内容区 ----
    let mut col = Flex::new(1, 33, WIN_W - 2, WIN_H - 34, None).column();
    col.set_frame(FrameType::FlatBox);
    col.set_color(pal.bg);
    col.set_margin(12);
    col.set_pad(10);

    // ---- 顶栏：模式页签 + 主题 + 语言（两种模式共用） ----
    let mut header = Flex::default().row();
    style_card(&mut header, pal);
    header.set_pad(9);
    header.set_margin(6);

    // 页签：灰底圆角容器 + 选中项高亮块（与主题分段控件同款）
    let mut tabs = Flex::default().row();
    tabs.set_frame(FrameType::RFlatBox);
    tabs.set_color(pal.seg_bg);
    tabs.set_pad(0);
    tabs.set_margin(3);
    let mut tab_btns: Vec<Button> = Vec::new();
    // 镜像站点在前：它是主推用法，默认也停在这一页
    for label in [t!("tab_sites"), t!("tab_proxy")] {
        let mut b = Button::default().with_label(&label);
        b.visible_focus(false);
        attach_hover(&mut b, Hover::Seg);
        tab_btns.push(b);
    }
    tabs.end();
    header.fixed(&tabs, 180);

    Frame::default(); // 弹性填充

    // 主题分段控件组：灰底圆角容器 + 选中项高亮块
    let mut seg = Flex::default().row();
    seg.set_frame(FrameType::RFlatBox);
    seg.set_color(pal.seg_bg);
    seg.set_pad(0);
    seg.set_margin(3);
    let mut theme_btns: Vec<Button> = Vec::new();
    for label in [t!("theme_system"), t!("theme_dark"), t!("theme_light")] {
        let mut b = Button::default().with_label(&label);
        b.visible_focus(false);
        attach_hover(&mut b, Hover::Seg);
        theme_btns.push(b);
    }
    seg.end();
    header.fixed(&seg, 196);
    // 语言切换按钮：显示目标语言（点击切过去）
    let mut lang_btn = Button::default().with_label(&t!("lang_switch"));
    style_ghost_btn(&mut lang_btn, pal);
    lang_btn.visible_focus(false);
    header.fixed(&lang_btn, 56);
    header.end();
    col.fixed(&header, 52);

    // ---- 页面容器：两个页面绝对定位叠放，靠 hide/show 切换（Flex 的 fixed=0 不会隐藏子控件） ----
    let mut page_area = Group::default();
    page_area.set_frame(FrameType::NoBox);
    page_area.set_color(pal.bg);

    // ======== 代理模式页 ========
    let mut page_proxy = Flex::new(0, 0, 0, 0, None).column();
    page_proxy.set_frame(FrameType::FlatBox);
    page_proxy.set_color(pal.bg);
    page_proxy.set_pad(10);
    page_proxy.set_margin(0);

    let mut proxy_bar = Flex::default().row();
    style_card(&mut proxy_bar, pal);
    proxy_bar.set_pad(9);
    proxy_bar.set_margin(6);
    let mut addr_label = Frame::default().with_label(&t!("listen_addr"));
    addr_label.set_label_color(pal.subtext);
    addr_label.set_align(Align::Right | Align::Inside);
    proxy_bar.fixed(&addr_label, 62);
    let mut listen_input = Input::default();
    style_input(&mut listen_input, pal);
    listen_input.set_value(&config.proxy_listen);
    proxy_bar.fixed(&listen_input, 180);
    let mut auto_proxy = CheckButton::default().with_label(&t!("sys_proxy"));
    style_check(&mut auto_proxy, pal, CHECK_LABEL_SIZE);
    auto_proxy.set_checked(config.auto_proxy);
    proxy_bar.fixed(&auto_proxy, 110);
    Frame::default(); // 弹性填充：把启动按钮和状态推到右侧，与镜像站点页对齐
    let mut proxy_start_btn = Button::default();
    style_primary_btn(&mut proxy_start_btn, pal);
    proxy_start_btn.set_label(&t!("start"));
    proxy_bar.fixed(&proxy_start_btn, 76);
    let mut proxy_status = Frame::default().with_label(&t!("status_stopped"));
    proxy_status.set_label_color(pal.subtext);
    proxy_bar.fixed(&proxy_status, 70);
    proxy_bar.end();
    page_proxy.fixed(&proxy_bar, 52);

    // 代理规则卡片
    let mut rules_card = Flex::default().column();
    style_card(&mut rules_card, pal);
    rules_card.set_pad(6);
    rules_card.set_margin(12);
    rules_card.begin();
    let cap = caption(&t!("rules_title"), pal);
    rules_card.fixed(&cap, 26);
    let (col_header, col_header_frames) = header_row(&RULE_COLS, pal);
    rules_card.fixed(&col_header, 20);
    let mut scroll = Scroll::default();
    style_scroll(&mut scroll, pal);
    let mut rows_pack = Pack::new(0, 0, ROW_W, 0, None).with_type(PackType::Vertical);
    rows_pack.set_spacing(ROW_GAP);
    rows_pack.end();
    scroll.end();
    let mut rules_bar = Flex::default().row();
    rules_bar.set_pad(6);
    Frame::default(); // 弹性填充，把按钮推到右侧
    let mut add_btn = Button::default().with_label(&t!("add_rule"));
    style_ghost_btn(&mut add_btn, pal);
    rules_bar.fixed(&add_btn, 96);
    let mut save_btn = Button::default().with_label(&t!("save_apply"));
    style_primary_btn(&mut save_btn, pal);
    rules_bar.fixed(&save_btn, 96);
    rules_bar.end();
    rules_card.fixed(&rules_bar, 40);
    rules_card.end();
    page_proxy.end();

    // ======== 镜像站点页 ========
    page_area.begin();
    let mut page_site = Flex::new(0, 0, 0, 0, None).column();
    page_site.set_frame(FrameType::FlatBox);
    page_site.set_color(pal.bg);
    page_site.set_pad(10);
    page_site.set_margin(0);

    let mut site_bar = Flex::default().row();
    style_card(&mut site_bar, pal);
    site_bar.set_pad(9);
    site_bar.set_margin(6);
    let mut site_hint = Frame::default().with_label(&t!("site_hint"));
    site_hint.set_label_color(pal.subtext);
    site_hint.set_label_size(13);
    site_hint.set_align(Align::Left | Align::Inside);
    let mut site_start_btn = Button::default();
    style_primary_btn(&mut site_start_btn, pal);
    site_start_btn.set_label(&t!("start"));
    site_bar.fixed(&site_start_btn, 76);
    let mut site_status = Frame::default().with_label(&t!("status_stopped"));
    site_status.set_label_color(pal.subtext);
    site_bar.fixed(&site_status, 70);
    site_bar.end();
    page_site.fixed(&site_bar, 52);

    // 站点列表卡片
    let mut sites_card = Flex::default().column();
    style_card(&mut sites_card, pal);
    sites_card.set_pad(6);
    sites_card.set_margin(12);
    sites_card.begin();
    let site_cap = caption(&t!("sites_title"), pal);
    sites_card.fixed(&site_cap, 26);
    let (site_header, site_col_header_frames) = header_row(&SITE_COLS, pal);
    set_addr_column(&site_col_header_frames, config.manual_local_addr);
    sites_card.fixed(&site_header, 20);
    let mut site_scroll = Scroll::default();
    style_scroll(&mut site_scroll, pal);
    let mut site_pack = Pack::new(0, 0, SITE_ROW_W, 0, None).with_type(PackType::Vertical);
    site_pack.set_spacing(SITE_ROW_GAP);
    site_pack.end();
    site_scroll.end();
    let mut sites_bar = Flex::default().row();
    sites_bar.set_pad(6);
    Frame::default(); // 弹性填充
    // 默认不手动配地址：这一列收起来，端口启动时自动分配
    let mut manual_addr = CheckButton::default().with_label(&t!("site_manual_addr"));
    style_check(&mut manual_addr, pal, CHECK_LABEL_SIZE);
    manual_addr.set_label_color(pal.subtext);
    manual_addr.set_checked(config.manual_local_addr);
    manual_addr.set_tooltip(&t!("site_manual_addr_tip"));
    sites_bar.fixed(&manual_addr, 168);
    let mut add_site_btn = Button::default().with_label(&t!("add_site"));
    style_ghost_btn(&mut add_site_btn, pal);
    sites_bar.fixed(&add_site_btn, 96);
    let mut site_page_save_btn = Button::default().with_label(&t!("save_apply"));
    style_primary_btn(&mut site_page_save_btn, pal);
    sites_bar.fixed(&site_page_save_btn, 96);
    sites_bar.end();
    sites_card.fixed(&sites_bar, 40);
    sites_card.end();
    // 站点卡片吃满整页：本站转发规则已经挪进每行的「配置」浮窗
    page_site.end();

    page_area.end();
    // page_area 不 fixed → 吃掉剩余高度；两个页面各自的 fixed 由 controller 切换

    // ---- 统计卡片（两页共用） ----
    let mut stats_card = Flex::default().row();
    style_card(&mut stats_card, pal);
    stats_card.set_margin(10);
    let mut stat_frames = Vec::new();
    for key in ["stats_active", "stats_total", "stats_up", "stats_down"] {
        let mut f = Frame::default().with_label(&format!("{}  -", t!(key)));
        f.set_label_color(pal.subtext);
        f.set_label_size(13);
        stat_frames.push(f);
    }
    stats_card.end();
    col.fixed(&stats_card, 44);
    let stats: [Frame; 4] = stat_frames.try_into().unwrap();

    // ---- 日志卡片（两页共用） ----
    let mut log_card = Flex::default().column();
    style_card(&mut log_card, pal);
    log_card.set_pad(6);
    log_card.set_margin(12);
    let lcap = caption(&t!("log_title"), pal);
    log_card.fixed(&lcap, 26);
    let mut log_disp = TextDisplay::default();
    log_disp.set_frame(FrameType::RFlatBox);
    log_disp.set_color(pal.input_bg);
    log_disp.set_text_color(pal.text);
    log_disp.set_text_size(13);
    let log_buf = TextBuffer::default();
    log_disp.set_buffer(log_buf.clone());
    // 日志区滚动条也按列表的细条尺寸走（默认那条 14px 粗条跟列表不是一个风格）
    log_disp.set_scrollbar_size(8);
    log_card.end();
    style_text_scrollbars(&log_disp, pal);
    col.fixed(&log_card, 180);

    col.end();

    // ---- 本站转发规则：主窗口内的蒙版层 + 居中圆角弹窗 ----
    // 做成窗口内的覆盖层（而不是独立小窗）：跟主窗口天然同进同退，也不会被别的窗口压住
    let mut overlay = Group::new(0, 0, WIN_W, WIN_H, None);
    overlay.set_frame(FrameType::NoBox);
    // 蒙版只负责自绘半透明黑 + 吃掉落到卡片外的点击，所以用 Frame（见 controller::wire）：
    // 换成 Button 的话，按下和松开各会把框型画一遍 —— 半透明再叠一层，点一下整窗就更黑一下
    let mut mask = Frame::new(0, 0, WIN_W, WIN_H, None);
    mask.set_frame(FrameType::ShadowBox); // 已被重写成「半透明铺满」的绘制
    mask.set_color(pal.bg);

    // 弹窗本体：宽度由规则行反推（行宽 + 滚动条 + 卡片内边距 + 弹窗外边距），
    // 这样表格正好填满卡片，右侧不会留一条空白
    let (dw, dh) = (DIALOG_W, DIALOG_H);
    let mut rules_root = Flex::new((WIN_W - dw) / 2, (WIN_H - dh) / 2, dw, dh, None).column();
    rules_root.set_frame(FrameType::OvalBox); // 已被重写成「圆角填充 + 1px 描边」
    rules_root.set_color(pal.card);
    rules_root.set_margin(12);
    rules_root.set_pad(8);

    rules_root.begin();
    let mut rules_head = Flex::default().row();
    rules_head.set_frame(FrameType::NoBox);
    rules_head.set_color(pal.card);
    rules_head.set_pad(0);
    // 标题随选中站点变化（「本站转发规则 · 站点名」），由逻辑层刷新
    let site_rule_cap = caption(&t!("site_rules_title"), pal);
    let mut rules_close_btn = Button::default().with_label("✕");
    style_ghost_btn(&mut rules_close_btn, pal);
    rules_head.fixed(&rules_close_btn, 32);
    rules_head.end();
    rules_root.fixed(&rules_head, 30);

    rules_root.begin();
    let mut site_rules_card = Flex::default().column();
    style_card(&mut site_rules_card, pal);
    site_rules_card.set_pad(6);
    site_rules_card.set_margin(8);
    site_rules_card.begin();
    let (site_rule_header, site_rule_header_frames) = header_row(&SITE_RULE_COLS, pal);
    site_rules_card.fixed(&site_rule_header, 20);
    site_rules_card.begin();
    let mut site_rule_scroll = Scroll::default();
    style_scroll(&mut site_rule_scroll, pal);
    let mut site_rule_pack =
        Pack::new(0, 0, SITE_RULE_ROW_W, 0, None).with_type(PackType::Vertical);
    site_rule_pack.set_spacing(SITE_RULE_ROW_GAP);
    site_rule_pack.end();
    site_rule_scroll.end();
    site_rules_card.begin();
    let mut site_rules_bar = Flex::default().row();
    site_rules_bar.set_pad(6);
    Frame::default(); // 弹性填充
    let mut add_site_rule_btn = Button::default().with_label(&t!("add_rule"));
    style_ghost_btn(&mut add_site_rule_btn, pal);
    site_rules_bar.fixed(&add_site_rule_btn, 96);
    let mut site_save_btn = Button::default().with_label(&t!("save_apply"));
    style_primary_btn(&mut site_save_btn, pal);
    site_rules_bar.fixed(&site_save_btn, 96);
    site_rules_bar.end();
    site_rules_card.fixed(&site_rules_bar, 40);
    site_rules_card.end();
    rules_root.end();

    // ---- 发现新版本弹窗：叠在同一层蒙版上的第二张卡片（与规则弹窗互斥显示） ----
    let (uw, uh) = (UPDATE_DIALOG_W, UPDATE_DIALOG_H);
    let mut update_root = Flex::new((WIN_W - uw) / 2, (WIN_H - uh) / 2, uw, uh, None).column();
    update_root.set_frame(FrameType::OvalBox); // 圆角填充 + 1px 描边
    update_root.set_color(pal.card);
    // 左右 20 / 上下 16 的内边距，子块之间 10 的间距：文字不再贴着卡片边
    update_root.set_margins(20, 16, 20, 16);
    update_root.set_pad(10);
    update_root.begin();
    let mut update_head = Flex::default().row();
    update_head.set_frame(FrameType::NoBox);
    update_head.set_color(pal.card);
    update_head.set_pad(0);
    let update_title = caption(&t!("update_dialog_title", version = ""), pal);
    let mut update_close_btn = Button::default().with_label("✕");
    style_ghost_btn(&mut update_close_btn, pal);
    update_head.fixed(&update_close_btn, 32);
    update_head.end();
    update_root.fixed(&update_head, 32);
    update_root.begin();
    // 正文：固定两行（文案里带换行），行高留够不挤在一起
    let mut update_msg = Frame::default();
    update_msg.set_label_color(pal.text);
    update_msg.set_label_size(13);
    update_msg.set_align(Align::Left | Align::Inside | Align::Wrap);
    update_root.fixed(&update_msg, 46);
    // 状态行：次要字号，允许换行（错误信息可能较长）
    let mut update_status = Frame::default();
    update_status.set_label_color(pal.subtext);
    update_status.set_label_size(12);
    update_status.set_align(Align::Left | Align::Inside | Align::Wrap);
    update_root.fixed(&update_status, 32);
    // 进度条：始终占位，只在下载中由逻辑层设置比例后才会画出来
    let mut update_progress = Frame::default();
    update_progress.set_frame(FrameType::GtkUpBox); // 已被重写成「圆角轨道 + 主色进度」
    update_root.fixed(&update_progress, 8);
    Frame::default(); // 弹性填充
    let mut update_bar = Flex::default().row();
    update_bar.set_frame(FrameType::NoBox);
    update_bar.set_color(pal.card);
    update_bar.set_pad(8);
    Frame::default(); // 弹性填充，把按钮推到右侧
    let mut update_later_btn = Button::default().with_label(&t!("update_later"));
    style_ghost_btn(&mut update_later_btn, pal);
    update_bar.fixed(&update_later_btn, 84);
    let mut update_now_btn = Button::default().with_label(&t!("update_now"));
    style_primary_btn(&mut update_now_btn, pal);
    update_bar.fixed(&update_now_btn, 96);
    update_bar.end();
    update_root.fixed(&update_bar, 32);
    update_root.end();
    update_root.hide();

    overlay.end();
    overlay.hide();
    OVERLAY_ROOT.with(|c| *c.borrow_mut() = Some(overlay.clone()));
    win.end();

    View {
        win,
        col,
        title_bar,
        icon,
        title,
        version,
        header,
        tab_bar: tabs,
        tab_btns,
        seg,
        theme_btns,
        lang_btn,
        update_btn,
        page_area,
        page_proxy,
        page_site,
        proxy_bar,
        addr_label,
        listen_input,
        proxy_start_btn,
        proxy_status,
        auto_proxy,
        rules_card,
        rule_cap: cap,
        col_header_frames,
        scroll,
        rows_pack,
        add_btn,
        save_btn,
        site_bar,
        site_hint,
        site_start_btn,
        site_status,
        sites_card,
        site_cap,
        site_header,
        site_col_header_frames,
        site_scroll,
        site_pack,
        manual_addr,
        add_site_btn,
        site_page_save_btn,
        overlay,
        mask,
        rules_root,
        rules_head,
        rules_close_btn,
        site_rules_card,
        site_rule_cap,
        site_rule_header_frames,
        site_rule_scroll,
        site_rule_pack,
        add_site_rule_btn,
        site_save_btn,
        update_root,
        update_title,
        update_close_btn,
        update_msg,
        update_status,
        update_progress,
        update_now_btn,
        update_later_btn,
        stats_card,
        stats,
        log_card,
        log_cap: lcap,
        log_disp,
        log_buf,
        close_btn,
        min_btn,
        gh_btn,
    }
}

/// 一条规则行的控件句柄
pub struct RowWidgets {
    pub row: Flex,
    pub m_addr: Input,
    pub m_prefix: Input,
    pub f_addr: Input,
    pub f_prefix: Input,
    pub arrow: Frame,
    pub del_btn: Button,
}

/// 在 pack 末尾构建一行规则的控件（回调由逻辑层接线）
pub fn add_rule_row_widgets(pack: &Pack, pal: Palette, idx: i32, rule: &Rule) -> RowWidgets {
    let pack = pack.clone();
    // FLTK 新建控件会自动挂到当前 group，必须先 begin 把 pack 设为当前
    pack.begin();
    let mut row = Flex::new(0, idx * (ROW_H + ROW_GAP), ROW_CONTENT_W, ROW_H, None).row();
    style_card(&mut row, pal);
    row.set_pad(10);
    row.set_margin(4);

    let mut m_addr = Input::default();
    style_input(&mut m_addr, pal);
    m_addr.set_value(&rule.matcher.addr);
    row.fixed(&m_addr, 190);

    let mut m_prefix = Input::default();
    style_input(&mut m_prefix, pal);
    m_prefix.set_value(&rule.matcher.path_prefix);
    row.fixed(&m_prefix, 110);

    let mut arrow = Frame::default().with_label("→");
    arrow.set_label_color(pal.subtext);
    row.fixed(&arrow, 24);

    let mut f_addr = Input::default();
    style_input(&mut f_addr, pal);
    f_addr.set_value(&rule.forward.addr);
    row.fixed(&f_addr, 190);

    let mut f_prefix = Input::default();
    style_input(&mut f_prefix, pal);
    f_prefix.set_value(&rule.forward.path_prefix);
    row.fixed(&f_prefix, 110);

    let mut del_btn = Button::default().with_label(&t!("rule_delete"));
    style_danger_btn(&mut del_btn, pal);
    row.fixed(&del_btn, 52);
    row.end();
    pack.end();

    RowWidgets {
        row,
        m_addr,
        m_prefix,
        f_addr,
        f_prefix,
        arrow,
        del_btn,
    }
}

/// 行内间隔垫：NoBox 按钮，点上去等于点整行（FLTK 的 Group 不处理 FL_PUSH，光留空隙点不动）
pub(crate) fn row_pad(row: &mut Flex, gaps: &mut Vec<Button>, w: i32, pal: Palette) {
    let mut b = Button::default();
    b.set_frame(FrameType::NoBox);
    b.set_down_frame(FrameType::NoBox);
    b.set_color(pal.card);
    b.set_label("");
    b.visible_focus(false);
    row.fixed(&b, w);
    gaps.push(b);
}

/// 一个站点行的控件句柄
pub struct SiteWidgets {
    pub row: Flex,
    pub enable: CheckButton,
    pub name: Input,
    pub listen: Input,
    /// 本地地址那一格的只读形态：自动模式下用灰字显示分配到的端口
    pub addr_hint: Frame,
    pub upstream: Input,
    pub insecure: CheckButton,
    /// 打开「本站转发规则」浮窗
    pub rules_btn: Button,
    pub open_btn: Button,
    pub del_btn: Button,
    /// 列之间那些「不可见的点击垫」：FLTK 的 Group 不处理 FL_PUSH，
    /// 光靠行容器的 callback 收不到空白处点击，垫子用无框 Button 顶上
    pub gaps: Vec<Button>,
}

/// 灰字显示的本地地址：还没分配时给一句说明，分配到了就显示真实地址
pub fn addr_hint_text(addr: &str) -> String {
    if addr.trim().is_empty() {
        t!("site_addr_pending").to_string()
    } else {
        listen_spec(addr)
    }
}

/// 在 pack 末尾构建一行站点配置（回调由逻辑层接线）。
/// `manual` = 手动配置本地地址：false 时整列收起，宽度让给上游地址
pub fn add_site_row_widgets(
    pack: &Pack,
    pal: Palette,
    idx: i32,
    site: &Site,
    manual: bool,
) -> SiteWidgets {
    let pack = pack.clone();
    pack.begin();
    let mut row = Flex::new(
        0,
        idx * (SITE_ROW_H + SITE_ROW_GAP),
        SITE_ROW_CONTENT_W,
        SITE_ROW_H,
        None,
    )
    .row();
    style_card(&mut row, pal);
    // 列间距不再交给 pad，而是插入可点中的垫子（宽度还是 10，行宽不变）
    row.set_pad(0);
    row.set_margin(4);

    let mut gaps = Vec::new();
    let add_gap = |row: &mut Flex, gaps: &mut Vec<Button>| row_pad(row, gaps, 10, pal);

    let mut enable = CheckButton::default();
    style_check(&mut enable, pal, CHECK_LABEL_SIZE);
    enable.set_checked(site.enable);
    row.fixed(&enable, 26);
    add_gap(&mut row, &mut gaps);

    let mut name = Input::default();
    style_input(&mut name, pal);
    name.set_value(&site.name);
    row.fixed(&name, 120);
    add_gap(&mut row, &mut gaps);

    let mut listen = Input::default();
    style_input(&mut listen, pal);
    listen.set_value(&site.listen_addr);
    // FLTK 的输入框没有 placeholder，留空 = 自动分配只能靠 tooltip + 页面提示说明
    listen.set_tooltip(&t!("site_listen_tip"));
    row.fixed(&listen, SITE_LISTEN_W);
    add_gap(&mut row, &mut gaps);

    // 同一格的另一种形态：自动模式下用灰字显示分配到的端口（跟输入框互斥显示）
    let mut addr_hint = Frame::default();
    addr_hint.set_label_size(12);
    addr_hint.set_label_color(pal.subtext);
    addr_hint.set_align(Align::Left | Align::Inside);
    addr_hint.set_label(&addr_hint_text(&site.listen_addr));
    row.fixed(&addr_hint, SITE_LISTEN_W);
    add_gap(&mut row, &mut gaps);

    let mut upstream = Input::default();
    style_input(&mut upstream, pal);
    upstream.set_value(&site.upstream);
    row.fixed(&upstream, SITE_UPSTREAM_W);
    add_gap(&mut row, &mut gaps);

    let mut insecure = CheckButton::default().with_label(&t!("site_insecure"));
    style_check(&mut insecure, pal, CHECK_LABEL_SIZE);
    insecure.set_label_color(pal.subtext);
    insecure.set_checked(site.insecure);
    row.fixed(&insecure, 90);
    add_gap(&mut row, &mut gaps);

    let mut rules_btn = Button::default().with_label(&t!("site_rule_cfg"));
    style_ghost_btn(&mut rules_btn, pal);
    row.fixed(&rules_btn, 52);
    row_pad(&mut row, &mut gaps, 6, pal);

    let mut open_btn = Button::default().with_label(&t!("site_open"));
    style_ghost_btn(&mut open_btn, pal);
    row.fixed(&open_btn, 52);
    row_pad(&mut row, &mut gaps, 6, pal);

    let mut del_btn = Button::default().with_label(&t!("rule_delete"));
    style_danger_btn(&mut del_btn, pal);
    row.fixed(&del_btn, 52);

    if manual {
        addr_hint.hide();
    } else {
        listen.hide();
    }

    row.end();
    pack.end();

    SiteWidgets {
        row,
        enable,
        name,
        listen,
        addr_hint,
        upstream,
        insecure,
        rules_btn,
        open_btn,
        del_btn,
        gaps,
    }
}

/// 一条站点内嵌规则行的控件句柄
pub struct SiteRuleWidgets {
    pub row: Flex,
    pub prefix: Input,
    pub arrow: Frame,
    pub addr: Input,
    pub fwd_prefix: Input,
    pub del_btn: Button,
}

/// 在 pack 末尾构建一行站点规则（回调由逻辑层接线）
pub fn add_site_rule_row_widgets(
    pack: &Pack,
    pal: Palette,
    idx: i32,
    rule: &SiteRule,
) -> SiteRuleWidgets {
    let pack = pack.clone();
    pack.begin();
    let mut row = Flex::new(
        0,
        idx * (SITE_RULE_ROW_H + SITE_RULE_ROW_GAP),
        SITE_RULE_ROW_CONTENT_W,
        SITE_RULE_ROW_H,
        None,
    )
    .row();
    style_card(&mut row, pal);
    row.set_pad(10);
    row.set_margin(4);

    let mut prefix = Input::default();
    style_input(&mut prefix, pal);
    prefix.set_value(&rule.path_prefix);
    row.fixed(&prefix, 110);

    let mut arrow = Frame::default().with_label("→");
    arrow.set_label_color(pal.subtext);
    row.fixed(&arrow, 24);

    let mut addr = Input::default();
    style_input(&mut addr, pal);
    addr.set_value(&rule.forward_addr);
    row.fixed(&addr, 190);

    let mut fwd_prefix = Input::default();
    style_input(&mut fwd_prefix, pal);
    fwd_prefix.set_value(&rule.forward_prefix);
    row.fixed(&fwd_prefix, 110);

    let mut del_btn = Button::default().with_label(&t!("rule_delete"));
    style_danger_btn(&mut del_btn, pal);
    row.fixed(&del_btn, 52);

    row.end();
    pack.end();

    SiteRuleWidgets {
        row,
        prefix,
        arrow,
        addr,
        fwd_prefix,
        del_btn,
    }
}

/// Windows 平台窗口修补：Win11 圆角 + 无边框窗口补任务栏图标
#[cfg(target_os = "windows")]
pub fn platform_window_fixups(win: &Window) {
    #[link(name = "dwmapi")]
    unsafe extern "C" {
        fn DwmSetWindowAttribute(hwnd: isize, attr: u32, value: *const u32, size: u32) -> i32;
    }
    #[link(name = "user32")]
    unsafe extern "C" {
        fn GetWindowLongPtrW(hwnd: isize, idx: i32) -> isize;
        fn SetWindowLongPtrW(hwnd: isize, idx: i32, val: isize) -> isize;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    const GWL_EXSTYLE: i32 = -20;
    const GWL_STYLE: i32 = -16;
    const WS_EX_TOOLWINDOW: isize = 0x0000_0080;
    const WS_EX_APPWINDOW: isize = 0x0004_0000;
    const WS_MINIMIZEBOX: isize = 0x0002_0000;
    unsafe {
        let hwnd = win.raw_handle() as isize;
        if hwnd == 0 {
            return;
        }
        // 跨不同 DPI 的显示器移动时接管 WM_DPICHANGED（见 install_dpi_hook）
        install_dpi_hook(hwnd);
        // Win11 圆角，旧系统静默忽略
        DwmSetWindowAttribute(hwnd, 33, &2u32, 4);
        // 无边框窗口默认无任务栏按钮，补 WS_EX_APPWINDOW
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, (ex & !WS_EX_TOOLWINDOW) | WS_EX_APPWINDOW);
        // 补 WS_MINIMIZEBOX，任务栏图标再次点击才能最小化
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
        SetWindowLongPtrW(hwnd, GWL_STYLE, style | WS_MINIMIZEBOX);
        // 任务栏按钮在 show 时已创建，hide→show 强制按新样式重建
        ShowWindow(hwnd, 0); // SW_HIDE
        ShowWindow(hwnd, 5); // SW_SHOW
    }
}

/// 非 Windows 平台没有 dwmapi/user32，留空实现让调用点不分平台
#[cfg(not(target_os = "windows"))]
pub fn platform_window_fixups(_win: &Window) {}

/// 跨不同 DPI 的显示器移动窗口时，接管 WM_DPICHANGED 让 FLTK 重新缩放重排。
///
/// FLTK 1.5 只在「当前屏 DPI 变了」或「FLTK 认为换了屏」两种情况下才重排窗口，可
/// WM_MOVE 比 WM_DPICHANGED 先到，FLTK 在 WM_MOVE 里已经把窗口的 screen_num 换成了新屏，
/// 等 WM_DPICHANGED 到达时两个条件都不成立，于是它什么都不做：窗口物理尺寸停在旧屏的
/// 大小、双缓冲里还是旧缩放的画面，之后定时重绘的控件按新缩放画上去就出现重影和错位。
/// 拖动过程中 FLTK 还会拿新屏的缩放去换算物理尺寸，把逻辑宽高算成物理值（860 变 1075）。
/// 这里在消息处理完之后延后一拍归一化（见 normalize_window_scale）。
#[cfg(target_os = "windows")]
fn install_dpi_hook(hwnd: isize) {
    #[link(name = "user32")]
    unsafe extern "C" {
        fn SetWindowLongPtrW(h: isize, idx: i32, val: isize) -> isize;
    }
    const GWLP_WNDPROC: i32 = -4;
    MAIN_HWND.store(hwnd, std::sync::atomic::Ordering::Relaxed);
    let old = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, dpi_wndproc as *const () as usize as isize) };
    OLD_WNDPROC.store(old, std::sync::atomic::Ordering::Relaxed);
}

/// 主窗口句柄（只有一个窗口，跨屏归一化时用它找回 FLTK 窗口）
#[cfg(target_os = "windows")]
static MAIN_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// FLTK 原来的窗口过程
#[cfg(target_os = "windows")]
static OLD_WNDPROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// 已经排了一次归一化，别重复排
#[cfg(target_os = "windows")]
static NORMALIZE_PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(target_os = "windows")]
unsafe extern "system" fn dpi_wndproc(hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize {
    #[link(name = "user32")]
    unsafe extern "C" {
        fn CallWindowProcW(proc: isize, hwnd: isize, msg: u32, wp: usize, lp: isize) -> isize;
        fn LoadCursorW(inst: isize, name: *const u16) -> isize;
        fn SetCursor(h: isize) -> isize;
    }
    const WM_DPICHANGED: u32 = 0x02E0;
    const WM_SETCURSOR: u32 = 0x0020;
    // 光标压在禁用的控件上时显示「禁止」（圆圈斜杠）
    if msg == WM_SETCURSOR && (lp & 0xFFFF) == 1 && DISABLED_HOVER.with(|c| c.get()) {
        const IDC_NO: usize = 32648;
        unsafe { SetCursor(LoadCursorW(0, IDC_NO as *const u16)) };
        return 1;
    }
    let old = OLD_WNDPROC.load(std::sync::atomic::Ordering::Relaxed);
    let ret = unsafe { CallWindowProcW(old, hwnd, msg, wp, lp) };
    if msg == WM_DPICHANGED && !NORMALIZE_PENDING.swap(true, std::sync::atomic::Ordering::Relaxed) {
        // 延后到事件循环里做：rescale 内部要 wait_for_expose 嵌套跑事件循环，
        // 在窗口过程里直接调会打断当前消息分发；拖动中窗口还在动，等它停下来
        app::add_timeout3(0.08, |_| {
            NORMALIZE_PENDING.store(false, std::sync::atomic::Ordering::Relaxed);
            normalize_window_scale();
        });
    }
    ret
}

/// 按窗口实际所在的显示器，把 FLTK 的缩放、窗口逻辑尺寸、物理尺寸和双缓冲一次性对齐。
///
/// 跨屏拖动时 FLTK 会留下三种不一致：逻辑宽高被算成物理值、物理尺寸还是旧屏缩放、
/// 双缓冲里是旧缩放的画面。这里以 Win32 的物理矩形和窗口实际 DPI 为准重建一次：
/// 先把逻辑尺寸纠回设计尺寸（rescale 是拿当前逻辑宽高重算物理尺寸的，不纠会再放大一轮），
/// 再调 FLTK 的屏幕缩放 —— 它会重建双缓冲、按逻辑尺寸重算物理尺寸并整窗重绘。
#[cfg(target_os = "windows")]
fn normalize_window_scale() {
    #[link(name = "user32")]
    unsafe extern "C" {
        fn GetWindowRect(h: isize, r: *mut [i32; 4]) -> i32;
        fn GetDpiForWindow(h: isize) -> u32;
        fn SetWindowPos(h: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    }
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    let hwnd = MAIN_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if hwnd == 0 {
        return;
    }
    let Some(mut win) = (unsafe { Window::find_by_handle(hwnd as *mut std::ffi::c_void) }) else {
        return;
    };
    let mut r = [0i32; 4];
    unsafe { GetWindowRect(hwnd, &mut r) };
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        return;
    }
    let scale = dpi as f32 / 96.0;
    let (cx, cy) = ((r[0] + r[2]) as f32 / 2.0, (r[1] + r[3]) as f32 / 2.0);
    let Some(ns) = fltk_screen_at(cx, cy) else {
        return;
    };
    // FLTK 现在记的该屏缩放：逻辑坐标按它换算，set_screen_scale 之后再按新值重排
    let old_scale = app::screen_scale(ns);
    let lx = (r[0] as f32 / old_scale).round() as i32;
    let ly = (r[1] as f32 / old_scale).round() as i32;
    win.set_screen_num(ns);
    win.resize(lx, ly, WIN_W, WIN_H);
    // 缩放值没变也要调：FLTK 自己的 WM_DPICHANGED 已经空跑，只有这次调用会重建
    // 双缓冲、按逻辑尺寸重算物理尺寸并整窗重绘
    app::set_screen_scale(ns, scale);
    // 兜底：物理矩形和 FLTK 认为的对不上（比如上面 resize 没真正落到系统）就直接按物理像素摆正
    let mut r2 = [0i32; 4];
    unsafe { GetWindowRect(hwnd, &mut r2) };
    let want_x = (win.x() as f32 * scale).round() as i32;
    let want_y = (win.y() as f32 * scale).round() as i32;
    let want_w = (WIN_W as f32 * scale) as i32;
    let want_h = (WIN_H as f32 * scale) as i32;
    let ok = (r2[0] - want_x).abs() <= 1
        && (r2[1] - want_y).abs() <= 1
        && (r2[2] - r2[0] - want_w).abs() <= 1
        && (r2[3] - r2[1] - want_h).abs() <= 1;
    if !ok {
        unsafe { SetWindowPos(hwnd, 0, want_x, want_y, want_w, want_h, SWP_NOZORDER | SWP_NOACTIVATE) };
        win.redraw();
    }
}

/// 物理坐标点落在哪块 FLTK 屏幕上
/// （`screen_xywh` 返回的是除过缩放的逻辑值，乘回缩放才是物理矩形）
#[cfg(target_os = "windows")]
fn fltk_screen_at(cx: f32, cy: f32) -> Option<i32> {
    (0..app::screen_count()).find(|&n| {
        let s = app::screen_scale(n);
        let (x, y, w, h) = app::screen_xywh(n);
        let (x, y, w, h) = (x as f32 * s, y as f32 * s, w as f32 * s, h as f32 * s);
        cx >= x && cx < x + w && cy >= y && cy < y + h
    })
}

/// 给进程一个显式 AppUserModelID。
///
/// 不设的话 Windows 按 exe 路径去对开始菜单里的快捷方式，任务栏按钮直接用
/// 快捷方式那个静态图标（`IconLocation=",0"` 指向 exe 里的那张图），窗口图标
/// 换成什么它都不看——所以以前启动/停止时按钮一直不变色。设了之后按钮认窗口
/// 自己的图标，换色才生效。要在建窗口之前调用。
#[cfg(target_os = "windows")]
pub fn set_explicit_app_id(id: &str) {
    #[link(name = "shell32")]
    unsafe extern "C" {
        fn SetCurrentProcessExplicitAppUserModelID(id: *const u16) -> i32;
    }
    let mut wide: Vec<u16> = id.encode_utf16().collect();
    wide.push(0);
    unsafe {
        SetCurrentProcessExplicitAppUserModelID(wide.as_ptr());
    }
}

/// 非 Windows 平台没有 shell32，留空实现让调用点不分平台
#[cfg(not(target_os = "windows"))]
pub fn set_explicit_app_id(_id: &str) {}

/// 主题分段控件选中态（选中：色块；未选中：无框融入容器）
pub fn refresh_theme_btns(btns: &mut [Button], sel: usize, pal: Palette) {
    for (i, b) in btns.iter_mut().enumerate() {
        if i == sel {
            b.set_frame(FrameType::RFlatBox);
            b.set_color(pal.accent);
            b.set_label_color(Color::White);
        } else {
            b.set_frame(FrameType::NoBox);
            b.set_color(pal.seg_bg); // 必须和分段容器同色，否则未选中项会亮出一块
            b.set_label_color(pal.subtext);
        }
        b.redraw(); // set_color 不带 damage，必须手动重绘
    }
}

/// 页签选中态：与主题分段控件同一套画法
pub fn refresh_tab_btns(btns: &mut [Button], sel: usize, pal: Palette) {
    refresh_theme_btns(btns, sel, pal);
}
