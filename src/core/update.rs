//! 自动更新：检查 GitHub Release 是否有新版本，下载对应平台的可执行文件并原地替换重启。
//!
//! 检查优先走 `releases/latest` 的 302 Location（不消耗 GitHub API 配额，匿名请求
//! api.github.com 经常被限流），拿不到再退回 API 的 JSON。下载地址按 tag 直接拼出来，
//! 流式写进 exe 同目录的 `.new` 临时文件，校验可执行头之后替换并重启。

use anyhow::{Context, Result, anyhow};
use rust_i18n::t;
use rustls::pki_types::ServerName;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tracing::{debug, error, info, warn};

/// 当前编译进去的版本号
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
/// 仓库地址（取自 Cargo.toml 的 repository）
const REPO: &str = env!("CARGO_PKG_REPOSITORY");
/// 更新重启时告诉新进程：先等旧进程退出再继续启动（单实例互斥量要等它释放）
const PREV_PID_ENV: &str = "DEVROUTE_UPDATE_FROM_PID";
/// 连接 / TLS 握手超时
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// 单次读写超时
const IO_TIMEOUT: Duration = Duration::from_secs(20);
/// 最多跟几跳重定向
const MAX_REDIRECTS: usize = 5;
/// 下载体积上限：正常只有几 MB，防止异常响应把磁盘写爆
const MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;

/// 更新流程的当前状态（界面轮询渲染，后台线程只改状态）
#[derive(Clone, Debug, PartialEq)]
pub enum UpdateState {
    /// 还没检查过 / 自动检查失败后回到常态
    Idle,
    /// 正在查询 GitHub Release
    Checking,
    /// 已经是最新版本
    UpToDate,
    /// 发现新版本，等待用户点击下载
    Available {
        tag: String,
        version: String,
    },
    /// 正在下载新版本
    Downloading {
        version: String,
        got: u64,
        total: Option<u64>,
    },
    /// 新版本已替换到位，等界面重启
    Ready { version: String },
    /// 下载或替换失败：保留 tag/version，弹窗里可以直接重试
    DownloadFailed {
        tag: String,
        version: String,
        message: String,
    },
    /// 检查更新失败（或重启新版本失败）
    Failed { message: String },
}

impl UpdateState {
    /// 正在忙（检查 / 下载 / 等待重启）：此时忽略再次点击
    pub fn busy(&self) -> bool {
        matches!(
            self,
            UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Ready { .. }
        )
    }
}

fn state_cell() -> &'static Mutex<UpdateState> {
    static STATE: OnceLock<Mutex<UpdateState>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(UpdateState::Idle))
}

/// 当前更新状态快照
pub fn snapshot() -> UpdateState {
    state_cell()
        .lock()
        .map(|s| s.clone())
        .unwrap_or(UpdateState::Idle)
}

fn set_state(state: UpdateState) {
    if let Ok(mut s) = state_cell().lock() {
        *s = state;
    }
}

/// 原子地把 Ready 消费成 Idle：界面据此只重启一次
pub fn take_ready() -> Option<String> {
    let mut s = state_cell().lock().ok()?;
    if let UpdateState::Ready { version } = &*s {
        let version = version.clone();
        *s = UpdateState::Idle;
        Some(version)
    } else {
        None
    }
}

/// 界面侧把状态置为失败（例如启动新版本失败），让按钮回到可重试形态
pub fn mark_failed(message: String) {
    set_state(UpdateState::Failed { message });
}

/// 后台检查是否有新版本。`manual = false` 是启动时的自动检查：
/// 失败只记 debug 并回到 Idle，不打扰用户；手动检查失败会留在 Failed 让界面提示
pub fn check_async(manual: bool) {
    {
        let Ok(mut s) = state_cell().lock() else { return };
        if s.busy() {
            return;
        }
        *s = UpdateState::Checking;
    }
    std::thread::spawn(move || {
        let result = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt.block_on(check_latest()),
            Err(e) => Err(anyhow!("创建异步运行时失败: {e}")),
        };
        match result {
            Ok(tag) => {
                let version = tag.trim_start_matches(['v', 'V']).to_string();
                if is_newer(&tag, CURRENT_VERSION) {
                    info!(
                        "{}",
                        t!(
                            "log.update_available",
                            version = version,
                            current = CURRENT_VERSION
                        )
                    );
                    set_state(UpdateState::Available { tag, version });
                } else {
                    if manual {
                        info!("{}", t!("log.update_latest", version = CURRENT_VERSION));
                    } else {
                        debug!("已是最新版本 v{CURRENT_VERSION}");
                    }
                    set_state(UpdateState::UpToDate);
                }
            }
            Err(e) => {
                let message = format!("{e:#}");
                if manual {
                    warn!("{}", t!("log.update_check_fail", e = message));
                    set_state(UpdateState::Failed { message });
                } else {
                    debug!("自动检查更新失败: {message}");
                    set_state(UpdateState::Idle);
                }
            }
        }
    });
}

