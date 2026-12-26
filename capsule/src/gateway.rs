//! 飞牛统一网关（HTTPS/WSS）传输：基于 Windows 自带 WinHTTP，不引入第三方 crate。
//! 仅在外网网关模式下使用；局域网仍走原有 TCP/ws。

use std::cell::RefCell;
use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption, WinHttpSetTimeouts, WinHttpWebSocketClose, WinHttpWebSocketCompleteUpgrade,
    WinHttpWebSocketReceive, WinHttpWebSocketSend, ERROR_WINHTTP_TIMEOUT,
    SECURITY_FLAG_IGNORE_CERT_CN_INVALID, SECURITY_FLAG_IGNORE_CERT_DATE_INVALID,
    SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE, SECURITY_FLAG_IGNORE_UNKNOWN_CA,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_DISABLE_REDIRECTS,
    WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_SECURITY_FLAGS, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WINHTTP_WEB_SOCKET_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE, WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE,
    WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
};

const RESOLVE_TIMEOUT_MS: i32 = 5_000;
const CONNECT_TIMEOUT_MS: i32 = 5_000;
const SEND_TIMEOUT_MS: i32 = 10_000;
const HANDSHAKE_TIMEOUT_MS: i32 = 10_000;
/// 读超时：与外网长连接轮询命令的节奏对齐，空闲时不占 CPU。
const READ_TIMEOUT_MS: i32 = 500;

/// 地址是否为网关 URL（http/https；ws:// 仍按旧局域网写法处理）。
pub fn is_gateway_addr(addr: &str) -> bool {
    let a = addr.trim().to_ascii_lowercase();
    a.starts_with("http://") || a.starts_with("https://")
}

/// 飞牛 FN Connect 应用子域名（如 https://hetaocapsule.demo.5ddd.com）：
/// 应用已设为 native_app 自认证，可直接用配对令牌走 WSS，不走局域网直连与浏览器桥接。
/// 主域名 `demo.5ddd.com`（<FNID>.5ddd.com）仍是统一网关入口，需保持浏览器确权桥接，不能命中。
pub fn is_fn_connect_addr(addr: &str) -> bool {
    if !is_gateway_addr(addr) {
        return false;
    }
    let Ok(u) = parse_url(addr) else {
        return false;
    };
    let host = u
        .host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    let suffix = if host.ends_with(".5ddd.com") {
        ".5ddd.com"
    } else if host.ends_with(".fnnas.net") {
        ".fnnas.net"
    } else if host.ends_with(".fnos.net") {
        ".fnos.net"
    } else {
        return false;
    };
    host[..host.len() - suffix.len()].matches('.').count() >= 1
}

/// 从网关主域名地址中提取裸 FN ID（`https://<FNID>.5ddd.com/app/...` → `<FNID>`）；
/// 非 FN 主域名（如局域网 IP、FN Connect 应用子域名）返回 None。
pub fn fn_id_from_gateway_url(addr: &str) -> Option<String> {
    let u = parse_url(addr).ok()?;
    let host = u
        .host
        .trim_matches(|c| c == '[' || c == ']')
        .to_ascii_lowercase();
    let suffix = fn_connect_suffix(&host)?;
    let rest = &host[..host.len() - suffix.len()];
    if !rest.contains('.') && is_dns_label(rest) {
        Some(rest.to_string())
    } else {
        None
    }
}

/// 统一网关下的应用入口路径。
const FN_APP_PATH: &str = "/app/hetaocapsule";

fn fn_connect_suffix(host: &str) -> Option<&'static str> {
    [".5ddd.com", ".fnnas.net", ".fnos.net"]
        .into_iter()
        .find(|s| host.ends_with(s))
}

fn is_dns_label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// 把 FN ID 输入解析成网关地址：
/// - 裸 FN ID `<FNID>` 或带 FN 域名 `<FNID>.5ddd.com`（及 .fnnas.net / .fnos.net）→
///   统一网关入口 `https://<FNID>.5ddd.com/app/hetaocapsule`，需浏览器确权；
/// - 带协议的上述主域名（缺应用路径时补上）；
/// - FN Connect 应用子域名（如 `hetaocapsule.<FNID>.5ddd.com`）→ 补全为 https 地址直连。
/// 不是 FN ID / FN 域名形式时返回 None，交给其他地址解析。
pub fn fn_id_gateway_url(input: &str) -> Option<String> {
    let s = input.trim().to_ascii_lowercase();
    if s.is_empty() || s.contains('@') || s.contains('?') || s.contains('#') {
        return None;
    }
    if is_gateway_addr(&s) {
        let forced = force_https(&s);
        let u = parse_url(&forced).ok()?;
        let host = u.host.to_ascii_lowercase();
        let suffix = fn_connect_suffix(&host)?;
        let rest = &host[..host.len() - suffix.len()];
        if u.base_path.is_empty() {
            if !rest.contains('.') && is_dns_label(rest) {
                return Some(format!("{forced}{FN_APP_PATH}"));
            }
            if rest.contains('.') && is_fn_connect_addr(&forced) {
                return Some(forced);
            }
        }
        return None;
    }
    if s.contains(':') || s.contains('/') {
        return None;
    }
    if let Some(suffix) = fn_connect_suffix(&s) {
        let rest = &s[..s.len() - suffix.len()];
        if !rest.contains('.') {
            if !is_dns_label(rest) {
                return None;
            }
            return Some(format!("https://{s}{FN_APP_PATH}"));
        }
        let addr = format!("https://{s}");
        return if is_fn_connect_addr(&addr) {
            Some(addr)
        } else {
            None
        };
    }
    if s.contains('.') || !is_dns_label(&s) {
        return None;
    }
    Some(format!("https://{s}.5ddd.com{FN_APP_PATH}"))
}

/// 网关地址的主机位于局域网时，返回 NAS 的局域网直连地址（默认端口 18765）。
/// 局域网内直连不经过飞牛统一网关，因此不依赖浏览器页面确权；外网主机名返回 None。
pub fn lan_direct_addr(addr: &str) -> Option<String> {
    if !is_gateway_addr(addr) {
        return None;
    }
    let u = parse_url(addr).ok()?;
    if !is_lan_host(&u.host) {
        return None;
    }
    let host = if u.host.contains(':') {
        format!("[{}]", u.host)
    } else {
        u.host
    };
    Some(format!("{host}:18765"))
}

