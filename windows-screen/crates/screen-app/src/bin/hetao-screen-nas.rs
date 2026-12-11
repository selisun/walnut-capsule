//! `hetao-screen-nas` 入口：NAS 端（Linux/aarch64）小屏驱动进程。
//!
//! 与 Windows 的 `hetao-screen` 独立：不连 IPC、不读 NAS Token，
//! 数据全部来自本机 `/proc`，串口走 `/dev/serial/by-id`。
//!
//! 用法：
//! ```text
//! hetao-screen-nas [--config <path>] [--seconds <n>] [--tick-ms <n>]
//! ```

use std::path::PathBuf;
use std::process::ExitCode;

use screen_app::nas::{self, NasOptions};

const HELP: &str = "\
hetao-screen-nas — NAS 端小屏驱动

用法：
  hetao-screen-nas [选项]

选项：
  --config <path>   配置文件路径（默认 /etc/hetao-capsule/screen/config.toml）
  --seconds <n>     运行 n 秒后退出（默认常驻）
  --tick-ms <n>     主循环节拍毫秒（默认跟随配置的 refresh_secs）
  -h, --help        显示本帮助
";

fn parse_args<I: Iterator<Item = String>>(mut args: I) -> Result<Option<NasOptions>, String> {
    let mut options = NasOptions::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--config" => {
                let value = args.next().ok_or("--config 缺少路径")?;
                options.config_path = Some(PathBuf::from(value));
            }
            "--seconds" => {
                let value = args.next().ok_or("--seconds 缺少数值")?;
                options.run_seconds = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| format!("--seconds 非法：{value}"))?,
                );
            }
            "--tick-ms" => {
                let value = args.next().ok_or("--tick-ms 缺少数值")?;
                options.tick_ms = value
                    .parse::<u64>()
                    .map_err(|_| format!("--tick-ms 非法：{value}"))?;
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }
    Ok(Some(options))
}

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    let options = match parse_args(std::env::args().skip(1)) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            eprintln!("参数错误：{err}");
            eprintln!("{HELP}");
            return ExitCode::from(2);
        }
    };

    // 日志与 config 同级，便于随 FPK 一起排查
    let log_file = options
        .config_path
        .clone()
        .or_else(screen_app::default_config_path)
        .and_then(|p| p.parent().map(|dir| dir.join("hetao-screen-nas.log")));
    screen_app::logging::init("info", log_file);

    match nas::run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("hetao-screen-nas 仅在 Linux（NAS）上可用；Windows 请使用 hetao-screen");
    ExitCode::FAILURE
}