/// 后台下载并替换当前 exe；完成后状态变 Ready，由界面负责清理并重启
pub fn download_async(tag: String, version: String) {
    {
        let Ok(mut s) = state_cell().lock() else { return };
        // 只允许从「已发现新版本」或「上次下载失败」进入下载，避免并发重复下载
        if !matches!(
            *s,
            UpdateState::Available { .. } | UpdateState::DownloadFailed { .. }
        ) {
            return;
        }
        *s = UpdateState::Downloading {
            version: version.clone(),
            got: 0,
            total: None,
        };
    }
    std::thread::spawn(move || {
        info!("{}", t!("log.update_download_start", version = version));
        let result = match tokio::runtime::Runtime::new() {
            Ok(rt) => rt.block_on(async {
                let exe = std::env::current_exe().context("找不到当前 exe 路径")?;
                let temp = temp_path(&exe);
                let url = Url::parse(&download_url(&tag))?;
                let v = version.clone();
                let got = download_to(&url, &temp, move |got, total| {
                    set_state(UpdateState::Downloading {
                        version: v.clone(),
                        got,
                        total,
                    });
                })
                .await?;
                debug!("下载完成: {got} 字节");
                verify_downloaded(&temp)?;
                install_downloaded(&temp, &exe)?;
                Ok::<(), anyhow::Error>(())
            }),
            Err(e) => Err(anyhow!("创建异步运行时失败: {e}")),
        };
        match result {
            Ok(()) => {
                info!("{}", t!("log.update_install_done", version = version));
                set_state(UpdateState::Ready { version });
            }
            Err(e) => {
                let message = format!("{e:#}");
                error!("{}", t!("log.update_download_fail", e = message));
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::fs::remove_file(temp_path(&exe));
                }
                set_state(UpdateState::DownloadFailed {
                    tag,
                    version,
                    message,
                });
            }
        }
    });
}

/// 进程入口调用：自动更新重启时先等旧进程退出（单实例互斥量要等它释放），并清掉旧 exe 残留
pub fn prepare_startup() {
    if let Ok(pid) = std::env::var(PREV_PID_ENV)
        && let Ok(pid) = pid.trim().parse::<u32>()
    {
        wait_pid_exit(pid, Duration::from_secs(15));
    }
    cleanup_old_exe();
}

/// 清掉上次更新留下的 `<exe>.old`（此时已经没有进程占用它，删不掉也无所谓）
fn cleanup_old_exe() {
    if let Ok(exe) = std::env::current_exe() {
        let old = old_path(&exe);
        if old.exists() {
            let _ = std::fs::remove_file(&old);
        }
    }
}

#[cfg(target_os = "windows")]
fn wait_pid_exit(pid: u32, timeout: Duration) {
    #[link(name = "kernel32")]
    unsafe extern "C" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn WaitForSingleObject(h: isize, ms: u32) -> u32;
        fn CloseHandle(h: isize) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    unsafe {
        let h = OpenProcess(SYNCHRONIZE, 0, pid);
        if h == 0 {
            return; // 进程已经退出了
        }
        WaitForSingleObject(h, timeout.as_millis() as u32);
        CloseHandle(h);
    }
}