fn is_lan_host(host: &str) -> bool {
    let h = host.trim_matches(|c| c == '[' || c == ']');
    if let Ok(v4) = h.parse::<std::net::Ipv4Addr>() {
        let o = v4.octets();
        return v4.is_private()
            || v4.is_loopback()
            || v4.is_link_local()
            || (o[0] == 100 && (64..128).contains(&o[1]));
    }
    if let Ok(v6) = h.parse::<std::net::Ipv6Addr>() {
        let f = v6.segments()[0];
        return v6.is_loopback() || (f & 0xfe00) == 0xfc00 || (f & 0xffc0) == 0xfe80;
    }
    false
}

/// 连接地址类别：局域网 IP / 公网 IP / 域名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddrKind {
    LanIp,
    PublicIp,
    Domain,
}

/// 提取地址中的主机名（支持带协议 URL、host:port、[IPv6]:port）。
fn addr_host(addr: &str) -> Option<String> {
    let a = addr.trim();
    if a.is_empty() {
        return None;
    }
    let lower = a.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ws://")
        || lower.starts_with("wss://")
    {
        return parse_url(a).ok().map(|u| u.host);
    }
    let authority = a.split('/').next().unwrap_or(a);
    if let Some(rest) = authority.strip_prefix('[') {
        let end = rest.find(']')?;
        return Some(rest[..end].to_string());
    }
    if let Some((h, p)) = authority.rsplit_once(':') {
        if !h.is_empty() && p.parse::<u16>().is_ok() {
            return Some(h.to_string());
        }
    }
    Some(authority.to_string())
}

/// 公网 IP 禁止直连的提示文案。
pub const PUBLIC_IP_BLOCKED_MSG: &str = "禁止公网 IP 直连，请使用域名通过飞牛统一网关授权";

/// 地址是否属于被禁止的公网 IP（裸公网 IP 或带协议的 URL 主机为公网 IP）。
pub fn is_public_ip_addr(addr: &str) -> bool {
    matches!(addr_kind(addr), AddrKind::PublicIp)
}

/// 按主机部分区分：局域网 IP / 公网 IP / 域名。
pub fn addr_kind(addr: &str) -> AddrKind {
    let Some(host) = addr_host(addr) else {
        return AddrKind::Domain;
    };
    let h = host.trim_matches(|c| c == '[' || c == ']').trim();
    let is_ip = h.parse::<std::net::Ipv4Addr>().is_ok() || h.parse::<std::net::Ipv6Addr>().is_ok();
    if !is_ip {
        return AddrKind::Domain;
    }
    if is_lan_host(h) {
        AddrKind::LanIp
    } else {
        AddrKind::PublicIp
    }
}

/// 只有内网 IP 字面量（私有/回环/链路本地/CGNAT）允许放宽自签证书校验；
/// 域名（包括单标签、.local/.lan 等）一律严格校验证书，避免局域网域名被劫持后中间人。
fn is_local_authority(host: &str) -> bool {
    is_lan_host(host)
}

/// 统一强制 https：http/ws 一律改 https，飞牛默认端口 5666/80 分别映射到 5667/443。
pub fn force_https(url: &str) -> String {
    let Ok(u) = parse_url(url) else {
        return url.trim().to_string();
    };
    if u.secure {
        return url.trim().trim_end_matches('/').to_string();
    }
    let port = match u.port {
        80 => 443,
        5666 => 5667,
        p => p,
    };
    let host = if u.host.contains(':') {
        format!("[{}]", u.host)
    } else {
        u.host
    };
    if port == 443 {
        format!("https://{host}{}", u.base_path)
    } else {
        format!("https://{host}:{port}{}", u.base_path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub secure: bool,
    pub host: String,
    pub port: u16,
    /// 统一网关应用前缀，如 /app/hetaocapsule；空串表示根路径
    pub base_path: String,
}

/// 解析网关地址。支持 http/https/ws/wss、主机端口、IPv6 方括号与路径前缀。
pub fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let raw = url.trim();
    let lower = raw.to_ascii_lowercase();
    let (secure, rest) = if lower.starts_with("https://") {
        (true, &raw[8..])
    } else if lower.starts_with("wss://") {
        (true, &raw[6..])
    } else if lower.starts_with("http://") {
        (false, &raw[7..])
    } else if lower.starts_with("ws://") {
        (false, &raw[5..])
    } else {
        return Err(format!("不支持的地址：{raw}"));
    };
    let rest = rest.trim_end_matches('/');
    let (authority, base_path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].trim_end_matches('/')),
        None => (rest, ""),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    if authority.is_empty() {
        return Err("地址缺少主机名".to_string());
    }
    let default_port = if secure { 443 } else { 80 };
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped
            .find(']')
            .ok_or_else(|| "地址格式无效".to_string())?;
        let host = &stripped[..end];
        let tail = &stripped[end + 1..];
        let port = match tail.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| "端口无效".to_string())?,
            None => default_port,
        };
        (host.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (
                h.to_string(),
                p.parse::<u16>().map_err(|_| "端口无效".to_string())?,
            ),
            None => (authority.to_string(), default_port),
        }
    };
    if host.is_empty() {
        return Err("地址缺少主机名".to_string());
    }
    Ok(ParsedUrl {
        secure,
        host,
        port,
        base_path: base_path.to_string(),
    })
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub(crate) fn origin_header(u: &ParsedUrl) -> String {
    let scheme = if u.secure { "https" } else { "http" };
    let host = if u.host.contains(':') {
        format!("[{}]", u.host)
    } else {
        u.host.clone()
    };
    let default_port = if u.secure { 443 } else { 80 };
    if u.port == default_port {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{}", u.port)
    }
}

/// 去除请求头值里的换行，避免头注入。
fn clean_header(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .collect::<String>()
        .trim()
        .to_string()
}

