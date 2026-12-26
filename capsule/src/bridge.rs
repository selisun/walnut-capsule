//! 外网网关「浏览器确权」桥接。
//!
//! 飞牛 1.2.0503+ 的网关登录态放在 HttpOnly Cookie 里，页面脚本和桌面端都读不到令牌。
//! 这里在 127.0.0.1 上起一个临时 HTTP 服务（随机端口 + 一次性密钥），打开系统默认浏览器
//! 访问飞牛官方登录页；登录成功后跳回本应用管理页（地址栏 hash 带端口与密钥），
//! 管理页 JS 用浏览器自己的会话同源连接 WS，把数据帧和 HTTP 请求经本机桥转发给桌面端。
//! 桌面端全程不接触飞牛账号密码。

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::core::PCWSTR;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::gateway::{origin_header, parse_url};
use crate::sha256::Sha256;

const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(5);
const HTTP_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 512 * 1024;
const MAX_INCOMING: usize = 512;
const POLL_WAIT_MAX_SECS: u64 = 25;
const HTTP_WAIT: Duration = Duration::from_secs(10);
/// 页面最后一次轮询距今超过这个时长，视为标签已关闭/失联。
const PAGE_STALE: Duration = Duration::from_secs(10);
/// WS 上超过这个时长没有任何来自页面的数据帧，视为页面已关闭/失联。
/// NAS 每秒推送一次指标，15 秒足以覆盖网络抖动。
const INCOMING_STALE: Duration = Duration::from_secs(15);
/// 页面超过这个时长既未轮询也未推送，视为已关闭（用于重新拉起确权页）。
const PAGE_ABANDONED: Duration = Duration::from_secs(30);
/// 本次授权会话交付凭据的有效期：超时后桥接不再接受新的浏览器回调凭据。
const CRED_WINDOW: Duration = Duration::from_secs(15 * 60);

#[link(name = "advapi32")]
extern "system" {
    fn SystemFunction036(pbBuffer: *mut u8, uRandomBufferLength: u32) -> u8;
}

#[derive(Debug, Clone)]
pub struct HttpResult {
    pub status: u16,
    pub text: String,
}

struct Inner {
    ws_open: bool,
    /// 页面是否曾经成功建立过 WS（用于区分「尚未确权」与「确权后页面被关闭」）。
    ever_opened: bool,
    /// 页面已明确上报 WS 关闭（关闭标签页时 sendBeacon 也会上报）。
    page_closed: bool,
    /// 最近一次从页面收到 WS 数据帧的时间（或 WS 刚打开的时间）。
    last_incoming_at: Option<Instant>,
    page_seen_at: Option<Instant>,
    ws_error: Option<String>,
    cmds: VecDeque<String>,
    incoming: VecDeque<String>,
    next_id: u64,
    waiters: HashMap<u64, mpsc::SyncSender<HttpResult>>,
    /// 管理页从浏览器会话中提取的可复用飞牛凭据：(fnos token, Cookie)。
    cred: Option<(String, String)>,
    /// 本次授权凭据已被桌面端取走，之后不再接受新的浏览器回调凭据。
    cred_consumed: bool,
    created_at: Instant,
    closed: bool,
}

pub struct Bridge {
    port: u16,
    secret: String,
    origin: String,
    base_url: String,
    base_path: String,
    login_url: String,
    inner: Mutex<Inner>,
    cond: Condvar,
}