#[cfg(unix)]
fn wait_pid_exit(pid: u32, timeout: Duration) {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        // 信号 0 只做存在性探测：进程不在了返回 -1
        if unsafe { kill(pid as i32, 0) } != 0 {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 启动替换后的新版本（新进程会先等当前进程退出再继续启动）
pub fn spawn_restarted() -> Result<()> {
    let exe = std::env::current_exe().context("找不到当前 exe 路径")?;
    std::process::Command::new(&exe)
        .env(PREV_PID_ENV, std::process::id().to_string())
        .spawn()
        .with_context(|| format!("启动新版本失败: {}", exe.display()))?;
    Ok(())
}

/// 下载临时文件：exe 同目录的 `<exe>.new`（同分区才能原子改名）
pub fn temp_path(exe: &Path) -> PathBuf {
    sibling_path(exe, ".new")
}

/// 旧版本备份：Windows 上运行中的 exe 只能改名不能覆盖，先挪到这里
pub fn old_path(exe: &Path) -> PathBuf {
    sibling_path(exe, ".old")
}

fn sibling_path(exe: &Path, suffix: &str) -> PathBuf {
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "devroute".into());
    exe.with_file_name(format!("{name}{suffix}"))
}

/// 把下载好的临时文件替换到 exe 位置。
/// Windows 上先把自己改名成 `.old` 再放新文件（失败会还原）；Unix 上直接原子改名覆盖
pub fn install_downloaded(temp: &Path, exe: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = std::fs::metadata(temp)?.permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(temp, perm)?;
    }
    #[cfg(windows)]
    {
        let old = old_path(exe);
        let _ = std::fs::remove_file(&old);
        if exe.exists() {
            std::fs::rename(exe, &old)
                .with_context(|| format!("改名旧版本失败: {}", exe.display()))?;
        }
        if let Err(e) = std::fs::rename(temp, exe) {
            // 放不回去就把旧版本还原，别让程序消失
            let _ = std::fs::rename(&old, exe);
            return Err(e).with_context(|| format!("替换新版本失败: {}", exe.display()));
        }
    }
    #[cfg(not(windows))]
    {
        // 运行中的旧文件由系统保活，直接原子改名覆盖
        std::fs::rename(temp, exe).with_context(|| format!("替换新版本失败: {}", exe.display()))?;
    }
    Ok(())
}

/// 下载完校验可执行文件头：GitHub 出错时可能回一段 HTML 而不是二进制
fn verify_downloaded(path: &Path) -> Result<()> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)
        .with_context(|| format!("打开临时文件失败: {}", path.display()))?;
    let mut head = [0u8; 4];
    let n = f.read(&mut head)?;
    if !executable_magic_ok(&head[..n], target_os_name()) {
        return Err(anyhow!(
            "下载的文件不是有效的 {} 可执行文件",
            target_os_name()
        ));
    }
    Ok(())
}

/// 可执行文件魔数校验（拆出 os 参数方便单测覆盖各平台）
pub fn executable_magic_ok(head: &[u8], os: &str) -> bool {
    match os {
        "windows" => head.starts_with(b"MZ"),
        "macos" => {
            head.len() >= 4
                && matches!(
                    &head[..4],
                    [0xfe, 0xed, 0xfa, 0xce]
                        | [0xfe, 0xed, 0xfa, 0xcf]
                        | [0xce, 0xfa, 0xed, 0xfe]
                        | [0xcf, 0xfa, 0xed, 0xfe]
                        | [0xca, 0xfe, 0xba, 0xbe]
                )
        }
        _ => head.starts_with(b"\x7fELF"),
    }
}

fn target_os_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

/// 当前平台对应的 Release 资产名（与 .github/workflows/release.yml 保持一致）
pub fn asset_name() -> &'static str {
    match target_os_name() {
        "windows" => "devroute-windows.exe",
        "macos" => "devroute-macos",
        _ => "devroute-linux",
    }
}

/// 某个 tag 的下载地址
pub fn download_url(tag: &str) -> String {
    format!("{REPO}/releases/download/{tag}/{}", asset_name())
}

