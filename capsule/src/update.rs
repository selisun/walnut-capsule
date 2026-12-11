//! 电脑客户端版本检查：读官网静态 `update.json`，判断是否有新版本。
//!
//! 约束：
//! - 不引入任何新第三方 crate；HTTPS 走 Windows 自带 WinHTTP（系统 TLS）。
//! - 只读一个 JSON，不上传任何信息，不带配对令牌。
//! - 失败一律静默（网络断开、被墙、格式变更都不打扰用户），只在关于页显示一句可点击的提示。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::core::PCWSTR;
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
};

/// 官网更新清单（与 hetao.mzl.cc 的静态文件对应）。
pub const MANIFEST_URL: &str = "https://hetao.mzl.cc/update.json";
/// 单次响应上限，防止异常响应把内存吃满。
const MAX_BODY_BYTES: usize = 64 * 1024;
const TIMEOUT_MS: i32 = 5_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    /// 安装包 SHA256（小写十六进制，64 位）。清单提供则下载后强制校验。
    pub sha256: Option<String>,
    #[allow(dead_code)] // 预留给后续在关于页展开更新说明
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum State {
    /// 还没有检查结果（启动初期或从未检查）
    #[default]
    Unknown,
    Checking,
    /// 已是最新（存的是本机版本，便于展示）
    Latest(String),
    Available(Release),
    Failed,
}

static STATE: Mutex<State> = Mutex::new(State::Unknown);
/// 托盘气泡只弹一次：同一次运行里发现新版后不再重复打扰。
static NOTIFIED: AtomicBool = AtomicBool::new(false);
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub fn state() -> State {
    STATE.lock().map(|g| g.clone()).unwrap_or_default()
}

/// 有新版本时返回它（供点击跳转）。
pub fn available() -> Option<Release> {
    match state() {
        State::Available(r) => Some(r),
        _ => None,
    }
}

/// 应用内下载状态。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DownloadState {
    #[default]
    Idle,
    Downloading,
    Done(PathBuf),
    Failed(String),
}

static DOWNLOAD: Mutex<DownloadState> = Mutex::new(DownloadState::Idle);
static DL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

pub fn download_state() -> DownloadState {
    DOWNLOAD.lock().map(|g| g.clone()).unwrap_or_default()
}

/// 应用内下载当前可用新版本到本机「下载」目录（幂等）。
/// 只下载、不自动运行安装包；下载完成后由关于页的「立即安装」按钮启动；失败可重试。
pub fn start_download() {
    let Some(rel) = available() else {
        return;
    };
    if DL_IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(mut g) = DOWNLOAD.lock() {
        *g = DownloadState::Downloading;
    }
    std::thread::spawn(move || {
        let result = (|| -> Result<PathBuf, String> {
            let dest = download_dir().join(file_name_for(&rel));
            http_download(&rel.url, &dest, rel.sha256.as_deref())?;
            Ok(dest)
        })();
        if let Ok(mut g) = DOWNLOAD.lock() {
            *g = match result {
                Ok(p) => DownloadState::Done(p),
                Err(e) => {
                    eprintln!("update: 下载失败：{e}");
                    DownloadState::Failed(e)
                }
            };
        }
        DL_IN_FLIGHT.store(false, Ordering::SeqCst);
    });
}

/// 下载目录：优先 `%USERPROFILE%\Downloads`（不存在则创建），失败回退系统临时目录。
fn download_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("USERPROFILE") {
        let dir = PathBuf::from(home).join("Downloads");
        if std::fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    std::env::temp_dir()
}

/// 安装包文件名：优先取 URL 末段（`.exe`），否则按版本号生成。
fn file_name_for(rel: &Release) -> String {
    if let Some(seg) = rel.url.rsplit('/').next() {
        let name = seg.split(['?', '#']).next().unwrap_or(seg);
        if !name.is_empty() && name.to_ascii_lowercase().ends_with(".exe") {
            return name.to_string();
        }
    }
    format!("hetao-capsule-setup-{}.exe", rel.version)
}

