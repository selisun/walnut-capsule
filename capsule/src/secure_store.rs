//! 飞牛统一网关会话凭据的安全存储。
//!
//! 使用 Windows DPAPI（当前用户作用域）加密后存放在
//! `%APPDATA%\hetao-capsule\gateway_session.bin`，不写明文配置、不写程序目录、
//! 不打印凭据内容。会话与目标网关地址绑定，切换地址后旧会话不会被误用。

use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};

const MAGIC: &[u8] = b"HTGS1";
const SESSION_VERSION: u8 = 1;

/// 一条可供桌面端独立使用的飞牛统一网关会话（Cookie 形式）。
/// 不要派生 Debug：避免意外把 Cookie 打进日志。
#[derive(Clone, PartialEq, Eq)]
pub struct GatewaySession {
    pub target: String,
    pub cookie: String,
}

#[derive(Serialize, Deserialize)]
struct StoredSession {
    version: u8,
    target: String,
    cookie: String,
}

pub fn normalize_target(target: &str) -> String {
    target.trim().trim_end_matches('/').to_string()
}

fn store_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hetao-capsule")
}

pub fn store_path() -> PathBuf {
    store_dir().join("gateway_session.bin")
}

fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    let mut input = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &mut input,
            PCWSTR::null(),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("DPAPI 加密失败（{e}）"))?;
        let data = if output.pbData.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        if !output.pbData.is_null() {
            LocalFree(HLOCAL(output.pbData as *mut c_void));
        }
        Ok(data)
    }
}

fn unprotect_bytes(encrypted: &[u8]) -> Result<Vec<u8>, String> {
    let mut input = CRYPT_INTEGER_BLOB {
        cbData: encrypted.len() as u32,
        pbData: encrypted.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &mut input,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(|e| format!("DPAPI 解密失败（{e}）"))?;
        let data = if output.pbData.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec()
        };
        if !output.pbData.is_null() {
            LocalFree(HLOCAL(output.pbData as *mut c_void));
        }
        Ok(data)
    }
}

fn save_to(path: &Path, session: &GatewaySession) -> Result<(), String> {
    let target = normalize_target(&session.target);
    let cookie = session.cookie.trim().to_string();
    if target.is_empty() || cookie.is_empty() {
        return Err("拒绝保存空的网关会话".to_string());
    }
    let stored = StoredSession {
        version: SESSION_VERSION,
        target,
        cookie,
    };
    let plain = serde_json::to_vec(&stored).map_err(|e| format!("会话序列化失败：{e}"))?;
    let encrypted = protect_bytes(&plain)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("创建凭据目录失败：{e}"))?;
    }
    let mut buf = Vec::with_capacity(MAGIC.len() + encrypted.len());
    buf.extend_from_slice(MAGIC);
    buf.extend_from_slice(&encrypted);
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &buf).map_err(|e| format!("写入凭据失败：{e}"))?;
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        std::fs::rename(&tmp, path).map_err(|e| format!("保存凭据失败：{e}"))?;
    }
    Ok(())
}

fn load_from(path: &Path) -> Option<GatewaySession> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() <= MAGIC.len() || !bytes.starts_with(MAGIC) {
        return None;
    }
    let plain = unprotect_bytes(&bytes[MAGIC.len()..]).ok()?;
    let stored: StoredSession = serde_json::from_slice(&plain).ok()?;
    if stored.version != SESSION_VERSION {
        return None;
    }
    let target = normalize_target(&stored.target);
    let cookie = stored.cookie.trim().to_string();
    if target.is_empty() || cookie.is_empty() {
        return None;
    }
    Some(GatewaySession { target, cookie })
}