fn random_secret() -> String {
    let mut bytes = [0u8; 16];
    let ok = unsafe { SystemFunction036(bytes.as_mut_ptr(), bytes.len() as u32) } != 0;
    if ok {
        return bytes.iter().map(|b| format!("{:02x}", b)).collect();
    }
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut s = Sha256::new();
    s.update(&std::process::id().to_le_bytes());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    s.update(&now.as_nanos().to_le_bytes());
    s.update(&COUNTER.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    let local = 0u8;
    s.update(&(&local as *const u8 as usize).to_le_bytes());
    s.finish_hex()[..32].to_string()
}

/// 对 redirect_uri 值做百分号编码（仅保留 RFC 3986 unreserved 字符）。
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

/// 组装飞牛官方登录页地址：登录完成后前端会回跳到 redirect_uri。
fn build_login_url(
    base_url: &str,
    port: u16,
    secret: &str,
) -> Result<(String, String, String), String> {
    let u = parse_url(base_url)?;
    let origin = origin_header(&u);
    let back = format!("{}/#hc={}.{}", u.base_path, port, secret);
    let login = format!("{}/login?redirect_uri={}", origin, percent_encode(&back));
    Ok((login, origin, u.base_path))
}

impl Bridge {
    fn start(base_url: &str) -> Result<Arc<Self>, String> {
        let normalized = base_url.trim().trim_end_matches('/').to_string();
        parse_url(&normalized)?;
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| format!("本机端口绑定失败：{e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("读取本机端口失败：{e}"))?
            .port();
        let _ = listener.set_nonblocking(true);
        let secret = random_secret();
        let (login_url, origin, base_path) = build_login_url(&normalized, port, &secret)?;
        let bridge = Arc::new(Bridge {
            port,
            secret,
            origin,
            base_url: normalized,
            base_path,
            login_url,
            inner: Mutex::new(Inner {
                ws_open: false,
                ever_opened: false,
                page_closed: false,
                last_incoming_at: None,
                page_seen_at: None,
                ws_error: None,
                cmds: VecDeque::new(),
                incoming: VecDeque::new(),
                next_id: 1,
                waiters: HashMap::new(),
                cred: None,
                cred_consumed: false,
                created_at: Instant::now(),
                closed: false,
            }),
            cond: Condvar::new(),
        });
        let weak = Arc::downgrade(&bridge);
        std::thread::spawn(move || accept_loop(listener, weak));
        Ok(bridge)
    }

    pub fn login_url(&self) -> &str {
        &self.login_url
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn matches(&self, target: &str) -> bool {
        self.base_url == target.trim().trim_end_matches('/')
    }

    fn is_closed(&self) -> bool {
        self.inner.lock().map(|g| g.closed).unwrap_or(true)
    }

    fn incoming_recent_locked(g: &Inner) -> bool {
        g.last_incoming_at
            .map(|t| t.elapsed() < INCOMING_STALE)
            .unwrap_or(false)
    }

    pub fn is_ws_open(&self) -> bool {
        self.inner
            .lock()
            .map(|g| g.ws_open && !g.closed && Self::incoming_recent_locked(&g))
            .unwrap_or(false)
    }

    /// 页面曾经连上过，但已关闭或长时间既无数据帧也无轮询：确权页已被关闭/失联。
    pub fn page_abandoned(&self) -> bool {
        self.inner
            .lock()
            .map(|g| {
                if g.closed {
                    return false;
                }
                if !g.ever_opened {
                    // 尚未完成授权：用户关闭登录页后，轮询会在 30 秒内停止；
                    // 浏览器甚至没打开页面时，60 秒后也视为放弃。
                    return match g.page_seen_at {
                        Some(t) => t.elapsed() > PAGE_ABANDONED,
                        None => g.created_at.elapsed() > Duration::from_secs(60),
                    };
                }
                if g.page_closed || !Self::incoming_recent_locked(&g) {
                    return g.page_closed
                        || g.page_seen_at
                            .map(|t| t.elapsed() > PAGE_ABANDONED)
                            .unwrap_or(true);
                }
                false
            })
            .unwrap_or(false)
    }

    /// 取出管理页交付的飞牛会话凭据（仅取一次）。
    pub fn take_credential(&self) -> Option<(String, String)> {
        let mut g = self.inner.lock().ok()?;
        let cred = g.cred.take()?;
        g.cred_consumed = true;
        Some(cred)
    }

    pub fn error(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|g| if g.closed { None } else { g.ws_error.clone() })
    }

    /// 桌面端 → 管理页 WS 文本帧。
    pub fn enqueue_ws(&self, text: &str) -> Result<(), String> {
        let mut g = self.inner.lock().map_err(|_| "桥接状态异常".to_string())?;
        if g.closed {
            return Err("桥接已关闭".to_string());
        }
        if !g.ws_open {
            return Err("管理页尚未连接".to_string());
        }
        let cmd = serde_json::json!({"t": "ws", "text": text}).to_string();
        g.cmds.push_back(cmd);
        self.cond.notify_all();
        Ok(())
    }

    /// 桌面端 → 管理页同源 HTTP 请求（如 `/screen/config`），等页面把结果送回来。
    pub fn post_json_token(
        &self,
        endpoint: &str,
        token: &str,
        body: &str,
    ) -> Result<HttpResult, String> {
        let path = format!("{}{}", self.base_path, endpoint);
        let token = token.trim().to_string();
        let (id, rx) = {
            let mut g = self.inner.lock().map_err(|_| "桥接状态异常".to_string())?;
            if g.closed {
                return Err("桥接已关闭".to_string());
            }
            if !self.page_recent_locked(&g) {
                return Err("外网连接需要浏览器中的核桃胶囊页面保持打开".to_string());
            }
            let id = g.next_id;
            g.next_id += 1;
            let (tx, rx) = mpsc::sync_channel(1);
            g.waiters.insert(id, tx);
            let cmd = serde_json::json!({
                "t": "http",
                "id": id,
                "method": "POST",
                "path": path,
                "token": token,
                "ct": "application/json",
                "body": body,
            })
            .to_string();
            g.cmds.push_back(cmd);
            self.cond.notify_all();
            (id, rx)
        };
        match rx.recv_timeout(HTTP_WAIT) {
            Ok(res) => Ok(res),
            Err(_) => {
                if let Ok(mut g) = self.inner.lock() {
                    g.waiters.remove(&id);
                }
                Err("页面未响应请求，请确认浏览器中的核桃胶囊页面仍处于打开状态".to_string())
            }
        }
    }

    fn page_recent_locked(&self, g: &Inner) -> bool {
        g.page_seen_at
            .map(|t| t.elapsed() < PAGE_STALE)
            .unwrap_or(false)
    }

    pub fn pop_incoming(&self) -> Option<String> {
        self.inner.lock().ok()?.incoming.pop_front()
    }

    fn close(&self) {
        if let Ok(mut g) = self.inner.lock() {
            g.closed = true;
            g.ws_open = false;
            g.cmds.clear();
            g.waiters.clear();
        }
        self.cond.notify_all();
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.close();
    }
}

static ACTIVE: OnceLock<Mutex<Option<Arc<Bridge>>>> = OnceLock::new();

fn active_slot() -> &'static Mutex<Option<Arc<Bridge>>> {
    ACTIVE.get_or_init(|| Mutex::new(None))
}

/// 取当前网关地址对应的桥接会话；没有或地址变了则新建（旧会话自动关闭）。
/// 返回 `created` 表示本次是新建，调用方据此决定是否打开浏览器。
pub fn ensure(base_url: &str) -> Result<(Arc<Bridge>, bool), String> {
    let mut slot = active_slot()
        .lock()
        .map_err(|_| "桥接状态异常".to_string())?;
    if let Some(b) = slot.as_ref() {
        if b.matches(base_url) && !b.is_closed() {
            return Ok((b.clone(), false));
        }
    }
    if let Some(old) = slot.take() {
        old.close();
    }
    let b = Bridge::start(base_url)?;
    *slot = Some(b.clone());
    Ok((b, true))
}

/// 新建一次桥接会话（旧会话作废）：用于「测试连接」/重新授权时强制拉起新页面。
pub fn restart(base_url: &str) -> Result<Arc<Bridge>, String> {
    let mut slot = active_slot()
        .lock()
        .map_err(|_| "桥接状态异常".to_string())?;
    if let Some(old) = slot.take() {
        old.close();
    }
    let b = Bridge::start(base_url)?;
    *slot = Some(b.clone());
    Ok(b)
}

pub fn active_for(target: &str) -> Option<Arc<Bridge>> {
    let slot = active_slot().lock().ok()?;
    let b = slot.as_ref()?;
    if b.matches(target) && !b.is_closed() {
        Some(b.clone())
    } else {
        None
    }
}

/// 用系统默认浏览器打开飞牛官方登录页。
pub fn open_login(b: &Bridge) -> Result<(), String> {
    let url: Vec<u16> = b
        .login_url()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let launched = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(wide("open").as_ptr()),
            PCWSTR(url.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (launched.0 as isize) <= 32 {
        return Err("无法打开浏览器，请手动访问飞牛 NAS 登录页".to_string());
    }
    Ok(())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 确保桥接存在；仅当新建时自动打开浏览器。
pub fn ensure_and_open(base_url: &str) -> Result<Arc<Bridge>, String> {
    let (b, created) = ensure(base_url)?;
    if created {
        open_login(&b)?;
    }
    Ok(b)
}

/// 经桥接下发 `/screen/config`。
pub fn screen_config(base_url: &str, token: &str, body: &str) -> Result<(), String> {
    let b = active_for(base_url).ok_or_else(|| {
        "外网连接需要先完成浏览器飞牛登录确权，请在电脑客户端点「测试连接」".to_string()
    })?;
    let res = b.post_json_token("/screen/config", token, body)?;
    if res.status == 200 {
        Ok(())
    } else if res.text.trim().is_empty() {
        Err(format!("NAS 返回：HTTP {}", res.status))
    } else {
        Err(format!("NAS 返回：{}", res.text.trim()))
    }
}

// ---------------- 本机 HTTP 服务 ----------------

fn accept_loop(listener: TcpListener, weak: std::sync::Weak<Bridge>) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let Some(b) = weak.upgrade() else { break };
                std::thread::spawn(move || {
                    let _ = handle_conn(stream, &b);
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                // 会话关闭后仍保留端口直到 Arc 全部释放：旧标签页能收到 410 并收起横幅。
                if weak.upgrade().is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    origin: Option<String>,
    body: Vec<u8>,
}

fn parse_query(q: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for part in q.split('&') {
        if part.is_empty() {
            continue;
        }
        let (k, v) = part.split_once('=').unwrap_or((part, ""));
        out.insert(k.to_string(), v.to_string());
    }
    out
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let head_end;
    loop {
        if let Some(pos) = find_header_end(&buf) {
            head_end = pos;
            break;
        }
        if buf.len() > MAX_HEADER_BYTES {
            return None;
        }
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let target = first.next()?.to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), parse_query(q)),
        None => (target, HashMap::new()),
    };
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_len = headers
        .get("content-length")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0);
    if content_len > MAX_BODY_BYTES {
        return None;
    }
    let body_start = head_end + 4;
    let mut body = buf[body_start..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Some(Request {
        method,
        path,
        query,
        origin: headers.get("origin").cloned(),
        body,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    origin: &str,
    content_type: &str,
    body: &str,
    extra_headers: &str,
) {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        410 => "Gone",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: {origin}\r\nVary: Origin\r\nCache-Control: no-store\r\nConnection: close\r\n{extra_headers}\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

fn handle_conn(mut stream: TcpStream, bridge: &Bridge) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(HTTP_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_WRITE_TIMEOUT));
    let Some(req) = read_request(&mut stream) else {
        write_response(
            &mut stream,
            400,
            &bridge.origin,
            "text/plain",
            "bad request",
            "",
        );
        return Ok(());
    };
    // 浏览器带 Origin 时必须与网关同源，防止其他网页跨站调用本机桥。
    if let Some(o) = req.origin.as_deref() {
        if o != bridge.origin {
            write_response(
                &mut stream,
                403,
                &bridge.origin,
                "text/plain",
                "forbidden origin",
                "",
            );
            return Ok(());
        }
    }
    if req.method == "OPTIONS" {
        write_response(
            &mut stream,
            204,
            &bridge.origin,
            "text/plain",
            "",
            "Access-Control-Allow-Methods: GET, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nAccess-Control-Allow-Private-Network: true\r\nAccess-Control-Max-Age: 600\r\n",
        );
        return Ok(());
    }
    let key_ok = req
        .query
        .get("k")
        .map(|k| k == &bridge.secret)
        .unwrap_or(false);
    if !key_ok {
        write_response(
            &mut stream,
            403,
            &bridge.origin,
            "text/plain",
            "bad key",
            "",
        );
        return Ok(());
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/bridge/ping") => {
            mark_page_seen(bridge);
            write_response(
                &mut stream,
                200,
                &bridge.origin,
                "application/json",
                r#"{"ok":true}"#,
                "",
            );
        }
        ("GET", "/bridge/poll") => {
            let wait = req
                .query
                .get("wait")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(20)
                .min(POLL_WAIT_MAX_SECS);
            let deadline = Instant::now() + Duration::from_secs(wait);
            let mut g = match bridge.inner.lock() {
                Ok(g) => g,
                Err(_) => {
                    write_response(&mut stream, 500, &bridge.origin, "text/plain", "err", "");
                    return Ok(());
                }
            };
            g.page_seen_at = Some(Instant::now());
            loop {
                if g.closed {
                    write_response(&mut stream, 410, &bridge.origin, "text/plain", "closed", "");
                    return Ok(());
                }
                if !g.cmds.is_empty() {
                    let items: Vec<serde_json::Value> = g
                        .cmds
                        .drain(..)
                        .filter_map(|s| serde_json::from_str(&s).ok())
                        .collect();
                    let body = serde_json::json!({"cmds": items}).to_string();
                    drop(g);
                    write_response(
                        &mut stream,
                        200,
                        &bridge.origin,
                        "application/json",
                        &body,
                        "",
                    );
                    return Ok(());
                }
                let now = Instant::now();
                if now >= deadline {
                    drop(g);
                    write_response(
                        &mut stream,
                        200,
                        &bridge.origin,
                        "application/json",
                        r#"{"cmds":[]}"#,
                        "",
                    );
                    return Ok(());
                }
                let (ng, _) = match bridge.cond.wait_timeout(g, deadline - now) {
                    Ok(v) => v,
                    Err(_) => {
                        write_response(&mut stream, 500, &bridge.origin, "text/plain", "err", "");
                        return Ok(());
                    }
                };
                g = ng;
            }
        }
        ("POST", "/bridge/push") => {
            mark_page_seen(bridge);
            let text = String::from_utf8_lossy(&req.body).into_owned();
            if !text.is_empty() {
                if let Ok(mut g) = bridge.inner.lock() {
                    g.last_incoming_at = Some(Instant::now());
                    while g.incoming.len() >= MAX_INCOMING {
                        g.incoming.pop_front();
                    }
                    g.incoming.push_back(text);
                }
            }
            write_response(&mut stream, 200, &bridge.origin, "text/plain", "ok", "");
        }
        ("POST", "/bridge/state") => {
            mark_page_seen(bridge);
            let v: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null);
            let state = v.get("state").and_then(|x| x.as_str()).unwrap_or("");
            let msg = v
                .get("msg")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            if state == "diag" {
                let diag: String = v
                    .get("diag")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .chars()
                    .filter(|c| {
                        c.is_ascii_alphanumeric()
                            || matches!(c, ',' | '=' | '_' | '-' | ':' | '.' | ';')
                    })
                    .take(260)
                    .collect();
                crate::app::dbg_log(&format!("bridge diag {diag}"));
                bridge.cond.notify_all();
                write_response(&mut stream, 200, &bridge.origin, "text/plain", "ok", "");
                return Ok(());
            }
            if let Ok(mut g) = bridge.inner.lock() {
                match state {
                    "open" => {
                        g.ws_open = true;
                        g.ever_opened = true;
                        g.page_closed = false;
                        g.ws_error = None;
                        g.last_incoming_at = Some(Instant::now());
                    }
                    "closed" => {
                        g.ws_open = false;
                        g.page_closed = g.ever_opened;
                        g.last_incoming_at = None;
                    }
                    "error" => {
                        g.ws_open = false;
                        g.last_incoming_at = None;
                        g.ws_error = Some(if msg.is_empty() {
                            "浏览器端连接失败".to_string()
                        } else {
                            msg
                        });
                    }
                    _ => {}
                }
            }
            if matches!(state, "open" | "closed" | "error") {
                crate::app::dbg_log(&format!("bridge state {state}"));
            }
            bridge.cond.notify_all();
            write_response(&mut stream, 200, &bridge.origin, "text/plain", "ok", "");
        }
        ("POST", "/bridge/cred") => {
            mark_page_seen(bridge);
            let v: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null);
            let fnos = v
                .get("fnos")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let cookie = v
                .get("cookie")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let diag: String = v
                .get("diag")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .chars()
                .filter(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, ',' | '=' | '_' | '-' | ':' | '.' | ';')
                })
                .take(220)
                .collect();
            crate::app::dbg_log(&format!(
                "bridge cred fnos_len={} cookie_len={} diag={}",
                fnos.len(),
                cookie.len(),
                diag
            ));
            let mut rejected: Option<&'static str> = None;
            if !fnos.is_empty() || !cookie.is_empty() {
                if let Ok(mut g) = bridge.inner.lock() {
                    if g.cred_consumed {
                        rejected = Some("credential already consumed");
                    } else if g.created_at.elapsed() > CRED_WINDOW {
                        rejected = Some("credential window expired");
                    } else {
                        g.cred = Some((fnos, cookie));
                    }
                }
                if rejected.is_none() {
                    bridge.cond.notify_all();
                }
            }
            if let Some(reason) = rejected {
                write_response(&mut stream, 403, &bridge.origin, "text/plain", reason, "");
            } else {
                write_response(&mut stream, 200, &bridge.origin, "text/plain", "ok", "");
            }
        }
        ("POST", "/bridge/result") => {
            mark_page_seen(bridge);
            let v: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null);
            let id = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            let res = HttpResult {
                status: v.get("status").and_then(|x| x.as_u64()).unwrap_or(0) as u16,
                text: v
                    .get("text")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            };
            let tx = bridge
                .inner
                .lock()
                .ok()
                .and_then(|mut g| g.waiters.remove(&id));
            if let Some(tx) = tx {
                let _ = tx.send(res);
            }
            write_response(&mut stream, 200, &bridge.origin, "text/plain", "ok", "");
        }
        _ => {
            write_response(
                &mut stream,
                404,
                &bridge.origin,
                "text/plain",
                "not found",
                "",
            );
        }
    }
    Ok(())
}