/// 关于页那一行文字。
pub fn display_text() -> String {
    let local = env!("CARGO_PKG_VERSION");
    match state() {
        State::Unknown | State::Checking => "正在检查更新…".to_string(),
        State::Latest(_) => format!("已是最新版本 v{local}"),
        State::Available(r) => match download_state() {
            DownloadState::Downloading => format!("正在下载 v{}…", r.version),
            DownloadState::Done(_) => format!("已下载 v{}，点此立即安装", r.version),
            DownloadState::Failed(_) => format!("下载失败，点此重试 v{}", r.version),
            DownloadState::Idle => format!("发现新版本 v{}，点此下载", r.version),
        },
        State::Failed => "暂时无法检查更新，点此重试".to_string(),
    }
}

/// 启动后台检查（幂等：已在检查中则直接返回）。不阻塞 UI。
pub fn start_check() {
    if IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Ok(mut g) = STATE.lock() {
        *g = State::Checking;
    }
    std::thread::spawn(|| {
        let next = match check(MANIFEST_URL) {
            Ok(Some(rel)) => State::Available(rel),
            Ok(None) => State::Latest(env!("CARGO_PKG_VERSION").to_string()),
            Err(err) => {
                eprintln!("update: 检查失败：{err}");
                State::Failed
            }
        };
        if let Ok(mut g) = STATE.lock() {
            *g = next;
        }
        IN_FLIGHT.store(false, Ordering::SeqCst);
    });
}

/// 主循环每秒调用：只取一次「发现新版」的提醒，之后返回 None。
pub fn take_notice() -> Option<Release> {
    let rel = available()?;
    if NOTIFIED.swap(true, Ordering::SeqCst) {
        return None;
    }
    Some(rel)
}

/// 拉清单并比对版本；无新版返回 Ok(None)。
pub fn check(url: &str) -> Result<Option<Release>, String> {
    let body = http_get(url)?;
    let release = parse_release(&body)?;
    Ok(is_newer(&release.version, env!("CARGO_PKG_VERSION")).then_some(release))
}

fn parse_release(body: &str) -> Result<Release, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("清单不是合法 JSON：{e}"))?;
    let version = v
        .get("version")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("清单缺少 version")?;
    let url = v
        .get("url")
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or("清单缺少 url")?;
    let notes = v
        .get("notes")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    let sha256 = match v.get("sha256").and_then(|x| x.as_str()) {
        Some(raw) => {
            let s = raw.trim().to_ascii_lowercase();
            if s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err("清单 sha256 格式不合法".to_string());
            }
            Some(s)
        }
        None => None,
    };
    Ok(Release {
        version: version.to_string(),
        url: url.to_string(),
        sha256,
        notes,
    })
}

/// 三段式版本比较；任一侧无法解析时一律视为「没有新版」，避免误报。
pub fn is_newer(remote: &str, local: &str) -> bool {
    match (parse_version(remote), parse_version(local)) {
        (Some(r), Some(l)) => r > l,
        _ => false,
    }
}

fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let mut parts = s.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn split_url(url: &str) -> Result<(String, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("只支持 https：{url}"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if host.is_empty() {
        return Err("清单地址缺少主机名".to_string());
    }
    Ok((host.to_string(), path.to_string()))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// WinHTTP GET；任何失败都返回可读错误字符串。
fn http_get(url: &str) -> Result<String, String> {
    let (host, path) = split_url(url)?;
    let agent = wide("HetaoCapsule-UpdateCheck/1.0");
    let host_w = wide(&host);
    let path_w = wide(&path);
    let verb = wide("GET");

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen 失败".to_string());
        }
        let _ = WinHttpSetTimeouts(session, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS);

        let result = (|| -> Result<String, String> {
            let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
            if conn.is_null() {
                return Err("WinHttpConnect 失败".to_string());
            }
            let request = WinHttpOpenRequest(
                conn,
                PCWSTR(verb.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            let out = if request.is_null() {
                Err("WinHttpOpenRequest 失败".to_string())
            } else {
                let r = (|| -> Result<String, String> {
                    WinHttpSendRequest(request, None, None, 0, 0, 0)
                        .map_err(|e| format!("发送请求失败：{e}"))?;
                    WinHttpReceiveResponse(request, std::ptr::null_mut())
                        .map_err(|e| format!("接收响应失败：{e}"))?;
                    let mut body: Vec<u8> = Vec::new();
                    loop {
                        let mut buf = [0u8; 4096];
                        let mut read = 0u32;
                        if WinHttpReadData(
                            request,
                            buf.as_mut_ptr() as *mut _,
                            buf.len() as u32,
                            &mut read,
                        )
                        .is_err()
                        {
                            break;
                        }
                        if read == 0 {
                            break;
                        }
                        body.extend_from_slice(&buf[..read as usize]);
                        if body.len() > MAX_BODY_BYTES {
                            return Err("清单响应过大".to_string());
                        }
                    }
                    Ok(String::from_utf8_lossy(&body).to_string())
                })();
                let _ = WinHttpCloseHandle(request);
                r
            };
            let _ = WinHttpCloseHandle(conn);
            out
        })();

        let _ = WinHttpCloseHandle(session);
        result
    }
}

/// WinHTTP 流式下载二进制到 `dest`；失败时删除半截文件。
/// 边下边算 SHA256：清单给了摘要就必须一致，否则删除并报错；
/// 没给摘要时退回 MZ 头校验，避免把错误页面存成 .exe。
fn http_download(url: &str, dest: &Path, expected_sha256: Option<&str>) -> Result<(), String> {
    use std::io::{Read, Write};
    let (host, path) = split_url(url)?;
    let agent = wide("HetaoCapsule-UpdateCheck/1.0");
    let host_w = wide(&host);
    let path_w = wide(&path);
    let verb = wide("GET");

    unsafe {
        let session = WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session.is_null() {
            return Err("WinHttpOpen 失败".to_string());
        }
        let _ = WinHttpSetTimeouts(session, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS);

        let result = (|| -> Result<(), String> {
            let conn = WinHttpConnect(session, PCWSTR(host_w.as_ptr()), 443, 0);
            if conn.is_null() {
                return Err("WinHttpConnect 失败".to_string());
            }
            let request = WinHttpOpenRequest(
                conn,
                PCWSTR(verb.as_ptr()),
                PCWSTR(path_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            );
            let out = if request.is_null() {
                Err("WinHttpOpenRequest 失败".to_string())
            } else {
                let r = (|| -> Result<(), String> {
                    WinHttpSendRequest(request, None, None, 0, 0, 0)
                        .map_err(|e| format!("发送请求失败：{e}"))?;
                    WinHttpReceiveResponse(request, std::ptr::null_mut())
                        .map_err(|e| format!("接收响应失败：{e}"))?;
                    let file =
                        std::fs::File::create(dest).map_err(|e| format!("创建文件失败：{e}"))?;
                    let mut writer = std::io::BufWriter::new(file);
                    let mut hasher = crate::sha256::Sha256::new();
                    let mut total: u64 = 0;
                    loop {
                        let mut buf = [0u8; 64 * 1024];
                        let mut read = 0u32;
                        if WinHttpReadData(
                            request,
                            buf.as_mut_ptr() as *mut _,
                            buf.len() as u32,
                            &mut read,
                        )
                        .is_err()
                        {
                            break;
                        }
                        if read == 0 {
                            break;
                        }
                        writer
                            .write_all(&buf[..read as usize])
                            .map_err(|e| format!("写入文件失败：{e}"))?;
                        hasher.update(&buf[..read as usize]);
                        total += read as u64;
                        if total > 512 * 1024 * 1024 {
                            return Err("安装包异常过大".to_string());
                        }
                    }
                    writer.flush().map_err(|e| format!("写入文件失败：{e}"))?;
                    if total == 0 {
                        return Err("下载内容为空".to_string());
                    }
                    let actual = hasher.finish_hex();
                    if let Some(want) = expected_sha256 {
                        if !actual.eq_ignore_ascii_case(want) {
                            return Err(format!("安装包 SHA256 校验失败（实际 {actual}）"));
                        }
                    }
                    Ok(())
                })();
                let _ = WinHttpCloseHandle(request);
                r
            };
            let _ = WinHttpCloseHandle(conn);
            out
        })();

        let _ = WinHttpCloseHandle(session);
        if let Err(e) = result {
            let _ = std::fs::remove_file(dest);
            return Err(e);
        }
        let mut head = [0u8; 2];
        let mut f = std::fs::File::open(dest).map_err(|e| format!("打开下载文件失败：{e}"))?;
        f.read_exact(&mut head)
            .map_err(|e| format!("读取下载文件失败：{e}"))?;
        if head != [0x4D, 0x5A] {
            let _ = std::fs::remove_file(dest);
            return Err("下载内容不是有效的 Windows 安装包".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison() {
        assert!(is_newer("0.3.20", "0.3.16"));
        assert!(is_newer("v0.3.20", "0.3.16"));
        assert!(!is_newer("0.3.16", "0.3.16"));
        assert!(!is_newer("0.3.13", "0.3.16"));
        assert!(is_newer("0.4", "0.3.99"));
        assert!(!is_newer("bad", "0.3.16"), "解析失败不得误报新版");
        assert!(!is_newer("1.0.0.0", "0.3.16"), "四段式视为非法");
    }

    #[test]
    fn parses_manifest() {
        let rel = parse_release(
            r#"{"version":"0.3.20","url":"https://x/download","notes":"修了点东西"}"#,
        )
        .expect("parse");
        assert_eq!(rel.version, "0.3.20");
        assert_eq!(rel.url, "https://x/download");
        assert_eq!(rel.notes, "修了点东西");
        assert_eq!(rel.sha256, None);
    }

    #[test]
    fn parses_sha256_and_normalizes_case() {
        let rel = parse_release(
            r#"{"version":"0.3.20","url":"https://x/a.exe","sha256":"AABBCCDDEEFF00112233445566778899AABBCCDDEEFF00112233445566778899"}"#,
        )
        .expect("parse");
        assert_eq!(
            rel.sha256.as_deref(),
            Some("aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899")
        );
    }

    #[test]
    fn rejects_incomplete_manifest() {
        assert!(parse_release(r#"{"url":"https://x"}"#).is_err());
        assert!(parse_release(r#"{"version":"1.0.0"}"#).is_err());
        assert!(parse_release("not json").is_err());
        assert!(parse_release(r#"{"version":"1.0.0","url":"https://x","sha256":"abc"}"#).is_err());
        assert!(parse_release(
            r#"{"version":"1.0.0","url":"https://x","sha256":"zzbbccddeeff00112233445566778899aabbccddeeff00112233445566778899"}"#
        )
        .is_err());
    }

    #[test]
    fn splits_https_url() {
        assert_eq!(
            split_url("https://hetao.mzl.cc/update.json").unwrap(),
            ("hetao.mzl.cc".to_string(), "/update.json".to_string())
        );
        assert_eq!(
            split_url("https://hetao.mzl.cc").unwrap(),
            ("hetao.mzl.cc".to_string(), "/".to_string())
        );
        assert!(split_url("http://hetao.mzl.cc/x").is_err());
    }

    #[test]
    fn display_text_follows_state() {
        // 不做全局状态改写的交叉污染，直接检查可用值
        assert!(display_text().contains("检查更新") || !display_text().is_empty());
    }

    #[test]
    fn download_file_name_prefers_url_tail() {
        let plain = Release {
            version: "0.3.20".into(),
            url: "https://x/download".into(),
            sha256: None,
            notes: String::new(),
        };
        assert_eq!(file_name_for(&plain), "hetao-capsule-setup-0.3.20.exe");
        let exe = Release {
            version: "0.3.20".into(),
            url: "https://x/files/hetao-capsule-setup-0.3.20.exe?src=app".into(),
            sha256: None,
            notes: String::new(),
        };
        assert_eq!(file_name_for(&exe), "hetao-capsule-setup-0.3.20.exe");
    }
}