/// 飞牛网关会话 Cookie 请求头。
fn cookie_line(cookie: &str) -> String {
    let clean = clean_header(cookie);
    if clean.is_empty() {
        String::new()
    } else {
        format!("Cookie: {clean}\r\n")
    }
}

/// 飞牛统一网关凭据头：`Authorization: trim <飞牛账号令牌>`。
/// 网关 GetToken 识别 `trim ` 前缀，随后由飞牛令牌服务校验登录态。
fn auth_line(fnos_token: &str) -> String {
    let clean = clean_header(fnos_token);
    if clean.is_empty() {
        String::new()
    } else {
        format!("Authorization: trim {clean}\r\n")
    }
}

/// WebSocket 握手附加头：飞牛凭据 + 可选旧 Cookie。不带 Origin：网关可能改写 Host，
/// 应用侧同源校验会因此误拒；桌面客户端无 Origin 本就能通过。
fn ws_headers(fnos_token: &str, cookie: &str) -> String {
    format!("{}{}", auth_line(fnos_token), cookie_line(cookie))
}

/// 普通 HTTP 请求附加头：同源 Origin + 飞牛凭据 + 可选旧 Cookie。
fn extra_headers(fnos_token: &str, cookie: &str, origin: &str) -> String {
    format!(
        "Origin: {origin}\r\n{}{}",
        auth_line(fnos_token),
        cookie_line(cookie)
    )
}

fn disable_redirects(request: *mut c_void) {
    let flag: u32 = WINHTTP_DISABLE_REDIRECTS;
    let bytes = flag.to_ne_bytes();
    unsafe {
        let _ = WinHttpSetOption(Some(request), WINHTTP_OPTION_DISABLE_FEATURE, Some(&bytes));
    }
}

/// 判断 WinHTTP 错误是否由证书校验失败引起（自签 / 不受信任 / 主机名不匹配等）。
fn is_cert_error(message: &str) -> bool {
    // 0x80072F8F = ERROR_WINHTTP_SECURE_FAILURE；其余为常见的 Schannel 证书失败码
    [
        "0x80072F8F",
        "0x80072F78",
        "0x80072F7D",
        "0x80072F76",
        "0x80072F8A",
        "12175",
        "12045",
        "12057",
        "12157",
    ]
    .iter()
    .any(|s| message.contains(s))
}

/// 公网 / 域名网关在授权登录前必须通过系统证书校验；
/// 自签或不受信任证书的地址不允许进行 NAS 账号授权登录。
pub fn ensure_trusted_gateway_cert(base_url: &str) -> Result<(), String> {
    let u = parse_url(base_url)?;
    if !u.secure || is_local_authority(&u.host) {
        return Ok(());
    }
    match http_get(&u, "/", "") {
        Ok(_) => Ok(()),
        Err(e) if is_cert_error(&e) => Err(
            "该地址的 HTTPS 证书无效或不受信任，无法进行 NAS 账号授权，请更换带有效证书的地址"
                .to_string(),
        ),
        Err(_) => Ok(()),
    }
}

/// 域名网关地址归一：强制 `https://`，并保证带飞牛应用入口路径 `/app/hetaocapsule`。
/// FN Connect 应用子域名保持原样（直连应用根）。
pub fn normalize_domain_gateway_url(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() || !matches!(addr_kind(s), AddrKind::Domain) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    let candidate = if is_gateway_addr(s) {
        s.to_string()
    } else if lower.starts_with("ws://") {
        format!("https://{}", &s[5..])
    } else if lower.starts_with("wss://") {
        format!("https://{}", &s[6..])
    } else {
        format!("https://{s}")
    };
    let forced = force_https(&candidate);
    let u = parse_url(&forced).ok()?;
    if is_fn_connect_addr(&forced) || !u.base_path.is_empty() {
        return Some(forced);
    }
    Some(format!("{forced}{FN_APP_PATH}"))
}

/// 输入地址自动补全/纠正为 https：
/// - 明确写了 `http://` 的一律自动改成 `https://`（http 禁止连接与授权）；
/// - 裸域名（未带协议）自动补全 `https://` 并补齐应用入口路径；
/// - 裸内网 IP、公网 IP、FN ID、已带 https 的不改动。
pub fn auto_complete_https_input(input: &str) -> Option<String> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if fn_id_gateway_url(s).is_some() {
        if lower.starts_with("http://") {
            let forced = force_https(s);
            return if forced != s { Some(forced) } else { None };
        }
        return None;
    }
    if lower.starts_with("http://") {
        if let Some(norm) = normalize_domain_gateway_url(s) {
            return if norm != s { Some(norm) } else { None };
        }
        let forced = force_https(s);
        return if forced != s { Some(forced) } else { None };
    }
    if let Some(norm) = normalize_domain_gateway_url(s) {
        return if norm != s { Some(norm) } else { None };
    }
    None
}

/// 判断响应是否确实来自核桃胶囊应用的 `/health`（而不是网关 200 错误页）。
pub fn is_capsule_health_response(status: u32, body: &str) -> bool {
    if status != 200 {
        return false;
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(body.trim()) else {
        return false;
    };
    v.get("status").and_then(|x| x.as_str()) == Some("ok")
        && v.get("timestamp").and_then(|x| x.as_u64()).is_some()
}

/// 用候选网关会话 Cookie 请求真实应用的 `/health`（配对令牌放 `X-Capsule-Token` 头），
/// 只有返回核桃胶囊应用 JSON（status=ok + timestamp）才算验证通过。
/// 网关 Cookie 校验结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayVerify {
    /// /health 真实通过
    Accepted,
    /// Cookie/令牌不被接受（网关 invalid token / 应用 401 等）
    Rejected,
    /// NAS 端「允许外网连接」开关关闭（403 external connection disabled）
    ExternalDisabled,
}

