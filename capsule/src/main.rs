//! 核桃胶囊 — 电脑端入口。
//!
//! 只连接真实 NAS，不提供任何模拟/预览数据源。

#![windows_subsystem = "windows"]

mod app;
mod bridge;
mod config;
mod data;
mod fmt;
mod font;
mod gateway;
mod gateway_login;
mod icons;
mod pc_metrics;
mod secure_store;
// B-10 P1：快照映射与 IPC 编码。P2 才接入管道，故先允许未使用告警。
#[allow(dead_code)]
mod screen_bridge;
mod screen_native;
mod screen_remote;
mod sha256;
/// 主题结构 + 对比度校正：暂未接入渲染，先做纯逻辑与测试。
#[allow(dead_code)]
mod theme;
mod ui;
mod update;

fn main() {
    // 单实例：已有胶囊在跑（含升级后旧版本仍在运行的情况）就不再起第二个，
    // 否则托盘里会冒出两个胶囊、两个都在收数据。
    if !acquire_single_instance() {
        return;
    }

    let config = config::load();
    screen_native::log_startup(&config.screen);
    // 小屏由胶囊后台托管：写配置 → 拉起 hetao-screen.exe → 巡检重启。
    // 兼容引擎（PowerShell）已下线，启用即走 native。
    // 选「NAS 端」时本机让位：不拉起进程、不打开串口，避免与 NAS 抢设备。
    if config.screen.enabled && config.screen.position != config::SCREEN_POSITION_NAS {
        screen_native::start(&config.screen);
    } else {
        // 上次是「关闭小屏」关掉的：顺手清掉异常退出可能残留的进程
        screen_native::stop();
    }
    app::run(config);
    // 经由非 WM_DESTROY 的异常返回路径也收尾：先停推送（发 Bye），再收进程，避免残留。
    screen_bridge::stop();
    screen_native::stop();
}

/// 拿一个命名互斥体判断是否已有实例：已存在（ERROR_ALREADY_EXISTS）说明别人在跑。
/// 句柄本身不释放——它的生命周期就是进程生命周期，进程退出系统自动回收。
fn acquire_single_instance() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    // 隔离测试实例可通过环境变量使用独立互斥体，避免与正式客户端互斥。
    let mutex = match std::env::var("HETAO_CAPSULE_INSTANCE") {
        Ok(v) if !v.trim().is_empty() => format!("Local\\HetaoCapsule.Test.{}\0", v.trim()),
        _ => "Local\\HetaoCapsule.SingleInstance\0".to_string(),
    };
    let name: Vec<u16> = mutex.encode_utf16().collect();
    unsafe {
        match CreateMutexW(None, false, PCWSTR(name.as_ptr())) {
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
            // 创建失败（极端情况）不拦启动，宁可多开也别打不开
            Err(_) => true,
        }
    }
}