/// 解析语义化版本号（忽略前导 v 和 -/+ 后缀），只认三段数字
pub fn parse_version(raw: &str) -> Option<(u64, u64, u64)> {
    let s = raw.trim();
    let s = s.strip_prefix(['v', 'V']).unwrap_or(s);
    let core = s.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = match parts.next() {
        Some(p) => p.parse().ok()?,
        None => 0,
    };
    let patch: u64 = match parts.next() {
        Some(p) => p.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// latest 是否比 current 新（任何一边解析不出来都当没有更新，避免误替换）
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

/// 查询最新 Release 的 tag（如 `v0.9.8`）
pub async fn check_latest() -> Result<String> {
    // 先走 releases/latest 的 302 Location：不消耗 API 配额
    match latest_tag_from_redirect().await {
        Ok(tag) => return Ok(tag),
        Err(e) => debug!("releases/latest 重定向探测失败，改用 API: {e:#}"),
    }
    latest_tag_from_api().await
}

async fn latest_tag_from_redirect() -> Result<String> {
    let url = Url::parse(&format!("{REPO}/releases/latest"))?;
    let (head, _body, _stream) = request(&url, "*/*").await?;
    if !is_redirect(head.status) {
        return Err(anyhow!("状态码 {}", head.status));
    }
    let loc = head.location().ok_or_else(|| anyhow!("重定向缺少 Location"))?;
    tag_from_release_location(loc).ok_or_else(|| anyhow!("Location 里没有 tag: {loc}"))
}

/// 从 Release 页面地址里取 tag：`https://github.com/OWNER/REPO/releases/tag/v0.9.8`
pub fn tag_from_release_location(location: &str) -> Option<String> {
    let rest = location.split_once("/releases/tag/")?.1;
    let tag = rest.split(['?', '#', '/']).next()?.trim();
    if tag.is_empty()
        || !tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
    {
        return None;
    }
    Some(tag.to_string())
}

async fn latest_tag_from_api() -> Result<String> {
    let url = api_latest_url()?;
    let (head, body, mut stream) = get_following(&url, "application/vnd.github+json").await?;
    if head.status != 200 {
        return Err(anyhow!("GitHub API 返回 HTTP {}", head.status));
    }
    let body = read_body_limited(&mut stream, body, 512 * 1024).await?;
    extract_json_string(&body, "tag_name").ok_or_else(|| anyhow!("API 响应里没有 tag_name"))
}

/// `https://github.com/OWNER/REPO` → `https://api.github.com/repos/OWNER/REPO/releases/latest`
fn api_latest_url() -> Result<Url> {
    let slug = REPO
        .trim_end_matches('/')
        .strip_prefix("https://github.com/")
        .ok_or_else(|| anyhow!("仓库地址不合法: {REPO}"))?;
    Url::parse(&format!(
        "https://api.github.com/repos/{slug}/releases/latest"
    ))
}

/// 从 JSON 文本里抠出某个字符串字段的值（够用即可，不引入 JSON 依赖）
fn extract_json_string(body: &[u8], key: &str) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    let needle = format!("\"{key}\"");
    let start = text.find(&needle)? + needle.len();
    let rest = text[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => {
                if let Some(esc) = chars.next() {
                    out.push(esc);
                }
            }
            _ => out.push(c),
        }
    }
    None
}

// ---------------- 最小 HTTPS 客户端（tokio + rustls，与镜像站点共用同一套加密实现） ----------------

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
type BoxStream = Box<dyn Stream>;