pub fn verify_gateway_cookie_detail(
    base_url: &str,
    token: &str,
    cookie: &str,
) -> Result<GatewayVerify, String> {
    let u = parse_url(base_url)?;
    let path = format!("{}/health", u.base_path);
    let origin = origin_header(&u);
    let mut headers = format!("X-Capsule-Token: {}\r\n", token.trim());
    headers.push_str(&extra_headers("", cookie, &origin));
    let (status, body) = http_get(&u, &path, &headers)?;
    if status == 403
        && body
            .to_ascii_lowercase()
            .contains("external connection disabled")
    {
        return Ok(GatewayVerify::ExternalDisabled);
    }
    let ok = is_capsule_health_response(status, &body);
    if !ok {
        // 诊断日志：仅记录状态码与响应体前 80 字符（不含令牌/Cookie）
        let snippet: String = body.chars().take(80).collect();
        crate::app::dbg_log(&format!(
            "gateway verify rejected status={} body={}",
            status,
            snippet.replace(['\r', '\n'], " ")
        ));
    }
    Ok(if ok {
        GatewayVerify::Accepted
    } else {
        GatewayVerify::Rejected
    })
}

pub fn verify_gateway_cookie(base_url: &str, token: &str, cookie: &str) -> Result<bool, String> {
    Ok(verify_gateway_cookie_detail(base_url, token, cookie)? == GatewayVerify::Accepted)
}

/// 飞牛网关未授权时对普通 HTTP 请求返回 200 + `invalid token`；
/// 这类响应必须按鉴权失败处理，不能当成成功或“网关返回 200”。
fn is_gateway_reject_body(body: &str) -> bool {
    let b = body.trim().to_ascii_lowercase();
    b.contains("invalid token") || b.starts_with("<!doctype html") || b.contains("<html")
}

/// 读取失败响应体的小段文本（仅用于区分 403 原因，最多 512 字节）。
fn read_resp_snippet(request: *mut c_void) -> String {
    let mut out = Vec::new();
    loop {
        let mut buf = [0u8; 256];
        let mut read: u32 = 0;
        let ok = unsafe {
            WinHttpReadData(
                request,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read,
            )
        };
        if ok.is_err() || read == 0 {
            break;
        }
        out.extend_from_slice(&buf[..read as usize]);
        if out.len() >= 512 {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 局域网/本地主机上的 HTTPS 常为 NAS 自签证书（如飞牛默认证书），放宽 WinHTTP 校验；
/// 外网域名保持严格校验证书。
fn allow_local_self_signed(request: *mut c_void, u: &ParsedUrl) {
    if !u.secure || !is_local_authority(&u.host) {
        return;
    }
    let flags: u32 = SECURITY_FLAG_IGNORE_UNKNOWN_CA
        | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
        | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
        | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE;
    let bytes = flags.to_ne_bytes();
    unsafe {
        let _ = WinHttpSetOption(Some(request), WINHTTP_OPTION_SECURITY_FLAGS, Some(&bytes));
    }
}

fn query_status(request: *mut c_void) -> u32 {
    let mut status: u32 = 0;
    let mut len = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            request,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    if ok.is_ok() {
        status
    } else {
        0
    }
}

#[derive(Debug, Clone)]
pub struct ConnectError {
    /// 飞牛登录会话或配对令牌失效（401/403/网关返回 200 invalid token/网关重定向到登录页）
    pub auth: bool,
    /// 飞牛网关登录态本身失效，需要重新走浏览器确权
    pub reauth: bool,
    /// 网关以 HTTP 200 返回了登录/无效令牌页面（飞牛网关未授权时的实际表现）
    pub gateway_rejected: bool,
    /// NAS 端关闭了「允许外网连接」
    pub external_disabled: bool,
    pub message: String,
}

impl ConnectError {
    fn auth(message: impl Into<String>) -> Self {
        Self {
            auth: true,
            reauth: false,
            gateway_rejected: false,
            external_disabled: false,
            message: message.into(),
        }
    }
    fn gateway_reauth(message: impl Into<String>) -> Self {
        Self {
            auth: true,
            reauth: true,
            gateway_rejected: true,
            external_disabled: false,
            message: message.into(),
        }
    }
    fn external_disabled() -> Self {
        Self {
            auth: true,
            reauth: false,
            gateway_rejected: false,
            external_disabled: true,
            message: "NAS 已关闭外网连接，请在 NAS 管理页开启「允许外网连接」后重试".to_string(),
        }
    }
    fn other(message: impl Into<String>) -> Self {
        Self {
            auth: false,
            reauth: false,
            gateway_rejected: false,
            external_disabled: false,
            message: message.into(),
        }
    }
}

#[derive(Debug)]
pub enum WsEvent {
    Text(String),
    Timeout,
    Closed,
}

/// 经统一网关建立的 WSS 连接。仅单线程读写；Drop 时自动关闭全部句柄。
pub struct GatewayWs {
    session: *mut c_void,
    conn: *mut c_void,
    request: *mut c_void,
    ws: *mut c_void,
    frag: RefCell<Vec<u8>>,
}

impl Drop for GatewayWs {
    fn drop(&mut self) {
        unsafe {
            if !self.ws.is_null() {
                let _ = WinHttpWebSocketClose(self.ws, 1000u16, None, 0);
                let _ = WinHttpCloseHandle(self.ws);
            }
            if !self.request.is_null() {
                let _ = WinHttpCloseHandle(self.request);
            }
            if !self.conn.is_null() {
                let _ = WinHttpCloseHandle(self.conn);
            }
            if !self.session.is_null() {
                let _ = WinHttpCloseHandle(self.session);
            }
        }
    }
}

impl GatewayWs {
    pub fn send_text(&self, text: &str) -> Result<(), String> {
        let err = unsafe {
            WinHttpWebSocketSend(
                self.ws,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(text.as_bytes()),
            )
        };
        if err != 0 {
            return Err(format!("发送失败（{err}）"));
        }
        Ok(())
    }

    /// 接收一帧文本消息；读超时返回 Timeout 以便调用方轮询命令。
    pub fn recv(&self) -> Result<WsEvent, String> {
        loop {
            let mut buf = [0u8; 16 * 1024];
            let mut read: u32 = 0;
            let mut ty = WINHTTP_WEB_SOCKET_BUFFER_TYPE(0);
            let err = unsafe {
                WinHttpWebSocketReceive(
                    self.ws,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut read,
                    &mut ty,
                )
            };
            if err == ERROR_WINHTTP_TIMEOUT {
                return Ok(WsEvent::Timeout);
            }
            if err != 0 {
                return Err(format!("网关连接中断（{err}）"));
            }
            let n = read as usize;
            if ty.0 == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE.0 {
                return Ok(WsEvent::Closed);
            }
            if ty.0 == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE.0 {
                let mut frag = self.frag.borrow_mut();
                if frag.is_empty() {
                    return Ok(WsEvent::Text(
                        String::from_utf8_lossy(&buf[..n]).into_owned(),
                    ));
                }
                frag.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&frag).into_owned();
                frag.clear();
                return Ok(WsEvent::Text(text));
            }
            if ty.0 == WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE.0 {
                self.frag.borrow_mut().extend_from_slice(&buf[..n]);
            }
            // 二进制帧忽略，继续读下一帧
        }
    }
}

/// 通过 WinHTTP 向指定主机发起 WebSocket 握手并完成升级。
fn open_ws(u: &ParsedUrl, path: &str, headers: &str) -> Result<GatewayWs, ConnectError> {
    let flags = if u.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };

    let agent = wide("HetaoCapsule/1.0");
    let host_w = wide(&u.host);
    let path_w = wide(path);
    let verb_w = wide("GET");
    let headers_w = wide(headers);

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err(ConnectError::other("WinHttpOpen 失败"));
        }
        let _ = WinHttpSetTimeouts(
            session,
            RESOLVE_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            HANDSHAKE_TIMEOUT_MS,
        );
        let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), u.port, 0);
        if conn.is_null() {
            let _ = WinHttpCloseHandle(session);
            return Err(ConnectError::other("WinHttpConnect 失败"));
        }
        let request = WinHttpOpenRequest(
            conn,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if request.is_null() {
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(ConnectError::other("WinHttpOpenRequest 失败"));
        }
        disable_redirects(request);
        allow_local_self_signed(request, u);
        if WinHttpSetOption(Some(request), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None).is_err() {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(ConnectError::other("无法启用 WebSocket 升级"));
        }
        if !headers.is_empty()
            && WinHttpAddRequestHeaders(
                request,
                &headers_w[..headers_w.len() - 1],
                WINHTTP_ADDREQ_FLAG_ADD,
            )
            .is_err()
        {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
            return Err(ConnectError::other("设置请求头失败"));
        }
        let cleanup = |request: *mut c_void, conn: *mut c_void, session: *mut c_void| {
            let _ = WinHttpCloseHandle(request);
            let _ = WinHttpCloseHandle(conn);
            let _ = WinHttpCloseHandle(session);
        };
        if WinHttpSendRequest(request, None, None, 0, 0, 0).is_err() {
            cleanup(request, conn, session);
            return Err(ConnectError::other("连接网关失败"));
        }
        if WinHttpReceiveResponse(request, std::ptr::null_mut()).is_err() {
            cleanup(request, conn, session);
            return Err(ConnectError::other("网关无响应"));
        }
        let status = query_status(request);
        if status == 403
            && read_resp_snippet(request)
                .to_ascii_lowercase()
                .contains("external connection disabled")
        {
            cleanup(request, conn, session);
            return Err(ConnectError::external_disabled());
        }
        if status == 200 && is_gateway_reject_body(&read_resp_snippet(request)) {
            cleanup(request, conn, session);
            return Err(ConnectError::gateway_reauth(
                "飞牛登录已过期，请重新登录飞牛账号",
            ));
        }
        if (300..400).contains(&status) {
            cleanup(request, conn, session);
            return Err(ConnectError::gateway_reauth(format!(
                "飞牛登录已过期或需要重新登录（{status}），请重新登录飞牛账号"
            )));
        }
        if status == 401 || status == 403 {
            cleanup(request, conn, session);
            return Err(ConnectError::auth(format!(
                "飞牛登录已过期或配对令牌错误（{status}），请重新登录飞牛账号或核对配对令牌"
            )));
        }
        if status != 101 {
            cleanup(request, conn, session);
            return Err(ConnectError::other(format!("网关返回 {status}")));
        }
        let ws = WinHttpWebSocketCompleteUpgrade(request, 0);
        if ws.is_null() {
            cleanup(request, conn, session);
            return Err(ConnectError::other("WebSocket 升级失败"));
        }
        let _ = WinHttpSetTimeouts(
            session,
            RESOLVE_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            READ_TIMEOUT_MS,
        );
        Ok(GatewayWs {
            session,
            conn,
            request,
            ws,
            frag: RefCell::new(Vec::new()),
        })
    }
}

