//! Windows 资源（应用图标 + 版本信息）链接。
//!
//! 优先用 MSYS2 的 windres 现场编译 .rc（图标 + VERSIONINFO，版本取本包版本号）；
//! 路径含中文时 windres（窄字符程序）可能打不开，因此统一在 ASCII 临时目录里编译，
//! 再把产物拷回 OUT_DIR。windres 缺失或失败时退回 assets/icon.syso（仅图标），
//! 保证任何环境都能构建，只是 exe 缺少版本信息。
//!
//! x86_64-pc-windows-gnu + lld 能直接吃 COFF 目标里的 .rsrc 段，无需 rc.exe。

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.syso");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_version_resource();
    }
    embed_setup_core();
}

fn embed_version_resource() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let icon = manifest.join("assets/icon.ico");
    let fallback = manifest.join("assets/icon.syso");
    let windres = PathBuf::from(r"C:\msys64\mingw64\bin\windres.exe");

    if icon.is_file() && windres.is_file() {
        match compile_rc(&icon, &windres) {
            Some(obj) => {
                println!("cargo:rustc-link-arg={}", obj.display());
                return;
            }
            None => {
                println!(
                    "cargo:warning=windres 编译版本资源失败，退回 icon.syso（exe 将缺少版本信息）"
                );
            }
        }
    } else {
        println!("cargo:warning=未找到 windres 或 assets/icon.ico，exe 将缺少版本信息");
    }
    if fallback.exists() {
        println!("cargo:rustc-link-arg={}", fallback.display());
    }
}

fn rc_version() -> (u16, u16, u16) {
    let v = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let mut it = v.split('.').map(|p| p.parse::<u16>().unwrap_or(0));
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

fn compile_rc(icon: &Path, windres: &Path) -> Option<PathBuf> {
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").ok()?);
    // 固定目录名便于调试；每次编译前清空，结束后删除。
    let work = std::env::temp_dir().join("hetao-capsule-rc");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).ok()?;
    std::fs::copy(icon, work.join("icon.ico")).ok()?;

    let (a, b, c) = rc_version();
    let ver = format!("{a},{b},{c},0");
    let text = format!(
        r#"1 ICON "icon.ico"

1 VERSIONINFO
FILEVERSION {ver}
PRODUCTVERSION {ver}
FILEOS 0x4L
FILETYPE 0x1L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "080404b0"
    BEGIN
      VALUE "CompanyName", "蓝胖纸"
      VALUE "FileDescription", "核桃胶囊"
      VALUE "FileVersion", "{a}.{b}.{c}"
      VALUE "InternalName", "hetao-capsule"
      VALUE "LegalCopyright", "Copyright (C) 2026 蓝胖纸"
      VALUE "OriginalFilename", "hetao-capsule.exe"
      VALUE "ProductName", "核桃胶囊"
      VALUE "ProductVersion", "{a}.{b}.{c}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x804, 1200
  END
END
"#
    );
    std::fs::write(work.join("version.rc"), text).ok()?;

    let bin_dir = windres.parent()?.to_string_lossy().to_string();
    let path = format!("{};{}", bin_dir, std::env::var("PATH").unwrap_or_default());
    let status = Command::new(windres)
        .current_dir(&work)
        .env("PATH", path)
        .args([
            "-c",
            "65001",
            "-O",
            "coff",
            "-i",
            "version.rc",
            "-o",
            "version.o",
        ])
        .status()
        .ok()?;

    let built = work.join("version.o");
    let result = if status.success() && built.metadata().map(|m| m.len() > 0).unwrap_or(false) {
        let obj = out_dir.join("version-res.o");
        std::fs::copy(&built, &obj).ok().map(|_| obj)
    } else {
        None
    };
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// 把 Inno 核心安装包复制到 OUT_DIR，供 setup_ui 内嵌，最终对外只发布一个安装器。
///
/// 核心不存在时写 0 字节占位，保证任何时刻 `cargo build` 都能通过；
/// setup_ui 在运行时发现内嵌为空会回退到同目录的 core 文件（调试用）。
fn embed_setup_core() {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let core = manifest.join("installer/output/hetao-capsule-setup-core.exe");
    let out =
        std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("setup-core.bin");
    println!("cargo:rerun-if-changed={}", core.display());
    if core.is_file() {
        if std::fs::copy(&core, &out).is_err() {
            let _ = std::fs::write(&out, b"");
        }
    } else {
        let _ = std::fs::write(&out, b"");
    }
}