fn mark_page_seen(bridge: &Bridge) {
    if let Ok(mut g) = bridge.inner.lock() {
        g.page_seen_at = Some(Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};

    fn local_http(port: u16, req: &str) -> (u16, String) {
        let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut r = BufReader::new(s);
        let mut status_line = String::new();
        r.read_line(&mut status_line).unwrap();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            if line == "\r\n" || line.is_empty() {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0u8; len];
        r.read_exact(&mut body).unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    fn post_req(path: &str, origin: &str, body: &str) -> String {
        format!(
            "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {origin}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn builds_login_url_with_encoded_redirect() {
        let (login, origin, base) =
            build_login_url("https://nas.example.com/app/hetaocapsule/", 49152, "abc123").unwrap();
        assert_eq!(origin, "https://nas.example.com");
        assert_eq!(base, "/app/hetaocapsule");
        assert!(login.starts_with("https://nas.example.com/login?redirect_uri="));
        assert!(login.contains("%2Fapp%2Fhetaocapsule%2F%23hc%3D49152.abc123"));
    }

    #[test]
    fn random_secret_is_32_hex_and_unique() {
        let a = random_secret();
        let b = random_secret();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn bridge_roundtrips_over_loopback() {
        let b = Bridge::start("https://nas.example.com/app/hetaocapsule").unwrap();
        let port = b.port();
        let origin = "https://nas.example.com";
        let path_k = format!("/bridge/poll?k={}&wait=0", b.secret);

        // 无密钥被拒
        let req = format!("GET /bridge/ping?k=wrong HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(local_http(port, &req).0, 403);

        // 非白名单 Origin 被拒
        let req = post_req(
            &format!("/bridge/state?k={}", b.secret),
            "https://evil.example",
            "{}",
        );
        assert_eq!(local_http(port, &req).0, 403);

        // 页面报告 WS 打开
        let req = post_req(
            &format!("/bridge/state?k={}", b.secret),
            origin,
            r#"{"state":"open"}"#,
        );
        assert_eq!(local_http(port, &req).0, 200);
        assert!(b.is_ws_open());

        // 桌面下发 WS 文本，页面轮询取到
        b.enqueue_ws(r#"{"type":"hello"}"#).unwrap();
        let req = format!("GET {path_k} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {origin}\r\n\r\n");
        let (st, body) = local_http(port, &req);
        assert_eq!(st, 200);
        assert!(body.contains(r#""t":"ws""#));
        assert!(body.contains("hello"));

        // 页面推上来一帧，桌面能读到
        let req = post_req(
            &format!("/bridge/push?k={}", b.secret),
            origin,
            r#"{"type":"snapshot"}"#,
        );
        local_http(port, &req);
        assert_eq!(b.pop_incoming().as_deref(), Some(r#"{"type":"snapshot"}"#));

        // 桌面 HTTP 请求 → 页面取走 → 页面回结果
        let b2 = b.clone();
        let t = std::thread::spawn(move || b2.post_json_token("/screen/config", "tok", "{}"));
        // 等命令入队
        let req = format!("GET {path_k} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {origin}\r\n\r\n");
        let mut saw_http = false;
        let mut id = 0u64;
        for _ in 0..50 {
            let (_, body) = local_http(port, &req);
            if body.contains(r#""t":"http""#) {
                saw_http = true;
                let v: serde_json::Value = serde_json::from_str(&body).unwrap();
                id = v["cmds"][0]["id"].as_u64().unwrap();
                assert_eq!(v["cmds"][0]["path"], "/app/hetaocapsule/screen/config");
                assert_eq!(v["cmds"][0]["token"], "tok");
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(saw_http);
        let req = post_req(
            &format!("/bridge/result?k={}", b.secret),
            origin,
            &format!(r#"{{"id":{id},"status":200,"text":"ok"}}"#),
        );
        local_http(port, &req);
        let res = t.join().unwrap().unwrap();
        assert_eq!(res.status, 200);
        assert_eq!(res.text, "ok");

        // 页面交付飞牛会话凭据，桌面只取一次
        let req = post_req(
            &format!("/bridge/cred?k={}", b.secret),
            origin,
            r#"{"fnos":"tok123","cookie":"fnos-token=tok123; fnos-long-token=long456"}"#,
        );
        assert_eq!(local_http(port, &req).0, 200);
        assert_eq!(
            b.take_credential(),
            Some((
                "tok123".to_string(),
                "fnos-token=tok123; fnos-long-token=long456".to_string()
            ))
        );
        assert!(b.take_credential().is_none());
        // 凭据已消费后，同一桥接不再接受新的浏览器回调凭据（防止任意后续回调被永久信任）
        let cred_req = post_req(
            &format!("/bridge/cred?k={}", b.secret),
            origin,
            r#"{"fnos":"evil","cookie":"fnos-token=evil"}"#,
        );
        assert_eq!(local_http(port, &cred_req).0, 403);
        assert!(b.take_credential().is_none());

        // 页面关闭后收不到数据帧：超时即视为桥接已断开
        {
            let mut g = b.inner.lock().unwrap();
            g.last_incoming_at = Some(Instant::now() - INCOMING_STALE - Duration::from_secs(1));
            g.page_seen_at = Some(Instant::now() - PAGE_ABANDONED - Duration::from_secs(1));
        }
        assert!(!b.is_ws_open());
        assert!(b.page_abandoned());

        // 关闭后轮询返回 410
        b.close();
        let req = post_req(
            &format!("/bridge/result?k={}", b.secret),
            origin,
            &format!(r#"{{"id":{id},"status":200,"text":"ok"}}"#),
        );
        let (st, _) = local_http(port, &req);
        assert_eq!(st, 200); // result 仍可处理
        let req = format!("GET {path_k} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert_eq!(local_http(port, &req).0, 410);

        // 页面明确上报 closed 后应立即判为失联，无需等待超时
        let b3 = Bridge::start("https://nas.example.com/app/hetaocapsule").unwrap();
        let p3 = b3.port();
        let req = post_req(
            &format!("/bridge/state?k={}", b3.secret),
            origin,
            r#"{"state":"open"}"#,
        );
        local_http(p3, &req);
        assert!(!b3.page_abandoned());
        let req = post_req(
            &format!("/bridge/state?k={}", b3.secret),
            origin,
            r#"{"state":"closed"}"#,
        );
        assert_eq!(local_http(p3, &req).0, 200);
        assert!(!b3.is_ws_open());
        assert!(b3.page_abandoned());
    }
}
