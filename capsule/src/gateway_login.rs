//! 飞牛账号专用登录窗口与会话凭据捕获。
//!
//! 实现路线：使用系统 Microsoft Edge 的独立 `--user-data-dir` 应用窗口
//! （Chromium 内核，与 WebView2 同源引擎；不引入新第三方 crate，也不读取用户
//! 日常浏览器的 Cookie），仅通过本机随机端口的 CDP 读取**该专用会话**的 Cookie，
//! 在内存中逐个向真实统一网关发起 `/health` 请求验证，只有验证通过的会话凭据
//! 才交给 `secure_store` 做 DPAPI 加密保存。全程不打印 Cookie / 令牌明文。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::Message;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::gateway::{is_fn_connect_addr, is_gateway_addr, origin_header, parse_url};

/// 登录流程结果。不包含任何凭据值（仅记录被验证通过的 Cookie 名称与长度）。
#[derive(Debug, Clone)]
pub enum LoginOutcome {
    Success { target: String, cookie_name: String },
    Cancelled(String),
    Failed(String),
}

static ACTIVE: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static RESULT: Mutex<Option<LoginOutcome>> = Mutex::new(None);

pub fn is_running() -> bool {
    ACTIVE.lock().map(|g| g.is_some()).unwrap_or(false)
}

pub fn take_result() -> Option<LoginOutcome> {
    RESULT.lock().ok().and_then(|mut g| g.take())
}

/// 取消正在进行的登录窗口（后台线程会在约 1 秒内关闭 Edge 并结束）。
pub fn cancel() {
    if let Ok(g) = ACTIVE.lock() {
        if let Some(flag) = g.as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

fn appdata_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hetao-capsule")
}

/// 核桃胶囊专用登录窗口的独立用户数据目录（与日常 Edge / Chrome 完全隔离）。
pub fn profile_dir() -> PathBuf {
    appdata_dir().join("fn-login-profile")
}

/// 进程退出前调用：取消未完成的登录窗口并等待后台线程关闭 Edge。
pub fn shutdown() {
    cancel();
    let deadline = Instant::now() + Duration::from_secs(4);
    while is_running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn force_remove_dir(dir: &Path) -> Result<(), String> {
    fn clear_readonly(path: &Path) {
        if let Ok(md) = std::fs::metadata(path) {
            let mut perm = md.permissions();
            if perm.readonly() {
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(path, perm);
            }
        }
    }
    fn walk(path: &Path) {
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                let p = entry.path();
                clear_readonly(&p);
                if p.is_dir() {
                    walk(&p);
                }
            }
        }
    }
    walk(dir);
    clear_readonly(dir);
    std::fs::remove_dir_all(dir).map_err(|e| e.to_string())
}

/// 清除专用登录窗口的本地会话数据（退出登录 / 重新授权时使用）。
pub fn clear_profile() {
    let dir = profile_dir();
    if !dir.exists() {
        return;
    }
    match force_remove_dir(&dir) {
        Ok(()) => {
            crate::app::dbg_log("fnos login profile cleared");
            return;
        }
        Err(e) => {
            crate::app::dbg_log(&format!("fnos login profile clear pending: {e}"));
        }
    }
    // Edge / 系统索引可能短暂占用 profile 文件：后台持续重试（最多约 60 秒）
    std::thread::spawn(move || {
        for attempt in 1..=120u32 {
            if is_running() {
                std::thread::sleep(Duration::from_millis(500));
                continue;
            }
            match force_remove_dir(&dir) {
                Ok(()) => {
                    crate::app::dbg_log(&format!("fnos login profile cleared on retry {attempt}"));
                    return;
                }
                Err(e) => {
                    if attempt == 1 || attempt % 10 == 0 {
                        crate::app::dbg_log(&format!(
                            "fnos login profile clear retry {attempt}: {e}"
                        ));
                    }
                }
            }
            if !dir.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        crate::app::dbg_log("fnos login profile clear gave up after retries");
    });
}

/// 启动专用登录窗口。完成后向 `hwnd` 投递 `msg`，结果用 `take_result()` 取回。
pub fn start(target: &str, token: &str, hwnd: isize, msg: u32) -> Result<(), String> {
    let target = crate::secure_store::normalize_target(target);
    if crate::gateway::is_public_ip_addr(&target) {
        return Err(crate::gateway::PUBLIC_IP_BLOCKED_MSG.to_string());
    }
    if !is_gateway_addr(&target) {
        return Err("飞牛账号登录仅支持 FN ID 外网网关地址".to_string());
    }
    if is_fn_connect_addr(&target) {
        return Err("当前地址为应用直连域名，无需飞牛账号登录".to_string());
    }
    if token.trim().is_empty() {
        return Err("请先填写配对令牌，再登录飞牛账号".to_string());
    }
    // 公网/域名地址必须持有受信任的 HTTPS 证书，自签或无证书不允许授权登录
    crate::gateway::ensure_trusted_gateway_cert(&target)?;
    let login_url = login_url_for(&target)?;
    let edge = edge_executable()
        .ok_or_else(|| "未找到 Microsoft Edge，无法打开核桃胶囊专用飞牛登录窗口".to_string())?;

    {
        let mut active = ACTIVE.lock().map_err(|_| "登录状态异常".to_string())?;
        if active.is_some() {
            return Err("飞牛登录窗口已经打开，请先完成或关闭".to_string());
        }
        let cancel = Arc::new(AtomicBool::new(false));
        *active = Some(cancel.clone());
        if let Ok(mut r) = RESULT.lock() {
            *r = None;
        }
        let token = token.trim().to_string();
        let hwnd_isize = hwnd;
        std::thread::spawn(move || {
            let (outcome, published) =
                run_login(&target, &token, &edge, &login_url, &cancel, hwnd_isize, msg);
            if !published {
                publish_result(hwnd_isize, msg, &outcome);
            }
            if let Ok(mut active) = ACTIVE.lock() {
                *active = None;
            }
        });
    }
    Ok(())
}

/// 把登录结果交回客户端（写入结果槽并投递窗口消息），调用方需保证只调用一次。
fn publish_result(hwnd_isize: isize, msg: u32, outcome: &LoginOutcome) {
    match outcome {
        LoginOutcome::Success {
            target,
            cookie_name,
        } => crate::app::dbg_log(&format!(
            "fnos login success target={} cookie_name={}",
            target, cookie_name
        )),
        LoginOutcome::Cancelled(msg) | LoginOutcome::Failed(msg) => {
            crate::app::dbg_log(&format!("fnos login ended: {msg}"));
        }
    }
    if let Ok(mut r) = RESULT.lock() {
        *r = Some(outcome.clone());
    }
    unsafe {
        let _ = PostMessageW(HWND(hwnd_isize as *mut _), msg, WPARAM(0), LPARAM(0));
    }
}

fn run_login(
    target: &str,
    token: &str,
    edge: &Path,
    login_url: &str,
    cancel: &AtomicBool,
    hwnd_isize: isize,
    msg: u32,
) -> (LoginOutcome, bool) {
    // 每次授权使用全新的空 profile，避免复用上次的飞牛登录态（跳过密码/二次验证）。
    let root = profile_dir();
    if let Err(e) = std::fs::create_dir_all(&root) {
        return (
            LoginOutcome::Failed(format!("创建登录窗口数据目录失败：{e}")),
            false,
        );
    }
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let profile = root.join(format!("session-{}-{nonce}", std::process::id()));
    if let Err(e) = std::fs::create_dir_all(&profile) {
        return (
            LoginOutcome::Failed(format!("创建登录会话目录失败：{e}")),
            false,
        );
    }
    let port = match free_local_port() {
        Ok(p) => p,
        Err(e) => {
            let _ = force_remove_dir(&profile);
            return (LoginOutcome::Failed(e), false);
        }
    };
    let mut child = match spawn_edge(edge, login_url, &profile, port) {
        Ok(c) => c,
        Err(e) => {
            let _ = force_remove_dir(&profile);
            return (LoginOutcome::Failed(e), false);
        }
    };
    let (outcome, published) =
        wait_and_capture(&mut child, port, target, token, cancel, hwnd_isize, msg);
    close_edge(&mut child, port);
    // 登录窗口关闭后清理本次会话数据（含飞牛登录 Cookie）
    let cleanup = profile.clone();
    std::thread::spawn(move || {
        if let Err(e) = force_remove_dir(&cleanup) {
            crate::app::dbg_log(&format!("fnos login session cleanup pending: {e}"));
        }
    });
    (outcome, published)
}

fn edge_executable() -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(p).join("Microsoft/Edge/Application/msedge.exe"));
    }
    if let Some(p) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(p).join("Microsoft/Edge/Application/msedge.exe"));
    }
    if let Some(p) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(p).join("Microsoft/Edge/Application/msedge.exe"));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn free_local_port() -> Result<u16, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("分配登录窗口调试端口失败：{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取登录窗口调试端口失败：{e}"))?
        .port();
    Ok(port)
}

