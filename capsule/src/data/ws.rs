//! WsSource：连接 NAS 的 /ws，订阅推送，断线自动重连（1s/2s/5s/10s）。

use super::*;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

const BACKOFF: &[u64] = &[1, 2, 5, 10];
/// NAS 关闭外网连接后的慢速探测间隔：保持 ExternalDisabled 展示，直到开关重新开启后自动恢复。
const EXTERNAL_RETRY: &[u64] = &[5, 10, 20, 30];

fn external_retry_wait(idx: usize) -> u64 {
    EXTERNAL_RETRY[idx.min(EXTERNAL_RETRY.len() - 1)]
}

pub struct WsSource;

impl DataSource for WsSource {
    fn run(self, cx: SourceCtx) {
        let mut target = cx.target.clone();
        let mut token = cx.token.clone();
        let mut cookie = cx.cookie.clone();
        let mut fnos = cx.fnos_token.clone();
        let mut detail = Detail::Collapsed;
        let mut backoff_idx = 0;
        let mut external_retry_idx = 0;
        let mut external_retrying = false;
        let mut force_reconnect = false;

        loop {
            // 处理积压命令
            match drain_cmds(
                &cx,
                &mut target,
                &mut token,
                &mut cookie,
                &mut fnos,
                &mut detail,
                &mut force_reconnect,
            ) {
                CmdFlow::Continue => {}
                CmdFlow::Shutdown => return,
            }

            // 外网开关关闭后的自动探测保持 ExternalDisabled 状态，避免界面在 Connecting 间闪烁
            if !external_retrying {
                set_status(&cx, ConnStatus::Connecting);
            }
            match session(
                &cx,
                &mut target,
                &mut token,
                &mut cookie,
                &mut fnos,
                &mut detail,
                &mut force_reconnect,
            ) {
                SessionEnd::Shutdown => return,
                SessionEnd::ExternalDisabled => {
                    external_retrying = true;
                    let wait = external_retry_wait(external_retry_idx);
                    external_retry_idx += 1;
                    if sleep_or_shutdown(
                        &cx,
                        Duration::from_secs(wait),
                        &mut target,
                        &mut token,
                        &mut cookie,
                        &mut fnos,
                    ) {
                        return;
                    }
                }
                SessionEnd::Reconnect => {
                    external_retrying = false;
                    external_retry_idx = 0;
                    if force_reconnect {
                        force_reconnect = false;
                        backoff_idx = 0;
                        continue;
                    }
                    let wait = BACKOFF[backoff_idx.min(BACKOFF.len() - 1)];
                    backoff_idx += 1;
                    set_status(&cx, ConnStatus::Reconnect(wait));
                    if sleep_or_shutdown(
                        &cx,
                        Duration::from_secs(wait),
                        &mut target,
                        &mut token,
                        &mut cookie,
                        &mut fnos,
                    ) {
                        return;
                    }
                }
            }
        }
    }
}

enum CmdFlow {
    Continue,
    Shutdown,
}

enum SessionEnd {
    Reconnect,
    /// NAS 关闭了外网连接：显示禁用状态并按慢速退避探测开关是否重新开启
    ExternalDisabled,
    Shutdown,
}

fn drain_cmds(
    cx: &SourceCtx,
    target: &mut String,
    token: &mut String,
    cookie: &mut String,
    fnos: &mut String,
    detail: &mut Detail,
    force_reconnect: &mut bool,
) -> CmdFlow {
    loop {
        match cx.cmd_rx.try_recv() {
            Ok(SourceCmd::SetDetail(d)) => *detail = d,
            Ok(SourceCmd::SetTarget(t, tok, ck, fk)) => {
                if *target != t || *token != tok || *cookie != ck || *fnos != fk {
                    *target = t;
                    *token = tok;
                    *cookie = ck;
                    *fnos = fk;
                    *force_reconnect = true;
                }
            }
            Ok(SourceCmd::Shutdown) => return CmdFlow::Shutdown,
            Err(TryRecvError::Empty) => return CmdFlow::Continue,
            Err(TryRecvError::Disconnected) => return CmdFlow::Shutdown,
        }
    }
}

