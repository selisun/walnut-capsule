//! Linux/NAS 端串口传输：`/dev/serial/by-id` 枚举 + `stty` 配置 + `std::fs` 读写。
//!
//! 设计约束（见 `docs/windows-screen/46-NAS端小屏驱动进程ADR.md` §D5/D7）：
//! - 设备按 `by-id` 路径打开，**不按 `ttyACM` 编号**（编号会随插拔漂移）。
//! - 不手写 `termios` 结构体：`NCCS` 等字段在 x86_64 与 aarch64 间不同，
//!   手写极易错位；改用系统自带的 `stty` 设置参数，只依赖路径。
//! - 不引入任何第三方 crate。
//! - 权限由 udev 规则授予（0660 + `ID_MM_DEVICE_IGNORE`），程序不自行 `chmod`。

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use screen_adapter_api::{AdapterError, PortCandidate, Transport};
use screen_core::TransportKind;

/// `by-id` 文件名前缀：图灵智显 3.5 英寸屏。
pub const DEVICE_BY_ID_PREFIX: &str = "usb-Turing_UsbMonitor_USB35INCHIPSV2";

/// `by-id` 目录。测试时可替换为临时目录。
const BY_ID_DIR: &str = "/dev/serial/by-id";

/// 串口参数：115200 8N1、无流控位翻转前的基线（ADR-46 D5：`CLOCAL` + `CRTSCTS`）。
const SERIAL_ARGS: [&str; 10] = [
    "115200", "cs8", "-cstopb", "-parenb", "clocal", "crtscts", "raw", "-echo", "-echoe", "-echok",
];

/// 读超时：`min 0 time 1` = 无数据立即返回，最多等 100ms。
const READ_TIMEOUT_ARGS: [&str; 3] = ["min", "0", "time"];

/// 阻塞式串口传输。独占持有文件句柄，写满一帧期间不与其他线程共享。
pub struct PosixSerialTransport {
    file: Option<File>,
    path: Option<PathBuf>,
}

impl Default for PosixSerialTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl PosixSerialTransport {
    pub fn new() -> Self {
        Self {
            file: None,
            path: None,
        }
    }

    pub fn is_open(&self) -> bool {
        self.file.is_some()
    }

    /// 在指定目录下枚举匹配的设备（生产用 [`BY_ID_DIR`]，测试传临时目录）。
    fn enumerate_dir(dir: &Path) -> Result<Vec<PortCandidate>, AdapterError> {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            // 目录不存在 = 没插设备，不是错误
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(AdapterError::Io(format!("{}: {err}", dir.display()))),
        };

        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| AdapterError::Io(e.to_string()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(DEVICE_BY_ID_PREFIX) {
                continue;
            }
            let link = entry.path();
            // by-id 是符号链接；打开真实节点更稳定，也便于日志排查
            let real = std::fs::canonicalize(&link).unwrap_or_else(|_| link.clone());
            out.push(PortCandidate {
                key: link.to_string_lossy().into_owned(),
                description: name.clone(),
                transport: TransportKind::Cdc,
                stable_id: Some(name),
                open_path: Some(real.to_string_lossy().into_owned()),
            });
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        Ok(out)
    }

    /// 用 `stty` 配置波特率与线路参数。失败说明设备不可用（权限/被占用/不支持）。
    fn configure(path: &Path) -> Result<(), AdapterError> {
        let mut args: Vec<String> = Vec::new();
        args.push("-F".to_string());
        args.push(path.to_string_lossy().into_owned());
        args.extend(SERIAL_ARGS.iter().map(|s| s.to_string()));
        args.extend(READ_TIMEOUT_ARGS.iter().map(|s| s.to_string()));
        args.push("1".to_string());

        let output = Command::new("stty")
            .args(&args)
            .output()
            .map_err(|e| AdapterError::Io(format!("无法执行 stty：{e}")))?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(AdapterError::Io(format!(
                "stty 配置失败 {}：{}",
                path.display(),
                if err.is_empty() {
                    output.status.to_string()
                } else {
                    err
                }
            )));
        }
        Ok(())
    }
}