fn spawn_edge(edge: &Path, login_url: &str, profile: &Path, port: u16) -> Result<Child, String> {
    Command::new(edge)
        .arg(format!("--app={login_url}"))
        .arg(format!("--user-data-dir={}", profile.display()))
        .arg(format!("--remote-debugging-port={port}"))
        .arg("--remote-debugging-address=127.0.0.1")
        .arg("--no-first-run")
        .arg("--no-default-browser-check")
        .arg("--window-size=520,780")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("无法打开飞牛登录窗口：{e}"))
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

fn login_url_for(target: &str) -> Result<String, String> {
    let normalized = crate::secure_store::normalize_target(target);
    let u = parse_url(&normalized)?;
    if !u.secure {
        return Err("飞牛账号登录需要 HTTPS 网关地址".to_string());
    }
    let origin = origin_header(&u);
    let back = format!("{normalized}/");
    Ok(format!(
        "{origin}/login?redirect_uri={}",
        percent_encode(&back)
    ))
}

/// 已取得登录 Cookie 但 `/health` 持续拒绝时，同一组 Cookie 多久后判定失败。
/// 典型场景：FN ID 填的是另一台 NAS，配对令牌却还是上一台的 → 校验永远不通过，
/// 不能一直空等到 300 秒超时才提示。
const VERIFY_DENIED_GRACE: Duration = Duration::from_secs(8);

/// 「Cookie 已拿到但配对令牌始终通不过 /health 校验」的判定器（独立成结构便于单测）。
struct VerifyDeniedGuard {
    grace: Duration,
    sig: Option<String>,
    since: Option<Instant>,
}

impl VerifyDeniedGuard {
    fn new(grace: Duration) -> Self {
        Self {
            grace,
            sig: None,
            since: None,
        }
    }

    /// 每轮轮询调用。
    /// - `sig`：当前候选 Cookie 组签名（None = 还没拿到任何候选 Cookie）；
    /// - `rejected`：本轮有新 Cookie 被 /health 明确拒绝（Ok(false)）；
    /// - `errored`：本轮校验出现请求错误（不据此判失败，避免网络抖动误报）。
    /// 返回 true 表示同一组 Cookie 持续被拒绝已超过宽限期。
    fn expired(&mut self, sig: Option<&str>, rejected: bool, errored: bool, now: Instant) -> bool {
        let Some(sig) = sig else {
            self.sig = None;
            self.since = None;
            return false;
        };
        if self.sig.as_deref() != Some(sig) {
            self.sig = Some(sig.to_string());
            self.since = if rejected && !errored {
                Some(now)
            } else {
                None
            };
            return false;
        }
        if self.since.is_none() && rejected && !errored {
            self.since = Some(now);
        }
        match self.since {
            Some(since) => now.saturating_duration_since(since) >= self.grace,
            None => false,
        }
    }
}