/// 经统一网关连接应用 WebSocket（路径 `<base_path>/ws`）。
/// 网关用 `Authorization: trim <飞牛令牌>`（或旧 Cookie）校验飞牛登录态；
/// 配对令牌放 `X-Capsule-Token` 请求头，不进入 URL。
pub fn ws_connect(
    base_url: &str,
    token: &str,
    cookie: &str,
    fnos_token: &str,
) -> Result<GatewayWs, ConnectError> {
    let u = parse_url(base_url).map_err(ConnectError::other)?;
    let path = format!("{}/ws", u.base_path);
    let mut headers = ws_headers(fnos_token, cookie);
    headers.push_str(&format!("X-Capsule-Token: {}\r\n", token.trim()));
    open_ws(&u, &path, &headers)
}

/// 经统一网关发送 JSON POST（如 `/screen/config`），返回错误字符串供调用方提示。
/// 配对令牌走 `X-Capsule-Token` 请求头，不进 URL；`Authorization: trim <飞牛令牌>` 供网关校验。
pub fn post_json(
    base_url: &str,
    endpoint: &str,
    token: &str,
    cookie: &str,
    fnos_token: &str,
    body: &str,
) -> Result<(), String> {
    let u = parse_url(base_url)?;
    let path = format!("{}{}", u.base_path, endpoint);
    let origin = origin_header(&u);
    let mut headers = String::from("Content-Type: application/json\r\n");
    headers.push_str(&format!("X-Capsule-Token: {}\r\n", token.trim()));
    headers.push_str(&extra_headers(fnos_token, cookie, &origin));
    let flags = if u.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };

    let agent = wide("HetaoCapsule/1.0");
    let host_w = wide(&u.host);
    let path_w = wide(&path);
    let verb_w = wide("POST");
    let headers_w = wide(&headers);

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen 失败".to_string());
        }
        let _ = WinHttpSetTimeouts(
            session,
            RESOLVE_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            HANDSHAKE_TIMEOUT_MS,
        );
        let result = (|| -> Result<(), String> {
            let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), u.port, 0);
            if conn.is_null() {
                return Err("WinHttpConnect 失败".to_string());
            }
            let request = WinHttpOpenRequest(
                conn,
                PCWSTR(verb_w.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            );
            let out = if request.is_null() {
                Err("WinHttpOpenRequest 失败".to_string())
            } else {
                let r = (|| -> Result<(), String> {
                    allow_local_self_signed(request, &u);
                    if let Err(e) = WinHttpAddRequestHeaders(
                        request,
                        &headers_w[..headers_w.len() - 1],
                        WINHTTP_ADDREQ_FLAG_ADD,
                    ) {
                        return Err(format!("设置请求头失败：{e:?}"));
                    }
                    let bytes = body.as_bytes();
                    WinHttpSendRequest(
                        request,
                        None,
                        Some(bytes.as_ptr() as *const c_void),
                        bytes.len() as u32,
                        bytes.len() as u32,
                        0,
                    )
                    .map_err(|e| format!("发送失败：{e}"))?;
                    WinHttpReceiveResponse(request, std::ptr::null_mut())
                        .map_err(|e| format!("接收响应失败：{e}"))?;
                    let status = query_status(request);
                    let mut resp = Vec::new();
                    loop {
                        let mut buf = [0u8; 512];
                        let mut read: u32 = 0;
                        if WinHttpReadData(
                            request,
                            buf.as_mut_ptr() as *mut c_void,
                            buf.len() as u32,
                            &mut read,
                        )
                        .is_err()
                        {
                            break;
                        }
                        if read == 0 {
                            break;
                        }
                        resp.extend_from_slice(&buf[..read as usize]);
                        if resp.len() >= 4096 {
                            break;
                        }
                    }
                    if status == 200 {
                        if is_gateway_reject_body(&String::from_utf8_lossy(&resp)) {
                            return Err("飞牛登录已过期，请重新登录飞牛账号".to_string());
                        }
                        return Ok(());
                    }
                    let detail = String::from_utf8_lossy(&resp).trim().to_string();
                    if detail.is_empty() {
                        Err(format!("NAS 返回：HTTP {status}"))
                    } else {
                        Err(format!("NAS 返回：{detail}"))
                    }
                })();
                let _ = WinHttpCloseHandle(request);
                r
            };
            let _ = WinHttpCloseHandle(conn);
            out
        })();
        let _ = WinHttpCloseHandle(session);
        result
    }
}

