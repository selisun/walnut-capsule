//! NAS 端小屏主循环（Linux/aarch64）。
//!
//! 与 Windows 侧 `runtime::run_loop` 的差异：
//! - 没有 IPC：数据由本机 `/proc` 采集，不连 NAS、不读 Token。
//! - 没有状态文件：`status.json` 是给胶囊看 Windows 本地设备用的，NAS 端不写。
//! - 复用同一套渲染、差分、清屏与整帧校准逻辑（`runtime` 的 `pub(crate)` 工具函数），
//!   避免两套实现漂移导致「电脑端正常、NAS 端异常」。
//!
//! 设备归属由用户在胶囊里声明（ADR-46 D1/D2）：选「NAS 端」时电脑端让位，
//! 本进程独占串口。

use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "linux")]
use screen_adapter_api::{DeviceAdapter, Transport};
#[cfg(target_os = "linux")]
use screen_adapter_turzx_cdc::{TurzxCdcAdapter, MODEL_ID};
#[cfg(target_os = "linux")]
use screen_core::{Orientation, ScreenProfile, TransportKind};
#[cfg(target_os = "linux")]
use screen_transport_cdc::{DeviceEvent, DeviceWatcher, PosixSerialTransport};

#[cfg(target_os = "linux")]
use crate::app::ScreenApp;
#[cfg(target_os = "linux")]
use crate::dirty::plan_send;
#[cfg(target_os = "linux")]
use crate::runtime::{clear_frame, send_planned, tick_wait_ms, PHYSICAL_HEIGHT, PHYSICAL_WIDTH};
#[cfg(target_os = "linux")]
use crate::session::DeviceSession;

pub mod collect;

/// NAS 端运行参数。
#[derive(Debug, Clone)]
pub struct NasOptions {
    pub config_path: Option<PathBuf>,
    /// `None` = 常驻；`Some(n)` = n 秒后退出（调试用）。
    pub run_seconds: Option<u64>,
    /// 主循环节拍；0 表示跟随配置的 `display.refresh_secs`。
    pub tick_ms: u64,
    /// 设备重连退避，必须 ≥5s。
    pub retry_ms: u64,
    /// 周期性整帧校准间隔（ms）；0 关闭。
    pub full_refresh_ms: u64,
    /// 清屏帧后的等待时间（ms）。
    pub sync_settle_ms: u64,
}

impl Default for NasOptions {
    fn default() -> Self {
        Self {
            config_path: None,
            run_seconds: None,
            tick_ms: 0,
            retry_ms: 5_000,
            full_refresh_ms: crate::runtime::DEFAULT_FULL_REFRESH_MS,
            sync_settle_ms: crate::runtime::DEFAULT_SYNC_SETTLE_MS,
        }
    }
}

