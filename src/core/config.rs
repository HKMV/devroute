use rust_i18n::t;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct AppConfig {
    /// 代理模式的转发规则（镜像站点各自内嵌规则，不读这张表）
    #[serde(alias = "rules")]
    pub proxy_rules: Vec<Rule>,
    /// 代理监听地址
    #[serde(alias = "listen_addr")]
    pub proxy_listen: String,
    /// GUI 主题: system | dark | light
    pub theme: String,
    /// 界面语言: auto | zh | en（auto = 跟随系统）
    pub language: String,
    /// 启动代理时自动设置系统代理
    pub auto_proxy: bool,
    /// headless 模式下是否启动代理监听；GUI 由界面上的启停按钮决定，忽略此项
    pub proxy_enable: bool,
    /// 镜像站点：每个站点一个本地端口，页面取自 upstream，接口按站点内嵌规则转发
    pub sites: Vec<Site>,
    /// 是否手动配置站点的本地地址。false（默认）= 列表里不显示这一列，
    /// 启动时自动分配 127.0.0.1 的空闲端口
    pub manual_local_addr: bool,
}
impl Default for AppConfig {
    fn default() -> Self {
        Self {
            proxy_rules: vec![Rule {
                //默认示例
                matcher: Host {
                    addr: "192.168.120.177:81".to_string(),
                    path_prefix: "/api".to_string(),
                },
                forward: Host {
                    addr: "127.0.0.1:8686".to_string(),
                    path_prefix: "".to_string(),
                },
            }],
            proxy_listen: "127.0.0.1:1080".to_string(),
            theme: "system".to_string(),
            language: "auto".to_string(),
            auto_proxy: false,
            proxy_enable: true,
            sites: vec![Site::default()],
            manual_local_addr: false,
        }
    }
}
impl AppConfig {
    pub(crate) fn init() -> anyhow::Result<Self> {
        let conf_file_path = "config.toml";
        match std::fs::read_to_string(conf_file_path) {
            Ok(content) => Ok(toml::from_str(&content)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // 首次运行生成默认配置
                let config = AppConfig::default();
                config.save_to(conf_file_path)?;
                Ok(config)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// 保存为内联表格式：避免 [[rules]]+[rules.matcher] 重复表头被编辑器 TOML 检查器误报
    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to("config.toml")
    }

    fn save_to(&self, path: &str) -> anyhow::Result<()> {
        let mut s = format!(
            "proxy_listen = {}\nproxy_enable = {}\ntheme = {}\nlanguage = {}\nauto_proxy = {}\nmanual_local_addr = {}\n",
            toml_basic_str(&self.proxy_listen),
            self.proxy_enable,
            toml_basic_str(&self.theme),
            toml_basic_str(&self.language),
            self.auto_proxy,
            self.manual_local_addr
        );
        // [[sites]] / [[proxy_rules]] 都是数组表，必须写在所有普通键之后；
        // 站点自己的规则是 [[sites.rules]]，必须紧跟在该 [[sites]] 的键之后
        for site in &self.sites {
            s.push_str(&format!(
                "\n[[sites]]\nenable = {}\nname = {}\nlisten_addr = {}\nupstream = {}\ninsecure = {}\n",
                site.enable,
                toml_basic_str(&site.name),
                toml_basic_str(&site.listen_addr),
                toml_basic_str(&site.upstream),
                site.insecure,
            ));
            for r in &site.rules {
                s.push_str(&format!(
                    "\n[[sites.rules]]\npath_prefix = {}\nforward_addr = {}\nforward_prefix = {}\n",
                    toml_basic_str(&r.path_prefix),
                    toml_basic_str(&r.forward_addr),
                    toml_basic_str(&r.forward_prefix),
                ));
            }
        }
        for r in &self.proxy_rules {
            s.push_str(&format!(
                "\n[[proxy_rules]]\nmatcher = {{ addr = {}, path_prefix = {} }}\nforward = {{ addr = {}, path_prefix = {} }}\n",
                toml_basic_str(&r.matcher.addr),
                toml_basic_str(&r.matcher.path_prefix),
                toml_basic_str(&r.forward.addr),
                toml_basic_str(&r.forward.path_prefix),
            ));
        }
        std::fs::write(path, s)?;
        Ok(())
    }
}

/// TOML basic string 转义
fn toml_basic_str(s: &str) -> String {
    let escaped = s
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

/// 镜像站点的默认本地地址：本地地址留空时用它，端口交给系统分配
pub const DEFAULT_LOCAL_HOST: &str = "127.0.0.1";

/// 规范化站点的本地监听地址 —— 地址和端口都允许不填：
/// - 留空 → `127.0.0.1:0`（端口由系统分配）
/// - 只填端口 `8088` / `:8088` → `127.0.0.1:8088`
/// - 只填地址 `0.0.0.0` → `0.0.0.0:0`
/// - 完整 `host:port` 原样返回（IPv6 的 `[::1]:8088` 走这条）
pub fn listen_spec(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return format!("{DEFAULT_LOCAL_HOST}:0");
    }
    if s.chars().all(|c| c.is_ascii_digit()) {
        return format!("{DEFAULT_LOCAL_HOST}:{s}");
    }
    if let Some(port) = s.strip_prefix(':') {
        return format!(
            "{DEFAULT_LOCAL_HOST}:{}",
            if port.is_empty() { "0" } else { port }
        );
    }
    if s.starts_with('[') || s.contains(':') {
        return s.to_string();
    }
    format!("{s}:0")
}

/// 地址里的端口（解析不出来时 None）
pub fn port_of(raw: &str) -> Option<u16> {
    listen_spec(raw).rsplit_once(':')?.1.parse().ok()
}

/// 试绑一次这个地址：Ok = 现在能绑（监听已立刻释放），Err = 不能用，原因已翻成人话。
/// 端口被 Windows 的 Hyper-V/WinNAT 保留段占着时是 WSAEACCES(10013)，
/// 被别的进程占着是 WSAEADDRINUSE(10048)
pub fn probe_addr(raw: &str) -> Result<(), String> {
    match std::net::TcpListener::bind(listen_spec(raw)) {
        Ok(l) => {
            drop(l);
            Ok(())
        }
        Err(e) => Err(match e.raw_os_error() {
            Some(10013) | Some(13) => t!("log.port_reserved").to_string(),
            Some(10048) | Some(98) => t!("log.port_in_use").to_string(),
            _ => e.to_string(),
        }),
    }
}

/// 挑一个可用的本地端口：让系统从空闲池里分配（Windows 上天然跳过被保留的端口段），
/// 拿到端口后立刻释放。`avoid` 里的端口会被跳过。
pub fn pick_free_addr(host: &str, avoid: &[u16]) -> std::io::Result<String> {
    // 候选端口先绑住不放，避免系统下一次又把同一个端口分配出来
    let mut held = Vec::new();
    for _ in 0..32 {
        let l = std::net::TcpListener::bind((host, 0))?;
        let port = l.local_addr()?.port();
        if avoid.contains(&port) {
            held.push(l);
            continue;
        }
        return Ok(format!("{host}:{port}"));
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        "no free port",
    ))
}

/// 一批本地地址的落地方案：留空或现在绑不上的，换成自动分配的可用端口。
/// 返回 (下标, 新地址, 原来那个地址为什么不能用)，原因 `None` 表示本来就是留空；
/// 结果里没有的下标表示原地址可直接沿用
pub fn plan_listen_addrs(raw: &[String]) -> Vec<(usize, String, Option<String>)> {
    // 已配置的端口先占住，自动分配时避开它们
    let mut taken: Vec<u16> = raw.iter().filter_map(|a| port_of(a)).collect();
    let mut plan = Vec::new();
    for (idx, addr) in raw.iter().enumerate() {
        let addr = addr.trim();
        let reason = if addr.is_empty() {
            None
        } else {
            match probe_addr(addr) {
                Ok(()) => continue,
                Err(reason) => Some(reason),
            }
        };
        let Ok(picked) = pick_free_addr(DEFAULT_LOCAL_HOST, &taken) else {
            continue;
        };
        if let Some(port) = port_of(&picked) {
            taken.push(port);
        }
        plan.push((idx, picked, reason));
    }
    plan
}

/// 由配置值解析实际 locale：zh/en 直用，auto 跟随系统，非中文系统回退英文
pub fn resolve_locale(cfg_lang: &str) -> &'static str {
    match cfg_lang {
        "zh" => "zh",
        "en" => "en",
        _ => {
            let sys = sys_locale::get_locale().unwrap_or_default().to_lowercase();
            if sys.starts_with("zh") { "zh" } else { "en" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_roundtrip() {
        let config = AppConfig {
            proxy_listen: "127.0.0.1:1080".into(),
            theme: "dark".into(),
            language: "en".into(),
            auto_proxy: false,
            proxy_enable: false,
            manual_local_addr: false,
            sites: vec![
                Site {
                    enable: true,
                    name: "调试站".into(),
                    listen_addr: "127.0.0.1:8088".into(),
                    upstream: "https://192.168.120.177:81".into(),
                    insecure: true,
                    rules: vec![
                        SiteRule {
                            path_prefix: "/api".into(),
                            forward_addr: "127.0.0.1:8686".into(),
                            forward_prefix: String::new(),
                        },
                        SiteRule {
                            path_prefix: "/upload".into(),
                            forward_addr: "127.0.0.1:8686".into(),
                            forward_prefix: "/v1".into(),
                        },
                    ],
                },
                Site {
                    enable: false,
                    name: String::new(),
                    listen_addr: "127.0.0.1:8089".into(),
                    upstream: "http://192.168.120.181:81".into(),
                    insecure: false,
                    rules: Vec::new(),
                },
            ],
            proxy_rules: vec![
                Rule {
                    matcher: Host { addr: "a.com:80".into(), path_prefix: "/api".into() },
                    forward: Host { addr: "127.0.0.1:8686".into(), path_prefix: "".into() },
                },
                Rule {
                    matcher: Host { addr: "b.com".into(), path_prefix: "/x\\y\"z".into() },
                    forward: Host { addr: "127.0.0.1:1".into(), path_prefix: "/p".into() },
                },
            ],
        };
        let dir = std::env::temp_dir().join("pf_cfg_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        config.save_to(path.to_str().unwrap()).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        // 编辑器友好的关键断言：没有重复的 [rules.xxx] 表头
        assert!(!content.contains("[rules.matcher]"));
        assert!(!content.contains("[proxy_rules.matcher]"));
        let back: AppConfig = toml::from_str(&content).unwrap();
        assert_eq!(back.proxy_rules.len(), 2);
        assert_eq!(back.proxy_rules[1].matcher.path_prefix, "/x\\y\"z");
        assert_eq!(back.proxy_listen, "127.0.0.1:1080");
        assert_eq!(back.theme, "dark");
        assert_eq!(back.language, "en");
        assert!(!back.auto_proxy);
        assert!(content.contains("auto_proxy = false"));
        assert!(!back.manual_local_addr);
        assert!(content.contains("manual_local_addr = false"));
        assert!(!back.proxy_enable);
        // 数组表必须写在普通键之后，否则 [[sites]] 里的键会被解析到别的表里
        assert!(content.find("proxy_enable").unwrap() < content.find("[[sites]]").unwrap());
        assert!(content.find("[[sites]]").unwrap() < content.find("[[proxy_rules]]").unwrap());
        assert_eq!(back.sites.len(), 2);
        assert!(back.sites[0].enable);
        assert!(back.sites[0].insecure);
        assert_eq!(back.sites[0].upstream, "https://192.168.120.177:81");
        assert!(!back.sites[1].enable);
        // 站点规则必须归到自己站点名下，不能串到下一个 [[sites]]
        assert_eq!(back.sites[0].rules.len(), 2);
        assert_eq!(back.sites[0].rules[1].path_prefix, "/upload");
        assert_eq!(back.sites[0].rules[1].forward_prefix, "/v1");
        assert!(back.sites[1].rules.is_empty());
        assert_eq!(back.proxy_rules[0].matcher.addr, "a.com:80");
        assert_eq!(resolve_locale("auto"), if sys_locale::get_locale().unwrap_or_default().to_lowercase().starts_with("zh") { "zh" } else { "en" });
        assert_eq!(resolve_locale("zh"), "zh");
        assert_eq!(resolve_locale("en"), "en");
    }

    #[test]
    fn reads_legacy_key_names() {
        // 旧版配置的 listen_addr / [[rules]] 仍能读进来，站点没有内嵌规则时为空
        let legacy = r#"
listen_addr = "127.0.0.1:1080"
theme = "light"
language = "zh"
auto_proxy = true

[[sites]]
enable = true
name = "旧站"
listen_addr = "127.0.0.1:8088"
upstream = "http://192.168.120.177:81"
insecure = false

[[rules]]
matcher = { addr = "192.168.120.177:81", path_prefix = "/api" }
forward = { addr = "127.0.0.1:8686", path_prefix = "" }
"#;
        let c: AppConfig = toml::from_str(legacy).unwrap();
        assert_eq!(c.proxy_listen, "127.0.0.1:1080");
        assert_eq!(c.proxy_rules.len(), 1);
        assert_eq!(c.proxy_rules[0].matcher.path_prefix, "/api");
        assert_eq!(c.sites.len(), 1);
        assert!(c.sites[0].rules.is_empty());
        // 旧配置没有这个键：默认不手动配地址（列表里不显示这一列）
        assert!(!c.manual_local_addr);
    }

    #[test]
    fn listen_addr_optional() {
        // 留空 = 127.0.0.1 + 端口交给系统分配
        assert_eq!(listen_spec(""), "127.0.0.1:0");
        assert_eq!(listen_spec("   "), "127.0.0.1:0");
        // 只填端口
        assert_eq!(listen_spec("8088"), "127.0.0.1:8088");
        assert_eq!(listen_spec(":8088"), "127.0.0.1:8088");
        assert_eq!(listen_spec(":"), "127.0.0.1:0");
        // 只填地址
        assert_eq!(listen_spec("0.0.0.0"), "0.0.0.0:0");
        // 完整地址原样
        assert_eq!(listen_spec("127.0.0.1:8088"), "127.0.0.1:8088");
        assert_eq!(listen_spec("0.0.0.0:8088"), "0.0.0.0:8088");
        assert_eq!(listen_spec("[::1]:8088"), "[::1]:8088");
        // 站点默认值就是「不填」
        assert!(Site::default().listen_addr.is_empty());
        assert_eq!(port_of(""), Some(0));
        assert_eq!(port_of("8088"), Some(8088));
        assert_eq!(port_of("127.0.0.1:9000"), Some(9000));
    }

    #[test]
    fn auto_addr_is_bindable() {
        // 自动分配的端口必须是此刻真能绑上的（Windows 上会跳过被保留的端口段）
        let addr = pick_free_addr(DEFAULT_LOCAL_HOST, &[]).unwrap();
        assert!(addr.starts_with("127.0.0.1:"));
        assert!(probe_addr(&addr).is_ok());
        // 占住一个端口后：探测要报不可用，自动分配要避开它
        let busy = std::net::TcpListener::bind((DEFAULT_LOCAL_HOST, 0)).unwrap();
        let busy_port = busy.local_addr().unwrap().port();
        assert!(probe_addr(&format!("{DEFAULT_LOCAL_HOST}:{busy_port}")).is_err());
        let other = pick_free_addr(DEFAULT_LOCAL_HOST, &[busy_port]).unwrap();
        assert_ne!(port_of(&other), Some(busy_port));
    }

    #[test]
    fn plan_replaces_only_unusable() {
        // 一个占住不放的端口 + 一个现在空闲的端口
        let busy = std::net::TcpListener::bind((DEFAULT_LOCAL_HOST, 0)).unwrap();
        let busy_addr = format!("{DEFAULT_LOCAL_HOST}:{}", busy.local_addr().unwrap().port());
        let free = pick_free_addr(DEFAULT_LOCAL_HOST, &[]).unwrap();
        let raw = vec![busy_addr.clone(), free.clone(), String::new()];
        let plan = plan_listen_addrs(&raw);
        // 空闲的那个原样沿用（不在方案里），另外两个换成自动分配
        assert!(plan.iter().all(|(idx, _, _)| *idx != 1));
        let zero = plan.iter().find(|(idx, _, _)| *idx == 0).unwrap();
        assert!(zero.2.is_some(), "被占用的端口要带原因");
        assert_ne!(zero.1, busy_addr);
        let blank = plan.iter().find(|(idx, _, _)| *idx == 2).unwrap();
        assert!(blank.2.is_none(), "留空的不需要原因");
        assert!(blank.1.starts_with(&format!("{DEFAULT_LOCAL_HOST}:")));
        // 换出来的地址必须现在真能绑上，而且互不相同
        assert_ne!(zero.1, blank.1);
        assert!(probe_addr(&zero.1).is_ok());
        assert!(probe_addr(&blank.1).is_ok());
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Rule {
    /// 匹配配置
    pub matcher: Host,
    /// 转发配置
    pub forward: Host,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Host {
    /// host:port
    pub addr: String,
    /// 路径前缀
    pub path_prefix: String,
}

/// 镜像站点：本地开一个端口，页面取自上游站点，接口按站点自己的规则转发到本地服务。
/// 浏览器访问本地地址即为「上游页面 + 本地接口」，不依赖系统代理，也不会有 CORS/Cookie 问题。
///
/// 规则内嵌在站点里（`[[sites.rules]]`），只对这个站点的请求生效，
/// 和代理模式的 `[[proxy_rules]]` 互不干扰 —— 两种用法可以独立启用。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Site {
    /// 是否启用这个站点
    pub enable: bool,
    /// 站点备注名（仅界面/日志展示用）
    pub name: String,
    /// 本地访问入口，浏览器访问这个地址
    pub listen_addr: String,
    /// 上游站点地址，支持 http:// 与 https://
    pub upstream: String,
    /// 跳过上游证书校验（内网自签证书时用）
    pub insecure: bool,
    /// 本站点的转发规则：路径前缀命中就转到本地服务，否则照常取上游。
    /// 字段级 default：旧配置没有这段时是空规则，而不是 Site::default() 里的示例规则
    #[serde(default)]
    pub rules: Vec<SiteRule>,
}

/// 站点内嵌规则：站点已经绑定了上游，所以只需按路径前缀匹配
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct SiteRule {
    /// 匹配的路径前缀
    pub path_prefix: String,
    /// 转发到本地服务 host:port
    pub forward_addr: String,
    /// 转发前缀：替换掉匹配到的 path_prefix
    pub forward_prefix: String,
}

impl Default for SiteRule {
    fn default() -> Self {
        Self {
            path_prefix: "/api".to_string(),
            forward_addr: "127.0.0.1:8686".to_string(),
            forward_prefix: String::new(),
        }
    }
}

impl Default for Site {
    fn default() -> Self {
        Self {
            enable: false,
            name: "调试站".to_string(),
            // 默认不填本地地址：启动时自动分配 127.0.0.1 的可用端口
            listen_addr: String::new(),
            upstream: "http://192.168.120.177:81".to_string(),
            insecure: false,
            rules: vec![SiteRule::default()],
        }
    }
}