fn set_status(cx: &SourceCtx, status: ConnStatus) {
    let mut st = match cx.state.write() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[WsSource] RwLock poisoned in set_status: {:?}", e);
            return;
        }
    };
    st.conn = status;
    st.bump_seq();
    post_update(cx.hwnd);
}

/// 可中断的睡眠：期间响应 Shutdown / SetTarget（提前醒来重连）。
/// 收到 SetTarget 时写入新的地址与令牌并立即结束睡眠，返回 true 表示应退出线程。
fn sleep_or_shutdown(
    cx: &SourceCtx,
    total: Duration,
    target: &mut String,
    token: &mut String,
    cookie: &mut String,
    fnos: &mut String,
) -> bool {
    let step = Duration::from_millis(100);
    let mut slept = Duration::ZERO;
    while slept < total {
        match cx.cmd_rx.try_recv() {
            Ok(SourceCmd::Shutdown) => return true,
            Ok(SourceCmd::SetTarget(t, tok, ck, fk)) => {
                // 必须落盘新目标，否则重连仍用旧令牌（会导致认证失败无法恢复）
                *target = t;
                *token = tok;
                *cookie = ck;
                *fnos = fk;
                return false;
            }
            Ok(SourceCmd::SetDetail(_)) => {}
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return true,
        }
        std::thread::sleep(step);
        slept += step;
    }
    false
}

/// 自报设备名与版本，NAS 管理页“连接管理”据此显示是哪台电脑。
/// 旧版 NAS 会忽略未知 type，不影响连接。
fn hello_msg() -> String {
    let device = std::env::var("COMPUTERNAME").unwrap_or_default();
    serde_json::json!({
        "type": "hello",
        "device": device,
        "version": env!("CARGO_PKG_VERSION")
    })
    .to_string()
}

fn subscribe_msg(detail: Detail) -> String {
    match detail {
        Detail::Collapsed => serde_json::json!({
            "type": "subscribe",
            "metrics": ["cpu.usage", "gpu.usage", "mem.usage", "disk.io", "net.io"],
            "interval": 1000
        })
        .to_string(),
        Detail::Expanded => serde_json::json!({
            "type": "subscribe",
            "interval": 1000
        })
        .to_string(),
    }
}

enum Conn {
    Lan(crate::gateway::GatewayWs),
    Gw(crate::gateway::GatewayWs),
}

enum ReadEvent {
    Text(String),
    Timeout,
    Closed,
}

impl Conn {
    fn send_text(&mut self, text: &str) -> bool {
        match self {
            Conn::Lan(gw) | Conn::Gw(gw) => gw.send_text(text).is_ok(),
        }
    }

    fn read(&mut self) -> Result<ReadEvent, ()> {
        match self {
            Conn::Lan(gw) | Conn::Gw(gw) => match gw.recv() {
                Ok(crate::gateway::WsEvent::Text(t)) => Ok(ReadEvent::Text(t)),
                Ok(crate::gateway::WsEvent::Timeout) => Ok(ReadEvent::Timeout),
                Ok(crate::gateway::WsEvent::Closed) => Ok(ReadEvent::Closed),
                Err(_) => Err(()),
            },
        }
    }
}

enum ConnectFailure {
    /// 网关（或飞牛登录会话）鉴权失败
    Auth,
    /// 局域网直连鉴权失败：配对令牌错误，与网关会话无关
    AuthLan,
    /// NAS 端关闭了「允许外网连接」（403 external connection disabled）
    ExternalDisabled,
    Retry,
}