#[cfg(target_os = "linux")]
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 按 `by-id` 找到设备并打开会话；没插设备返回 `Ok(None)`。
#[cfg(target_os = "linux")]
fn try_connect() -> Result<Option<DeviceSession<dyn DeviceAdapter>>, String> {
    let mut transport = PosixSerialTransport::new();
    let candidates = transport.enumerate().map_err(|e| e.to_string())?;
    let Some(candidate) = candidates.into_iter().next() else {
        return Ok(None);
    };
    let info = screen_adapter_api::DeviceInfo {
        key: candidate.key,
        model_id: MODEL_ID.to_string(),
        stable_id: candidate.stable_id,
        transport: TransportKind::Cdc,
        open_path: candidate.open_path,
    };
    let adapter: Box<dyn DeviceAdapter> =
        Box::new(TurzxCdcAdapter::new(PosixSerialTransport::new()));
    DeviceSession::connect(adapter, &info)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// 主循环：采集 → 渲染 → 差分下发。
#[cfg(target_os = "linux")]
pub fn run(options: &NasOptions) -> Result<(), String> {
    let mut app = ScreenApp::init(options.config_path.as_deref()).map_err(|e| e.to_string())?;
    let physical = ScreenProfile::new(
        "3.5-physical",
        PHYSICAL_WIDTH,
        PHYSICAL_HEIGHT,
        Orientation::Portrait,
        true,
    )
    .map_err(|e| e.to_string())?;

    let tick_ms = if options.tick_ms == 0 {
        app.config().tick_ms()
    } else {
        options.tick_ms
    };
    let retry_ms = options.retry_ms.max(5_000) as i64;

    let mut collector = collect::Collector::new();
    let watcher = DeviceWatcher::register().map_err(|e| e.to_string())?;
    let mut device: Option<DeviceSession<dyn DeviceAdapter>> = None;
    let mut last_sent: Option<screen_core::Frame> = None;
    let mut last_snapshot: Option<screen_core::Snapshot> = None;
    let mut next_retry_ms = now_ms();
    let mut last_full_ms = now_ms();
    let mut seq = 0u64;
    let started = now_ms();
    let deadline = options
        .run_seconds
        .map(|s| started.saturating_add(s as i64 * 1_000));

    crate::logging::info("NAS 端小屏驱动启动（/proc 采集 + by-id 串口）");

    loop {
        let now = now_ms();
        if deadline.is_some_and(|d| now >= d) {
            break;
        }

        // 1) 插拔事件：移除立即关闭，避免继续往已消失的 fd 写
        match watcher.try_recv() {
            Some(DeviceEvent::Removal) => {
                if let Some(mut session) = device.take() {
                    session.close();
                    crate::logging::warn("设备已移除，关闭 Session");
                }
                last_sent = None;
                next_retry_ms = now.saturating_add(retry_ms);
            }
            Some(DeviceEvent::Arrival) => {
                if device.is_none() {
                    next_retry_ms = now;
                }
            }
            Some(DeviceEvent::Other) | None => {}
        }

        // 2) 重连（有退避，不做重试风暴）
        if device.is_none() && now >= next_retry_ms {
            match try_connect() {
                Ok(Some(mut session)) => {
                    // 清屏同步帧：吸收上一个进程可能残留的半帧字节
                    match clear_frame(&physical) {
                        Some(frame) => match session.send_frame(&frame) {
                            Ok(()) => {
                                if options.sync_settle_ms > 0 {
                                    std::thread::sleep(std::time::Duration::from_millis(
                                        options.sync_settle_ms,
                                    ));
                                }
                                device = Some(session);
                                last_sent = None;
                                crate::logging::info("设备已连接并初始化（仅一次），已清屏");
                            }
                            Err(err) => {
                                crate::logging::warn(&format!("清屏同步帧发送失败：{err}"));
                                session.close();
                                next_retry_ms = now.saturating_add(retry_ms);
                            }
                        },
                        None => {
                            device = Some(session);
                            last_sent = None;
                        }
                    }
                }
                Ok(None) => {
                    crate::logging::warn(&format!("未发现设备，{}s 后重试", retry_ms / 1_000));
                    next_retry_ms = now.saturating_add(retry_ms);
                }
                Err(err) => {
                    crate::logging::warn(&format!(
                        "设备不可用：{err}，{}s 后重试",
                        retry_ms / 1_000
                    ));
                    next_retry_ms = now.saturating_add(retry_ms);
                }
            }
        }

        // 3) 采集并交给 App（品牌键随 vendor=arm 切到 ARM 底图）
        seq += 1;
        let snapshot = collector.sample(seq, now);
        // 显示相关字段完全没变时，不必重绘整屏（省掉每帧约 614KB 的绘制与分配）。
        // seq / ts_ms 每秒都变，所以只比较真正上屏的部分。
        let unchanged = last_snapshot.as_ref().is_some_and(|prev| {
            prev.metrics == snapshot.metrics && prev.nas == snapshot.nas && prev.pc == snapshot.pc
        });
        if let Err(err) = app.receive_snapshot(&snapshot, now) {
            crate::logging::warn(&format!("快照被拒绝：{err}"));
        }
        last_snapshot = Some(snapshot);

        let calibration_due = options.full_refresh_ms > 0
            && now.saturating_sub(last_full_ms) >= options.full_refresh_ms as i64;
        // 设备上已有正确画面、内容未变、又不到校准时间 → 本拍不渲染也不发送
        let skip_render = unchanged
            && !calibration_due
            && last_sent.is_some()
            && device.as_ref().is_some_and(|s| s.is_ready());

        // 4) 渲染 + 差分下发
        if !skip_render {
            let frame_result = app.render_with_data(&physical);
            if let (Ok(frame), Some(session)) = (frame_result, device.as_mut()) {
                if session.is_ready() {
                    let plan = if calibration_due {
                        crate::dirty::FrameSend::Full
                    } else {
                        plan_send(last_sent.as_ref(), &frame)
                    };
                    match send_planned(session, &frame, plan) {
                        crate::runtime::SendOutcome::Full => {
                            last_sent = Some(frame);
                            last_full_ms = now;
                        }
                        crate::runtime::SendOutcome::Partial => {
                            last_sent = Some(frame);
                        }
                        crate::runtime::SendOutcome::Skipped => {}
                        crate::runtime::SendOutcome::Failed => {
                            crate::logging::error("发送失败，进入重连退避");
                        }
                    }
                }
            }
        }

        if device.as_ref().is_some_and(|s| !s.is_ready()) {
            device = None;
            last_sent = None;
            next_retry_ms = now.saturating_add(retry_ms);
        }

        let spent = (now_ms() - now).max(0) as u64;
        std::thread::sleep(std::time::Duration::from_millis(tick_wait_ms(
            tick_ms,
            spent,
            deadline,
            now_ms(),
        )));
    }

    if let Some(mut session) = device.take() {
        session.close();
    }
    crate::logging::info("NAS 端小屏驱动退出（句柄已释放）");
    Ok(())
}

/// 非 Linux 平台只给出明确错误，避免误以为是「静默不工作」。
#[cfg(not(target_os = "linux"))]
pub fn run(_options: &NasOptions) -> Result<(), String> {
    Err("NAS 端小屏驱动仅在 Linux 上可用".to_string())
}