impl Transport for PosixSerialTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::Cdc
    }

    fn enumerate(&mut self) -> Result<Vec<PortCandidate>, AdapterError> {
        Self::enumerate_dir(Path::new(BY_ID_DIR))
    }

    fn open(&mut self, candidate: &PortCandidate) -> Result<(), AdapterError> {
        if self.file.is_some() {
            return Err(AdapterError::Busy);
        }
        let path = candidate
            .open_path
            .as_deref()
            .ok_or(AdapterError::Unsupported("候选设备缺少打开路径"))?;
        let path = PathBuf::from(path);

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|err| match err.kind() {
                std::io::ErrorKind::PermissionDenied => AdapterError::Io(format!(
                    "{}: 权限不足（需要 udev 规则授予 0660）",
                    path.display()
                )),
                std::io::ErrorKind::NotFound => AdapterError::Disconnected,
                _ => AdapterError::Io(format!("{}: {err}", path.display())),
            })?;

        // 配置失败时立即释放句柄，避免半初始化状态占住设备
        if let Err(err) = Self::configure(&path) {
            drop(file);
            return Err(err);
        }

        self.file = Some(file);
        self.path = Some(path);
        Ok(())
    }

    fn write(&mut self, bytes: &[u8], _timeout_ms: u32) -> Result<usize, AdapterError> {
        let file = self.file.as_mut().ok_or(AdapterError::Disconnected)?;
        // 串口写是阻塞的；调用方（适配器）已用 deadline 控制整体时长
        match file.write_all(bytes) {
            Ok(()) => Ok(bytes.len()),
            Err(err) => Err(map_write_error(err)),
        }
    }

    fn read(&mut self, buf: &mut [u8], _timeout_ms: u32) -> Result<usize, AdapterError> {
        let file = self.file.as_mut().ok_or(AdapterError::Disconnected)?;
        match file.read(buf) {
            // `min 0 time 1`：无数据时返回 0，语义为超时
            Ok(0) => Err(AdapterError::Timeout),
            Ok(n) => Ok(n),
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Err(AdapterError::Timeout),
            Err(err) => Err(map_write_error(err)),
        }
    }

    fn close(&mut self) {
        self.file = None;
        self.path = None;
    }
}

fn map_write_error(err: std::io::Error) -> AdapterError {
    match err.kind() {
        // USB 被拔出时 Linux 返回 EIO / ENXIO，统一按断开处理
        std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::NotFound
        | std::io::ErrorKind::NotConnected => AdapterError::Disconnected,
        _ => AdapterError::Io(err.to_string()),
    }
}

/// 设备插拔事件，语义与 Windows 版一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceEvent {
    Arrival,
    Removal,
    Other,
}

/// Linux 侧的插拔监视：按需重新枚举 `by-id` 目录并比较结果。
///
/// 不注册 inotify/udev 监听：NAS 上插拔是小概率事件，主循环每秒调用一次
/// `try_recv` 的成本只是一次 `read_dir`，比多一条常驻 fd 更简单可靠。
/// 接口签名与 Windows 版保持一致（内部状态用 `Cell` 承载，因此都是 `&self`）。
pub struct DeviceWatcher {
    last_present: std::cell::Cell<Option<bool>>,
}

impl DeviceWatcher {
    pub fn register() -> Result<Self, AdapterError> {
        Ok(Self {
            last_present: std::cell::Cell::new(None),
        })
    }

    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<DeviceEvent> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(event) = self.try_recv() {
                return Some(event);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    pub fn try_recv(&self) -> Option<DeviceEvent> {
        let present = PosixSerialTransport::enumerate_dir(Path::new(BY_ID_DIR))
            .map(|found| !found.is_empty())
            .unwrap_or(false);
        match self.last_present.get() {
            Some(prev) if prev == present => None,
            Some(_) => {
                self.last_present.set(Some(present));
                Some(if present {
                    DeviceEvent::Arrival
                } else {
                    DeviceEvent::Removal
                })
            }
            None => {
                self.last_present.set(Some(present));
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_by_id_dir_is_not_an_error() {
        let dir = std::env::temp_dir().join("hetao-nonexistent-by-id-dir");
        let _ = std::fs::remove_dir_all(&dir);
        let found = PosixSerialTransport::enumerate_dir(&dir).expect("目录不存在应视为无设备");
        assert!(found.is_empty());
    }

    #[test]
    fn enumerate_filters_unrelated_links() {
        let dir = std::env::temp_dir().join("hetao-by-id-filter");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");

        // 只建普通文件代替符号链接：枚举只按文件名过滤，不要求能解析
        std::fs::write(dir.join(format!("{DEVICE_BY_ID_PREFIX}-if00")), b"").expect("write match");
        std::fs::write(dir.join("usb-Other_Device-if00"), b"").expect("write other");

        let found = PosixSerialTransport::enumerate_dir(&dir).expect("enumerate");
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].stable_id.as_deref(),
            Some(format!("{DEVICE_BY_ID_PREFIX}-if00").as_str())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_without_path_is_rejected() {
        let mut transport = PosixSerialTransport::new();
        let candidate = PortCandidate {
            key: "k".into(),
            description: "d".into(),
            transport: TransportKind::Cdc,
            stable_id: None,
            open_path: None,
        };
        assert!(matches!(
            transport.open(&candidate),
            Err(AdapterError::Unsupported(_))
        ));
    }

    #[test]
    fn write_before_open_is_disconnected() {
        let mut transport = PosixSerialTransport::new();
        let mut buf = [0u8; 4];
        assert_eq!(
            transport.write(&[1, 2], 100),
            Err(AdapterError::Disconnected)
        );
        assert_eq!(
            transport.read(&mut buf, 100),
            Err(AdapterError::Disconnected)
        );
    }

    #[test]
    fn missing_device_file_maps_to_disconnected() {
        let mut transport = PosixSerialTransport::new();
        let candidate = PortCandidate {
            key: "k".into(),
            description: "d".into(),
            transport: TransportKind::Cdc,
            stable_id: None,
            open_path: Some("/dev/definitely-not-a-serial-port".into()),
        };
        assert_eq!(transport.open(&candidate), Err(AdapterError::Disconnected));
    }
}
