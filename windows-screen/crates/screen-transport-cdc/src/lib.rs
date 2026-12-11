//! CDC/串口传输实现。
//!
//! - Windows：SetupAPI 枚举 + `CreateFileW`/`DCB`/超时/同步读写（阶段 A 批准的七项 feature）。
//! - Linux（NAS 端）：`/dev/serial/by-id` 枚举 + `stty` 配置 + `std::fs` 读写，
//!   不引入任何第三方 crate，也不手写 `termios` 结构体（避免架构间布局差异）。
//!
//! `Security` 与 `System_IO` 仅用于 `CreateFileW`/`ReadFile`/`WriteFile` 的编译门控，
//! 不实现 ACL、身份验证或异步 IO。

#[cfg(windows)]
mod enumerate;
#[cfg(windows)]
pub mod port;
#[cfg(windows)]
pub mod watch;

#[cfg(windows)]
pub use port::{map_win32_code, CdcTransport, FlushReport};
#[cfg(windows)]
pub use watch::{DeviceEvent, DeviceWatcher};

#[cfg(target_os = "linux")]
pub mod posix;
#[cfg(target_os = "linux")]
pub use posix::{DeviceEvent, DeviceWatcher, PosixSerialTransport, DEVICE_BY_ID_PREFIX};

/// 非 Windows、非 Linux 平台只提供空事件类型，保证依赖方可以编译。
#[cfg(not(any(windows, target_os = "linux")))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceEvent {
    Other,
}

#[cfg(test)]
mod api_probe {
    //! 最小编译验证：确认阶段 A 七项 feature 下这些 API/类型可导入。
    #[cfg(windows)]
    #[test]
    fn approved_stage_a_apis_import() {
        use windows::core::PCWSTR;
        use windows::Win32::Devices::Communication::{
            GetCommState, SetCommState, SetCommTimeouts, COMMTIMEOUTS, DCB,
        };
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Storage::FileSystem::{CreateFileW, ReadFile, WriteFile};

        let _ = std::mem::size_of::<DCB>();
        let _ = std::mem::size_of::<COMMTIMEOUTS>();
        let _: unsafe fn(
            PCWSTR,
            u32,
            windows::Win32::Storage::FileSystem::FILE_SHARE_MODE,
            Option<*const windows::Win32::Security::SECURITY_ATTRIBUTES>,
            windows::Win32::Storage::FileSystem::FILE_CREATION_DISPOSITION,
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
            HANDLE,
        ) -> windows::core::Result<HANDLE> = CreateFileW::<PCWSTR, HANDLE>;
        let _: unsafe fn(
            HANDLE,
            Option<&mut [u8]>,
            Option<*mut u32>,
            Option<*mut windows::Win32::System::IO::OVERLAPPED>,
        ) -> windows::core::Result<()> = ReadFile::<HANDLE>;
        let _: unsafe fn(
            HANDLE,
            Option<&[u8]>,
            Option<*mut u32>,
            Option<*mut windows::Win32::System::IO::OVERLAPPED>,
        ) -> windows::core::Result<()> = WriteFile::<HANDLE>;
        let _: unsafe fn(HANDLE, *mut DCB) -> windows::core::Result<()> = GetCommState::<HANDLE>;
        let _: unsafe fn(HANDLE, *const DCB) -> windows::core::Result<()> = SetCommState::<HANDLE>;
        let _: unsafe fn(HANDLE, *const COMMTIMEOUTS) -> windows::core::Result<()> =
            SetCommTimeouts::<HANDLE>;
    }
}