#[derive(Debug, Clone, PartialEq)]
struct Url {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

impl Url {
    fn parse(raw: &str) -> Result<Self> {
        let raw = raw.trim();
        let (rest, https) = if let Some(r) = raw.strip_prefix("https://") {
            (r, true)
        } else if let Some(r) = raw.strip_prefix("http://") {
            (r, false)
        } else {
            return Err(anyhow!("不支持的地址: {raw}"));
        };
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], rest[i..].to_string()),
            None => (rest, "/".to_string()),
        };
        if authority.is_empty() {
            return Err(anyhow!("地址缺少主机名: {raw}"));
        }
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() => {
                let port: u16 = p.parse().with_context(|| format!("端口不合法: {raw}"))?;
                (h.to_string(), port)
            }
            _ => (authority.to_string(), if https { 443 } else { 80 }),
        };
        Ok(Self {
            https,
            host,
            port,
            path,
        })
    }

    fn host_header(&self) -> String {
        if (self.https && self.port == 443) || (!self.https && self.port == 80) {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    fn origin(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        format!("{scheme}://{}", self.host_header())
    }

    /// 按当前地址解析重定向 Location（绝对 / 协议相对 / 根路径 / 相对路径）
    fn join(&self, location: &str) -> Result<Self> {
        let location = location.trim();
        if location.starts_with("http://") || location.starts_with("https://") {
            return Self::parse(location);
        }
        if let Some(rest) = location.strip_prefix("//") {
            let scheme = if self.https { "https:" } else { "http:" };
            return Self::parse(&format!("{scheme}//{rest}"));
        }
        if location.starts_with('/') {
            return Self::parse(&format!("{}{}", self.origin(), location));
        }
        let dir = self.path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
        Self::parse(&format!("{}{}/{}", self.origin(), dir, location))
    }
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    static CFG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    if let Some(cfg) = CFG.get() {
        return Ok(cfg.clone());
    }
    crate::core::mirror::install_crypto_provider();
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let _ = CFG.set(cfg.clone());
    Ok(cfg)
}

async fn connect(url: &Url) -> Result<BoxStream> {
    let tcp = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((url.host.as_str(), url.port)),
    )
    .await
    .map_err(|_| anyhow!("连接 {} 超时", url.host))?
    .with_context(|| format!("连接 {} 失败", url.host))?;
    tcp.set_nodelay(true).ok();
    if !url.https {
        return Ok(Box::new(tcp));
    }
    let server_name = ServerName::try_from(url.host.clone())
        .map_err(|_| anyhow!("无法作为 TLS 服务器名: {}", url.host))?;
    let stream = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TlsConnector::from(tls_config()?).connect(server_name, tcp),
    )
    .await
    .map_err(|_| anyhow!("TLS 握手超时: {}", url.host))?
    .with_context(|| format!("TLS 握手失败: {}", url.host))?;
    Ok(Box::new(stream))
}

struct Head {
    status: u16,
    headers: Vec<(String, String)>,
}

impl Head {
    fn get(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn location(&self) -> Option<&str> {
        self.get("location")
    }

    fn content_length(&self) -> Option<u64> {
        self.get("content-length").and_then(|v| v.trim().parse().ok())
    }
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn parse_head(raw: &[u8]) -> Result<Head> {
    let text = std::str::from_utf8(raw).context("响应头不是 UTF-8")?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| anyhow!("空响应"))?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| anyhow!("无法解析响应状态行: {status_line}"))?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Ok(Head { status, headers })
}

/// 发一次 GET，读到响应头为止；返回 (响应头, 已读到的响应体片段, 连接)
async fn request(url: &Url, accept: &str) -> Result<(Head, Vec<u8>, BoxStream)> {
    let mut stream = connect(url).await?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: devroute/{}\r\nAccept: {}\r\nConnection: close\r\n\r\n",
        url.path,
        url.host_header(),
        CURRENT_VERSION,
        accept
    );
    stream
        .write_all(req.as_bytes())
        .await
        .context("发送请求失败")?;
    stream.flush().await.ok();
    read_head(stream).await
}