fn clear_at(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// 把短文本（如配对令牌）用 DPAPI 加密成 `dpapi:<hex>`，用于配置文件中避免明文落盘。
pub fn protect_text(plain: &str) -> Option<String> {
    if plain.is_empty() {
        return None;
    }
    let enc = protect_bytes(plain.as_bytes()).ok()?;
    let mut out = String::with_capacity(6 + enc.len() * 2);
    out.push_str("dpapi:");
    for b in enc {
        out.push_str(&format!("{b:02x}"));
    }
    Some(out)
}

/// 解密 `protect_text` 生成的 `dpapi:<hex>`；格式不对或解密失败返回 None。
pub fn unprotect_text(stored: &str) -> Option<String> {
    let hex = stored.strip_prefix("dpapi:")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    for pair in raw.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        bytes.push(((hi << 4) | lo) as u8);
    }
    String::from_utf8(unprotect_bytes(&bytes).ok()?).ok()
}

pub fn save(session: &GatewaySession) -> Result<(), String> {
    save_to(&store_path(), session)
}

pub fn load() -> Option<GatewaySession> {
    load_from(&store_path())
}

/// 取指定网关地址对应的会话 Cookie；地址不匹配返回 None。
pub fn load_for(target: &str) -> Option<String> {
    let session = load()?;
    if session.target == normalize_target(target) {
        Some(session.cookie)
    } else {
        None
    }
}

pub fn clear() {
    clear_at(&store_path());
}

/// 仅当存储中的会话属于该目标地址时才清除，避免误删另一个网关的会话。
pub fn clear_for(target: &str) {
    match load() {
        Some(session) if session.target == normalize_target(target) => clear(),
        Some(_) => {}
        // 文件损坏/无法解密时直接清掉，避免残留不可用凭据
        None => clear(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_file(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "hetao_secure_store_test_{}_{}_{}.bin",
            std::process::id(),
            tag,
            N.fetch_add(1, Ordering::Relaxed)
        ))
    }

    #[test]
    fn dpapi_roundtrips_bytes() {
        let plain = b"gateway session payload";
        let enc = protect_bytes(plain).unwrap();
        assert_ne!(enc, plain);
        assert_eq!(unprotect_bytes(&enc).unwrap(), plain);
    }

    #[test]
    fn session_file_is_encrypted_and_roundtrips() {
        let path = temp_file("roundtrip");
        let session = GatewaySession {
            target: "https://demo.5ddd.com/app/hetaocapsule/".into(),
            cookie: "ost=secret-value-123".into(),
        };
        save_to(&path, &session).unwrap();
        let raw = std::fs::read(&path).unwrap();
        assert!(raw.starts_with(MAGIC));
        // 文件内容不能出现明文 Cookie
        assert!(!raw
            .windows(session.cookie.len())
            .any(|w| w == session.cookie.as_bytes()));
        let loaded = load_from(&path).unwrap();
        assert_eq!(loaded.target, "https://demo.5ddd.com/app/hetaocapsule");
        assert_eq!(loaded.cookie, session.cookie);
        clear_at(&path);
        assert!(load_from(&path).is_none());
    }

    #[test]
    fn corrupted_or_foreign_file_is_rejected() {
        let path = temp_file("bad");
        std::fs::write(&path, b"not a session file").unwrap();
        assert!(load_from(&path).is_none());
        clear_at(&path);
        let path2 = temp_file("badmagic");
        let mut buf = Vec::from(MAGIC);
        buf.extend_from_slice(b"garbage-cipher");
        std::fs::write(&path2, &buf).unwrap();
        assert!(load_from(&path2).is_none());
        clear_at(&path2);
    }

    #[test]
    fn rejects_empty_session() {
        let path = temp_file("empty");
        let empty_cookie = GatewaySession {
            target: "https://a.example/app/x".into(),
            cookie: String::new(),
        };
        assert!(save_to(&path, &empty_cookie).is_err());
        let empty_target = GatewaySession {
            target: String::new(),
            cookie: "ost=x".into(),
        };
        assert!(save_to(&path, &empty_target).is_err());
    }

    #[test]
    fn target_normalization_matches_slashes() {
        assert_eq!(
            normalize_target(" https://a.example/app/x/ "),
            "https://a.example/app/x"
        );
    }
}