/// 发起一次 HTTP GET（附加请求头，最多读 4KB 响应体），返回 (状态码, 响应体)。
fn http_get(u: &ParsedUrl, path: &str, headers: &str) -> Result<(u32, String), String> {
    let flags = if u.secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let agent = wide("HetaoCapsule/1.0");
    let host_w = wide(&u.host);
    let path_w = wide(path);
    let verb_w = wide("GET");
    let headers_w = wide(headers);

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen 失败".to_string());
        }
        let _ = WinHttpSetTimeouts(
            session,
            RESOLVE_TIMEOUT_MS,
            CONNECT_TIMEOUT_MS,
            SEND_TIMEOUT_MS,
            HANDSHAKE_TIMEOUT_MS,
        );
        let result = (|| -> Result<(u32, String), String> {
            let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), u.port, 0);
            if conn.is_null() {
                return Err("WinHttpConnect 失败".to_string());
            }
            let out = (|| -> Result<(u32, String), String> {
                let request = WinHttpOpenRequest(
                    conn,
                    PCWSTR(verb_w.as_ptr()),
                    PCWSTR(path_w.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    flags,
                );
                if request.is_null() {
                    return Err("WinHttpOpenRequest 失败".to_string());
                }
                let r = (|| -> Result<(u32, String), String> {
                    disable_redirects(request);
                    allow_local_self_signed(request, u);
                    if !headers.is_empty()
                        && WinHttpAddRequestHeaders(
                            request,
                            &headers_w[..headers_w.len() - 1],
                            WINHTTP_ADDREQ_FLAG_ADD,
                        )
                        .is_err()
                    {
                        return Err("设置请求头失败".to_string());
                    }
                    WinHttpSendRequest(request, None, None, 0, 0, 0)
                        .map_err(|e| format!("发送失败：{e}"))?;
                    WinHttpReceiveResponse(request, std::ptr::null_mut())
                        .map_err(|e| format!("接收响应失败：{e}"))?;
                    let status = query_status(request);
                    let mut resp = Vec::new();
                    loop {
                        let mut buf = [0u8; 512];
                        let mut read: u32 = 0;
                        if WinHttpReadData(
                            request,
                            buf.as_mut_ptr() as *mut c_void,
                            buf.len() as u32,
                            &mut read,
                        )
                        .is_err()
                        {
                            break;
                        }
                        if read == 0 {
                            break;
                        }
                        resp.extend_from_slice(&buf[..read as usize]);
                        if resp.len() >= 4096 {
                            break;
                        }
                    }
                    Ok((status, String::from_utf8_lossy(&resp).into_owned()))
                })();
                let _ = WinHttpCloseHandle(request);
                r
            })();
            let _ = WinHttpCloseHandle(conn);
            out
        })();
        let _ = WinHttpCloseHandle(session);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gateway_urls() {
        let u = parse_url("https://fnos.example.com/app/hetaocapsule/").unwrap();
        assert!(u.secure);
        assert_eq!(u.host, "fnos.example.com");
        assert_eq!(u.port, 443);
        assert_eq!(u.base_path, "/app/hetaocapsule");

        let u = parse_url("http://192.168.1.10:5666/app/hetaocapsule").unwrap();
        assert!(!u.secure);
        assert_eq!(u.port, 5666);
        assert_eq!(u.base_path, "/app/hetaocapsule");

        let u = parse_url("wss://nas.local").unwrap();
        assert!(u.secure);
        assert_eq!(u.base_path, "");
        assert_eq!(u.port, 443);

        let u = parse_url("https://[2001:db8::1]:8443/app/x").unwrap();
        assert_eq!(u.host, "2001:db8::1");
        assert_eq!(u.port, 8443);
    }

    #[test]
    fn rejects_non_url() {
        assert!(parse_url("192.168.1.2:18765").is_err());
        assert!(parse_url("https://").is_err());
        assert!(parse_url("https://host:abc").is_err());
    }

    #[test]
    fn detects_gateway_addr() {
        assert!(is_gateway_addr("https://nas.example.com/app/hetaocapsule"));
        assert!(is_gateway_addr("HTTP://h/p"));
        assert!(!is_gateway_addr("ws://192.168.1.2:18765"));
        assert!(!is_gateway_addr("192.168.1.2:18765"));
    }

    #[test]
    fn extracts_fn_id_from_gateway_url() {
        assert_eq!(
            fn_id_from_gateway_url("https://demo.5ddd.com/app/hetaocapsule").as_deref(),
            Some("demo")
        );
        assert_eq!(
            fn_id_from_gateway_url("https://DEMO.fnnas.net/app/hetaocapsule").as_deref(),
            Some("demo")
        );
        // FN Connect 应用子域名、局域网地址与普通网关不暴露为 FN ID
        assert_eq!(
            fn_id_from_gateway_url("https://hetaocapsule.demo.5ddd.com"),
            None
        );
        assert_eq!(
            fn_id_from_gateway_url("https://192.168.1.2:5667/app/hetaocapsule"),
            None
        );
        assert_eq!(
            fn_id_from_gateway_url("https://nas.example.com/app/hetaocapsule"),
            None
        );
    }

    #[test]
    fn addr_kind_distinguishes_lan_public_ip_and_domain() {
        assert_eq!(addr_kind("192.168.1.200:18765"), AddrKind::LanIp);
        assert_eq!(
            addr_kind("http://10.0.0.5/app/hetaocapsule"),
            AddrKind::LanIp
        );
        assert_eq!(addr_kind("[fe80::1]:18765"), AddrKind::LanIp);
        assert_eq!(addr_kind("8.8.8.8:18765"), AddrKind::PublicIp);
        assert_eq!(
            addr_kind("https://8.8.8.8/app/hetaocapsule"),
            AddrKind::PublicIp
        );
        assert_eq!(addr_kind("demo.5ddd.com"), AddrKind::Domain);
        assert_eq!(
            addr_kind("https://demo.5ddd.com/app/hetaocapsule"),
            AddrKind::Domain
        );
        assert_eq!(addr_kind("nas.example.com:18765"), AddrKind::Domain);
    }

    #[test]
    fn derives_lan_direct_addr_for_private_hosts_only() {
        assert_eq!(
            lan_direct_addr("http://192.168.1.126:5666/app/hetaocapsule").as_deref(),
            Some("192.168.1.126:18765")
        );
        assert_eq!(
            lan_direct_addr("http://10.0.0.5/app/hetaocapsule").as_deref(),
            Some("10.0.0.5:18765")
        );
        assert_eq!(
            lan_direct_addr("http://100.64.1.2:5666/app/hetaocapsule").as_deref(),
            Some("100.64.1.2:18765")
        );
        assert_eq!(
            lan_direct_addr("http://[fe80::1]:5666/app/hetaocapsule").as_deref(),
            Some("[fe80::1]:18765")
        );
        assert_eq!(
            lan_direct_addr("https://fnos.example.com/app/hetaocapsule"),
            None
        );
        assert_eq!(
            lan_direct_addr("http://8.8.8.8:5666/app/hetaocapsule"),
            None
        );
        assert_eq!(lan_direct_addr("192.168.1.126:18765"), None);
    }

    #[test]
    fn detects_fn_connect_domains() {
        assert!(is_fn_connect_addr("https://hetaocapsule.demo.5ddd.com"));
        assert!(is_fn_connect_addr(
            "https://hetaocapsule.demo.fnnas.net/app/hetaocapsule"
        ));
        assert!(!is_fn_connect_addr(
            "https://demo.5ddd.com/app/hetaocapsule"
        ));
        assert!(!is_fn_connect_addr("https://demo.5ddd.com"));
        assert!(!is_fn_connect_addr("https://192.168.1.126:5667/app/x"));
        assert!(!is_fn_connect_addr("192.168.1.126:18765"));
    }

    #[test]
    fn resolves_fn_id_to_gateway_url() {
        assert_eq!(
            fn_id_gateway_url("demo").as_deref(),
            Some("https://demo.5ddd.com/app/hetaocapsule")
        );
        assert_eq!(
            fn_id_gateway_url("  DeMo ").as_deref(),
            Some("https://demo.5ddd.com/app/hetaocapsule")
        );
        assert_eq!(
            fn_id_gateway_url("demo.fnnas.net").as_deref(),
            Some("https://demo.fnnas.net/app/hetaocapsule")
        );
        assert_eq!(
            fn_id_gateway_url("https://demo.5ddd.com").as_deref(),
            Some("https://demo.5ddd.com/app/hetaocapsule")
        );
        assert_eq!(
            fn_id_gateway_url("http://demo.5ddd.com").as_deref(),
            Some("https://demo.5ddd.com/app/hetaocapsule")
        );
        assert_eq!(
            fn_id_gateway_url("hetaocapsule.demo.5ddd.com").as_deref(),
            Some("https://hetaocapsule.demo.5ddd.com")
        );
        // 已带路径的完整网关地址交给常规网关解析
        assert_eq!(
            fn_id_gateway_url("https://demo.5ddd.com/app/hetaocapsule"),
            None
        );
        // 局域网地址、host:port、IPv4 不受影响
        assert_eq!(fn_id_gateway_url("192.168.1.126"), None);
        assert_eq!(fn_id_gateway_url("192.168.1.126:18765"), None);
        assert_eq!(fn_id_gateway_url("nas:18765"), None);
        assert_eq!(fn_id_gateway_url("nas.local"), None);
        assert_eq!(fn_id_gateway_url("-bad"), None);
        assert_eq!(fn_id_gateway_url("ws://192.168.1.5:9000"), None);
    }

    #[test]
    fn builds_headers_with_auth_and_cookie() {
        let u = parse_url("https://fnos.example.com:8443/app/x").unwrap();
        let h = extra_headers(
            "fnos-token-value",
            "fnos-token=abc; fnos-long-token=def",
            &origin_header(&u),
        );
        assert!(h.contains("Origin: https://fnos.example.com:8443\r\n"));
        assert!(h.contains("Authorization: trim fnos-token-value\r\n"));
        assert!(h.contains("Cookie: fnos-token=abc; fnos-long-token=def\r\n"));
        let h = extra_headers("", "", &origin_header(&u));
        assert!(!h.contains("Authorization:"));
        assert!(!h.contains("Cookie:"));
        // WS 握手不带 Origin，换行注入会被过滤
        let h = ws_headers("fnos-token-a\r\nX-Evil: 1", "a=b");
        assert!(!h.contains("Origin:"));
        assert!(h.contains("Authorization: trim fnos-token-aX-Evil: 1\r\n"));
        assert!(h.contains("Cookie: a=b\r\n"));
        // 空令牌不产生 Authorization 头
        assert_eq!(ws_headers("  ", ""), "");
    }

    #[test]
    fn force_https_maps_ports_and_keeps_path() {
        assert_eq!(
            force_https("http://nas.example.com:5666/app/hetaocapsule"),
            "https://nas.example.com:5667/app/hetaocapsule"
        );
        assert_eq!(
            force_https("http://nas.example.com:80/app/hetaocapsule/"),
            "https://nas.example.com/app/hetaocapsule"
        );
        assert_eq!(
            force_https("http://nas.example.com:8080/app/x"),
            "https://nas.example.com:8080/app/x"
        );
        assert_eq!(
            force_https("https://nas.example.com:5667/app/hetaocapsule/"),
            "https://nas.example.com:5667/app/hetaocapsule"
        );
    }

    #[test]
    fn only_lan_ip_literals_may_skip_cert_check() {
        for h in [
            "192.168.1.126",
            "172.16.0.1",
            "172.31.255.255",
            "10.0.0.5",
            "127.0.0.1",
            "fe80::1",
        ] {
            assert!(is_local_authority(h), "{h}");
        }
        for h in [
            "nas",
            "nas.local",
            "fnos.lan",
            "nas.example.com",
            "capsule.example.org",
            "evilnas.local.example.com",
            // 公网 IP 不放宽证书校验：自签/无证书地址不允许授权登录
            "8.8.8.8",
            "203.0.113.179",
        ] {
            assert!(!is_local_authority(h), "{h}");
        }
    }

    #[test]
    fn auto_completes_https_for_plain_domains_and_http() {
        assert_eq!(
            auto_complete_https_input("nas.example.com").as_deref(),
            Some("https://nas.example.com/app/hetaocapsule")
        );
        assert_eq!(
            auto_complete_https_input("fn.mzl.cc").as_deref(),
            Some("https://fn.mzl.cc/app/hetaocapsule")
        );
        assert_eq!(
            auto_complete_https_input("nas.example.com:8443").as_deref(),
            Some("https://nas.example.com:8443/app/hetaocapsule")
        );
        // 明确写了 http:// 的一律改成 https://（端口按既有规则映射）
        assert_eq!(
            auto_complete_https_input("http://nas.example.com").as_deref(),
            Some("https://nas.example.com/app/hetaocapsule")
        );
        assert_eq!(
            auto_complete_https_input("http://nas.example.com:5666/app/hetaocapsule").as_deref(),
            Some("https://nas.example.com:5667/app/hetaocapsule")
        );
        assert_eq!(
            auto_complete_https_input("http://192.168.1.5:18765").as_deref(),
            Some("https://192.168.1.5:18765")
        );
        assert_eq!(
            auto_complete_https_input("http://203.0.113.179:11689").as_deref(),
            Some("https://203.0.113.179:11689")
        );
        // 已带 https + 应用路径 / 裸内网 IP / 裸公网 IP / FN ID 均不处理
        assert_eq!(
            auto_complete_https_input("https://fn.mzl.cc/app/hetaocapsule"),
            None
        );
        assert_eq!(auto_complete_https_input("192.168.1.5"), None);
        assert_eq!(auto_complete_https_input("172.20.1.8:18765"), None);
        assert_eq!(auto_complete_https_input("203.0.113.179:11689"), None);
        assert_eq!(auto_complete_https_input("demo"), None);
    }

    #[test]
    fn detects_certificate_validation_failures() {
        assert!(is_cert_error("发送失败：0x80072F8F"));
        assert!(is_cert_error("接收响应失败：0x80072F78"));
        assert!(!is_cert_error("发送失败：0x80072EFD"));
        assert!(!is_cert_error("连接网关失败"));
    }

    #[test]
    fn gateway_200_invalid_token_is_treated_as_auth_rejection() {
        assert!(is_gateway_reject_body("invalid token\n"));
        assert!(is_gateway_reject_body(
            "<!DOCTYPE html><html><body>登录</body></html>"
        ));
        assert!(!is_gateway_reject_body(r#"{"cookie":"a=b"}"#));
    }

    #[test]
    fn capsule_health_response_requires_app_json() {
        assert!(is_capsule_health_response(
            200,
            r#"{"status":"ok","timestamp":1798110256552}"#
        ));
        // 网关 200 但返回 invalid token / 登录页：不能当成功
        assert!(!is_capsule_health_response(200, "invalid token\n"));
        assert!(!is_capsule_health_response(
            200,
            "<!DOCTYPE html><html></html>"
        ));
        assert!(!is_capsule_health_response(200, r#"{"status":"ok"}"#));
        assert!(!is_capsule_health_response(
            302,
            r#"{"status":"ok","timestamp":1}"#
        ));
    }
}