async fn read_head(mut stream: BoxStream) -> Result<(Head, Vec<u8>, BoxStream)> {
    let mut buf = Vec::with_capacity(4096);
    let head_end = loop {
        let mut chunk = [0u8; 4096];
        let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| anyhow!("读取响应超时"))?
            .context("读取响应失败")?;
        if n == 0 {
            return Err(anyhow!("响应头未结束连接就断了"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 64 * 1024 {
            return Err(anyhow!("响应头过大"));
        }
    };
    let head = parse_head(&buf[..head_end])?;
    let body = buf[head_end..].to_vec();
    Ok((head, body, stream))
}

/// 发 GET 并跟随重定向，直到拿到非重定向响应
async fn get_following(start: &Url, accept: &str) -> Result<(Head, Vec<u8>, BoxStream)> {
    let mut url = start.clone();
    for _ in 0..=MAX_REDIRECTS {
        let (head, body, stream) = request(&url, accept).await?;
        if is_redirect(head.status) {
            let loc = head.location().ok_or_else(|| anyhow!("重定向缺少 Location"))?;
            url = url.join(loc)?;
            continue;
        }
        return Ok((head, body, stream));
    }
    Err(anyhow!("重定向次数过多"))
}

async fn read_body_limited(stream: &mut BoxStream, mut body: Vec<u8>, limit: usize) -> Result<Vec<u8>> {
    while body.len() < limit {
        let mut chunk = [0u8; 8192];
        let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| anyhow!("读取响应超时"))?
            .context("读取响应失败")?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(limit);
    Ok(body)
}

/// 流式下载到 dest，边下边回调进度；返回实际字节数
async fn download_to<F>(start: &Url, dest: &Path, mut progress: F) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    let mut url = start.clone();
    let mut response = None;
    for _ in 0..=MAX_REDIRECTS {
        let (head, body, stream) = request(&url, "application/octet-stream").await?;
        if is_redirect(head.status) {
            let loc = head.location().ok_or_else(|| anyhow!("重定向缺少 Location"))?;
            url = url.join(loc)?;
            continue;
        }
        response = Some((head, body, stream));
        break;
    }
    let (head, mut body, mut stream) = response.ok_or_else(|| anyhow!("重定向次数过多"))?;
    if head.status != 200 {
        return Err(anyhow!("下载失败：HTTP {}", head.status));
    }
    let total = head.content_length();
    let file = std::fs::File::create(dest)
        .with_context(|| format!("创建临时文件失败: {}", dest.display()))?;
    let mut file = std::io::BufWriter::new(file);
    let mut got = 0u64;
    if !body.is_empty() {
        write_chunk(&mut file, &body, &mut got, total, &mut progress)?;
        body.clear();
    }
    loop {
        let mut chunk = [0u8; 32 * 1024];
        let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| anyhow!("下载超时"))?
            .context("读取下载数据失败")?;
        if n == 0 {
            break;
        }
        write_chunk(&mut file, &chunk[..n], &mut got, total, &mut progress)?;
    }
    {
        use std::io::Write;
        file.flush().context("刷新临时文件失败")?;
    }
    if let Some(total) = total
        && got != total
    {
        return Err(anyhow!("下载不完整：收到 {got} / {total} 字节"));
    }
    Ok(got)
}