/// 局域网 WSS 直连（直连 NAS 的 wss://host:port/ws）。
/// 内网自签证书由 gateway 仅在局域网/本地主机上放宽校验，令牌仍用配对令牌。
fn connect_lan(target: &str, token: &str) -> Result<Conn, ConnectFailure> {
    let base = format!("https://{target}");
    match crate::gateway::ws_connect(&base, token, "", "") {
        Ok(gw) => Ok(Conn::Lan(gw)),
        Err(e) if e.external_disabled => Err(ConnectFailure::ExternalDisabled),
        Err(e) if e.auth => Err(ConnectFailure::AuthLan),
        Err(_) => Err(ConnectFailure::Retry),
    }
}

/// 建立一次连接：网关地址优先尝试局域网直连（无需浏览器页面确权），
/// 局域网不可达或主机位于外网时再走 WinHTTP WSS 网关。
fn connect(target: &str, token: &str, cookie: &str, fnos: &str) -> Result<Conn, ConnectFailure> {
    if crate::gateway::is_gateway_addr(target) {
        if let Some(direct) = crate::gateway::lan_direct_addr(target) {
            match connect_lan(&direct, token) {
                Ok(c) => return Ok(c),
                Err(ConnectFailure::AuthLan) => {
                    eprintln!("[WsSource] 局域网直连鉴权失败：配对令牌错误或已被禁用");
                    return Err(ConnectFailure::AuthLan);
                }
                Err(ConnectFailure::Retry)
                | Err(ConnectFailure::Auth)
                | Err(ConnectFailure::ExternalDisabled) => {}
            }
        }
        return match crate::gateway::ws_connect(target, token, cookie, fnos) {
            Ok(gw) => Ok(Conn::Gw(gw)),
            Err(e) if e.external_disabled => {
                eprintln!("[WsSource] 网关拒绝：{}", e.message);
                Err(ConnectFailure::ExternalDisabled)
            }
            Err(e) if e.auth => {
                eprintln!("[WsSource] 网关鉴权失败：{}", e.message);
                Err(ConnectFailure::Auth)
            }
            Err(e) => {
                eprintln!("[WsSource] 网关连接失败：{}", e.message);
                Err(ConnectFailure::Retry)
            }
        };
    }
    connect_lan(target, token)
}

/// 丢弃本地缓存的网关会话凭据（安全存储与配置里的旧字段），通知 UI 提示重新登录。
fn clear_gateway_cred(cx: &SourceCtx, target: &str, fnos: &mut String, cookie: &mut String) {
    fnos.clear();
    cookie.clear();
    crate::secure_store::clear_for(target);
    crate::app::dbg_log("gateway session rejected by gateway; cleared secure store");
    crate::config::queue_gateway_cred(target.to_string(), String::new(), String::new());
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            windows::Win32::Foundation::HWND(cx.hwnd as *mut _),
            crate::app::WM_APP_GATEWAY_CRED,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        );
    }
}

/// 认证失败不重连，阻塞等待用户改令牌或地址或退出。
fn wait_auth_change(
    cx: &SourceCtx,
    target: &mut String,
    token: &mut String,
    cookie: &mut String,
    fnos: &mut String,
    force_reconnect: &mut bool,
) -> SessionEnd {
    wait_status_change(
        cx,
        target,
        token,
        cookie,
        fnos,
        force_reconnect,
        ConnStatus::AuthFailed,
    )
}

/// 标记外网连接被 NAS 禁止；首次进入时更新状态与日志，后续探测保持同一状态。
fn mark_external_disabled(cx: &SourceCtx, cookie: &str, fnos: &str) -> SessionEnd {
    let already = match cx.state.read() {
        Ok(st) => st.conn == ConnStatus::ExternalDisabled,
        Err(_) => false,
    };
    if !already {
        crate::app::dbg_log(&format!(
            "ws stopped status={:?} cookie_len={} fnos_len={}",
            ConnStatus::ExternalDisabled,
            cookie.len(),
            fnos.len()
        ));
        set_status(cx, ConnStatus::ExternalDisabled);
    }
    SessionEnd::ExternalDisabled
}

