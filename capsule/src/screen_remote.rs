//! 把电脑端的小屏设置下发给 NAS。
//!
//! 当用户在胶囊设置里选「小屏接在 NAS 端」时，屏由 NAS 上的 `hetao-screen-nas`
//! 驱动。电脑端此时让位、不占用串口，因此主题/方向/组件等设置必须送到 NAS，
//! 由 NAS 落盘 `screen/config.toml` 并重启自己的小屏进程——
//! 与电脑端「写本地配置 + 重启本地进程」完全同构，只是动作发生在对端。
//!
//! 不引入新 crate：手写最小 HTTP/1.1 请求，令牌放 `Authorization` 头。

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use crate::config::{NasConfig, ScreenConfig};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const IO_TIMEOUT: Duration = Duration::from_secs(6);

/// 客户端方向值 → (orientation, flip)。
///
/// 客户端用一个字符串表达四种组合，NAS 配置分成两个独立维度。
fn split_orientation(value: &str) -> (&'static str, &'static str) {
    match value {
        "portrait" => ("portrait", "normal"),
        "portrait-flip" => ("portrait", "flipped"),
        "landscape-flip" => ("landscape", "flipped"),
        _ => ("landscape", "normal"),
    }
}

/// 组装与 NAS `/screen/config` 约定的 JSON。
fn build_body(screen: &ScreenConfig) -> String {
    let (orientation, flip) = split_orientation(&screen.orientation);
    let mut visible: Vec<&str> = Vec::new();
    if screen.cpu {
        visible.push("cpu");
    }
    if screen.memory {
        visible.push("memory");
    }
    if screen.gpu {
        visible.push("gpu");
    }
    if screen.network {
        visible.push("network");
    }
    if screen.disk {
        visible.push("disk");
    }
    if screen.storage {
        visible.push("storage");
    }
    if screen.temp {
        visible.push("temp");
    }
    if screen.clock {
        visible.push("clock");
    }
    // 一项都没选时退回默认五卡，避免 NAS 端拒绝空列表导致整屏不显示
    if visible.is_empty() {
        visible = vec!["cpu", "memory", "gpu", "network", "disk"];
    }
    let quoted: Vec<String> = visible.iter().map(|v| format!("\"{v}\"")).collect();

    format!(
        r#"{{"theme":"{}","orientation":"{}","flip":"{}","refresh_secs":{},"brightness":{},"visible":[{}]}}"#,
        screen.theme,
        orientation,
        flip,
        screen.interval.max(1),
        screen.brightness,
        quoted.join(",")
    )
}

/// 下发一次设置。失败只返回错误字符串，由调用方决定是否提示；不影响本地功能。
pub fn push(nas: &NasConfig, screen: &ScreenConfig) -> Result<(), String> {
    let host = nas.host.trim();
    if host.is_empty() {
        return Err("未配置 NAS 地址".to_string());
    }
    let target = format!("{host}:{}", nas.port);
    let addrs = target
        .to_socket_addrs()
        .map_err(|e| format!("解析 {target} 失败：{e}"))?;

    let mut stream = None;
    for addr in addrs {
        if let Ok(s) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            stream = Some(s);
            break;
        }
    }
    let mut stream = stream.ok_or_else(|| format!("连接 {target} 失败"))?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let body = build_body(screen);
    let request = format!(
        "POST /screen/config HTTP/1.1\r\nHost: {target}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        nas.token,
        body.len(),
        body
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("发送失败：{e}"))?;

    // 只读状态行与少量响应体，用于给出可读的错误原因
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]);
    let status = text.lines().next().unwrap_or("");
    if status.contains(" 200 ") {
        return Ok(());
    }
    let detail = text
        .split("\r\n\r\n")
        .nth(1)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| status.to_string());
    Err(format!("NAS 返回：{detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> ScreenConfig {
        ScreenConfig {
            theme: "pulsecore-white".into(),
            orientation: "portrait-flip".into(),
            interval: 3,
            brightness: 80,
            cpu: true,
            memory: true,
            gpu: false,
            network: true,
            disk: false,
            storage: false,
            temp: false,
            clock: false,
            ..Default::default()
        }
    }

    #[test]
    fn orientation_splits_into_two_dimensions() {
        assert_eq!(split_orientation("portrait"), ("portrait", "normal"));
        assert_eq!(split_orientation("portrait-flip"), ("portrait", "flipped"));
        assert_eq!(split_orientation("landscape"), ("landscape", "normal"));
        assert_eq!(
            split_orientation("landscape-flip"),
            ("landscape", "flipped")
        );
        // 未知值按横屏正放处理，不 panic
        assert_eq!(split_orientation("weird"), ("landscape", "normal"));
    }

    #[test]
    fn body_contains_only_selected_components() {
        let body = build_body(&screen());
        assert!(body.contains(r#""theme":"pulsecore-white""#));
        assert!(body.contains(r#""orientation":"portrait""#));
        assert!(body.contains(r#""flip":"flipped""#));
        assert!(body.contains(r#""refresh_secs":3"#));
        assert!(body.contains(r#""visible":["cpu","memory","network"]"#));
        assert!(!body.contains("gpu"));
        assert!(!body.contains("disk"));
    }

    #[test]
    fn empty_selection_falls_back_to_default_cards() {
        let mut s = screen();
        s.cpu = false;
        s.memory = false;
        s.gpu = false;
        s.network = false;
        s.disk = false;
        let body = build_body(&s);
        assert!(body.contains(r#""visible":["cpu","memory","gpu","network","disk"]"#));
    }

    #[test]
    fn empty_host_is_rejected_without_connecting() {
        let nas = NasConfig {
            host: "  ".into(),
            port: 8765,
            token: "t".into(),
        };
        assert!(push(&nas, &screen()).is_err());
    }
}
