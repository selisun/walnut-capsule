//! 把电脑端的小屏设置下发给 NAS。
//!
//! 当用户在胶囊设置里选「小屏接在 NAS 端」时，屏由 NAS 上的 `hetao-screen-nas`
//! 驱动。电脑端此时让位、不占用串口，因此主题/方向/组件等设置必须送到 NAS，
//! 由 NAS 落盘 `screen/config.toml` 并重启自己的小屏进程——
//! 与电脑端「写本地配置 + 重启本地进程」完全同构，只是动作发生在对端。
//!
//! 统一走 HTTPS（WinHTTP，局域网自签证书仅对本地/内网主机放宽），令牌放 `?token=`。

use crate::config::{NasConfig, ScreenConfig};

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

/// 局域网 HTTPS 直连下发（`https://<host:port>/screen/config`）。
fn post_lan(target: &str, token: &str, body: &str) -> Result<(), String> {
    let base = format!("https://{target}");
    crate::gateway::post_json(&base, "/screen/config", token, "", "", body)
}

/// 下发一次设置。失败只返回错误字符串，由调用方决定是否提示；不影响本地功能。
pub fn push(nas: &NasConfig, screen: &ScreenConfig) -> Result<(), String> {
    let body = build_body(screen);
    if nas.is_gateway() {
        // 网关会话 Cookie 只从 DPAPI 安全存储读取，不读配置里的旧明文字段
        let cookie = crate::secure_store::load_for(&nas.addr()).unwrap_or_default();
        if cookie.trim().is_empty() {
            // 局域网内优先直连 NAS；不可达时提示先完成飞牛账号登录，不再用浏览器页面中继
            if let Some(direct) = crate::gateway::lan_direct_addr(&nas.addr()) {
                if let Ok(()) = post_lan(&direct, &nas.token, &body) {
                    return Ok(());
                }
            }
            return Err("外网连接需要先在设置页点击「飞牛账号登录」".to_string());
        }
        return crate::gateway::post_json(
            &nas.addr(),
            "/screen/config",
            &nas.token,
            &cookie,
            "",
            &body,
        );
    }
    let host = nas.host.trim();
    if host.is_empty() {
        return Err("未配置 NAS 地址".to_string());
    }
    let target = format!("{host}:{}", nas.port);
    post_lan(&target, &nas.token, &body)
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
            port: 18765,
            token: "t".into(),
            gateway_cookie: String::new(),
            gateway_token: String::new(),
        };
        assert!(push(&nas, &screen()).is_err());
    }
}