fn write_chunk<F>(
    file: &mut std::io::BufWriter<std::fs::File>,
    chunk: &[u8],
    got: &mut u64,
    total: Option<u64>,
    progress: &mut F,
) -> Result<()>
where
    F: FnMut(u64, Option<u64>),
{
    use std::io::Write;
    *got += chunk.len() as u64;
    if *got > MAX_DOWNLOAD {
        return Err(anyhow!("下载文件超过体积上限"));
    }
    file.write_all(chunk).context("写入临时文件失败")?;
    progress(*got, total);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_url() {
        let u = Url::parse("https://github.com/HKMV/devroute/releases/latest").unwrap();
        assert!(u.https);
        assert_eq!(u.host, "github.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.path, "/HKMV/devroute/releases/latest");
        assert_eq!(u.host_header(), "github.com");
        assert_eq!(u.origin(), "https://github.com");

        let u = Url::parse("http://example.com:8080/a/b?c=1").unwrap();
        assert!(!u.https);
        assert_eq!(u.host_header(), "example.com:8080");
        assert_eq!(u.path, "/a/b?c=1");

        assert!(Url::parse("ftp://x").is_err());
        assert!(Url::parse("https:///path").is_err());
    }

    #[test]
    fn joins_redirect_locations() {
        let base = Url::parse("https://github.com/HKMV/devroute/releases/latest").unwrap();
        let abs = base
            .join("https://release-assets.githubusercontent.com/x?y=1")
            .unwrap();
        assert_eq!(abs.host, "release-assets.githubusercontent.com");
        assert_eq!(abs.path, "/x?y=1");
        let root = base.join("/releases/tag/v0.9.8").unwrap();
        assert_eq!(root.host, "github.com");
        assert_eq!(root.path, "/releases/tag/v0.9.8");
        let proto = base.join("//objects.githubusercontent.com/z").unwrap();
        assert!(proto.https);
        assert_eq!(proto.host, "objects.githubusercontent.com");
        let rel = base.join("tag/v0.9.8").unwrap();
        assert_eq!(rel.path, "/HKMV/devroute/releases/tag/v0.9.8");
    }

    #[test]
    fn parses_redirect_tag() {
        assert_eq!(
            tag_from_release_location("https://github.com/HKMV/devroute/releases/tag/v0.9.8"),
            Some("v0.9.8".to_string())
        );
        assert_eq!(
            tag_from_release_location("https://github.com/HKMV/devroute/releases/tag/v1.0.0?x=1"),
            Some("v1.0.0".to_string())
        );
        assert_eq!(tag_from_release_location("https://github.com/HKMV/devroute/releases/latest"), None);
        assert_eq!(tag_from_release_location("https://github.com/HKMV/devroute/releases/tag/"), None);
        assert_eq!(tag_from_release_location("https://github.com/HKMV/devroute/releases/tag/a b"), None);
    }

    #[test]
    fn compares_versions() {
        assert_eq!(parse_version("v0.9.7"), Some((0, 9, 7)));
        assert_eq!(parse_version("0.9.7"), Some((0, 9, 7)));
        assert_eq!(parse_version("V1.2"), Some((1, 2, 0)));
        assert_eq!(parse_version("1"), Some((1, 0, 0)));
        assert_eq!(parse_version("0.10.0-rc1"), Some((0, 10, 0)));
        assert_eq!(parse_version("v0.9.7.1"), None);
        assert_eq!(parse_version("public-ip"), None);

        assert!(is_newer("v0.9.8", "0.9.7"));
        assert!(is_newer("v0.10.0", "0.9.7"));
        assert!(is_newer("v1.0.0", "0.9.7"));
        assert!(!is_newer("v0.9.7", "0.9.7"));
        assert!(!is_newer("v0.9.6", "0.9.7"));
        assert!(!is_newer("not-a-version", "0.9.7"));
    }

    #[test]
    fn extracts_tag_from_api_json() {
        let body = br#"{"url":"https://api.github.com/...","tag_name":"v0.9.8","name":"v0.9.8","assets":[]}"#;
        assert_eq!(extract_json_string(body, "tag_name"), Some("v0.9.8".to_string()));
        assert_eq!(extract_json_string(br#"{"message":"rate limit"}"#, "tag_name"), None);
        assert_eq!(extract_json_string(br#"{"tag_name": null}"#, "tag_name"), None);
    }

    #[test]
    fn checks_executable_magic() {
        assert!(executable_magic_ok(b"MZ\x90\x00", "windows"));
        assert!(!executable_magic_ok(b"<html>", "windows"));
        assert!(executable_magic_ok(b"\x7fELF\x02\x01", "linux"));
        assert!(!executable_magic_ok(b"MZ\x90\x00", "linux"));
        assert!(executable_magic_ok(&[0xcf, 0xfa, 0xed, 0xfe], "macos"));
        assert!(!executable_magic_ok(b"\x7fELF", "macos"));
    }

    #[test]
    fn builds_download_url_and_sibling_paths() {
        let url = download_url("v0.9.8");
        assert!(url.starts_with("https://github.com/HKMV/devroute/releases/download/v0.9.8/"));
        assert!(url.ends_with(asset_name()));

        let exe = Path::new("/tmp/devroute.exe");
        assert_eq!(temp_path(exe), PathBuf::from("/tmp/devroute.exe.new"));
        assert_eq!(old_path(exe), PathBuf::from("/tmp/devroute.exe.old"));
    }

    #[test]
    fn install_replaces_temp_into_place() {
        let dir = std::env::temp_dir().join(format!(
            "devroute_update_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("devroute-test.bin");
        let temp = temp_path(&exe);
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&temp, b"new").unwrap();

        install_downloaded(&temp, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert!(!temp.exists());
        #[cfg(windows)]
        {
            assert_eq!(std::fs::read(old_path(&exe)).unwrap(), b"old");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_response_head() {
        let raw = b"HTTP/1.1 302 Found\r\nLocation: https://github.com/x\r\nContent-Length: 0\r\n\r\n";
        let head = parse_head(raw).unwrap();
        assert_eq!(head.status, 302);
        assert_eq!(head.location(), Some("https://github.com/x"));
        assert_eq!(head.content_length(), Some(0));
        assert!(parse_head(b"garbage").is_err());
    }

    #[test]
    fn api_url_comes_from_repository() {
        let url = api_latest_url().unwrap();
        assert_eq!(url.host, "api.github.com");
        assert_eq!(url.path, "/repos/HKMV/devroute/releases/latest");
    }

    /// 真实网络自测：默认跳过，`cargo test -- --ignored live_check`
    #[test]
    #[ignore]
    fn live_check_latest() {
        let tag = tokio::runtime::Runtime::new()
            .unwrap()
            .block_on(check_latest())
            .unwrap();
        assert!(parse_version(&tag).is_some(), "tag 解析失败: {tag}");
    }
}