fn wait_and_capture(
    child: &mut Child,
    port: u16,
    target: &str,
    token: &str,
    cancel: &AtomicBool,
    hwnd_isize: isize,
    msg: u32,
) -> (LoginOutcome, bool) {
    // 1) 等 Edge 的本地调试端口就绪
    let started = Instant::now();
    let ready_deadline = started + Duration::from_secs(25);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return (
                LoginOutcome::Cancelled("已取消飞牛账号登录".to_string()),
                false,
            );
        }
        if cdp_get_json(port, "/json/version").is_ok() {
            break;
        }
        if started.elapsed() > Duration::from_millis(2000) {
            if let Ok(Some(_)) = child.try_wait() {
                return (
                    LoginOutcome::Failed("登录窗口未能打开，请重试".to_string()),
                    false,
                );
            }
        }
        if Instant::now() >= ready_deadline {
            return (
                LoginOutcome::Failed("登录窗口启动超时，请重试".to_string()),
                false,
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }

    // 2) 在登录窗口上启用 CDP 文档拦截：登录完成后网关会重定向到 NAS 管理页，
    //    直接拦截这个主文档请求并用「正在验证授权…」页面响应，管理页内容完全不加载。
    let interceptor = StatusInterceptor::start(port, target);
    crate::app::dbg_log(&format!(
        "fnos login status interceptor active={}",
        interceptor.is_some()
    ));

    // 3) 轮询专用会话 Cookie，并逐个用真实 /health 请求验证
    let host = parse_url(target).map(|u| u.host).unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(300);
    let mut tried: HashMap<String, String> = HashMap::new();
    let mut tried_jars: HashSet<String> = HashSet::new();
    let mut cdp_failures = 0u32;
    let mut denied = VerifyDeniedGuard::new(VERIFY_DENIED_GRACE);
    let mut fallback_verifying_shown = false;
    let mut keep_login_checked = false;
    let mut keep_login_at: Option<Instant> = None;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return (
                LoginOutcome::Cancelled("已取消飞牛账号登录".to_string()),
                false,
            );
        }
        if Instant::now() >= deadline {
            return (
                LoginOutcome::Failed("飞牛登录超时，请重试".to_string()),
                false,
            );
        }
        let cookies = match cdp_get_cookies(port) {
            Ok(v) => {
                cdp_failures = 0;
                v
            }
            Err(e) => {
                cdp_failures += 1;
                if matches!(child.try_wait(), Ok(Some(_))) || cdp_failures >= 5 {
                    return (
                        LoginOutcome::Cancelled("登录窗口已关闭，未完成飞牛登录".to_string()),
                        false,
                    );
                }
                crate::app::dbg_log(&format!("fnos login cdp poll failed: {e}"));
                std::thread::sleep(Duration::from_millis(800));
                continue;
            }
        };
        let candidates = parse_cookie_candidates(&cookies, &host);
        let combined = cookie_jar_header(&candidates);
        let names_label = cookie_names_label(&candidates);
        let on_login_page = cdp_page_url(port)
            .map(|u| is_login_page_url(&u))
            .unwrap_or(true);
        // 打开登录页后自动勾选「保持登录」：飞牛会据此下发长期会话；
        // 未勾选时只给约 1 小时有效的短期会话，关机重开后就会授权失效。
        if on_login_page && !keep_login_checked {
            let due = keep_login_at
                .map(|t| t.elapsed() >= Duration::from_secs(1))
                .unwrap_or(true);
            if due {
                keep_login_at = Some(Instant::now());
                match cdp_ensure_keep_login(port) {
                    Ok(true) => {
                        keep_login_checked = true;
                        crate::app::dbg_log("fnos login keep-login checkbox enabled");
                    }
                    Ok(false) => {}
                    Err(e) => {
                        crate::app::dbg_log(&format!("fnos login keep-login check failed: {e}"));
                    }
                }
            }
        }
        let mut verified: Option<(String, String)> = None;
        let mut rejected = false;
        let mut errored = false;
        // 优先整组验证并保存（包含 ost 短期会话 + osrt/fnos-long-token 长期凭据）。
        // 只保存单个 ost 会导致会话在一小时后失效，开机自动连接随之失败。
        if !candidates.is_empty() && !tried_jars.contains(&combined) {
            match crate::gateway::verify_gateway_cookie_detail(target, token, &combined) {
                Ok(crate::gateway::GatewayVerify::Accepted) => {
                    verified = Some((combined.clone(), names_label.clone()));
                }
                Ok(crate::gateway::GatewayVerify::ExternalDisabled) => {
                    // 网关与令牌均已通过，是 NAS 端关闭了「允许外网连接」：立即明确提示，不空等
                    let msg =
                        "NAS 已关闭外网连接，请在 NAS 管理页开启「允许外网连接」后重试".to_string();
                    crate::app::dbg_log("fnos login rejected: external connection disabled on NAS");
                    if let Some(it) = &interceptor {
                        it.set_page(&StatusPage::Failure(msg.clone()));
                    }
                    let _ = render_status_page(port, &StatusPage::Failure(msg.clone()));
                    std::thread::sleep(Duration::from_millis(1500));
                    return (LoginOutcome::Failed(msg), false);
                }
                Ok(crate::gateway::GatewayVerify::Rejected) => {
                    tried_jars.insert(combined.clone());
                    rejected = true;
                    crate::app::dbg_log(&format!(
                        "fnos login verify rejected cookie_jar names={}",
                        names_label
                    ));
                }
                Err(e) => {
                    errored = true;
                    crate::app::dbg_log(&format!(
                        "fnos login verify error cookie_jar names={} err={}",
                        names_label, e
                    ));
                }
            }
        }
        if verified.is_none() {
            for cand in &candidates {
                if tried
                    .get(&cand.name)
                    .map(|v| v == &cand.value)
                    .unwrap_or(false)
                {
                    continue;
                }
                let header = format!("{}={}", cand.name, cand.value);
                match crate::gateway::verify_gateway_cookie_detail(target, token, &header) {
                    Ok(crate::gateway::GatewayVerify::Accepted) => {
                        verified = Some((header, cand.name.clone()));
                        break;
                    }
                    Ok(crate::gateway::GatewayVerify::ExternalDisabled) => {
                        // 网关与令牌均已通过，是 NAS 端关闭了「允许外网连接」：立即明确提示，不空等
                        let msg = "NAS 已关闭外网连接，请在 NAS 管理页开启「允许外网连接」后重试"
                            .to_string();
                        crate::app::dbg_log(
                            "fnos login rejected: external connection disabled on NAS",
                        );
                        if let Some(it) = &interceptor {
                            it.set_page(&StatusPage::Failure(msg.clone()));
                        }
                        let _ = render_status_page(port, &StatusPage::Failure(msg.clone()));
                        std::thread::sleep(Duration::from_millis(1500));
                        return (LoginOutcome::Failed(msg), false);
                    }
                    Ok(crate::gateway::GatewayVerify::Rejected) => {
                        tried.insert(cand.name.clone(), cand.value.clone());
                        rejected = true;
                        // 仅记录名称与长度，绝不记录 Cookie 值
                        crate::app::dbg_log(&format!(
                            "fnos login verify rejected cookie_name={} cookie_len={}",
                            cand.name,
                            cand.value.len()
                        ));
                    }
                    Err(e) => {
                        // 网络抖动等错误不写入 tried，下一轮继续重试这个 Cookie
                        errored = true;
                        // 仅记录名称与长度，绝不记录 Cookie 值
                        crate::app::dbg_log(&format!(
                            "fnos login verify error cookie_name={} cookie_len={} err={}",
                            cand.name,
                            cand.value.len(),
                            e
                        ));
                    }
                }
            }
        }
        // 登录已完成（拿到会话 Cookie 且页面已离开登录页）但 /health 始终拒绝：
        // 多为配对令牌不对（仍属另一台 NAS）。登录页本身就会写入 language 等 Cookie，
        // 仍停留在登录页时不能据此判失败，避免用户还没来得及登录就被报错。
        // 拦截器未启动时兜底：重定向页面一旦落到非登录地址，立即替换成「正在验证授权…」
        if interceptor.is_none()
            && verified.is_none()
            && !candidates.is_empty()
            && !on_login_page
            && !fallback_verifying_shown
        {
            if render_status_page(port, &StatusPage::Verifying) {
                fallback_verifying_shown = true;
                crate::app::dbg_log("fnos login verifying page shown (fallback)");
            }
        }
        if let Some((cookie, cookie_label)) = verified {
            let session = crate::secure_store::GatewaySession {
                target: crate::secure_store::normalize_target(target),
                cookie,
            };
            return match crate::secure_store::save(&session) {
                Ok(()) => {
                    // 只有 /health 真实验证通过并保存成功后才显示连接成功页；
                    // 客户端「已授权」状态与成功页同步更新，然后再停留片刻关闭窗口
                    if let Some(it) = &interceptor {
                        it.set_page(&StatusPage::Success);
                    }
                    let shown = render_status_page(port, &StatusPage::Success);
                    let outcome = LoginOutcome::Success {
                        target: crate::secure_store::normalize_target(target),
                        cookie_name: cookie_label,
                    };
                    publish_result(hwnd_isize, msg, &outcome);
                    crate::app::dbg_log(&format!(
                        "fnos login verified: success page shown={shown}; published to client"
                    ));
                    std::thread::sleep(Duration::from_millis(1500));
                    (outcome, true)
                }
                Err(e) => {
                    let msg = format!("保存飞牛登录会话失败：{e}");
                    if let Some(it) = &interceptor {
                        it.set_page(&StatusPage::Failure(msg.clone()));
                    }
                    let _ = render_status_page(port, &StatusPage::Failure(msg.clone()));
                    std::thread::sleep(Duration::from_millis(2200));
                    (LoginOutcome::Failed(msg), false)
                }
            };
        }
        let sig = (!candidates.is_empty() && !on_login_page).then(|| combined.clone());
        if denied.expired(sig.as_deref(), rejected, errored, Instant::now()) {
            crate::app::dbg_log(&format!(
                "fnos login verify denied: cookies={} token_len={}",
                candidates.len(),
                token.trim().len()
            ));
            let msg = "配对令牌错误或与当前 NAS 不匹配，请核对配对令牌后重试".to_string();
            if let Some(it) = &interceptor {
                it.set_page(&StatusPage::Failure(msg.clone()));
            }
            let _ = render_status_page(port, &StatusPage::Failure(msg.clone()));
            std::thread::sleep(Duration::from_millis(2200));
            return (LoginOutcome::Failed(msg), false);
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

/// 登录窗口内展示的状态页（登录完成后不再显示 NAS 管理页）。
enum StatusPage {
    Verifying,
    Success,
    Failure(String),
}

fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn status_page_html(page: &StatusPage) -> String {
    let (mark, title, body, tone) = match page {
        StatusPage::Verifying => (
            r#"<div class="spinner" aria-hidden="true"></div>"#,
            "正在验证授权…",
            r#"<div class="sub">正在核对配对令牌，请稍候</div>"#.to_string(),
            "verify",
        ),
        StatusPage::Success => (
            r#"<div class="mark ok"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12.5l4.2 4.2L19 7"/></svg></div>"#,
            "连接成功",
            r#"<div class="badge">令牌匹配成功</div><div class="sub">窗口即将自动关闭…</div>"#
                .to_string(),
            "success",
        ),
        StatusPage::Failure(msg) => (
            r#"<div class="mark bad"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round"><path d="M7 7l10 10M17 7L7 17"/></svg></div>"#,
            "连接失败",
            format!(
                r#"<div class="reason">{}</div><div class="sub">请返回核桃胶囊检查后重试</div>"#,
                html_escape(msg)
            ),
            "failure",
        ),
    };
    let logo = logo_data_uri();
    format!(
        r#"<!DOCTYPE html><html lang="zh-CN"><head><meta charset="utf-8"><title>核桃胶囊</title><style>
*{{box-sizing:border-box}}
html,body{{height:100%;margin:0}}
body{{display:flex;align-items:center;justify-content:center;background:#f5f3ee;color:#1f2937;font:14px/1.6 "Microsoft YaHei","Segoe UI",sans-serif}}
.card{{width:min(340px,calc(100vw - 48px));padding:38px 28px 32px;background:#fff;border:1px solid #e7e3da;border-radius:20px;box-shadow:0 12px 32px rgba(31,41,55,.10);text-align:center}}
.brand{{position:relative;width:72px;height:72px;margin:0 auto 22px}}
.logo{{display:block;width:72px;height:72px;border-radius:18px;box-shadow:0 6px 18px rgba(18,70,58,.18)}}
.mark{{position:absolute;right:-7px;bottom:-7px;width:32px;height:32px;border-radius:50%;border:3px solid #fff;display:flex;align-items:center;justify-content:center;box-shadow:0 2px 6px rgba(0,0,0,.12)}}
.mark svg{{width:15px;height:15px}}
.mark.ok{{background:#e7f6ec;color:#1f8a4c}}
.mark.bad{{background:#fdecec;color:#c33a3a}}
.spinner{{position:absolute;right:-5px;bottom:-5px;width:30px;height:30px;border-radius:50%;background:#fff;border:3px solid #e5e7eb;border-top-color:#12463a;box-shadow:0 2px 6px rgba(0,0,0,.12);animation:spin .9s linear infinite}}
@keyframes spin{{to{{transform:rotate(360deg)}}}}
.title{{font-size:21px;font-weight:700;letter-spacing:.5px;color:#111827}}
.badge{{display:inline-block;margin:10px 0 0;padding:5px 14px;border-radius:999px;background:#e7f6ec;color:#1f8a4c;font-size:14px;font-weight:700}}
.reason{{margin:12px 0 0;padding:10px 12px;border-radius:10px;background:#fdf3f3;color:#b42323;font-size:13px;line-height:1.7;word-break:break-word}}
.sub{{margin-top:14px;color:#8a909c;font-size:12.5px;line-height:1.8}}
.foot{{margin-top:26px;color:#b4b8c0;font-size:11.5px;letter-spacing:1px}}
</style></head><body><div class="card {tone}"><div class="brand"><img class="logo" src="{logo}" alt="">{mark}</div><div class="title">{title}</div>{body}<div class="foot">核桃胶囊</div></div></body></html>"#
    )
}

/// 结果页顶部使用的核桃胶囊 logo（内嵌资源，不依赖网络或外部文件）。
fn logo_data_uri() -> String {
    let png = include_bytes!("../assets/setup-logo.png");
    format!("data:image/png;base64,{}", base64_encode(png))
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// 重定向到 NAS 管理页的主文档请求拦截器。
///
/// 登录成功后网关会把窗口导航到 `{target}/`（管理页）。这里通过 CDP Fetch 域
/// 在请求阶段暂停这个主文档请求，并直接用「正在验证授权…」HTML 响应，
/// 管理页根本不会被加载或显示；验证结果出来后再把当前页面替换成成功/失败页。
struct StatusInterceptor {
    stop: Arc<AtomicBool>,
    html: Arc<Mutex<String>>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl StatusInterceptor {
    /// 立即返回，不阻塞 Cookie 轮询；后台线程等登录窗口的页面目标就绪后启用 Fetch 拦截。
    fn start(port: u16, target: &str) -> Option<Self> {
        let normalized = crate::secure_store::normalize_target(target);
        let stop = Arc::new(AtomicBool::new(false));
        let html = Arc::new(Mutex::new(status_page_html(&StatusPage::Verifying)));
        let (stop_t, html_t) = (stop.clone(), html.clone());
        let join = std::thread::spawn(move || {
            run_status_interceptor(port, &normalized, &stop_t, &html_t);
        });
        Some(Self {
            stop,
            html,
            join: Some(join),
        })
    }

    fn set_page(&self, page: &StatusPage) {
        if let Ok(mut h) = self.html.lock() {
            *h = status_page_html(page);
        }
    }
}

impl Drop for StatusInterceptor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// 是否是从登录页重定向到目标 NAS 管理页的地址。
fn is_login_redirect_target(url: &str, normalized_target: &str) -> bool {
    let base = normalized_target.trim_end_matches('/').to_ascii_lowercase();
    if base.is_empty() {
        return false;
    }
    let u = url.to_ascii_lowercase();
    u == base
        || u.starts_with(&format!("{base}/"))
        || u.starts_with(&format!("{base}?"))
        || u.starts_with(&format!("{base}#"))
}

fn run_status_interceptor(port: u16, target: &str, stop: &AtomicBool, html: &Mutex<String>) {
    let mut retry = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let ws_url = match cdp_page_ws(port) {
            Ok(w) => w,
            Err(e) => {
                retry += 1;
                if retry == 1 || retry % 25 == 0 {
                    crate::app::dbg_log(&format!(
                        "fnos status interceptor waiting for page target retry={retry}: {e}"
                    ));
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let (mut ws, _) = match tungstenite::connect(&ws_url) {
            Ok(v) => v,
            Err(e) => {
                retry += 1;
                if retry == 1 || retry % 25 == 0 {
                    crate::app::dbg_log(&format!(
                        "fnos status interceptor connect retry={retry}: {e}"
                    ));
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        if let MaybeTlsStream::Plain(stream) = ws.get_mut() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        }
        let enable = serde_json::json!({
            "id": 1,
            "method": "Fetch.enable",
            "params": { "patterns": [{ "urlPattern": "*", "resourceType": "Document", "requestStage": "Request" }] }
        });
        if ws.send(Message::Text(enable.to_string())).is_err() {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        let mut next_id = 2u64;
        loop {
            if stop.load(Ordering::Relaxed) {
                let _ = ws.close(None);
                break;
            }
            match ws.read() {
                Ok(Message::Text(t)) => {
                    let Ok(v) = serde_json::from_str::<Value>(&t) else {
                        continue;
                    };
                    if v.get("id").and_then(|x| x.as_u64()) == Some(1) {
                        if v.get("error").is_some() {
                            crate::app::dbg_log("fnos status interceptor enable failed");
                            break;
                        }
                        crate::app::dbg_log("fnos status interceptor enabled");
                        continue;
                    }
                    if v.get("method").and_then(|x| x.as_str()) != Some("Fetch.requestPaused") {
                        continue;
                    }
                    let Some(p) = v.get("params") else {
                        continue;
                    };
                    let rid = p.get("requestId").and_then(|x| x.as_str()).unwrap_or("");
                    let url = p
                        .get("request")
                        .and_then(|r| r.get("url"))
                        .and_then(|x| x.as_str())
                        .unwrap_or("");
                    let intercept = is_login_redirect_target(url, target);
                    let msg = if intercept {
                        let page = html.lock().map(|g| g.clone()).unwrap_or_default();
                        serde_json::json!({
                            "id": next_id,
                            "method": "Fetch.fulfillRequest",
                            "params": {
                                "requestId": rid,
                                "responseCode": 200,
                                "responseHeaders": [
                                    { "name": "Content-Type", "value": "text/html; charset=utf-8" },
                                    { "name": "Cache-Control", "value": "no-store" }
                                ],
                                "body": base64_encode(page.as_bytes())
                            }
                        })
                    } else {
                        serde_json::json!({
                            "id": next_id,
                            "method": "Fetch.continueRequest",
                            "params": { "requestId": rid }
                        })
                    };
                    if ws.send(Message::Text(msg.to_string())).is_ok() && intercept {
                        crate::app::dbg_log(
                            "fnos status interceptor served status page for redirect",
                        );
                    }
                    next_id += 1;
                }
                Ok(Message::Ping(p)) => {
                    let _ = ws.send(Message::Pong(p));
                }
                Ok(Message::Close(_)) => break,
                Ok(_) => {}
                Err(tungstenite::Error::Io(ref e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // 页面目标切换或调试通道断开时稍后重连并重新启用拦截
        std::thread::sleep(Duration::from_millis(200));
    }
    crate::app::dbg_log("fnos status interceptor stopped");
}

/// 在登录窗口当前页面直接渲染状态页（保持地址不变，仅替换文档内容）。
fn render_status_page(port: u16, page: &StatusPage) -> bool {
    let html = status_page_html(page);
    let Ok(html_json) = serde_json::to_string(&html) else {
        return false;
    };
    let expression = format!("document.open();document.write({html_json});document.close();");
    for _ in 0..6 {
        if let Ok(ws) = cdp_page_ws(port) {
            let params = serde_json::json!({ "expression": expression });
            if cdp_command_timeout(
                &ws,
                "Runtime.evaluate",
                Some(params),
                Duration::from_millis(1500),
            )
            .is_ok()
            {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

fn cdp_port_open(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
}

fn close_edge(child: &mut Child, port: u16) {
    if let Ok(version) = cdp_get_json(port, "/json/version") {
        if let Some(ws) = version.get("webSocketDebuggerUrl").and_then(|v| v.as_str()) {
            let _ = cdp_command_timeout(ws, "Browser.close", None, Duration::from_millis(900));
        }
    }
    // 以本机调试端口实际关闭作为「登录窗口已关闭」的判据：Edge 可能由启动器
    // 转交浏览器进程，Child 提前退出并不代表窗口已经消失。
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && cdp_port_open(port) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let port_closed = !cdp_port_open(port);
    // 调试端口关闭后再确保启动的子进程退出，避免残留进程
    let child_deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < child_deadline && !matches!(child.try_wait(), Ok(Some(_))) {
        std::thread::sleep(Duration::from_millis(100));
    }
    let child_gone = matches!(child.try_wait(), Ok(Some(_)));
    let _ = child.kill();
    let _ = child.wait();
    crate::app::dbg_log(&format!(
        "fnos login window close port_closed={port_closed} child_gone={child_gone}"
    ));
}

// ---------------- 本机 CDP（仅访问 127.0.0.1 随机端口） ----------------

fn cdp_get_json(port: u16, path: &str) -> Result<Value, String> {
    let body = local_http_get(port, path)?;
    serde_json::from_slice(&body).map_err(|e| format!("CDP 响应解析失败：{e}"))
}

fn local_http_get(port: u16, path: &str) -> Result<Vec<u8>, String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(700))
        .map_err(|e| format!("连接本机登录窗口失败：{e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("请求本机登录窗口失败：{e}"))?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > 2 * 1024 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let sep = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "本机登录窗口响应不完整".to_string())?;
    let head = String::from_utf8_lossy(&buf[..sep]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or("");
    if !status_line.contains(" 200 ") {
        return Err(format!("本机登录窗口返回异常：{}", status_line.trim()));
    }
    let mut content_len: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "content-length" {
                content_len = v.parse::<usize>().ok();
            } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let raw = &buf[sep + 4..];
    if chunked {
        return Ok(decode_chunked(raw));
    }
    if let Some(n) = content_len {
        let take = n.min(raw.len());
        return Ok(raw[..take].to_vec());
    }
    Ok(raw.to_vec())
}

fn decode_chunked(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_text = String::from_utf8_lossy(&data[..pos]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16).unwrap_or(0);
        data = &data[pos + 2..];
        if size == 0 || data.len() < size + 2 {
            break;
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
    out
}

fn cdp_page_ws(port: u16) -> Result<String, String> {
    let list = cdp_get_json(port, "/json/list")?;
    let arr = list
        .as_array()
        .ok_or_else(|| "CDP 目标列表格式异常".to_string())?;
    let mut fallback: Option<String> = None;
    for t in arr {
        let Some(ws) = t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()) else {
            continue;
        };
        if t.get("type").and_then(|v| v.as_str()) == Some("page") {
            let url = t.get("url").and_then(|v| v.as_str()).unwrap_or("");
            if url.starts_with("http") {
                return Ok(ws.to_string());
            }
        }
        if fallback.is_none() {
            fallback = Some(ws.to_string());
        }
    }
    fallback.ok_or_else(|| "未找到登录页面".to_string())
}

/// 登录窗口当前页面地址（CDP `/json/list` 的 page 目标）；取不到返回 None。
fn cdp_page_url(port: u16) -> Option<String> {
    let list = cdp_get_json(port, "/json/list").ok()?;
    for t in list.as_array()? {
        if t.get("type").and_then(|v| v.as_str()) != Some("page") {
            continue;
        }
        let url = t.get("url").and_then(|v| v.as_str()).unwrap_or("");
        if url.starts_with("http") {
            return Some(url.to_string());
        }
    }
    None
}

/// 是否仍停在飞牛登录页（登录窗口入口固定为 `/login?redirect_uri=...`）。
fn is_login_page_url(url: &str) -> bool {
    url.to_ascii_lowercase().contains("/login")
}

/// 在飞牛登录页自动勾选「保持登录」（只勾选，不取消用户已勾选的）。
/// 勾选后飞牛会下发长期会话凭据，避免关机重开后短期会话过期导致自动连接失败。
fn cdp_ensure_keep_login(port: u16) -> Result<bool, String> {
    let ws_url = cdp_page_ws(port)?;
    let expression = r##"
(function () {
  var keys = ['保持登录', '保持登入', '记住', '自动登录', 'keep me logged in', 'keep logged in', 'remember me', 'stay signed in'];
  var boxes = Array.prototype.slice.call(document.querySelectorAll('input[type="checkbox"]'));
  for (var i = 0; i < boxes.length; i++) {
    var b = boxes[i];
    if (b.disabled) continue;
    var text = '';
    var p = b;
    for (var j = 0; j < 4 && p; j++, p = p.parentElement) {
      var t = (p.innerText || p.textContent || '').trim();
      if (t) { text = t.toLowerCase(); break; }
    }
    var matched = keys.some(function (k) { return text.indexOf(k.toLowerCase()) >= 0; });
    if (!matched) continue;
    if (b.checked) return 'checked';
    b.click();
    return 'clicked';
  }
  return '';
})()
"##;
    let params = serde_json::json!({
        "expression": expression,
        "returnByValue": true,
        "awaitPromise": false
    });
    let res = cdp_command_timeout(
        &ws_url,
        "Runtime.evaluate",
        Some(params),
        Duration::from_millis(1200),
    )?;
    let value = res
        .get("result")
        .and_then(|v| v.get("result"))
        .and_then(|v| v.get("value"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    Ok(!value.is_empty())
}

fn cdp_get_cookies(port: u16) -> Result<Vec<Value>, String> {
    let ws_url = cdp_page_ws(port)?;
    let res = cdp_command_timeout(
        &ws_url,
        "Network.getAllCookies",
        None,
        Duration::from_millis(2500),
    )?;
    Ok(res
        .get("cookies")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default())
}

fn cdp_command_timeout(
    ws_url: &str,
    method: &str,
    params: Option<Value>,
    timeout: Duration,
) -> Result<Value, String> {
    let (mut ws, _resp) =
        tungstenite::connect(ws_url).map_err(|e| format!("连接登录窗口调试通道失败：{e}"))?;
    if let MaybeTlsStream::Plain(stream) = ws.get_mut() {
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(1200)));
    }
    let req = match params {
        Some(p) => serde_json::json!({"id": 1, "method": method, "params": p}),
        None => serde_json::json!({"id": 1, "method": method}),
    };
    ws.send(Message::Text(req.to_string()))
        .map_err(|e| format!("发送登录窗口调试请求失败：{e}"))?;
    let deadline = Instant::now() + timeout + Duration::from_millis(500);
    loop {
        if Instant::now() > deadline {
            return Err("登录窗口调试请求超时".to_string());
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                let v: Value = match serde_json::from_str(&t) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                if v.get("id").and_then(|x| x.as_u64()) == Some(1) {
                    if let Some(err) = v.get("error") {
                        let msg = err
                            .get("message")
                            .and_then(|x| x.as_str())
                            .unwrap_or("unknown error");
                        return Err(format!("登录窗口调试返回错误：{msg}"));
                    }
                    return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                }
            }
            Ok(Message::Close(_)) => return Err("登录窗口调试通道已关闭".to_string()),
            Ok(_) => {}
            Err(e) => return Err(format!("读取登录窗口调试响应失败：{e}")),
        }
    }
}

// ---------------- Cookie 候选解析与匹配 ----------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct CookieCandidate {
    name: String,
    value: String,
}

fn cookie_applies(cookie_domain: &str, host: &str) -> bool {
    let d = cookie_domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let h = host.trim().to_ascii_lowercase();
    if d.is_empty() || h.is_empty() {
        return false;
    }
    h == d || h.ends_with(&format!(".{d}"))
}

fn cookie_jar_header(candidates: &[CookieCandidate]) -> String {
    candidates
        .iter()
        .map(|c| format!("{}={}", c.name, c.value))
        .collect::<Vec<_>>()
        .join("; ")
}

fn cookie_names_label(candidates: &[CookieCandidate]) -> String {
    candidates
        .iter()
        .map(|c| c.name.as_str())
        .collect::<Vec<_>>()
        .join("+")
}

fn parse_cookie_candidates(cookies: &[Value], host: &str) -> Vec<CookieCandidate> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let mut out = Vec::new();
    for c in cookies {
        let name = c.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let value = c.get("value").and_then(|v| v.as_str()).unwrap_or("");
        let domain = c.get("domain").and_then(|v| v.as_str()).unwrap_or("");
        if name.is_empty() || value.is_empty() || !cookie_applies(domain, host) {
            continue;
        }
        // 跳过已过期 Cookie；会话 Cookie（expires <= 0）保留
        if let Some(exp) = c.get("expires").and_then(|v| v.as_f64()) {
            if exp > 0.0 && exp < now {
                continue;
            }
        }
        if !name
            .chars()
            .all(|ch| ch.is_ascii_graphic() && ch != ';' && ch != '=')
        {
            continue;
        }
        if value
            .chars()
            .any(|ch| ch.is_control() || ch == ';' || !ch.is_ascii())
        {
            continue;
        }
        out.push(CookieCandidate {
            name: name.to_string(),
            value: value.to_string(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cookie_jar_keeps_short_and_long_session_together() {
        let candidates = vec![
            CookieCandidate {
                name: "language".into(),
                value: "zh-CN".into(),
            },
            CookieCandidate {
                name: "ost".into(),
                value: "short-session".into(),
            },
            CookieCandidate {
                name: "osrt".into(),
                value: "long-session".into(),
            },
        ];
        assert_eq!(
            cookie_jar_header(&candidates),
            "language=zh-CN; ost=short-session; osrt=long-session"
        );
        assert_eq!(cookie_names_label(&candidates), "language+ost+osrt");
    }

    #[test]
    fn parse_cookie_candidates_keeps_long_session_cookie() {
        let cookies = vec![
            serde_json::json!({"name":"ost","value":"short","domain":".demo.5ddd.com","expires":-1.0}),
            serde_json::json!({"name":"osrt","value":"long","domain":".demo.5ddd.com","expires":1900000000.0}),
        ];
        let out = parse_cookie_candidates(&cookies, "demo.5ddd.com");
        let names: Vec<&str> = out.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["ost", "osrt"]);
        assert_eq!(cookie_jar_header(&out), "ost=short; osrt=long");
    }

    #[test]
    fn builds_login_url_with_official_login_path() {
        let url = login_url_for("https://demo.5ddd.com/app/hetaocapsule/").unwrap();
        assert_eq!(
            url,
            "https://demo.5ddd.com/login?redirect_uri=https%3A%2F%2Fdemo.5ddd.com%2Fapp%2Fhetaocapsule%2F"
        );
    }

    #[test]
    fn cookie_domain_matching_accepts_parent_domains_only() {
        assert!(cookie_applies(".demo.5ddd.com", "demo.5ddd.com"));
        assert!(cookie_applies("demo.5ddd.com", "demo.5ddd.com"));
        assert!(cookie_applies(".5ddd.com", "demo.5ddd.com"));
        assert!(!cookie_applies(".evil.com", "demo.5ddd.com"));
        assert!(!cookie_applies(".5ddd.com.evil.com", "demo.5ddd.com"));
        assert!(!cookie_applies("", "demo.5ddd.com"));
    }

    #[test]
    fn filters_cookie_candidates_without_presupposing_names() {
        let cookies = vec![
            serde_json::json!({"name":"ost","value":"abc123","domain":".demo.5ddd.com","expires":-1.0}),
            serde_json::json!({"name":"other","value":"xyz","domain":".demo.5ddd.com","expires":-1.0}),
            serde_json::json!({"name":"foreign","value":"nope","domain":".example.com","expires":-1.0}),
            serde_json::json!({"name":"empty","value":"","domain":".demo.5ddd.com","expires":-1.0}),
            serde_json::json!({"name":"expired","value":"old","domain":".demo.5ddd.com","expires":1.0}),
            serde_json::json!({"name":"bad","value":"a;b","domain":".demo.5ddd.com","expires":-1.0}),
        ];
        let out = parse_cookie_candidates(&cookies, "demo.5ddd.com");
        let names: Vec<&str> = out.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["ost", "other"]);
    }

    #[test]
    fn chunked_body_decoding() {
        let data = b"4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(data), b"Wikipedia");
    }

    #[test]
    fn login_url_rejects_non_gateway_input() {
        assert!(login_url_for("http://192.168.1.2:18765").is_err());
    }

    #[test]
    fn force_remove_dir_removes_readonly_profile_files() {
        let dir =
            std::env::temp_dir().join(format!("hetao_login_profile_test_{}", std::process::id()));
        let sub = dir.join("Default");
        std::fs::create_dir_all(&sub).unwrap();
        let file = sub.join("Cookies");
        std::fs::write(&file, b"dummy").unwrap();
        let mut perm = std::fs::metadata(&file).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&file, perm).unwrap();
        assert!(force_remove_dir(&dir).is_ok());
        assert!(!dir.exists());
    }

    #[test]
    fn login_page_url_detection_requires_leaving_login_page() {
        assert!(is_login_page_url(
            "https://demo.5ddd.com/login?redirect_uri=https%3A%2F%2Fdemo.5ddd.com%2Fapp%2Fhetaocapsule%2F"
        ));
        assert!(is_login_page_url("https://cy.mzl.cc:11689/Login?x=1"));
        assert!(!is_login_page_url(
            "https://demo.5ddd.com/app/hetaocapsule/"
        ));
        assert!(!is_login_page_url("https://cy.mzl.cc:11689/"));
    }

    #[test]
    fn deny_guard_requires_stable_cookie_set_after_grace() {
        let t0 = Instant::now();
        let mut g = VerifyDeniedGuard::new(Duration::from_secs(8));
        // 还没拿到 Cookie（用户尚未登录完）不判失败
        assert!(!g.expired(None, false, false, t0));
        // 首次拿到 Cookie 但 /health 拒绝：开始计时，宽限期内不失败
        assert!(!g.expired(Some("ost=abc"), true, false, t0));
        assert!(!g.expired(Some("ost=abc"), false, false, t0 + Duration::from_secs(5)));
        // 超过宽限期：判定为令牌不匹配
        assert!(g.expired(Some("ost=abc"), false, false, t0 + Duration::from_secs(9)));
        // Cookie 变化（例如用户重新登录）会重新计时
        assert!(!g.expired(Some("ost=def"), true, false, t0 + Duration::from_secs(9)));
        assert!(!g.expired(Some("ost=def"), false, false, t0 + Duration::from_secs(12)));
        assert!(g.expired(Some("ost=def"), false, false, t0 + Duration::from_secs(18)));
    }

    #[test]
    fn status_pages_only_show_success_after_real_verification() {
        let ok = status_page_html(&StatusPage::Success);
        assert!(ok.contains("连接成功"));
        assert!(ok.contains("令牌匹配成功"));
        assert!(!ok.contains("授权成功"));
        assert!(!ok.contains("核桃胶囊已获得访问 NAS 的授权"));
        assert!(ok.contains("data:image/png;base64,"));
        let fail = status_page_html(&StatusPage::Failure(
            "配对令牌错误或与当前 NAS 不匹配".to_string(),
        ));
        assert!(fail.contains("连接失败"));
        assert!(fail.contains("配对令牌错误或与当前 NAS 不匹配"));
        assert!(!fail.contains("连接成功"));
        assert!(!fail.contains("令牌匹配成功"));
        let verify = status_page_html(&StatusPage::Verifying);
        assert!(verify.contains("正在验证授权"));
        assert!(verify.contains("正在核对配对令牌"));
        assert!(!verify.contains("NAS 账号"));
        assert!(!verify.contains("连接成功"));
        // 失败原因必须转义，避免被拼进 HTML
        let escaped = status_page_html(&StatusPage::Failure("<b>x</b>".to_string()));
        assert!(escaped.contains("&lt;b&gt;x&lt;/b&gt;"));
        assert!(!escaped.contains("<b>x</b>"));
    }

    #[test]
    fn base64_encode_matches_standard_padding() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"a"), "YQ==");
        assert_eq!(base64_encode(b"ab"), "YWI=");
        assert_eq!(base64_encode(b"abc"), "YWJj");
        assert_eq!(base64_encode(&[0, 255, 16, 32]), "AP8QIA==");
    }

    #[test]
    fn login_redirect_target_intercepts_only_target_page() {
        let target = "https://demo.5ddd.com/app/hetaocapsule";
        assert!(is_login_redirect_target(
            "https://demo.5ddd.com/app/hetaocapsule/",
            target
        ));
        assert!(is_login_redirect_target(target, target));
        assert!(is_login_redirect_target(
            "https://demo.5ddd.com/app/hetaocapsule/?x=1",
            target
        ));
        assert!(!is_login_redirect_target(
            "https://demo.5ddd.com/login?redirect_uri=https%3A%2F%2Fdemo.5ddd.com%2Fapp%2Fhetaocapsule%2F",
            target
        ));
        assert!(!is_login_redirect_target(
            "https://demo.5ddd.com/app/hetaocapsule-other/",
            target
        ));
        assert!(!is_login_redirect_target(
            "https://other.example/app/hetaocapsule/",
            target
        ));
    }

    #[test]
    fn deny_guard_ignores_errored_verify_and_resets_when_cookies_gone() {
        let t0 = Instant::now();
        let mut g = VerifyDeniedGuard::new(Duration::from_secs(8));
        // 只有网络错误时不判失败（不能把抖动误报成令牌错误）
        assert!(!g.expired(Some("ost=abc"), false, true, t0));
        assert!(!g.expired(Some("ost=abc"), false, false, t0 + Duration::from_secs(30)));
        // 随后明确被拒绝才重新开始计时
        assert!(!g.expired(Some("ost=abc"), true, false, t0 + Duration::from_secs(31)));
        assert!(g.expired(Some("ost=abc"), false, false, t0 + Duration::from_secs(40)));
        // Cookie 被清空（登出）则复位，后续新一轮拒绝重新计时
        assert!(!g.expired(None, false, false, t0 + Duration::from_secs(41)));
        assert!(!g.expired(Some("ost=abc"), true, false, t0 + Duration::from_secs(42)));
        assert!(!g.expired(Some("ost=abc"), false, false, t0 + Duration::from_secs(45)));
        assert!(g.expired(Some("ost=abc"), false, false, t0 + Duration::from_secs(51)));
    }
}