/// 鉴权失败：不重连，阻塞等待用户修改设置或退出。
fn wait_status_change(
    cx: &SourceCtx,
    target: &mut String,
    token: &mut String,
    cookie: &mut String,
    fnos: &mut String,
    force_reconnect: &mut bool,
    status: ConnStatus,
) -> SessionEnd {
    crate::app::dbg_log(&format!(
        "ws stopped status={:?} cookie_len={} fnos_len={}",
        status,
        cookie.len(),
        fnos.len()
    ));
    set_status(cx, status);
    loop {
        match cx.cmd_rx.recv() {
            Ok(SourceCmd::SetTarget(t, tok, ck, fk)) => {
                // 记录新地址/令牌/Cookie/飞牛令牌，否则重连仍用旧值
                *target = t;
                *token = tok;
                *cookie = ck;
                *fnos = fk;
                *force_reconnect = true;
                return SessionEnd::Reconnect;
            }
            Ok(SourceCmd::Shutdown) => return SessionEnd::Shutdown,
            Ok(SourceCmd::SetDetail(_)) => {}
            Err(_) => return SessionEnd::Shutdown,
        }
    }
}

/// 单次连接会话。返回时连接已断开或收到命令。
fn session(
    cx: &SourceCtx,
    target: &mut String,
    token: &mut String,
    cookie: &mut String,
    fnos: &mut String,
    detail: &mut Detail,
    force_reconnect: &mut bool,
) -> SessionEnd {
    // 公网 IP 一律禁止连接（无论裸 IP 还是带协议 URL），等待用户改为域名或内网 IP
    if crate::gateway::is_public_ip_addr(target) {
        crate::app::dbg_log("ws blocked: public ip connection prohibited");
        return wait_auth_change(cx, target, token, cookie, fnos, force_reconnect);
    }
    let mut conn = if crate::gateway::is_fn_connect_addr(target) {
        // FN Connect 域名：直接带配对令牌走 WSS，无需浏览器确权
        match crate::gateway::ws_connect(target, token, "", "") {
            Ok(gw) => Conn::Gw(gw),
            Err(e) if e.external_disabled => {
                eprintln!("[WsSource] FN Connect 拒绝：{}", e.message);
                return mark_external_disabled(cx, cookie, fnos);
            }
            Err(e) if e.auth => {
                eprintln!("[WsSource] FN Connect 鉴权失败：{}", e.message);
                return wait_auth_change(cx, target, token, cookie, fnos, force_reconnect);
            }
            Err(e) => {
                eprintln!("[WsSource] FN Connect 连接失败：{}", e.message);
                return SessionEnd::Reconnect;
            }
        }
    } else if crate::gateway::is_gateway_addr(target) {
        // 统一网关：局域网直连可用则直连；否则用安全存储的网关会话 Cookie 走网关。
        // 不再启动浏览器页面中继；无凭据或鉴权失败时进入等待，由用户在设置页点「飞牛账号登录」。
        match connect(target, token, cookie, fnos) {
            Ok(c) => c,
            Err(ConnectFailure::Retry) => return SessionEnd::Reconnect,
            Err(ConnectFailure::AuthLan) => {
                return wait_auth_change(cx, target, token, cookie, fnos, force_reconnect);
            }
            Err(ConnectFailure::ExternalDisabled) => {
                return mark_external_disabled(cx, cookie, fnos);
            }
            Err(ConnectFailure::Auth) => {
                // 刚开机 / 网络切换时网关可能短暂返回鉴权失败：先重试几次再判定会话失效，
                // 避免把仍有效的授权误清掉导致开机自动连接失败。
                let mut recovered = None;
                for attempt in 0..3u32 {
                    crate::app::dbg_log(&format!(
                        "ws gateway auth rejected; retry {}/3",
                        attempt + 1
                    ));
                    std::thread::sleep(Duration::from_millis(1500));
                    match connect(target, token, cookie, fnos) {
                        Ok(c) => {
                            recovered = Some(c);
                            break;
                        }
                        Err(ConnectFailure::Auth) => {}
                        Err(ConnectFailure::ExternalDisabled) => {
                            return mark_external_disabled(cx, cookie, fnos);
                        }
                        Err(ConnectFailure::AuthLan) => {
                            return wait_auth_change(
                                cx,
                                target,
                                token,
                                cookie,
                                fnos,
                                force_reconnect,
                            );
                        }
                        Err(ConnectFailure::Retry) => return SessionEnd::Reconnect,
                    }
                }
                match recovered {
                    Some(c) => c,
                    None => {
                        if !cookie.trim().is_empty() || !fnos.trim().is_empty() {
                            // 网关会话过期/被撤销：清除安全存储的会话，等待用户重新登录
                            clear_gateway_cred(cx, target, fnos, cookie);
                        }
                        return wait_auth_change(cx, target, token, cookie, fnos, force_reconnect);
                    }
                }
            }
        }
    } else {
        match connect_lan(target, token) {
            Ok(c) => c,
            Err(ConnectFailure::Retry) | Err(ConnectFailure::Auth) => {
                return SessionEnd::Reconnect;
            }
            Err(ConnectFailure::AuthLan) => {
                return wait_auth_change(cx, target, token, cookie, fnos, force_reconnect);
            }
            Err(ConnectFailure::ExternalDisabled) => {
                return mark_external_disabled(cx, cookie, fnos);
            }
        }
    };
    // 先自报设备身份，再订阅指标；失败与订阅失败同样视为连接失效。
    if !conn.send_text(&hello_msg()) {
        return SessionEnd::Reconnect;
    }
    if !conn.send_text(&subscribe_msg(*detail)) {
        return SessionEnd::Reconnect;
    }
    let (online_status, route) = match &conn {
        Conn::Lan(_) => (ConnStatus::OnlineLan, "lan"),
        Conn::Gw(_) => (ConnStatus::OnlinePublic, "public"),
    };
    set_status(cx, online_status);
    crate::app::dbg_log(&format!("ws online via {route}"));

    loop {
        match conn.read() {
            Ok(ReadEvent::Text(txt)) => handle_push(cx, &txt),
            Ok(ReadEvent::Timeout) => {}
            Ok(ReadEvent::Closed) | Err(()) => return SessionEnd::Reconnect,
        }
        // 每个读周期检查一次命令
        match cx.cmd_rx.try_recv() {
            Ok(SourceCmd::SetDetail(d)) => {
                *detail = d;
                if !conn.send_text(&subscribe_msg(d)) {
                    return SessionEnd::Reconnect;
                }
            }
            Ok(SourceCmd::SetTarget(t, tok, ck, fk)) => {
                // 记录新地址/令牌/Cookie/飞牛令牌再重连，避免用旧值反复失败
                *target = t;
                *token = tok;
                *cookie = ck;
                *fnos = fk;
                *force_reconnect = true;
                return SessionEnd::Reconnect;
            }
            Ok(SourceCmd::Shutdown) => return SessionEnd::Shutdown,
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => return SessionEnd::Shutdown,
        }
    }
}

fn handle_push(cx: &SourceCtx, txt: &str) {
    let inc: Snapshot = match serde_json::from_str(txt) {
        Ok(v) => v,
        Err(_) => return, // 坏包丢弃，等下一帧
    };
    let mut st = match cx.state.write() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[WsSource] RwLock poisoned in handle_push: {:?}", e);
            return;
        }
    };
    let mut next = (*st.snap).clone();
    next.merge(&inc);
    st.snap = Arc::new(next);
    st.has_data = true;
    st.bump_seq();
    drop(st);
    post_update(cx.hwnd);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_retry_backoff_is_slow_and_bounded() {
        let waits: Vec<u64> = (0..6).map(external_retry_wait).collect();
        assert_eq!(waits, vec![5, 10, 20, 30, 30, 30]);
        assert!(waits.iter().all(|&s| s >= 5));
    }
}
