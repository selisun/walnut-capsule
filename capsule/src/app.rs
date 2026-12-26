//! 主窗口：无边框置顶、层叠透明 DIB、系统托盘。
//!
//! 架构：
//!   - 1 个 DWM 顶层窗口（WS_POPUP、WS_EX_TOPMOST、WS_EX_LAYERED），
//!     全部绘制由 tiny-skia → DIB → UpdateLayeredWindow 完成；
//!   - 鼠标拖动：WM_LBUTTONDOWN 捕获 → WM_MOUSEMOVE 移动 → WM_LBUTTONUP；
//!     移动距离 < 4px 视为点击，触发展开/收起；
//!   - 展开时 SetActiveWindow 以接收 Esc / WM_KILLFOCUS（点击外部收起）。

use crate::config::{CardVis, Config};
use crate::data::*;
use crate::font::Font;
use crate::ui::capsule_view::{self, CapsuleView};
use crate::ui::View;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::raw::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, RwLock};
use std::time::Instant;

#[allow(dead_code)]
pub(crate) fn dbg_log(s: &str) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let path = std::env::var("HETAO_CAPSULE_DEBUG_LOG").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join("htc_debug.log")
            .to_string_lossy()
            .into_owned()
    });
    let _ = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut f| writeln!(f, "{}.{:03} {}", t.as_secs() % 10000, t.subsec_millis(), s));
}
use windows::core::PCWSTR;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::Networking::WinSock::{WSAStartup, WSADATA};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// 鼠标离开窗口（部分 feature 组合下该常量不导出，这里直接给出值）。
const WM_MOUSELEAVE: u32 = 0x02A3;
/// 设置窗内「透明度滑条被拖动」的自定义消息（滑条子类 → 父窗口）。
const WM_SETTINGS_OPACITY: u32 = 0x0400 + 1; // WM_APP + 1
/// 设置窗内「悬停提示图标」显示 / 隐藏气泡（图标子类 → 父窗口）。
const WM_SETTINGS_HINT_SHOW: u32 = 0x0400 + 2;
const WM_SETTINGS_HINT_HIDE: u32 = 0x0400 + 3;
/// 透明度滑条松手：父窗口把当前选项落盘（拖动过程中只做即时预览，避免频繁写盘）
const WM_SETTINGS_OPACITY_DONE: u32 = 0x0400 + 4;
/// 小屏亮度滑条拖动 / 松手
const WM_SETTINGS_BRIGHTNESS: u32 = 0x0400 + 5;
const WM_SETTINGS_BRIGHTNESS_DONE: u32 = 0x0400 + 6;
/// 自绘滚动条拖动：把新的滚动偏移发给父窗口（胶囊主题 / 小屏主题各一）
const WM_SETTINGS_CAPTHEME_SCROLL: u32 = 0x0400 + 7;
const WM_SETTINGS_THEME_SCROLL: u32 = 0x0400 + 8;

fn pcwstr(s: &str) -> PCWSTR {
    let v: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    let leaked: &'static [u16] = Box::leak(v.into_boxed_slice());
    PCWSTR(leaked.as_ptr())
}

/// GetProcAddress 用 ANSI 名称。
fn pcstr(s: &str) -> windows::core::PCSTR {
    let v: Vec<u8> = s.bytes().chain(Some(0)).collect();
    let leaked: &'static [u8] = Box::leak(v.into_boxed_slice());
    windows::core::PCSTR(leaked.as_ptr())
}

/// 缓存版画刷：WM_CTLCOLOR* / 自绘里反复用到，每次 CreateSolidBrush 会泄漏 GDI 对象。
fn cached_brush(key: &'static str, color: COLORREF) -> HBRUSH {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<HashMap<&'static str, isize>>> = OnceLock::new();
    let mut g = MAP
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    let v = g
        .entry(key)
        .or_insert_with(|| unsafe { CreateSolidBrush(color).0 as isize });
    HBRUSH(*v as *mut c_void)
}

/// 缓存版 1px 实线画笔（自绘边框 / 折线反复用到，避免 GDI 句柄泄漏）。
fn cached_pen(key: &'static str, color: COLORREF) -> HPEN {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<HashMap<&'static str, isize>>> = OnceLock::new();
    let mut g = MAP
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    let v = g
        .entry(key)
        .or_insert_with(|| unsafe { CreatePen(PS_SOLID, 1, color).0 as isize });
    HPEN(*v as *mut c_void)
}

/// 缓存版宽字符串：用于轮询路径（如每 500ms 查任务栏），避免 pcwstr 反复泄漏。
fn static_pcwstr(s: &'static str) -> PCWSTR {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<HashMap<&'static str, &'static [u16]>>> = OnceLock::new();
    let mut g = MAP
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    let v = g.entry(s).or_insert_with(|| {
        Box::leak(
            s.encode_utf16()
                .chain(Some(0))
                .collect::<Vec<u16>>()
                .into_boxed_slice(),
        )
    });
    PCWSTR(v.as_ptr())
}

fn class_name() -> PCWSTR {
    static WIDE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let v = WIDE.get_or_init(|| "HeTaoCapsule0".encode_utf16().chain(Some(0)).collect());
    PCWSTR(v.as_ptr())
}

fn window_title() -> PCWSTR {
    static WIDE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let v = WIDE.get_or_init(|| "核桃胶囊".encode_utf16().chain(Some(0)).collect());
    PCWSTR(v.as_ptr())
}

/// rsrc 写入 PE 资源的 RT_GROUP_ICON 编号（rsrc 工具固定为 1）。
const APP_ICON_ID: u16 = 1;

/// MAKEINTRESOURCEW：整数资源 ID 转名字指针（windows 0.58 未导出该宏）。
fn make_int_resource(id: u16) -> PCWSTR {
    PCWSTR(id as usize as *const u16)
}

/// 应用图标：(大图标 窗口类/Alt-Tab, 小图标 托盘/标题栏)。
/// 从嵌入 PE 的 ico 资源组按尺寸选取，进程期常驻、LR_SHARED 无需销毁。
fn app_icons() -> (HICON, HICON) {
    // HICON 内含裸指针，不是 Send/Sync，用 Once + static mut 做一次性初始化
    static ONCE: std::sync::Once = std::sync::Once::new();
    static mut ICONS: (HICON, HICON) = HICON_NULL_PAIR;
    unsafe {
        ONCE.call_once(|| {
            let inst = GetModuleHandleW(None).unwrap_or_default();
            let res = make_int_resource(APP_ICON_ID);
            let to_icon = |h: HANDLE| HICON(h.0);
            let big = LoadImageW(
                HINSTANCE(inst.0),
                res,
                IMAGE_ICON,
                0,
                0,
                IMAGE_FLAGS(LR_DEFAULTSIZE.0 | LR_SHARED.0),
            )
            .map(to_icon)
            .unwrap_or_default();
            let (sx, sy) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
            let small = LoadImageW(
                HINSTANCE(inst.0),
                res,
                IMAGE_ICON,
                sx,
                sy,
                IMAGE_FLAGS(LR_SHARED.0),
            )
            .map(to_icon)
            .unwrap_or(big);
            ICONS = (big, small);
        });
        ICONS
    }
}

/// HICON 不能用于 const 构造，用该常量占位初始化 static mut。
const HICON_NULL_PAIR: (HICON, HICON) = (HICON(std::ptr::null_mut()), HICON(std::ptr::null_mut()));

/// 按指定边长取应用图标（ICO 资源组里挑最接近的一档，必要时由系统缩放）。
fn app_icon_at(size: i32) -> HICON {
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let res = make_int_resource(APP_ICON_ID);
        LoadImageW(
            HINSTANCE(inst.0),
            res,
            IMAGE_ICON,
            size,
            size,
            IMAGE_FLAGS(LR_SHARED.0),
        )
        .map(|h| HICON(h.0))
        .unwrap_or_default()
    }
}

/// 小屏主题预览缩略图（192×288，构建期嵌入，按 SCREEN_THEMES 顺序）
const PREVIEW_DARK: &[u8] = include_bytes!("../../tools/nas-screen/preview/dark.png");
const PREVIEW_LIGHT: &[u8] = include_bytes!("../../tools/nas-screen/preview/light.png");
const PREVIEW_BIGNUM_LIGHT: &[u8] = include_bytes!("../assets/preview/bignum-light.png");
const PREVIEW_BIGNUM_DARK: &[u8] = include_bytes!("../assets/preview/bignum-dark.png");
const PREVIEW_PULSECORE_DARK: &[u8] = include_bytes!("../assets/preview/pulsecore-dark.png");
const PREVIEW_PULSECORE_WHITE: &[u8] = include_bytes!("../assets/preview/pulsecore-white.png");
const PREVIEW_L2_RINGS: &[u8] = include_bytes!("../assets/preview/l2-rings.png");
const PREVIEW_L3_MASONRY: &[u8] = include_bytes!("../assets/preview/l3-masonry.png");

/// RGBA 像素 → 32bpp 顶朝下 DIB（STATIC SS_BITMAP 直接贴图用）
fn hbitmap_from_rgba(w: i32, h: i32, rgba: &[u8]) -> HBITMAP {
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0, // BI_RGB
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = null_mut();
        let hbm = CreateDIBSection(
            HDC::default(),
            &bi,
            DIB_RGB_COLORS,
            &mut bits,
            HANDLE(null_mut()),
            0,
        )
        .unwrap_or_default();
        if bits.is_null() || rgba.len() < (w * h * 4) as usize {
            return hbm;
        }
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        for i in (0..dst.len()).step_by(4) {
            dst[i] = rgba[i + 2];
            dst[i + 1] = rgba[i + 1];
            dst[i + 2] = rgba[i];
            dst[i + 3] = 255;
        }
        hbm
    }
}

/// 主题预览位图缓存（进程内只解码一次）
fn screen_preview_bitmaps() -> &'static [isize] {
    use std::sync::OnceLock;
    static B: OnceLock<Vec<isize>> = OnceLock::new();
    B.get_or_init(|| {
        let sources: [&[u8]; 8] = [
            PREVIEW_DARK,
            PREVIEW_BIGNUM_LIGHT,
            PREVIEW_LIGHT,
            PREVIEW_BIGNUM_DARK,
            PREVIEW_PULSECORE_DARK,
            PREVIEW_PULSECORE_WHITE,
            PREVIEW_L2_RINGS,
            PREVIEW_L3_MASONRY,
        ];
        sources
            .iter()
            .map(|png| match tiny_skia::Pixmap::decode_png(png) {
                Ok(p) => {
                    hbitmap_from_rgba(p.width() as i32, p.height() as i32, p.data()).0 as isize
                }
                Err(_) => 0,
            })
            .collect()
    })
}

/// 胶囊主题预览位图缓存（按主题 id，进程内只绘制一次）。
fn capsule_theme_preview_bitmap(theme_id: &str) -> isize {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static C: OnceLock<Mutex<HashMap<String, isize>>> = OnceLock::new();
    let cache = C.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&hbm) = guard.get(theme_id) {
        return hbm;
    }
    let hbm = match crate::ui::theme_preview::capsule_theme_preview(
        theme_id,
        crate::ui::theme_preview::PREVIEW_W,
        crate::ui::theme_preview::PREVIEW_H,
    ) {
        Some(pm) => hbitmap_from_rgba(pm.width() as i32, pm.height() as i32, pm.data()).0 as isize,
        None => 0,
    };
    guard.insert(theme_id.to_string(), hbm);
    hbm
}

/// 任务栏内三环窗口的尺寸（固定到任务栏时的收起态尺寸）。
const CAPSULE_W: u32 = capsule_view::RINGS_W;
/// 初始窗口高度（未固定时药丸胶囊的高度；固定态由三环窗口尺寸决定）。
const CAPSULE_H: u32 = 52;

/// 主入口。阻塞直到进程退出。
pub fn run(mut config: Config) {
    // UIA 客户端需要 COM；UI 线程消息循环本就按 STA 运行，这里初始化一次。
    // 已被别的模式初始化时返回 RPC_E_CHANGED_MODE，忽略即可。
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    // 定时器精度提到 1ms：展开动画与帧节拍更稳，并缩短 UI 线程被高优先级线程
    // 抢占后的最坏等待（默认 15.6ms 粒度下一次抢占就可能让单帧破 6ms 红线）。
    // 本进程空闲时完全阻塞在消息循环，不额外耗 CPU。
    unsafe {
        let _ = timeBeginPeriod(1);
        // UI 线程略提优先级，压低 DWM/其他进程造成的帧内调度抖动；
        // 面板构建线程保持 BELOW_NORMAL，确保光栅化不抢占 UI 帧。
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
    }

    // winsock 首次初始化必须在建窗口之前于本线程同步完成：
    // WSAStartup 会加载 mswsock 并枚举协议目录，若与窗口首显（GDI/IME/TSF/DWM
    // 等系统组件首次初始化）并发，实测会触发系统侧约 68MB 的异常内存提交；
    // 串行预热后该问题消失。
    unsafe {
        let mut wsa: WSADATA = std::mem::zeroed();
        let _ = WSAStartup(0x0202, &mut wsa);
    }

    let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: instance.into(),
        lpszClassName: class_name(),
        hIcon: app_icons().0,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        hbrBackground: HBRUSH(null_mut()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc);
    }

    // 任务栏内三环子窗口使用独立的窗口类（不同 wndproc）。
    let wc_rings = WNDCLASSW {
        lpfnWndProc: Some(rings_wndproc),
        hInstance: instance.into(),
        lpszClassName: rings_class_name(),
        hCursor: unsafe { LoadCursorW(None, IDC_HAND).unwrap_or_default() },
        hbrBackground: HBRUSH(null_mut()),
        ..Default::default()
    };
    unsafe {
        let _ = RegisterClassW(&wc_rings);
    }

    // 启动即按配置切调色板，避免第一帧先闪一下浅色
    crate::ui::apply_capsule_theme(&config.capsule.theme);
    let shared = Arc::new(RwLock::new(SharedState::default()));
    {
        // 启动即把卡片开关同步给渲染侧（UI 线程与面板构建线程共用这一份）
        let mut sh = match shared.write() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[App] RwLock poisoned during init: {:?}", e);
                return;
            }
        };
        sh.nas_host = config.nas.display_host();
        sh.dark = config.capsule.theme_dark();
        sh.cards = config.capsule.cards;
        sh.big = config.capsule.expand_big();
    }
    // B-10 P2：config 会被移交 AppState，先把 native 推送参数取出
    // 选「NAS 端」时不推送：NAS 自己采集，本机推送没有意义
    let bridge_interval = (config.screen.enabled
        && config.screen.position != crate::config::SCREEN_POSITION_NAS)
        .then_some(config.screen.interval);
    let (cmd_tx, cmd_rx) = channel::<SourceCmd>();

    let hwnd = create_window(instance, (initial_w(&config), CAPSULE_H));
    if hwnd.is_invalid() {
        return;
    }
    set_initial_pos(hwnd, &config);

    tray_init(hwnd, app_icons().1);

    let view = Box::new(CapsuleView::new(Arc::new(
        std::sync::atomic::AtomicIsize::new(hwnd.0 as isize),
    )));
    let font = Font::load();
    // 预热界面用字字形缓存（启动期一次性冷光栅化，避免展开首帧毫秒级尖峰）
    if let Some(f) = &font {
        f.preheat();
    }
    let addr = config.nas.addr();
    let token = config.nas.token.clone();
    // 网关会话凭据只从 DPAPI 安全存储读取；旧配置里的明文字段先迁移再清空。
    let mut cookie = String::new();
    if crate::gateway::is_gateway_addr(&addr) {
        let legacy_cookie = config.nas.gateway_cookie.trim().to_string();
        if !legacy_cookie.is_empty() && crate::secure_store::load_for(&addr).is_none() {
            let session = crate::secure_store::GatewaySession {
                target: crate::secure_store::normalize_target(&addr),
                cookie: legacy_cookie,
            };
            if let Err(e) = crate::secure_store::save(&session) {
                eprintln!("[App] 迁移旧网关会话到安全存储失败：{e}");
            }
        }
        cookie = crate::secure_store::load_for(&addr).unwrap_or_default();
    }
    if !config.nas.gateway_cookie.is_empty() || !config.nas.gateway_token.is_empty() {
        config.nas.gateway_cookie.clear();
        config.nas.gateway_token.clear();
        if let Err(e) = crate::config::save(&config) {
            eprintln!("[App] 清除旧明文网关凭据失败：{e}");
        }
    }
    let fnos_token = String::new();
    let has_session_cookie = crate::gateway::is_gateway_addr(&addr) && !cookie.trim().is_empty();
    let account_status = if has_session_cookie && !token.trim().is_empty() {
        AccountStatus::Checking
    } else {
        AccountStatus::LoggedOut
    };

    let state = AppState {
        hwnd,
        shared: shared.clone(),
        cmd_tx: cmd_tx.clone(),
        view,
        font,
        pix: tiny_skia::Pixmap::new(CAPSULE_W, CAPSULE_H).unwrap(),
        back_dc: unsafe { CreateCompatibleDC(HDC(null_mut())) },
        hbmp: HBITMAP(null_mut()),
        dib_bits: null_mut(),
        dib_size: (0, 0),
        dragging: false,
        drag_start: (0, 0),
        drag_origin: (0, 0),
        drag_moved: false,
        config,
        settings_hwnd: HWND(null_mut()),
        settings_card_order: crate::config::DEFAULT_CARD_ORDER,
        settings_font: HFONT(null_mut()),
        about_title_font: HFONT(null_mut()),
        nav_icon_font: HFONT(null_mut()),
        page_title_font: HFONT(null_mut()),
        label_font: HFONT(null_mut()),
        mono_font: HFONT(null_mut()),
        strong_font: HFONT(null_mut()),
        fnos_name_font: HFONT(null_mut()),
        settings_tab: 0,
        theme_scroll: 0,
        capsule_theme_count: 0,
        capsule_theme_scroll: 0,
        settings_hint_on: usize::MAX,
        about_copied_until: None,
        conn_test_status: None,
        account_status,
        account_note: None,
        account_prev: account_status,
        last_seq: 0,
        pin_anchor: None,
        pin_hidden: false,
        rings: None,
        acrylic: None,
        seg: None,
        seg_rect: None,
        seg_at: None,
        pin_avoid_cand: None,
        pin_avoid_hits: 0,
        pin_avoid_x: None,
        pin_check_at: None,
        net_peak: (0, 0),
        fs_hidden: false,
        screen_device: None,
        bridge_pending: 0,
    };

    let raw = Box::into_raw(Box::new(state));
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
    }

    // 仅首次运行/配置不完整时自动打开设置窗；网关缺少登录会话时不再自动弹出。
    // 授权窗口只由用户手动点击「授权 NAS 账号」拉起。
    // UI 回归截图可通过环境变量强制打开设置窗；正常启动不打开。
    let open_settings_for_test = std::env::var("HETAO_CAPSULE_OPEN_SETTINGS")
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false);
    if unsafe { (*raw).config.nas.needs_setup() } || open_settings_for_test {
        unsafe {
            open_settings(&mut *raw, SettingsAnchor::Panel);
        }
    }

    // 小屏模式下启动即保持隐藏，连首帧的 ShowWindow 都不做，避免闪一下胶囊
    let start_screen_mode = screen_mode_active(unsafe { &*raw });
    unsafe {
        if !start_screen_mode {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = UpdateWindow(hwnd);
    }
    // 启动即按配置位置/方向偏好定好形态：贴左右边缘或显式选了竖向就摆成细长条
    apply_layout(unsafe { &mut *raw }, true);
    paint_frame(unsafe { &mut *raw }, true);

    // 启动时若已开启“固定在任务栏”，立即归位并开始保持置顶
    if unsafe { (*raw).config.capsule.taskbar_pin } {
        apply_taskbar_pin(unsafe { &mut *raw });
    }

    // 小屏模式：隐藏主窗口 / 三环 / 磨砂层（托盘图标与设置窗仍可用）
    apply_screen_mode(unsafe { &mut *raw });

    // 全屏应用检测：游戏 / 放映进入全屏时隐藏悬浮窗，退出后恢复。
    // 500ms 一次，每次只是几次窗口查询，空闲开销可忽略。
    unsafe {
        let _ = SetTimer(hwnd, IDT_FS, 500, None);
        // 小屏设备状态：1s 轮询一次 status.json，USB 拔出时弹托盘提示。
        let _ = SetTimer(hwnd, IDT_SCREEN_STATE, 1000, None);
        // 版本检查：启动即查一次（后台线程），之后每 6 小时一次。
        let _ = SetTimer(hwnd, IDT_UPDATE, UPDATE_INTERVAL_MS, None);
    }
    crate::update::start_check();

    // 数据源在窗口首帧完成后再启动：配合入口处的 WSAStartup 串行预热，
    // 双重保证 winsock 首次连接不与窗口/合成器初始化并发（否则系统侧会
    // 出现约 68MB 的异常内存提交，实测概率性触发）。
    // 网关且没有安全会话凭据时不再自动打开浏览器，等待用户在设置页点击「飞牛账号登录」。
    if crate::gateway::is_gateway_addr(&addr)
        && cookie.trim().is_empty()
        && !lan_direct_reachable(&addr)
    {
        dbg_log("gateway session missing; waiting for fnos login");
    }
    // 登录状态必须由真实 /health 验证结果决定，不能只看本地是否存在会话文件。
    if has_session_cookie && !token.trim().is_empty() {
        spawn_account_check(hwnd, addr.clone(), token.clone(), cookie.clone());
    }

    let source_handle = WsSource.spawn(SourceCtx {
        hwnd: hwnd.0 as isize,
        state: shared.clone(),
        cmd_rx,
        target: addr,
        token,
        cookie,
        fnos_token,
    });

    // B-10 P2：native 引擎下后台推送快照给小屏（powershell 引擎下小屏未运行，推送无意义）
    if let Some(interval) = bridge_interval {
        crate::screen_bridge::start(shared.clone(), interval);
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.into() {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    crate::gateway_login::shutdown();
    let _ = cmd_tx.send(SourceCmd::Shutdown);
    let _ = source_handle.join();
    unsafe {
        let _ = timeEndPeriod(1);
    }
}

/// 飞牛账号状态（必须由真实凭据验证/连接结果驱动）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccountStatus {
    LoggedOut,
    Checking,
    LoggingIn,
    LoggedIn,
    Expired,
    Unverified,
}

struct AppState {
    hwnd: HWND,
    shared: Arc<RwLock<SharedState>>,
    cmd_tx: std::sync::mpsc::Sender<SourceCmd>,
    view: Box<dyn View>,
    font: Option<Font>,
    pix: tiny_skia::Pixmap,
    back_dc: HDC,
    hbmp: HBITMAP,
    dib_bits: *mut c_void,
    dib_size: (u32, u32),
    dragging: bool,
    drag_start: (i32, i32),
    /// 按下时光标的屏幕坐标 + 是否已构成拖动（窗口跟手移动时客户区坐标不变，只能用屏幕坐标判定）
    drag_origin: (i32, i32),
    drag_moved: bool,
    config: Config,
    settings_hwnd: HWND,
    /// 设置窗里卡片的勾选顺序（勾一张挪到末尾）
    settings_card_order: [u8; crate::config::CARD_COUNT],
    /// 设置窗子控件用的系统 UI 字体（窗口销毁时释放）
    settings_font: HFONT,
    /// 关于页应用名的放大加粗字体（窗口销毁时释放）
    about_title_font: HFONT,
    /// 左侧导航用的图标字体（Segoe Fluent Icons / MDL2 Assets，窗口销毁时释放）
    nav_icon_font: HFONT,
    /// 页头标题字体（18px / 600，窗口销毁时释放）
    page_title_font: HFONT,
    /// 卡片小标题字体（11px，窗口销毁时释放）
    label_font: HFONT,
    /// 地址 / 令牌输入框的等宽字体（Consolas 13px，窗口销毁时释放）
    mono_font: HFONT,
    /// 强调小字（连接状态 / 测试连接按钮，12px / 600，窗口销毁时释放）
    strong_font: HFONT,
    /// 授权卡片里的 NAS 设备名（15px / 700，窗口销毁时释放）
    fnos_name_font: HFONT,
    /// 设置窗当前标签页（0 连接 / 1 胶囊 / 2 胶囊主题 / 3 小屏 / 4 小屏主题 / 5 关于）
    settings_tab: usize,
    /// 主题页滚动偏移（像素，0 = 顶部）
    theme_scroll: i32,
    /// 胶囊主题页卡片数量（= theme::options() 长度，WM_CREATE 时固定）
    capsule_theme_count: usize,
    /// 胶囊主题页滚动偏移（像素，0 = 顶部）
    capsule_theme_scroll: i32,
    /// 当前显示的说明气泡下标（HINT_COUNT = 未显示）
    settings_hint_on: usize,
    /// 关于页「已复制」气泡的截止时刻（None = 不显示）
    about_copied_until: Option<Instant>,
    /// 最近一次「测试连接」结果（覆盖服务器卡片状态；None = 跟随实时连接）
    conn_test_status: Option<&'static str>,
    /// 飞牛账号状态：由登录验证、启动 /health 校验、网关鉴权失败与退出登录驱动
    account_status: AccountStatus,
    /// 账号状态补充说明（不包含 Cookie / Token / 内部路径）
    account_note: Option<String>,
    /// 进入登录中之前的账号状态（重新登录取消失败时恢复）
    account_prev: AccountStatus,
    last_seq: u64,
    /// 固定在任务栏时的锚点：(收起态左上角 x, 顶边 y, 是否向上展开)
    pin_anchor: Option<(i32, i32, bool)>,
    /// 固定在任务栏但当前无可用槽位：窗口整体隐藏（托盘仍可操作）
    pin_hidden: bool,
    /// 任务栏内的三环子窗口（固定到任务栏时创建，取消固定时销毁）
    rings: Option<RingsWin>,
    /// 亚克力磨砂背景窗口（底层普通窗口负责系统磨砂 + 圆角裁剪）
    acrylic: Option<AcrylicWin>,
    /// 任务栏可用空段缓存及其计算时刻（像素扫描开销大，降低重算频率）
    seg: Option<(i32, i32)>,
    /// 缓存对应的任务栏矩形（变化时立即失效重算）
    seg_rect: Option<(i32, i32, i32, i32)>,
    seg_at: Option<Instant>,
    /// 遮挡兜底：上次观察到的候选空位（列左缘）与连续命中次数
    pin_avoid_cand: Option<i32>,
    pin_avoid_hits: u8,
    /// 遮挡兜底最终搬到的位置（内存态，不写配置；不再拥挤时回到用户位置）
    pin_avoid_x: Option<i32>,
    /// 遮挡检查的节流时刻（与像素扫描同量级的开销）
    pin_check_at: Option<Instant>,
    /// 网络环兜底刻度（会话峰值 rx/tx，字节/秒）：网卡协商速率读不到时（WiFi 等）用它做满环基准
    net_peak: (u64, u64),
    /// 因全屏应用（游戏 / 放映）而临时隐藏了悬浮窗
    fs_hidden: bool,
    /// 小屏设备最近一次上报的连接状态（None = 未知/未启用）。
    screen_device: Option<bool>,
    /// 浏览器确权完成后设置窗要执行的动作（FNOS_PURPOSE_*，0 = 无）
    bridge_pending: u8,
}

/// 任务栏内的三环子窗口：归属任务栏（owner = Shell_TrayWnd），常驻其上方。
struct RingsWin {
    hwnd: HWND,
    pix: tiny_skia::Pixmap,
    back_dc: HDC,
    hbmp: HBITMAP,
    dib_bits: *mut c_void,
    dib_size: (u32, u32),
    last_seq: u64,
    dragging: bool,
    drag_moved: bool,
    /// 按下时光标的屏幕坐标（判定点击 vs 拖动）
    drag_origin: (i32, i32),
    /// 光标相对窗口左缘的屏幕坐标偏移
    drag_grab: i32,
    /// 按下瞬间面板是否已展开（抬起时按“按下时的意图”取反，避免失焦收起后又被重新展开）
    expanded_at_press: bool,
}

impl RingsWin {
    fn new(hwnd: HWND) -> Self {
        let (w, h) = (capsule_view::RINGS_W, capsule_view::RINGS_H);
        Self {
            hwnd,
            pix: tiny_skia::Pixmap::new(w, h).unwrap(),
            back_dc: unsafe { CreateCompatibleDC(HDC(null_mut())) },
            hbmp: HBITMAP(null_mut()),
            dib_bits: null_mut(),
            dib_size: (0, 0),
            last_seq: 0,
            dragging: false,
            drag_moved: false,
            drag_origin: (0, 0),
            drag_grab: 0,
            expanded_at_press: false,
        }
    }

    /// 释放 GDI 资源（DestroyWindow 前调用）。
    fn release(&mut self) {
        unsafe {
            // 先销毁 DC，DIB 才会被换出选中态，随后 DeleteObject 才能成功。
            if !self.back_dc.0.is_null() {
                let _ = DeleteDC(self.back_dc);
            }
            if !self.hbmp.0.is_null() {
                let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            }
        }
        self.hbmp = HBITMAP(null_mut());
        self.back_dc = HDC(null_mut());
        self.dib_bits = null_mut();
        self.dib_size = (0, 0);
    }
}

/// 亚克力磨砂背景窗口：普通窗口（非分层）+ DWM 磨砂 + 圆角裁剪，
/// 位于分层内容窗口之下提供系统级亚克力效果。
struct AcrylicWin {
    hwnd: HWND,
}

impl AcrylicWin {
    fn new(hwnd: HWND) -> Self {
        Self { hwnd }
    }

    /// 释放资源（DestroyWindow 前调用）。亚克力窗口无需 GDI 资源管理。
    fn release(&mut self) {
        // 普通窗口无需手动释放 GDI 资源
    }
}

fn rings_class_name() -> PCWSTR {
    static WIDE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let v = WIDE.get_or_init(|| "HeTaoCapsule1".encode_utf16().chain(Some(0)).collect());
    PCWSTR(v.as_ptr())
}

fn acrylic_class_name() -> PCWSTR {
    static WIDE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let v = WIDE.get_or_init(|| "HeTaoCapsule2".encode_utf16().chain(Some(0)).collect());
    PCWSTR(v.as_ptr())
}

/// 亚克力窗口的窗口过程（简化版：仅处理基本消息）。
unsafe extern "system" fn acrylic_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _hdc = BeginPaint(hwnd, &mut ps);
            // 不绘制任何内容：DWM 磨砂背景由系统合成
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_NCHITTEST => {
            // 整个窗口区域对鼠标透明，事件穿透到上层分层窗口
            LRESULT(HTTRANSPARENT as isize)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 创建（如未创建）亚克力磨砂背景窗口。失败返回 false。
fn acrylic_ensure(state: &mut AppState) -> bool {
    if state.acrylic.is_some() {
        return true;
    }
    let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    // 注册亚克力窗口类（首次调用时）
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    REGISTERED.get_or_init(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(acrylic_wndproc),
            hInstance: instance.into(),
            lpszClassName: acrylic_class_name(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hbrBackground: HBRUSH(null_mut()),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
        true
    });

    // 创建普通窗口（非分层，用于 DWM 磨砂背景）
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            acrylic_class_name(),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            capsule_view::RINGS_W as i32,
            capsule_view::RINGS_H as i32,
            None,
            None,
            instance,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            dbg_log(&format!("acrylic: create failed {e:?}"));
            return false;
        }
    };

    if hwnd.is_invalid() {
        dbg_log("acrylic: create returned null");
        return false;
    }

    // 设置 DWM 系统磨砂背景（亚克力效果）
    unsafe {
        let backdrop_type = 3i32; // DWMSBT_TRANSIENTWINDOW (亚克力)
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop_type as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );

        // 设置圆角裁剪
        let corner_pref = 2i32; // DWMWCP_ROUND (圆角)
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33), // DWMWA_WINDOW_CORNER_PREFERENCE
            &corner_pref as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }

    let win = AcrylicWin::new(hwnd);
    state.acrylic = Some(win);
    true
}

/// 销毁亚克力窗口。
fn acrylic_destroy(state: &mut AppState) {
    if let Some(mut a) = state.acrylic.take() {
        a.release();
        unsafe {
            let _ = DestroyWindow(a.hwnd);
        }
    }
}

/// 亚克力窗口定位（ax/ay 为屏幕坐标，aw/ah 为尺寸）。
/// 位置/尺寸未变时不重复 SetWindowPos；可见性由 acrylic_show 单独控制。
fn acrylic_place(state: &mut AppState, ax: i32, ay: i32, aw: i32, ah: i32) {
    if let Some(a) = state.acrylic.as_ref() {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(a.hwnd, &mut rc);
        }
        if rc.left == ax && rc.top == ay && (rc.right - rc.left) == aw && (rc.bottom - rc.top) == ah
        {
            return;
        }
        unsafe {
            // 亚克力窗口在三环/面板之下，Z-order 低于 HWND_TOPMOST
            let _ = SetWindowPos(a.hwnd, HWND_NOTOPMOST, ax, ay, aw, ah, SWP_NOACTIVATE);
        }
    }
}

/// 显示/隐藏亚克力背景层。与面板可见性严格同步：固定态展开时显示、收起时隐藏，
/// 否则收起后会在桌面残留一块无内容的灰色磨砂面板。
fn acrylic_show(state: &AppState, show: bool) {
    if let Some(a) = state.acrylic.as_ref() {
        unsafe {
            let _ = ShowWindow(a.hwnd, if show { SW_SHOWNA } else { SW_HIDE });
        }
    }
}

/// 任务栏窗口句柄（三环子窗口的父窗口）。
fn shell_tray_wnd() -> Option<HWND> {
    let h = unsafe { FindWindowW(static_pcwstr("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
    (!h.0.is_null()).then_some(h)
}

/// 创建（如未创建）任务栏内的三环子窗口。任务栏不存在或创建失败返回 false。
fn rings_ensure(state: &mut AppState) -> bool {
    if state.rings.is_some() {
        return true;
    }
    let Some(tb) = shell_tray_wnd() else {
        return false;
    };
    let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
    // 三环窗口建成任务栏的“从属窗口”（owner = Shell_TrayWnd）：
    // 顶层分层窗口（UpdateLayeredWindow 上屏可用），归属任务栏后始终压在其上、
    // 随任务栏一起隐藏，点任务栏也不会被盖住。跨进程 WS_CHILD 子窗口无法分层合成，故不采用。
    let hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            rings_class_name(),
            window_title(),
            WS_POPUP,
            0,
            0,
            capsule_view::RINGS_W as i32,
            capsule_view::RINGS_H as i32,
            None,
            None,
            instance,
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            dbg_log(&format!("rings: create failed {e:?}"));
            return false;
        }
    };
    if hwnd.is_invalid() {
        dbg_log("rings: create returned null");
        return false;
    }
    unsafe {
        // GWL_HWNDPARENT 对顶层窗口即设置 owner
        SetWindowLongPtrW(hwnd, GWL_HWNDPARENT, tb.0 as isize);
    }
    let win = RingsWin::new(hwnd);
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as *mut AppState as isize);
    }
    state.rings = Some(win);

    // 同步创建亚克力磨砂背景窗口（底层）
    acrylic_ensure(state);

    true
}

/// 销毁三环子窗口（取消固定到任务栏时）。
fn rings_destroy(state: &mut AppState) {
    // 先销毁亚克力背景窗口
    acrylic_destroy(state);

    if let Some(mut r) = state.rings.take() {
        r.release();
        unsafe {
            let _ = DestroyWindow(r.hwnd);
        }
    }
}

/// 三环窗口定位（ax/ay 为屏幕坐标）。归属任务栏的顶层窗口，直接用屏幕坐标。
/// 位置未变时不重复 SetWindowPos（避免周期重排带来的额外开销）。
fn rings_place(state: &mut AppState, ax: i32, ay: i32) {
    if let Some(r) = state.rings.as_mut() {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(r.hwnd, &mut rc);
        }
        let visible = unsafe { IsWindowVisible(r.hwnd) }.as_bool();
        if visible && rc.left == ax && rc.top == ay {
            return;
        }
        unsafe {
            let _ = SetWindowPos(
                r.hwnd,
                HWND_TOPMOST,
                ax,
                ay,
                capsule_view::RINGS_W as i32,
                capsule_view::RINGS_H as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

/// 渲染并上屏三环子窗口。
fn rings_paint(state: &mut AppState, force: bool) {
    let Some(r) = state.rings.as_mut() else {
        return;
    };
    let seq = match state.shared.read() {
        Ok(g) => g.seq(),
        Err(e) => {
            eprintln!("[App] RwLock poisoned in rings_paint seq check: {:?}", e);
            return;
        }
    };
    if !force && seq == r.last_seq {
        return;
    }
    r.last_seq = seq;
    let frame_data = match state.shared.read() {
        Ok(g) => g.grab(),
        Err(e) => {
            eprintln!("[App] RwLock poisoned in rings_paint grab: {:?}", e);
            return;
        }
    };
    let frame = frame_data.as_frame();
    let (w, h) = (capsule_view::RINGS_W, capsule_view::RINGS_H);
    // 整块铺一层 alpha=1 的近乎透明底：分层窗口只有 alpha>0 的像素才响应鼠标，
    // 否则只有细环与文字可点、点环之间/环内的空处会穿透到任务栏，感觉"点不动"。
    let mut hit_bg = tiny_skia::Paint::default();
    hit_bg.set_color_rgba8(0, 0, 0, 1);
    hit_bg.blend_mode = tiny_skia::BlendMode::Source;
    r.pix.fill_rect(
        tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32).unwrap(),
        &hit_bg,
        tiny_skia::Transform::identity(),
        None,
    );
    // 协商速率读不到时（WiFi 网卡无 sysfs speed）网络环改用会话峰值做满环基准，
    // 峰值按帧缓慢衰减，避免历史尖峰长期钉住刻度
    let (rx, tx) = capsule_view::net_io_sum(frame.snap);
    let decay = |p: u64, v: u64| (p * 99 / 100).max(v);
    state.net_peak = (decay(state.net_peak.0, rx), decay(state.net_peak.1, tx));
    capsule_view::draw_rings(&mut r.pix, &frame, state.font.as_ref(), state.net_peak);
    let opacity = state.config.capsule.opacity.clamp(0.05, 1.0);
    blit_and_present(
        r.hwnd,
        &mut r.pix,
        r.back_dc,
        &mut r.hbmp,
        &mut r.dib_bits,
        &mut r.dib_size,
        opacity,
        &[],
        h,
        (w, h),
    );
}

/// 三环窗口在任务栏内的纵向基准（屏幕坐标）：条内垂直居中。
fn ring_anchor_y() -> i32 {
    match taskbar_rect() {
        Some(t) => t.top + (t.bottom - t.top - capsule_view::RINGS_H as i32) / 2,
        None => 0,
    }
}

/// 三环窗口拖动跟手：在整个任务栏范围内移动（不再限制在扫描出的空段里）。
fn rings_drag_move(state: &mut AppState) {
    let Some(tr) = taskbar_rect() else { return };
    let Some((x0, x1)) = taskbar_span(&tr) else {
        return;
    };
    let Some(grab) = state.rings.as_ref().map(|r| r.drag_grab) else {
        return;
    };
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let ax = pin_fit(x0, x1, Some(pt.x - grab));
    state.pin_anchor = Some((ax, ring_anchor_y(), true));
    rings_place(state, ax, ring_anchor_y());
}

/// 三环窗口拖动松手：记住选定位置。
fn rings_drag_commit(state: &mut AppState) {
    let Some(tr) = taskbar_rect() else { return };
    let Some((x0, x1)) = taskbar_span(&tr) else {
        return;
    };
    let Some(r) = state.rings.as_ref() else {
        return;
    };
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(r.hwnd, &mut wr);
    }
    let ax = pin_fit(x0, x1, Some(wr.left));
    state.config.capsule.taskbar_x = Some(ax);
    let _ = crate::config::save(&state.config);
    state.pin_anchor = Some((ax, ring_anchor_y(), true));
    rings_place(state, ax, ring_anchor_y());
}

/// 任务栏内三环子窗口的消息处理：点击展开/收起面板，拖动在任务栏内换位。
unsafe extern "system" fn rings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr as *mut AppState);

    match msg {
        WM_APP_DATA | WM_APP_PANEL => {
            rings_paint(state, true);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut pt = POINT::default();
            let mut wr = RECT::default();
            unsafe {
                let _ = GetCursorPos(&mut pt);
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            let expanded_now = state.view.expanded();
            if let Some(r) = state.rings.as_mut() {
                r.dragging = true;
                r.drag_moved = false;
                r.drag_origin = (pt.x, pt.y);
                r.drag_grab = pt.x - wr.left;
                r.expanded_at_press = expanded_now;
            }
            unsafe {
                let _ = SetCapture(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let moved = match state.rings.as_mut() {
                Some(r) if r.dragging => {
                    let mut pt = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut pt);
                    }
                    if (pt.x - r.drag_origin.0).abs() >= 4 || (pt.y - r.drag_origin.1).abs() >= 4 {
                        r.drag_moved = true;
                    }
                    r.drag_moved
                }
                _ => false,
            };
            if moved {
                rings_drag_move(state);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (dragging, moved, was_expanded) = match state.rings.as_mut() {
                Some(r) => {
                    let d = r.dragging;
                    let m = r.drag_moved;
                    let e = r.expanded_at_press;
                    r.dragging = false;
                    (d, m, e)
                }
                None => (false, false, false),
            };
            unsafe {
                let _ = ReleaseCapture();
            }
            if dragging {
                if moved {
                    rings_drag_commit(state);
                } else {
                    // 按「按下时的意图」取反：三环窗口在任务栏内，按下会先让面板失焦收起
                    set_panel_open(state, !was_expanded);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            // 三环形态：右键弹出与托盘一致的菜单
            show_tray_menu(state);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn create_window(instance: HMODULE, size: (u32, u32)) -> HWND {
    let ex_style = WS_EX_TOPMOST | WS_EX_LAYERED | WS_EX_TOOLWINDOW;
    let style = WS_POPUP;
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name(),
            window_title(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            size.0 as i32,
            size.1 as i32,
            None,
            None,
            instance,
            None,
        )
        .unwrap_or_default()
    };
    MAIN_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    hwnd
}

/// 启动时的收起态宽度：固定在任务栏用紧凑宽度，竖排用细长条宽度，否则为药丸胶囊宽度。
fn initial_w(config: &Config) -> u32 {
    if config.capsule.taskbar_pin {
        CAPSULE_W
    } else if config.capsule.orientation_hint() == Some(true) {
        capsule_view::PILL_V_W
    } else {
        CapsuleView::pill_width()
    }
}

/// 未固定时的收起态尺寸：竖排＝细长条，横排＝药丸胶囊。
fn collapsed_main_size(vertical: bool) -> (u32, u32) {
    if vertical {
        (capsule_view::PILL_V_W, capsule_view::PILL_V_H)
    } else {
        (CapsuleView::pill_width(), CAPSULE_H)
    }
}

/// 收起态默认位置：
/// - 横排：吸附工作区顶边，横向让开标题栏的窗口按钮区（最大化窗口的三键就在右上角）；
/// - 竖排：吸附工作区右缘，纵向让开标题栏那一行。
/// SM_CXSIZE 在不同系统上口径不一，按钮区宽度取 150px 兜底。
fn default_capsule_pos(w: i32, vertical: bool) -> (i32, i32) {
    /// 与屏幕边缘、与按钮区之间的留白
    const MARGIN: i32 = 12;
    let mut rc = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut rc as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    // 标题栏高度（随系统 DPI 缩放）
    let caption = unsafe { GetSystemMetrics(SM_CYCAPTION) };
    if vertical {
        (rc.right - w, rc.top + caption + MARGIN)
    } else {
        let buttons_w =
            (unsafe { GetSystemMetrics(SM_CXSIZE) * 3 + GetSystemMetrics(SM_CXPADDEDBORDER) * 2 })
                .max(150);
        ((rc.right - buttons_w - w - MARGIN).max(rc.left), rc.top)
    }
}

/// 判定当前应采用的方向与展开侧：
/// - 显式选了 横向/竖向 就照用（竖排的"面板在哪一侧"取离窗口较近的那边）；
/// - `auto` 且 `from_pos`（启动/拖动落定）时：贴左右边缘 12px 内 → 竖排，贴哪边决定面板在另一侧；
/// - 否则横排。
fn desired_layout(state: &AppState, from_pos: bool) -> (bool, bool) {
    // 固定到任务栏时主窗口只作展开面板用，方向设置不参与
    if state.config.capsule.taskbar_pin {
        return (false, false);
    }
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(state.hwnd, &mut rc);
    }
    let wa = monitor_work_area(unsafe { MonitorFromWindow(state.hwnd, MONITOR_DEFAULTTONEAREST) });
    if let Some(v) = state.config.capsule.orientation_hint() {
        // 竖排：贴右缘时面板在左（窗口右缘固定），贴左缘时面板在右
        let panel_left = (wa.right - rc.right) <= (rc.left - wa.left);
        return (v, v && panel_left);
    }
    if from_pos {
        // 展开态（尤其超大卡片贴边）窗口矩形是面板尺寸，直接拿它判「贴边」会把横排
        // 误判成竖排（收起后胶囊变成顶部竖三环）；此时改用配置里记录的收起态落点判断。
        let (left, right) = if state.view.expanded() {
            let w = CapsuleView::pill_width() as i32;
            match state.config.capsule.x {
                Some(x) => (x, x + w),
                None => (rc.left, rc.right),
            }
        } else {
            (rc.left, rc.right)
        };
        if left <= wa.left + SNAP_PX {
            return (true, false);
        }
        if right >= wa.right - SNAP_PX {
            return (true, true);
        }
    }
    (false, false)
}

/// 把方向/展开侧同步给渲染侧；有变化时立刻重排窗口并重绘（收起态尺寸也随方向变化）。
fn apply_layout(state: &mut AppState, from_pos: bool) {
    let (vertical, panel_left) = desired_layout(state, from_pos);
    let changed = {
        let mut sh = match state.shared.write() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[App] RwLock poisoned in apply_layout: {:?}", e);
                return;
            }
        };
        if sh.vertical == vertical && sh.panel_left == panel_left {
            false
        } else {
            sh.vertical = vertical;
            sh.panel_left = panel_left;
            sh.bump_seq();
            true
        }
    };
    if changed {
        resize_window(state);
        paint_frame(state, true);
    }
    // 小屏模式：布局照常算，但窗口最终保持隐藏
    if screen_mode_active(state) {
        hide_for_fullscreen(state);
    }
}

/// 初始位置：配置优先，否则用默认落点（按方向偏好选横排/竖排）。
fn set_initial_pos(hwnd: HWND, config: &Config) {
    let vertical = config.capsule.orientation_hint() == Some(true);
    let (cw, _) = collapsed_main_size(vertical);
    let (mut x, mut y) = match (config.capsule.x, config.capsule.y) {
        (Some(x), Some(y)) => (x, y),
        _ => default_capsule_pos(cw as i32, vertical),
    };
    // 落点必须在某台显示器内。不能只看 x<0/y<0——主屏左侧或上方的副屏坐标本来就是负的，
    // 那样会把副屏上的落点强行拉到主屏左上角（表现为"胶囊莫名跳到另一块屏"）。
    let pt = POINT { x, y };
    if unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONULL) }.is_invalid() {
        let (dx, dy) = default_capsule_pos(cw as i32, vertical);
        x = dx;
        y = dy;
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// 登记托盘图标。返回 false 表示当时 shell 不可用（例如开机自启早于资源管理器就绪）。
fn tray_init(hwnd: HWND, icon: HICON) -> bool {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    let tip: Vec<u16> = "核桃胶囊".encode_utf16().collect();
    let len = tip.len().min(nid.szTip.len() - 1);
    nid.szTip[..len].copy_from_slice(&tip[..len]);
    // 图标已存在时 NIM_ADD 会失败（例如 shell 反复广播 TaskbarCreated），回退到 NIM_MODIFY
    let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
        || unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() };
    if !ok {
        dbg_log("tray: NIM_ADD 失败");
    }
    ok
}

/// 托盘气泡提示（USB 拔出等需要用户注意的事件）。
fn tray_notify(hwnd: HWND, title: &str, body: &str) {
    unsafe {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        let t: Vec<u16> = title.encode_utf16().collect();
        let n = t.len().min(nid.szInfoTitle.len() - 1);
        nid.szInfoTitle[..n].copy_from_slice(&t[..n]);
        let b: Vec<u16> = body.encode_utf16().collect();
        let n = b.len().min(nid.szInfo.len() - 1);
        nid.szInfo[..n].copy_from_slice(&b[..n]);
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// 发现新版本时弹一次托盘气泡（同一次运行只提醒一次）。
fn poll_update_notice(state: &AppState) {
    if let Some(rel) = crate::update::take_notice() {
        tray_notify(
            state.hwnd,
            "发现新版本",
            &format!(
                "核桃胶囊 v{} 已发布，可在「设置 → 关于」查看并下载。",
                rel.version
            ),
        );
    }
    // 用户在「关于」点了检查更新：查到新版本后自动弹出更新弹窗（仅响应手动检查）
    if UPDATE_PROMPT_PENDING.load(Ordering::SeqCst) {
        match crate::update::state() {
            crate::update::State::Available(_) => {
                UPDATE_PROMPT_PENDING.store(false, Ordering::SeqCst);
                open_update_dialog(state, state.settings_hwnd);
            }
            crate::update::State::Latest(_) | crate::update::State::Failed => {
                UPDATE_PROMPT_PENDING.store(false, Ordering::SeqCst);
            }
            _ => {}
        }
    }
    // 应用内下载完成：自动启动安装包（弹窗点「立即下载」后无需二次确认）
    static AUTO_INSTALL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    match crate::update::download_state() {
        crate::update::DownloadState::Downloading => {
            AUTO_INSTALL.store(false, Ordering::SeqCst);
        }
        crate::update::DownloadState::Done(path) => {
            if !AUTO_INSTALL.swap(true, Ordering::SeqCst) {
                let parent = if !state.settings_hwnd.is_invalid() {
                    state.settings_hwnd
                } else {
                    state.hwnd
                };
                launch_downloaded_installer(parent, &path);
                close_update_dialog();
            }
        }
        _ => {}
    }
    if let Some(dlg) = update_dialog_hwnd() {
        sync_update_dialog(dlg);
    }
    // 设置窗打开时同步刷新关于页文字（下载进度 / 结果）
    if !state.settings_hwnd.is_invalid() {
        refresh_about_update(state.settings_hwnd);
    }
}

/// 启动已下载的安装包；启动失败才回退到资源管理器选中文件。
fn launch_downloaded_installer(hwnd: HWND, path: &std::path::Path) {
    let path_w: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let launched = unsafe {
        ShellExecuteW(
            hwnd,
            pcwstr("open"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if (launched.0 as isize) <= 32 {
        let arg = format!("/select,\"{}\"", path.display());
        let arg_w: Vec<u16> = arg.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let _ = ShellExecuteW(
                hwnd,
                pcwstr("open"),
                pcwstr("explorer.exe"),
                PCWSTR(arg_w.as_ptr()),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
}

/// 刷新关于页的更新状态文字（设置窗未打开时静默跳过）。
fn refresh_about_update(hwnd: HWND) {
    let Ok(ctl) = (unsafe { GetDlgItem(hwnd, IDC_ABOUT_UPDATE as i32) }) else {
        return;
    };
    let text = crate::update::display_text();
    // 文本未变化时不动控件，避免定时器每拍重设导致闪烁
    let mut buf = [0u16; 160];
    let n = unsafe { GetWindowTextW(ctl, &mut buf) }.max(0) as usize;
    if String::from_utf16_lossy(&buf[..n]) == text {
        return;
    }
    let text_w: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = SetWindowTextW(ctl, PCWSTR(text_w.as_ptr()));
        let _ = InvalidateRect(ctl, None, TRUE);
    }
}

/// 当前打开的更新弹窗句柄（0 = 未打开）。
static UPDATE_DLG_HWND: AtomicIsize = AtomicIsize::new(0);
/// 用户在关于页点了「检查更新」：查到新版本后自动弹更新弹窗（仅一次）。
static UPDATE_PROMPT_PENDING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// 弹窗已同步的下载状态签名，避免定时器每拍无谓重绘。
static UPDATE_DLG_SIG: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn update_dialog_hwnd() -> Option<HWND> {
    let raw = UPDATE_DLG_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        return None;
    }
    let h = HWND(raw as *mut c_void);
    (!h.is_invalid()).then_some(h)
}

fn close_update_dialog() {
    if let Some(h) = update_dialog_hwnd() {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
}

fn set_window_text(hwnd: HWND, s: &str) {
    let wide: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
    }
}

/// 弹出更新弹窗：展示版本号与更新日志，点「立即下载」后下载，完成时主循环自动安装。
fn open_update_dialog(state: &AppState, owner: HWND) {
    unsafe {
        if let Some(h) = update_dialog_hwnd() {
            let _ = SetForegroundWindow(h);
            return;
        }
        if owner.is_invalid() || crate::update::available().is_none() {
            return;
        }
        let instance = GetModuleHandleW(None).unwrap_or_default();
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(update_dlg_wndproc),
                hInstance: instance.into(),
                lpszClassName: {
                    let v: Vec<u16> = UPDATE_DLG_CLASS.encode_utf16().chain(Some(0)).collect();
                    PCWSTR(Box::leak(v.into_boxed_slice()).as_ptr())
                },
                hIcon: app_icons().0,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut c_void),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE;
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: UPDATE_DLG_W,
            bottom: UPDATE_DLG_H,
        };
        let _ = AdjustWindowRect(&mut frame, style, BOOL(0));
        let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
        // 在设置窗正中间弹出
        let mut sr = RECT::default();
        let _ = GetWindowRect(owner, &mut sr);
        let x = (sr.left + sr.right - w) / 2;
        let y = (sr.top + sr.bottom - h) / 2;
        let class_wide: Vec<u16> = UPDATE_DLG_CLASS.encode_utf16().chain(Some(0)).collect();
        if let Ok(mut g) = UPDATE_DLG_SIG.lock() {
            g.clear();
        }
        let hwnd = CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_TOPMOST,
            PCWSTR(class_wide.as_ptr()),
            pcwstr("发现新版本"),
            style,
            x,
            y,
            w,
            h,
            owner,
            None,
            instance,
            Some(state as *const AppState as *const c_void),
        )
        .unwrap_or_default();
        if hwnd.is_invalid() {
            return;
        }
        UPDATE_DLG_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        // 标题栏配色与设置窗保持一致
        let dark: BOOL = BOOL(0);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(20),
            &dark as *const BOOL as *const c_void,
            std::mem::size_of::<BOOL>() as u32,
        );
        let caption = set_side_bg().0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(35),
            &caption as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let caption_text = set_text().0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(36),
            &caption_text as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let border = set_line().0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(34),
            &border as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
        let _ = SetForegroundWindow(hwnd);
        sync_update_dialog(hwnd);
    }
}

/// 按下载状态同步弹窗按钮文字 / 可用态与底部提示（只在状态变化时更新控件）。
fn sync_update_dialog(hwnd: HWND) {
    let dl = crate::update::download_state();
    let sig = format!("{dl:?}");
    let changed = match UPDATE_DLG_SIG.lock() {
        Ok(mut g) => {
            if *g == sig {
                false
            } else {
                *g = sig;
                true
            }
        }
        Err(_) => true,
    };
    if !changed {
        return;
    }
    unsafe {
        if let Ok(btn) = GetDlgItem(hwnd, IDC_UPD_DOWNLOAD as i32) {
            let (label, enabled) = match &dl {
                crate::update::DownloadState::Idle => ("立即下载", true),
                crate::update::DownloadState::Downloading => ("正在下载…", false),
                crate::update::DownloadState::Done(_) => ("立即安装", true),
                crate::update::DownloadState::Failed(_) => ("重试下载", true),
            };
            set_window_text(btn, label);
            let _ = EnableWindow(btn, enabled);
            let _ = InvalidateRect(btn, None, TRUE);
        }
        let status_rc = RECT {
            left: 24,
            top: 302,
            right: 456,
            bottom: 324,
        };
        let _ = InvalidateRect(hwnd, Some(&status_rc), FALSE);
    }
}

unsafe extern "system" fn update_dlg_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AppState;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    update_dlg_impl(&*ptr, hwnd, msg, wparam, lparam)
}

unsafe fn update_dlg_impl(
    state: &AppState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let Some(rel) = crate::update::available() else {
                let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            };
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let mk = |class: &str,
                      text: &str,
                      style: WINDOW_STYLE,
                      x: i32,
                      y: i32,
                      w: i32,
                      h: i32,
                      id: usize|
             -> HWND {
                let hw = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    pcwstr(class),
                    pcwstr(text),
                    WS_CHILD | WS_VISIBLE | style,
                    x,
                    y,
                    w,
                    h,
                    hwnd,
                    HMENU(id as *mut c_void),
                    instance,
                    None,
                )
                .unwrap_or_default();
                child_font(hw, state.settings_font);
                hw
            };
            // 更新日志：只读多行 EDIT，超出可滚动
            let notes_style =
                WINDOW_STYLE(ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32)
                    | WS_VSCROLL;
            let edit = mk("EDIT", "", notes_style, 36, 116, 408, 166, IDC_UPD_NOTES);
            if !edit.is_invalid() {
                let notes = crate::update::changelog_text(&rel.notes);
                set_window_text(edit, &notes);
            }
            let download = mk(
                "BUTTON",
                "立即下载",
                WINDOW_STYLE(BS_OWNERDRAW as u32),
                340,
                330,
                116,
                36,
                IDC_UPD_DOWNLOAD,
            );
            subclass_slider(download, rounded_btn_proc);
            let later = mk(
                "BUTTON",
                "稍后",
                WINDOW_STYLE(BS_OWNERDRAW as u32),
                242,
                330,
                88,
                36,
                IDC_UPD_LATER,
            );
            subclass_slider(later, rounded_btn_proc);
            sync_update_dialog(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
            if let Some(rel) = crate::update::available() {
                let draw = |text: &str, font: HFONT, color: COLORREF, mut r: RECT, flags: u32| {
                    if !font.is_invalid() {
                        let _ = SelectObject(hdc, HGDIOBJ(font.0));
                    }
                    let _ = SetBkMode(hdc, TRANSPARENT);
                    let _ = SetTextColor(hdc, color);
                    let mut buf: Vec<u16> = text.encode_utf16().collect();
                    let _ = DrawTextW(hdc, &mut buf, &mut r, DRAW_TEXT_FORMAT(flags));
                };
                // 标题：发现新版本 vX
                draw(
                    &format!("发现新版本 v{}", rel.version),
                    state.page_title_font,
                    set_text(),
                    RECT {
                        left: 24,
                        top: 18,
                        right: 456,
                        bottom: 48,
                    },
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                );
                // 当前版本
                draw(
                    &format!("当前版本 v{}", env!("CARGO_PKG_VERSION")),
                    state.settings_font,
                    set_hint(),
                    RECT {
                        left: 24,
                        top: 50,
                        right: 456,
                        bottom: 70,
                    },
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                );
                // 小标签：更新日志
                draw(
                    "更新日志",
                    state.label_font,
                    set_hint(),
                    RECT {
                        left: 24,
                        top: 80,
                        right: 456,
                        bottom: 98,
                    },
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                );
                // 更新日志卡片底与描边（只读 EDIT 位于其内）
                let card = RECT {
                    left: 24,
                    top: 104,
                    right: 456,
                    bottom: 294,
                };
                let old_brush = SelectObject(
                    hdc,
                    HGDIOBJ(cached_brush("upd_notes_bg", settings_rgb(0xFA, 0xFB, 0xFC)).0),
                );
                let pen = CreatePen(PS_SOLID, 1, set_line());
                let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
                let _ = RoundRect(hdc, card.left, card.top, card.right, card.bottom, 16, 16);
                let _ = SelectObject(hdc, old_brush);
                let _ = SelectObject(hdc, old_pen);
                let _ = DeleteObject(HGDIOBJ(pen.0));
                // 底部状态提示
                let (status, color) = match crate::update::download_state() {
                    crate::update::DownloadState::Idle => {
                        ("下载完成后将自动启动安装程序".to_string(), set_hint())
                    }
                    crate::update::DownloadState::Downloading => {
                        ("正在下载安装包，完成后自动安装…".to_string(), set_hint())
                    }
                    crate::update::DownloadState::Done(_) => {
                        ("下载完成，正在启动安装程序…".to_string(), set_ok())
                    }
                    crate::update::DownloadState::Failed(e) => {
                        (format!("下载失败：{e}"), settings_rgb(0xC0, 0x39, 0x39))
                    }
                };
                draw(
                    &status,
                    state.settings_font,
                    color,
                    RECT {
                        left: 24,
                        top: 302,
                        right: 456,
                        bottom: 324,
                    },
                    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0,
                );
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_DRAWITEM => {
            let dis = &*(lparam.0 as *const SettingsDrawItem);
            let id = dis.ctl_id as usize;
            let rc = dis.rc_item;
            let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
            let disabled = (dis._item_state & 0x0004) != 0;
            let hot = HOT_BTN.load(Ordering::Relaxed) == id;
            let down = (dis._item_state & 0x0001) != 0;
            let mut buf = [0u16; 32];
            let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
            let mut text: Vec<u16> = buf[..n].to_vec();
            let fmt =
                DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
            if id == IDC_UPD_DOWNLOAD {
                // 主操作：实心主题色；下载中 / 已下载禁用为浅灰
                let (fill_key, fill_rgb) = if disabled {
                    ("set_btn_dis", settings_rgb(246, 248, 247))
                } else {
                    settings_btn_fill(true, hot, down)
                };
                let old_brush = SelectObject(dis.hdc, HGDIOBJ(cached_brush(fill_key, fill_rgb).0));
                let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
                let _ = SelectObject(dis.hdc, old_brush);
                let _ = SelectObject(dis.hdc, old_pen);
                if !state.strong_font.is_invalid() {
                    let _ = SelectObject(dis.hdc, HGDIOBJ(state.strong_font.0));
                }
                let _ = SetBkMode(dis.hdc, TRANSPARENT);
                let _ = SetTextColor(
                    dis.hdc,
                    if disabled {
                        set_hint()
                    } else {
                        settings_rgb(255, 255, 255)
                    },
                );
                let mut trc = rc;
                let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
            } else {
                // 次操作：白底 + 细描边，悬停浅灰
                let (fill_key, fill_rgb) = if down {
                    ("set_btn2_down", settings_rgb(226, 229, 234))
                } else if hot {
                    ("set_hover_soft", set_hover_soft())
                } else {
                    ("set_card", set_card_bg())
                };
                let old_brush = SelectObject(dis.hdc, HGDIOBJ(cached_brush(fill_key, fill_rgb).0));
                let pen = CreatePen(PS_SOLID, 1, set_btn_line());
                let old_pen = SelectObject(dis.hdc, HGDIOBJ(pen.0));
                let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
                let _ = SelectObject(dis.hdc, old_brush);
                let _ = SelectObject(dis.hdc, old_pen);
                let _ = DeleteObject(HGDIOBJ(pen.0));
                if !state.settings_font.is_invalid() {
                    let _ = SelectObject(dis.hdc, HGDIOBJ(state.settings_font.0));
                }
                let _ = SetBkMode(dis.hdc, TRANSPARENT);
                let _ = SetTextColor(dis.hdc, set_text2());
                let mut trc = rc;
                let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
            }
            LRESULT(1)
        }
        WM_CTLCOLORSTATIC => {
            let hdc = HDC(wparam.0 as *mut c_void);
            let ctl = HWND(lparam.0 as *mut c_void);
            if GetDlgItem(hwnd, IDC_UPD_NOTES as i32).ok() == Some(ctl) {
                let bg = settings_rgb(0xFA, 0xFB, 0xFC);
                let _ = SetBkColor(hdc, bg);
                let _ = SetTextColor(hdc, set_text());
                return LRESULT(cached_brush("upd_notes_bg", bg).0 as isize);
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_COMMAND => {
            let id = (wparam.0 as u32) & 0xFFFF;
            let code = ((wparam.0 as u32) >> 16) & 0xFFFF;
            if code == BN_CLICKED_CODE {
                if id as usize == IDC_UPD_DOWNLOAD {
                    match crate::update::download_state() {
                        crate::update::DownloadState::Downloading => {}
                        crate::update::DownloadState::Done(path) => {
                            launch_downloaded_installer(hwnd, &path);
                        }
                        _ => crate::update::start_download(),
                    }
                    sync_update_dialog(hwnd);
                } else if id as usize == IDC_UPD_LATER {
                    let _ = DestroyWindow(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_NCDESTROY => {
            if UPDATE_DLG_HWND.load(Ordering::SeqCst) == hwnd.0 as isize {
                UPDATE_DLG_HWND.store(0, Ordering::SeqCst);
                if let Ok(mut g) = UPDATE_DLG_SIG.lock() {
                    g.clear();
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 关于页「复制群号」：把群号写进隐藏 EDIT，再用 WM_COPY 交给剪贴板。
fn copy_about_qq(hwnd: HWND) {
    unsafe {
        let Ok(edit) = GetDlgItem(hwnd, IDC_ABOUT_CLIP_EDIT as i32) else {
            return;
        };
        let _ = SendMessageW(edit, EM_SETSEL_MSG, WPARAM(0), LPARAM(-1));
        let _ = SendMessageW(edit, WM_COPY_MSG, WPARAM(0), LPARAM(0));
    }
}

/// 轮询小屏进程上报的设备状态；从“已连接”变为“未连接”时弹托盘提示。
/// 选「NAS 端」时本机不碰设备，也不该报「小屏已断开」。
fn poll_screen_device(state: &mut AppState) {
    let local = state.config.screen.enabled
        && state.config.screen.position != crate::config::SCREEN_POSITION_NAS;
    let cur = if local {
        crate::screen_native::device_connected()
    } else {
        None
    };
    let prev = std::mem::replace(&mut state.screen_device, cur);
    if local && prev == Some(true) && cur == Some(false) {
        tray_notify(
            state.hwnd,
            "小屏已断开",
            "USB 连接已中断，请检查数据线；重新插上后会自动恢复。",
        );
    }
}

/// 资源管理器重启时 shell 会向所有顶层窗口广播这条注册消息（"TaskbarCreated"）。
fn taskbar_created_msg() -> u32 {
    static MSG: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MSG.get_or_init(|| {
        let name: Vec<u16> = "TaskbarCreated".encode_utf16().chain(Some(0)).collect();
        unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
    })
}

/// 资源管理器重启后的恢复：托盘图标已被 shell 清空，必须重新登记，否则只能等进程重启；
/// 三环是旧 Shell_TrayWnd 的从属窗口，重建后重新绑到新任务栏。
fn rebuild_after_shell_restart(state: &mut AppState) {
    let _ = tray_init(state.hwnd, app_icons().1);
    if !state.config.capsule.taskbar_pin {
        return;
    }
    // 旧任务栏随 shell 一起销毁后，三环窗口即使句柄还在也已失去 owner：
    // 不再压在任务栏之上、也不再随任务栏隐藏，表现为"窗口存在但画不出来"。
    // 所以不能靠 IsWindow 判断存活，一律重建并绑到新任务栏。
    let old_pos = state.rings.as_ref().map(|r| {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(r.hwnd, &mut rc);
        }
        (rc.left, rc.top)
    });
    if let Some(mut r) = state.rings.take() {
        r.release();
        unsafe {
            let _ = DestroyWindow(r.hwnd);
        }
    }
    // 位置与任务栏扫描缓存一并清空，交给 sync_taskbar_state 重新选位
    state.pin_anchor = None;
    state.pin_hidden = false;
    state.seg = None;
    state.seg_rect = None;
    state.seg_at = None;
    state.pin_avoid_cand = None;
    state.pin_avoid_hits = 0;
    state.pin_avoid_x = None;
    state.pin_check_at = None;
    if !rings_ensure(state) {
        return;
    }
    if state.view.expanded() {
        // 面板展开着：sync_taskbar_state 会跳过重算，先沿用重建前的位置
        if let Some((x, y)) = old_pos {
            rings_place(state, x, y);
        }
    } else {
        sync_taskbar_state(state);
    }
    rings_paint(state, true);
    // 小屏模式：资源管理器重启后重建完仍保持隐藏
    if screen_mode_active(state) {
        hide_for_fullscreen(state);
    }
}

fn tray_remove(hwnd: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

const WM_APP_TRAY: u32 = WM_APP + 2;
/// 面板展开期间，鼠标在面板外按下（由低级鼠标钩子投递）。
/// 注意避开已在用的 WM_APP+1（数据）、+2（托盘回调）、+3（面板就绪）。
const WM_APP_CLICK_OUTSIDE: u32 = WM_APP + 4;
/// 网关会话失效/被清除：由 UI 线程清理旧 JSON 字段并提示重新登录。
pub(crate) const WM_APP_GATEWAY_CRED: u32 = WM_APP + 5;
/// 飞牛账号专用登录窗口完成（成功/取消/失败），UI 线程取结果并更新连接。
pub(crate) const WM_APP_FNOS_LOGIN: u32 = WM_APP + 6;
/// 启动时后台校验已保存网关会话的结果（1 有效 / 2 失效 / 0 暂时无法验证）。
const WM_APP_ACCOUNT_CHECK: u32 = WM_APP + 7;
/// 展开期间安装的全局低级鼠标钩子句柄；0 表示未安装
static MOUSE_HOOK: AtomicIsize = AtomicIsize::new(0);
/// 主窗口句柄：钩子回调在消息泵上下文里执行，投递消息时也要能拿到它
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
const ID_TRAY_SETTINGS: u32 = 1001;
const ID_TRAY_EXIT: u32 = 1002;
/// 托盘菜单的三种互斥显示模式
const ID_TRAY_MODE_CAPSULE: u32 = 1005;
const ID_TRAY_MODE_RINGS: u32 = 1006;
const ID_TRAY_MODE_SCREEN: u32 = 1007;
/// 展开/收起动效定时器 ID
const IDT_ANIM: usize = 0x4A11;
/// 固定在任务栏时，周期性把窗口重新提到任务栏之上的定时器 ID
const IDT_PIN: usize = 0x4A12;
/// 全屏应用检测定时器 ID（500ms 一次，游戏进出全屏时及时隐藏/恢复）
const IDT_FS: usize = 0x4A13;
/// 小屏设备状态定时器 ID（1s 一次，轮询 status.json 并弹断开提示）
const IDT_SCREEN_STATE: usize = 0x4A15;
/// 版本检查定时器 ID（6 小时一次；启动时另立即检查一次）
const IDT_UPDATE: usize = 0x4A16;
/// 设置窗透明度的可调范围（千分比，1.0 = 100%）
const OPACITY_MIN_PER_MILLE: u32 = 300;
const OPACITY_MAX_PER_MILLE: u32 = 1000;

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr as *mut AppState);

    match msg {
        WM_APP_DATA => {
            paint_frame(state, false);
            // 固定在任务栏时，收起态三环由任务栏内的子窗口显示，随数据同步刷新
            rings_paint(state, false);
            LRESULT(0)
        }
        WM_APP_PANEL => {
            // 后台面板构建完成：seq 与上帧相同（数据未变、仅面板就绪），
            // 必须强制重绘一帧，否则会被 seq 去重早退、新面板要等下一秒数据帧才上屏。
            // 面板高度可能随设备增减变化，固定态展开时同步窗口高度（几何未变会被跳过）。
            if state.config.capsule.taskbar_pin && state.view.expanded() {
                resize_window(state);
            }
            paint_frame(state, true);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDT_ANIM => {
            let more = state.view.tick();
            resize_window(state);
            paint_frame(state, true);
            if !more {
                unsafe {
                    let _ = KillTimer(hwnd, IDT_ANIM);
                }
                // 固定到任务栏：收起动画结束后面板直接消失，收起态由任务栏内三环窗口承担
                if state.config.capsule.taskbar_pin && !state.view.expanded() {
                    unsafe {
                        let _ = ShowWindow(state.hwnd, SW_HIDE);
                    }
                    acrylic_show(state, false);
                } else if !state.view.expanded() {
                    // 收起完成：回到配置里记的收起态落点。展开时若为让长面板进屏而临时上移，
                    // 这个位移不该被带进收起态（竖排 838 高的面板在矮屏上会触发）。
                    if let (Some(cx), Some(cy)) = (state.config.capsule.x, state.config.capsule.y) {
                        let mut rc = RECT::default();
                        unsafe {
                            let _ = GetWindowRect(state.hwnd, &mut rc);
                        }
                        if rc.left != cx || rc.top != cy {
                            unsafe {
                                let _ = SetWindowPos(
                                    state.hwnd,
                                    None,
                                    cx,
                                    cy,
                                    0,
                                    0,
                                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                                );
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDT_PIN => {
            // 周期重估任务栏空间：任务栏内容变化（天气/小组件开关）时重新选空段并归位三环。
            if state.config.capsule.taskbar_pin {
                sync_taskbar_state(state);
            } else {
                unsafe {
                    let _ = KillTimer(hwnd, IDT_PIN);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDT_FS => {
            sync_fullscreen_state(state);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDT_SCREEN_STATE => {
            poll_screen_device(state);
            poll_update_notice(state);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == IDT_UPDATE => {
            crate::update::start_check();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = lparam.0 as i16 as i32;
            let y = (lparam.0 >> 16) as i16 as i32;
            state.dragging = true;
            state.drag_start = (x, y);
            state.drag_moved = false;
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            state.drag_origin = (pt.x, pt.y);
            let _ = SetCapture(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // 大卡网络柱图悬停：柱子下标变化时重绘一次（不是每帧）
            if state.view.expanded() {
                let hx = lparam.0 as i16 as i32;
                let hy = (lparam.0 >> 16) as i16 as i32;
                if state.view.set_hover_bar(state.view.hit_bar(hx, hy)) {
                    paint_frame(state, true);
                }
                // 登记离开通知，鼠标移出窗口时收到 WM_MOUSELEAVE
                unsafe {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            // 固定到任务栏时主窗口只作展开面板显示，不参与拖动（收起态由任务栏内三环窗口拖动换位）
            if state.config.capsule.taskbar_pin {
                return LRESULT(0);
            }
            if state.dragging {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                if (pt.x - state.drag_origin.0).abs() >= 4
                    || (pt.y - state.drag_origin.1).abs() >= 4
                {
                    state.drag_moved = true;
                }
                // 未固定：自由拖动
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                let mut rc = RECT::default();
                let _ = GetWindowRect(hwnd, &mut rc);
                let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                let mut nx = rc.left + (x - state.drag_start.0);
                let mut ny = rc.top + (y - state.drag_start.1);
                snap_to_work_area(hwnd, w, h, &mut nx, &mut ny);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    nx,
                    ny,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            // 鼠标离开窗口：清掉柱图悬停高亮
            if state.view.set_hover_bar(None) {
                paint_frame(state, true);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if state.dragging {
                state.dragging = false;
                let _ = ReleaseCapture();
                let x = lparam.0 as i16 as i32;
                let y = (lparam.0 >> 16) as i16 as i32;
                if !state.drag_moved {
                    // 展开态点中顶栏设置齿轮 → 打开设置窗口，不收起胶囊
                    if state.view.hit_settings(x, y) {
                        open_settings(state, SettingsAnchor::Panel);
                    } else if !state.view.expanded() || click_on_capsule_bar(state, x, y) {
                        // 收起态点胶囊 → 展开；展开态只有点到胶囊条（竖条 / 顶栏）才收起。
                        // 点在面板正文（大卡尤甚）不做任何事，收起只交给「点面板外」钩子，
                        // 否则齿轮命中稍有偏差就会把面板关掉。
                        toggle_expand(state);
                    }
                } else if !state.config.capsule.taskbar_pin && !state.view.expanded() {
                    // 收起态拖动落定：记住位置（下次启动回到这里），
                    // 并让"自动"档按新位置判定横排/竖排（贴到左右边缘即变竖条）
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(state.hwnd, &mut rc);
                    state.config.capsule.x = Some(rc.left);
                    state.config.capsule.y = Some(rc.top);
                    let _ = crate::config::save(&state.config);
                    apply_layout(state, true);
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            // 胶囊条形态：右键弹出与托盘一致的菜单
            show_tray_menu(state);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u32 == VK_ESCAPE.0 as u32 {
                collapse(state);
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            dbg_log("WM_KILLFOCUS");
            // 设置窗口打开时它才是前台，不因此收起
            if state.view.expanded() && wparam.0 as isize != state.settings_hwnd.0 as isize {
                // 固定到任务栏时，鼠标移向任务栏/三环也会让面板失焦——此时不能收起，
                // 否则用户还没点到三环面板就没了（点三环收起也因此失效）。
                let over_own = cursor_over_main(state)
                    || state
                        .rings
                        .as_ref()
                        .is_some_and(|r| cursor_over_window(r.hwnd));
                if !over_own {
                    collapse(state);
                }
            }
            LRESULT(0)
        }
        WM_APP_CLICK_OUTSIDE => {
            // 面板展开时，点击自身窗口（面板/三环）以外的任意位置即收起。
            // 用全局鼠标钩子而不是窗口焦点：面板是置顶浮窗，经常拿不到前台焦点，
            // 只靠 WM_KILLFOCUS 会出现"点了桌面面板不收"的情况。
            // 设置窗口开着时不收起，避免调设置时面板闪没。
            if state.config.capsule.click_outside_collapse
                && state.view.expanded()
                && state.settings_hwnd.0.is_null()
            {
                let over_own = cursor_over_main(state)
                    || state
                        .rings
                        .as_ref()
                        .is_some_and(|r| cursor_over_window(r.hwnd));
                if !over_own {
                    collapse(state);
                }
            }
            LRESULT(0)
        }
        WM_APP_GATEWAY_CRED => {
            if let Some((target, _fnos, _cookie)) = crate::config::take_gateway_cred() {
                let matched = state.config.nas.addr() == target.trim().trim_end_matches('/');
                dbg_log(&format!(
                    "gateway session invalidated target_matched={matched}"
                ));
                if matched {
                    let _ = crate::secure_store::clear_for(&target);
                    state.config.nas.gateway_cookie.clear();
                    state.config.nas.gateway_token.clear();
                    if let Err(e) = crate::config::save(&state.config) {
                        eprintln!("[App] 清除失效网关凭据失败：{e}");
                    }
                    state.account_status = AccountStatus::Expired;
                    state.account_note = None;
                    // 会话过期/被撤销：只更新状态，不自动弹出设置窗（授权由用户手动触发）
                    if !state.settings_hwnd.0.is_null() {
                        let settings = state.settings_hwnd;
                        settings_update_account_status(settings, state);
                        settings_update_conn_status(settings, state);
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_ACCOUNT_CHECK => {
            let res = ACCOUNT_CHECK_RESULT.lock().ok().and_then(|mut g| g.take());
            if let Some((target, cookie_hash, code)) = res {
                let matched = state.config.nas.addr() == target.trim().trim_end_matches('/');
                if matched {
                    let current = crate::secure_store::load_for(&target);
                    let same_hash = current
                        .as_deref()
                        .map(|c| {
                            let mut s = crate::sha256::Sha256::new();
                            s.update(c.as_bytes());
                            s.finish_hex() == cookie_hash
                        })
                        .unwrap_or(false);
                    match code {
                        1 => {
                            if same_hash {
                                state.account_status = AccountStatus::LoggedIn;
                                state.account_note = None;
                            } else if state.account_status == AccountStatus::Checking
                                && current.is_none()
                            {
                                state.account_status = AccountStatus::LoggedOut;
                            }
                        }
                        2 => {
                            if same_hash {
                                let _ = crate::secure_store::clear_for(&target);
                                state.config.nas.gateway_cookie.clear();
                                state.config.nas.gateway_token.clear();
                                if let Err(e) = crate::config::save(&state.config) {
                                    eprintln!("[App] 清除失效网关凭据失败：{e}");
                                }
                                state.account_status = AccountStatus::Expired;
                                state.account_note = None;
                                // 确保数据源不再用旧会话连接
                                let _ = state.cmd_tx.send(SourceCmd::SetTarget(
                                    state.config.nas.addr(),
                                    state.config.nas.token.clone(),
                                    String::new(),
                                    String::new(),
                                ));
                                // 启动校验发现会话失效：只标记为已过期，不自动弹出设置窗
                            }
                        }
                        _ => {
                            if state.account_status == AccountStatus::Checking {
                                state.account_status = AccountStatus::Unverified;
                            }
                        }
                    }
                    if !state.settings_hwnd.0.is_null() {
                        let settings = state.settings_hwnd;
                        settings_update_account_status(settings, state);
                        settings_update_conn_status(settings, state);
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_FNOS_LOGIN => {
            if let Some(outcome) = crate::gateway_login::take_result() {
                let settings = state.settings_hwnd;
                match outcome {
                    crate::gateway_login::LoginOutcome::Success {
                        target,
                        cookie_name,
                    } => {
                        let target_norm = target.trim().trim_end_matches('/').to_string();
                        let matched = state.config.nas.addr() == target_norm;
                        dbg_log(&format!(
                            "fnos login done cookie_name={cookie_name} target_matched={matched}"
                        ));
                        state.account_note = None;
                        let mut applied = false;
                        if !settings.0.is_null() {
                            let addr_text = get_dlg_text(settings, IDC_ADDR_EDIT as i32);
                            let token_text = get_dlg_text(settings, IDC_TOKEN_EDIT as i32);
                            let mut probe = state.config.nas.clone();
                            if probe.set_addr(&addr_text) && probe.addr() == target_norm {
                                let _ = settings_apply_and_reconnect(
                                    state,
                                    settings,
                                    &addr_text,
                                    &token_text,
                                );
                                applied = true;
                            }
                        } else if matched {
                            state.config.nas.gateway_cookie.clear();
                            state.config.nas.gateway_token.clear();
                            if let Err(e) = crate::config::save(&state.config) {
                                eprintln!("[App] 保存配置失败：{e}");
                            }
                            let cookie = crate::secure_store::load_for(&state.config.nas.addr())
                                .unwrap_or_default();
                            let _ = state.cmd_tx.send(SourceCmd::SetTarget(
                                state.config.nas.addr(),
                                state.config.nas.token.clone(),
                                cookie,
                                String::new(),
                            ));
                            applied = true;
                        }
                        if applied {
                            state.conn_test_status = None;
                            state.account_status = AccountStatus::LoggedIn;
                            state.account_note = None;
                        } else {
                            state.account_status = AccountStatus::LoggedOut;
                            state.account_note = Some(
                                "NAS 账号授权成功，但当前 FN ID 与授权地址不一致，请重新授权"
                                    .to_string(),
                            );
                        }
                        if !settings.0.is_null() {
                            set_dlg_text(settings, IDC_TEST_RESULT as i32, "");
                            settings_update_account_status(settings, state);
                            settings_update_conn_status(settings, state);
                        }
                    }
                    crate::gateway_login::LoginOutcome::Cancelled(msg) => {
                        dbg_log(&format!("fnos login cancelled: {msg}"));
                        let still_logged = state.account_prev == AccountStatus::LoggedIn
                            && crate::secure_store::load_for(&state.config.nas.addr()).is_some();
                        state.account_status = if still_logged {
                            AccountStatus::LoggedIn
                        } else {
                            AccountStatus::LoggedOut
                        };
                        state.account_note = Some(if still_logged {
                            "已取消重新授权，当前授权仍有效".to_string()
                        } else {
                            "已取消 NAS 账号授权".to_string()
                        });
                        if !settings.0.is_null() {
                            settings_update_account_status(settings, state);
                            settings_update_conn_status(settings, state);
                        }
                    }
                    crate::gateway_login::LoginOutcome::Failed(msg) => {
                        dbg_log(&format!("fnos login failed: {msg}"));
                        let still_logged = state.account_prev == AccountStatus::LoggedIn
                            && crate::secure_store::load_for(&state.config.nas.addr()).is_some();
                        state.account_status = if still_logged {
                            AccountStatus::LoggedIn
                        } else {
                            AccountStatus::LoggedOut
                        };
                        // 失败原因（如「配对令牌错误或与当前 NAS 不匹配」）直接展示给用户，便于自助排查
                        state.account_note = Some(if still_logged {
                            "重新授权未完成，当前授权仍有效".to_string()
                        } else {
                            msg
                        });
                        if !settings.0.is_null() {
                            settings_update_account_status(settings, state);
                            settings_update_conn_status(settings, state);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_APP_TRAY => {
            if lparam.0 as u32 == WM_RBUTTONUP {
                show_tray_menu(state);
            }
            LRESULT(0)
        }
        m if m == taskbar_created_msg() => {
            // 资源管理器重启：shell 会清空整个通知区域，托盘图标必须重新登记
            dbg_log("TaskbarCreated");
            rebuild_after_shell_restart(state);
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 as u32;
            if id == ID_TRAY_EXIT {
                let _ = state.cmd_tx.send(SourceCmd::Shutdown);
                tray_remove(state.hwnd);
                PostQuitMessage(0);
            } else if id == ID_TRAY_SETTINGS {
                // 从托盘菜单打开：在光标（托盘图标）处弹出
                open_settings(state, SettingsAnchor::Cursor);
            } else if id == ID_TRAY_MODE_CAPSULE {
                set_display_mode(state, crate::config::SCREEN_MODE_CAPSULE);
            } else if id == ID_TRAY_MODE_RINGS {
                set_display_mode(state, crate::config::SCREEN_MODE_RINGS);
            } else if id == ID_TRAY_MODE_SCREEN {
                set_display_mode(state, crate::config::SCREEN_MODE_SCREEN);
            }
            LRESULT(0)
        }
        WM_DESTROY | WM_CLOSE => {
            dbg_log("WM_DESTROY/CLOSE");
            let _ = state.cmd_tx.send(SourceCmd::Shutdown);
            tray_remove(state.hwnd);
            rings_destroy(state);
            // 清理全局鼠标钩子（规范做法：虽然进程结束时系统会自动清理，但应主动释放）
            mouse_hook_remove();
            // 结束后台托管的小屏进程，避免残留占串口
            crate::screen_native::stop();
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// 点击是否落在「可收起的胶囊条」上：竖排是窗口另一侧的竖条，横排是顶部那条胶囊。
/// 超大卡片的窗口本身就是整块面板；固定到任务栏时收起由三环负责——两种情况都返回 false，
/// 即展开态点面板正文不会收起。
fn click_on_capsule_bar(state: &AppState, x: i32, y: i32) -> bool {
    if state.config.capsule.expand_big() || state.config.capsule.taskbar_pin {
        return false;
    }
    let sh = match state.shared.read() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[App] RwLock poisoned in click_on_capsule_bar: {:?}", e);
            return false;
        }
    };
    if sh.vertical {
        let bar_x0 = if sh.panel_left {
            capsule_view::PANEL_W as i32
        } else {
            0
        };
        x >= bar_x0 && x < bar_x0 + capsule_view::PILL_V_W as i32
    } else {
        y < CAPSULE_H as i32
    }
}

/// 光标是否落在主窗口的**可见内容**上。
/// 竖排展开时窗口右侧（或左侧）有一条只放竖条的透明空带，点在空带上应视为"面板外"，
/// 否则点面板旁边的空白收不起面板。
fn cursor_over_main(state: &AppState) -> bool {
    let mut pt = POINT::default();
    let mut rc = RECT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        if GetWindowRect(state.hwnd, &mut rc).is_err() {
            return false;
        }
    }
    if pt.x < rc.left || pt.x >= rc.right || pt.y < rc.top || pt.y >= rc.bottom {
        return false;
    }
    let sh = match state.shared.read() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[App] RwLock poisoned in cursor_over_main: {:?}", e);
            return false;
        }
    };
    if !(sh.vertical && state.view.expanded()) {
        return true;
    }
    let (x, y) = (pt.x - rc.left, pt.y - rc.top);
    let panel_x0 = if sh.panel_left {
        0
    } else {
        capsule_view::PILL_V_W as i32
    };
    let bar_x0 = if sh.panel_left {
        capsule_view::PANEL_W as i32
    } else {
        0
    };
    let on_panel = x >= panel_x0 && x < panel_x0 + capsule_view::PANEL_W as i32;
    let on_bar = x >= bar_x0
        && x < bar_x0 + capsule_view::PILL_V_W as i32
        && y < capsule_view::PILL_V_H as i32;
    on_panel || on_bar
}

/// 光标当前是否落在指定窗口矩形内。
fn cursor_over_window(h: HWND) -> bool {
    if h.0.is_null() {
        return false;
    }
    let mut pt = POINT::default();
    let mut rc = RECT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        if GetWindowRect(h, &mut rc).is_err() {
            return false;
        }
    }
    pt.x >= rc.left && pt.x < rc.right && pt.y >= rc.top && pt.y < rc.bottom
}

/// 安装全局低级鼠标钩子（仅在面板展开期间存在，收起立即卸载，常驻零开销）。
fn mouse_hook_install() {
    if MOUSE_HOOK.load(Ordering::Relaxed) != 0 {
        return;
    }
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        if let Ok(h) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook_proc), instance, 0) {
            MOUSE_HOOK.store(h.0 as isize, Ordering::Relaxed);
        }
    }
}

fn mouse_hook_remove() {
    let v = MOUSE_HOOK.swap(0, Ordering::Relaxed);
    if v != 0 {
        unsafe {
            let _ = UnhookWindowsHookEx(HHOOK(v as *mut c_void));
        }
    }
}

/// 低级鼠标钩子回调：钩子在安装它的线程（本进程消息泵）里被调用，
/// 因此这里只做最轻的事——把「按钮按下」投给主窗口，是否在面板外、要不要收起
/// 都交给 wndproc 判定，避免在钩子里做窗口操作拖慢全局鼠标输入。
unsafe extern "system" fn mouse_hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        let m = wparam.0 as u32;
        if m == WM_LBUTTONDOWN || m == WM_RBUTTONDOWN || m == WM_MBUTTONDOWN {
            let h = MAIN_HWND.load(Ordering::Relaxed);
            if h != 0 {
                let _ = PostMessageW(
                    HWND(h as *mut c_void),
                    WM_APP_CLICK_OUTSIDE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

fn collapse(state: &mut AppState) {
    if !state.view.expanded() {
        return;
    }
    mouse_hook_remove(); // 面板收起，撤掉"点外部收起"用的全局鼠标钩子
    dbg_log("collapse");
    state.view.set_expanded(false);
    let _ = state.cmd_tx.send(SourceCmd::SetDetail(Detail::Collapsed));
    // 收起动画（固定到任务栏时从下往上缩回任务栏）；动画结束由 IDT_ANIM 收尾隐藏窗口
    start_anim(state);
}

fn paint_frame(state: &mut AppState, force: bool) {
    // 固定到任务栏但无可用槽位时窗口已隐藏，无需上屏
    if state.pin_hidden {
        return;
    }
    // 固定到任务栏的收起态由任务栏内的三环子窗口显示，主窗口此时隐藏
    if state.config.capsule.taskbar_pin && !state.view.expanded() {
        return;
    }
    let seq = match state.shared.read() {
        Ok(g) => g.seq(),
        Err(e) => {
            eprintln!("[App] RwLock poisoned in paint_frame seq check: {:?}", e);
            return;
        }
    };
    if !force && seq == state.last_seq {
        return;
    }
    state.last_seq = seq;

    let frame_data = match state.shared.read() {
        Ok(g) => g.grab(),
        Err(e) => {
            eprintln!("[App] RwLock poisoned in paint_frame grab: {:?}", e);
            return;
        }
    };
    // 超大卡片：几何按当前显示器工作区算好下发给视图（面板大小恒定，与卡片数无关）
    if state.config.capsule.expand_big() {
        let g = big_geometry(state);
        state.view.set_big_geometry(g.0, g.1, g.2);
    }
    let (vis_w, vis_h) = state.view.frame_size(&frame_data.as_frame());
    let (buf_w, buf_h) = state.view.buffer_size(&frame_data.as_frame());

    // 像素缓冲与 DIB 按“缓冲尺寸”分配：展开动画期间尺寸恒定为全展开尺寸，
    // 只在收起↔展开切换时各重建一次，避免动画每帧分配像素缓冲、重建 GDI DIB。
    if state.pix.width() != buf_w || state.pix.height() != buf_h {
        state.pix = tiny_skia::Pixmap::new(buf_w, buf_h).unwrap();
        // 旧 DIB 可能仍被 back_dc 选中：此时 DeleteObject 会静默失败并泄漏。
        // 保留 hbmp 句柄，等 ensure_dib 选入新 DIB 后再删除旧句柄。
        state.dib_bits = null_mut();
        state.dib_size = (0, 0);
    }

    // 只清可视矩形（缓冲可能高于/宽于可视区，动画期外沿不可见）。
    let mut clear = tiny_skia::Paint::default();
    clear.set_color_rgba8(0, 0, 0, 0);
    clear.blend_mode = tiny_skia::BlendMode::Source;
    state.pix.fill_rect(
        tiny_skia::Rect::from_xywh(0.0, 0.0, vis_w as f32, vis_h as f32).unwrap(),
        &clear,
        tiny_skia::Transform::identity(),
        None,
    );
    let presented = state.view.render(
        &mut state.pix,
        &frame_data.as_frame(),
        state.font.as_ref(),
        (vis_w, vis_h),
    );
    if !presented {
        // 视图判定本帧画面无变化（稳态数据帧已派发后台构建，等 WM_APP_PANEL
        // 携带新面板再上屏）：跳过像素拷贝与 UpdateLayeredWindow 提交。
        return;
    }

    // 暗色主题：整套界面按亮色构建，上屏前一次性把中性色翻转（彩色状态色原样保留）
    if frame_data.dark {
        capsule_view::apply_dark(&mut state.pix);
    }

    let opacity = state.config.capsule.opacity.clamp(0.05, 1.0);
    let fade = state.view.row_fade();
    blit_and_present(
        state.hwnd,
        &mut state.pix,
        state.back_dc,
        &mut state.hbmp,
        &mut state.dib_bits,
        &mut state.dib_size,
        opacity,
        fade,
        buf_h,
        (vis_w, vis_h),
    );
}

/// 把已渲染好的预乘 RGBA 像素缓冲按整体不透明度与逐行淡入处理后，
/// 完成 RGBA→BGRA 交换，经 GDI DIB + UpdateLayeredWindow 上屏。
/// 任务栏内三环子窗口与主窗口共用本函数。
#[allow(clippy::too_many_arguments)]
fn blit_and_present(
    hwnd: HWND,
    pix: &mut tiny_skia::Pixmap,
    back_dc: HDC,
    hbmp: &mut HBITMAP,
    dib_bits: &mut *mut c_void,
    dib_size: &mut (u32, u32),
    opacity: f32,
    fade: &[u8],
    buf_h: u32,
    vis: (u32, u32),
) {
    // 防御性夹取：frame_size 与 buffer_size 在某些动画边界上可能短暂不一致，
    // 可视区绝不能超过已分配的缓冲，否则下面的逐行切片会越界 panic。
    let buf_w = pix.width();
    let vis_w = vis.0.min(buf_w);
    let vis_h = vis.1.min(buf_h);
    let buf_stride = buf_w as usize * 4;
    let vis_row_bytes = vis_w as usize * 4;
    // 乘法用按行惰性构建的 256 项查找表：全帧行不透明度只有少数几种
    // （顶栏/面板），避免每像素数百万次 f32↔u8 转换。
    let data = pix.data_mut();
    let mut lut_key: i32 = -1;
    let mut lut = [0u8; 256];
    for y in 0..vis_h as usize {
        let f = fade.get(y).copied().unwrap_or(255) as i32;
        let start = y * buf_stride;
        let row = &mut data[start..start + vis_row_bytes];
        if f == 255 && opacity >= 0.9999 {
            for px4 in row.as_chunks_mut::<4>().0 {
                px4.swap(0, 2);
            }
        } else {
            if f != lut_key {
                lut_key = f;
                let k = opacity * f as f32 / 255.0;
                for (v, e) in lut.iter_mut().enumerate() {
                    // 源 alpha 非 0 的像素，缩放后**至少保留 1**：分层窗口的命中测试按 alpha
                    // 判定，乘完透明度取整到 0 会让这块区域变成"鼠标穿透"。三环窗口整块铺的
                    // alpha=1 近透明底就是这么被 70%/55% 透明度抹掉的——表现为"必须点在三环的
                    // 数值上才能弹出面板"；保留到 1 则与 100% 不透明度时的可点区域完全一致，
                    // 视觉上 0→1 无差别。源 alpha=0 的区域仍然保持穿透。
                    *e = if v == 0 {
                        0
                    } else {
                        (v as f32 * k).max(1.0) as u8
                    };
                }
            }
            for px4 in row.as_chunks_mut::<4>().0 {
                px4[0] = lut[px4[0] as usize];
                px4[1] = lut[px4[1] as usize];
                px4[2] = lut[px4[2] as usize];
                px4[3] = lut[px4[3] as usize];
                px4.swap(0, 2);
            }
        }
    }

    if !ensure_dib(back_dc, hbmp, dib_bits, dib_size, buf_w, buf_h) {
        // DIB 创建失败（GDI 句柄耗尽/内存不足）：本帧不上屏，避免向空指针拷贝。
        return;
    }

    // DIB 与像素缓冲等宽（stride 相同），逐行拷贝可视区域到 DIB 左上矩形。
    unsafe {
        let src = pix.data().as_ptr();
        let dst = *dib_bits as *const u8;
        for y in 0..vis_h as usize {
            let off = y * buf_stride;
            std::ptr::copy_nonoverlapping(src.add(off), dst.add(off) as *mut u8, vis_row_bytes);
        }
    }

    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    let pt_dst = POINT {
        x: rc.left,
        y: rc.top,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: vis_w as i32,
        cy: vis_h as i32,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        let screen_dc = GetDC(HWND(null_mut()));
        let _ = UpdateLayeredWindow(
            hwnd,
            screen_dc,
            Some(&pt_dst as *const POINT),
            Some(&size as *const SIZE),
            back_dc,
            Some(&pt_src as *const POINT),
            COLORREF(0),
            Some(&blend as *const BLENDFUNCTION),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(HWND(null_mut()), screen_dc);
    }
}

fn ensure_dib(
    back_dc: HDC,
    hbmp: &mut HBITMAP,
    dib_bits: &mut *mut c_void,
    dib_size: &mut (u32, u32),
    w: u32,
    h: u32,
) -> bool {
    if *dib_size == (w, h) {
        return true;
    }
    let old_hbmp = *hbmp;
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: w * h * 4,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let mut bits: *mut c_void = null_mut();
    let hbmp_new = unsafe {
        CreateDIBSection(
            back_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            HANDLE(null_mut()),
            0,
        )
        .unwrap_or_default()
    };
    if hbmp_new.0.is_null() || bits.is_null() {
        if !hbmp_new.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbmp_new.0));
            }
        }
        // 保留旧 DIB 与旧尺寸不变，下一次调用重试；本帧由调用方跳过。
        *dib_bits = null_mut();
        return false;
    }
    unsafe {
        // 先把新 DIB 选入 DC，旧 DIB 才会被 SelectObject 换出，随后 DeleteObject 才能成功。
        let _ = SelectObject(back_dc, HGDIOBJ(hbmp_new.0));
        if !old_hbmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(old_hbmp.0));
        }
    }
    *hbmp = hbmp_new;
    *dib_bits = bits;
    *dib_size = (w, h);
    true
}

fn toggle_expand(state: &mut AppState) {
    set_panel_open(state, !state.view.expanded());
}

/// 展开/收起胶囊面板。
/// 固定到任务栏时三环常驻任务栏、不参与形变：展开＝显示并聚焦面板窗口，收起＝直接隐藏。
/// 注意用「按下时的意图」而不是「当前状态取反」来调用：三环窗口是任务栏的从属窗口，
/// 按下它会先让面板失焦（WM_KILLFOCUS → collapse），若抬起时再按当前状态取反会把面板又展开。
fn set_panel_open(state: &mut AppState, open: bool) {
    dbg_log(&format!("set_panel_open open={open}"));
    // 小屏模式：胶囊面板不允许被任何路径展开显示
    if open && screen_mode_active(state) {
        return;
    }
    // 展开期间挂全局鼠标钩子（点面板外任意位置收起），收起时立即撤掉；
    // 设置里关掉"点击面板外自动收起"就不挂，面板只在按 Esc / 点胶囊时收起
    if open {
        if state.config.capsule.click_outside_collapse {
            mouse_hook_install();
        }
    } else {
        mouse_hook_remove();
    }
    let changed = state.view.expanded() != open;
    if changed {
        state.view.set_expanded(open);
        let detail = if open {
            Detail::Expanded
        } else {
            Detail::Collapsed
        };
        let _ = state.cmd_tx.send(SourceCmd::SetDetail(detail));
    }
    let pinned = state.config.capsule.taskbar_pin;
    if pinned && !changed {
        return; // 固定态已处于目标状态，无需重播动画
    }
    if open {
        // 展开前先把窗口摆到位（几何变化在隐藏态完成，避免显示瞬间闪现旧位置）
        resize_window(state);
        unsafe {
            let _ = ShowWindow(state.hwnd, SW_SHOWNA);
        }
        // 注意：亚克力磨砂背景层**不再显示**。它此前只挂在固定态，导致同一透明度下
        // 三环模式的面板比横/竖排"厚"一层（面板底下多垫了一块系统磨砂）；用户已要求去掉
        // 磨砂效果，这里统一为不加背景，两种模式的透明度表现就一致了。
        // 若要恢复"两种模式都带磨砂"，改成在这里无条件 acrylic_show(state, true)
        // 并让 resize_window 里也无条件 acrylic_place。
    }
    if pinned {
        if open {
            unsafe {
                let _ = SetActiveWindow(state.hwnd);
            }
        }
        // 固定到任务栏：面板底边贴任务栏，动画从下往上长出；收起动画结束时隐藏窗口
        start_anim(state);
        return;
    }
    if !changed {
        return;
    }
    if open {
        unsafe {
            let _ = SetActiveWindow(state.hwnd);
        }
    }
    start_anim(state);
}

/// 启动/继续展开动画：16ms 定时器逐帧推进。
fn start_anim(state: &mut AppState) {
    unsafe {
        let _ = SetTimer(state.hwnd, IDT_ANIM, 16, None);
    }
    resize_window(state);
    paint_frame(state, true);
}

/// 超大卡片几何：宽 660（工作区太窄时收窄）；高恒定按 6 个卡位算，
/// 不随勾选 / 可读卡片数变化（上限为工作区高 − 24）。
/// 贴边侧跟任务栏走：任务栏竖直位于屏幕右半时改贴左侧，其余情况贴右侧。
fn big_geometry(state: &AppState) -> (u32, u32, bool) {
    let wa = monitor_work_area(unsafe { MonitorFromWindow(state.hwnd, MONITOR_DEFAULTTONEAREST) });
    let full_w = (wa.right - wa.left).max(1) as u32;
    let full_h = (wa.bottom - wa.top).max(1) as u32;
    let w = capsule_view::BIG_W.min(full_w.saturating_sub(24)).max(320);
    // 面板大小固定：不随内张小卡片增减而变（放不下的部分由工作区高度封顶）
    let h = capsule_view::big_panel_height()
        .min(full_h.saturating_sub(24))
        .max(320);
    let left = taskbar_rect().is_some_and(|tr| {
        let (tw, th) = (tr.right - tr.left, tr.bottom - tr.top);
        th > tw && tr.left > wa.left + (wa.right - wa.left) / 2
    });
    (w, h, left)
}

/// 按当前动画进度重设窗口；宽度变化时保持右缘不动（向左展开/收回）。
/// 固定在任务栏时：面板在任务栏内三环上水平居中；任务栏在下方则面板向上生长（底边贴任务栏顶）。
fn resize_window(state: &mut AppState) {
    let frame_data = match state.shared.read() {
        Ok(g) => g.grab(),
        Err(e) => {
            eprintln!("[App] RwLock poisoned in resize_window: {:?}", e);
            return;
        }
    };
    let frame = frame_data.as_frame();
    // 超大卡片：几何按工作区下发；展开期间窗口一次到位，动画只让内容滑入
    let big = if state.config.capsule.expand_big() {
        let g = big_geometry(state);
        state.view.set_big_geometry(g.0, g.1, g.2);
        Some(g)
    } else {
        None
    };
    let (w, h) = state.view.frame_size(&frame);
    // 固定态：亚克力层按“可见面板高度”跟随（底/顶边与面板一致，随内容一起生长/收回）
    let vis_h = state.view.visible_panel_h(&frame) as i32;
    let up = frame.expand_up;
    unsafe {
        let mut rc = RECT::default();
        let _ = GetWindowRect(state.hwnd, &mut rc);
        let (x, y) = if let Some((_, _, left)) = big.filter(|_| state.view.expanded()) {
            // 贴工作区侧边：上下各 12，宽度取 big_geometry 的结果
            let wa = monitor_work_area(MonitorFromWindow(state.hwnd, MONITOR_DEFAULTTONEAREST));
            let x = if left {
                wa.left + 12
            } else {
                wa.right - 12 - w as i32
            };
            (x, wa.top + 12)
        } else {
            match (state.config.capsule.taskbar_pin, state.pin_anchor) {
                (true, Some((px, py, up))) => {
                    // 面板（320 宽）在任务栏内三环（CAPSULE_W 宽）上水平居中
                    let mut x = px + (CAPSULE_W as i32 - w as i32) / 2;
                    // 居中后可能探出屏幕边缘，夹回工作区
                    let mut wa = RECT::default();
                    let _ = SystemParametersInfoW(
                        SPI_GETWORKAREA,
                        0,
                        Some(&mut wa as *mut RECT as *mut c_void),
                        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                    );
                    if wa.right > wa.left {
                        x = x.clamp(wa.left, (wa.right - w as i32).max(wa.left));
                    }
                    let y = if up {
                        taskbar_rect()
                            .map(|t| t.top)
                            .unwrap_or(py + CAPSULE_H as i32)
                            - h as i32
                    } else {
                        taskbar_rect().map(|t| t.bottom).unwrap_or(py)
                    };
                    (x, y)
                }
                _ => {
                    // 未固定：横排与"竖条贴右缘"都保持右缘不动（面板向左推/向下长）；
                    // 只有"竖条贴左缘"时保持左缘不动（面板向右推）。
                    let (mut x, mut y) = if frame.vertical && !frame.panel_left {
                        (rc.left, rc.top)
                    } else {
                        (rc.right - w as i32, rc.top)
                    };
                    // 竖排面板很长（含全部卡片可达 800+）：底边超出工作区时整体上移，
                    // 保证竖条与面板都在屏内（方案 A：面板顶边对齐竖条顶边，超了就整体上夹）。
                    // 横向同理：面板 + 竖条共 376 宽，贴边展开时可能越过本显示器边界，
                    // 不夹回来就会"露到隔壁副屏上"。
                    let wa =
                        monitor_work_area(MonitorFromWindow(state.hwnd, MONITOR_DEFAULTTONEAREST));
                    if wa.right > wa.left {
                        x = x.clamp(wa.left, (wa.right - w as i32).max(wa.left));
                    }
                    if wa.bottom > wa.top {
                        y = y.min(wa.bottom - h as i32).max(wa.top);
                    }
                    (x, y)
                }
            }
        };
        // 几何未变时跳过 SetWindowPos：固定态展开动画只动内容，窗口尺寸一次到位，
        // 而 SWP_FRAMECHANGED 每帧都触发 WM_NCCALCSIZE，是展开动画抖动的根源。
        if !(rc.left == x
            && rc.top == y
            && (rc.right - rc.left) as u32 == w
            && (rc.bottom - rc.top) as u32 == h)
        {
            let _ = SetWindowPos(
                state.hwnd,
                HWND_TOPMOST,
                x,
                y,
                w as i32,
                h as i32,
                SWP_FRAMECHANGED | SWP_NOACTIVATE,
            );
        }

        // 亚克力磨砂背景层：与可见面板同框。固定态面板一次到位、内容由底部（向上展开时）
        // 生长，故背景层底边对齐面板底边、高度取可见高度，避免动画期间露出整块灰底。
        // 超大卡片自带不透明纯色底，不需要磨砂层。
        if state.config.capsule.taskbar_pin && !state.config.capsule.expand_big() {
            let ay = if up { y + h as i32 - vis_h } else { y };
            acrylic_place(state, x, ay, w as i32, vis_h);
        }
    }
}

/// 主显示器任务栏窗口矩形（Shell_TrayWnd）。
fn taskbar_rect() -> Option<RECT> {
    let h = unsafe { FindWindowW(static_pcwstr("Shell_TrayWnd"), PCWSTR::null()) }.ok()?;
    let mut rc = RECT::default();
    unsafe { GetWindowRect(h, &mut rc) }.ok()?;
    Some(rc)
}

/// 系统托盘区左缘（TrayNotifyWnd）。可用段的右边界。
fn taskbar_tray_left(tr: &RECT) -> i32 {
    let tb =
        unsafe { FindWindowW(static_pcwstr("Shell_TrayWnd"), PCWSTR::null()) }.unwrap_or_default();
    if let Ok(h) =
        unsafe { FindWindowExW(tb, None, static_pcwstr("TrayNotifyWnd"), PCWSTR::null()) }
    {
        if !h.0.is_null() {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(h, &mut r) }.is_ok() && r.left > tr.left {
                return r.left.min(tr.right);
            }
        }
    }
    tr.right
}

/// 任务栏“任务按钮区”右缘（ReBarWindow32）。可用段从左邻开始。
fn taskbar_rebar_right(tr: &RECT) -> i32 {
    let tb =
        unsafe { FindWindowW(static_pcwstr("Shell_TrayWnd"), PCWSTR::null()) }.unwrap_or_default();
    // ReBarWindow32 是任务按钮区的父容器；Win11 上其右缘即已打开窗口按钮区右缘。
    if let Ok(h) =
        unsafe { FindWindowExW(tb, None, static_pcwstr("ReBarWindow32"), PCWSTR::null()) }
    {
        if !h.0.is_null() {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(h, &mut r) }.is_ok()
                && r.right > tr.left
                && r.right < tr.right
            {
                return r.right;
            }
        }
    }
    // 兜底：取任务栏左起约 250px 作为“左侧内容区”右缘，避免盖住开始/搜索/天气。
    (tr.left + 250).min(tr.right)
}

/// 收起态胶囊宽度 + 两侧最小间隙。
const PIN_NEED: i32 = CAPSULE_W as i32 + 8;
const PIN_GAP: i32 = 4;

/// 列“有内容”的判定阈值：一条竖列在任务栏高度内的 RGB 极差之和。
/// 空白列颜色均匀（≈0~20），图标/文字/小组件列色差很大。
const CONTENT_DEV: i32 = 30;
/// 托盘左侧留白：托盘溢出按钮（^）等不在 TrayNotifyWnd 内，需额外让位。
const TRAY_MARGIN: i32 = 48;

/// 抓一次任务栏条带位图，逐列判定“是否为空”（列内 RGB 极差之和 ≤ CONTENT_DEV）。
/// Win11 任务栏右侧的按钮/小组件由 XAML 合成、拿不到子窗口、UIA 也枚举不出元素，
/// 因此直接看像素。返回 [任务栏左缘, 托盘左缘 - TRAY_MARGIN) 范围内每列的空闲标志；
/// 不排除自身窗口——落位时把自身覆盖列视为空，判断遮挡时只看窗口之外的列。
fn taskbar_free_columns(tr: &RECT) -> Option<Vec<bool>> {
    let tw = tr.right - tr.left;
    let th = tr.bottom - tr.top;
    if tw <= 8 || th <= 8 {
        return None;
    }
    // 只在托盘左侧搜索，并留出托盘溢出按钮（^）的余量
    let w = (taskbar_tray_left(tr) - tr.left - TRAY_MARGIN).clamp(0, tw) as usize;
    if w == 0 {
        return None;
    }
    let mem = unsafe { CreateCompatibleDC(HDC(null_mut())) };
    if mem.0.is_null() {
        return None;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: tw,
            biHeight: -th,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: (tw * th * 4) as u32,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD::default(); 1],
    };
    let mut bits: *mut c_void = null_mut();
    let bmp =
        unsafe { CreateDIBSection(mem, &bmi, DIB_RGB_COLORS, &mut bits, HANDLE(null_mut()), 0) }
            .unwrap_or_default();
    let cols = if bmp.0.is_null() || bits.is_null() {
        None
    } else {
        unsafe {
            let old = SelectObject(mem, HGDIOBJ(bmp.0));
            let screen = GetDC(HWND(null_mut()));
            let ok = BitBlt(mem, 0, 0, tw, th, screen, tr.left, tr.top, SRCCOPY).is_ok();
            let _ = ReleaseDC(HWND(null_mut()), screen);
            let out = if ok {
                Some(scan_columns(bits, tw, th, w))
            } else {
                None
            };
            let _ = SelectObject(mem, old);
            out
        }
    };
    unsafe {
        if !bmp.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        let _ = DeleteDC(mem);
    }
    cols
}

/// 逐列判定“是否为空”：列内在任务栏高度方向上的 RGB 极差之和 ≤ CONTENT_DEV 视为空列。
fn scan_columns(bits: *const c_void, tw: i32, th: i32, w: usize) -> Vec<bool> {
    let stride = tw as usize * 4;
    let data = unsafe { std::slice::from_raw_parts(bits as *const u8, stride * th as usize) };
    let mut free = vec![false; w];
    let y0 = 4usize;
    let y1 = (th as usize).saturating_sub(4);
    for (x, f) in free.iter_mut().enumerate() {
        let mut lo = [255i32; 3];
        let mut hi = [0i32; 3];
        for y in y0..y1 {
            let off = y * stride + x * 4;
            for (c, (l, h)) in lo.iter_mut().zip(hi.iter_mut()).enumerate() {
                let v = data[off + c] as i32;
                if v < *l {
                    *l = v;
                }
                if v > *h {
                    *h = v;
                }
            }
        }
        *f = (hi[0] - lo[0]) + (hi[1] - lo[1]) + (hi[2] - lo[2]) <= CONTENT_DEV;
    }
    free
}

/// 最长连续空闲列区间 [s, e)。
fn longest_free_run(free: &[bool]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < free.len() {
        if free[i] {
            let s = i;
            while i < free.len() && free[i] {
                i += 1;
            }
            if best.is_none_or(|(bs, be)| i - s > be - bs) {
                best = Some((s, i));
            }
        } else {
            i += 1;
        }
    }
    best
}

/// 给定左缘 x 处（宽 CAPSULE_W）是否被任务栏内容挤住：只看该区间左右两侧紧邻的窄带
/// （三环窗口自身像素看不到其下方内容，故不采自身范围）；两侧都有内容才算被挤住。
fn crowded_at(free: &[bool], cur: i32, tr_left: i32) -> bool {
    const BAND: i32 = 16;
    let n = free.len() as i32;
    let probe = |a: i32, b: i32| -> Option<bool> {
        if b - a < 8 {
            return None; // 窄带太窄，判不了
        }
        Some(free[a as usize..b as usize].iter().any(|f| !*f))
    };
    let l = (cur - tr_left).clamp(0, n);
    let r = (cur - tr_left + CAPSULE_W as i32).clamp(0, n);
    matches!(
        (probe((l - BAND).max(0), l), probe(r, (r + BAND).min(n))),
        (Some(true), Some(true))
    )
}

/// 在空闲列中找一个与 base 位置不重叠、宽度足够的空位左缘（屏幕坐标）。
fn avoid_candidate(free: &[bool], base: i32, tr_left: i32) -> Option<i32> {
    let (s, e) = longest_free_run(free)?;
    let (seg0, seg1) = (tr_left + s as i32, tr_left + e as i32);
    if seg1 - seg0 < PIN_NEED {
        return None;
    }
    // 与用户位置重叠就不算候选，否则会原地打转
    if seg0 < base + CAPSULE_W as i32 && base < seg1 {
        return None;
    }
    Some(seg0 + PIN_GAP)
}

/// 三环窗口当前左缘（屏幕坐标）。用于定位滞回：任务栏透明时像素判定会随壁纸噪声抖动，
/// 若每次都吸附到空段左缘，三环会来回跑；以当前位置为首选即可保持稳定。
fn rings_current_x(state: &AppState) -> Option<i32> {
    if state.pin_hidden {
        return None;
    }
    let r = state.rings.as_ref()?;
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(r.hwnd, &mut rc);
    }
    (rc.right > rc.left).then_some(rc.left)
}

/// 位置微调死区：与当前位置差异小于该值就不动，避免像素噪声造成的持续微移。
const PIN_DEADZONE: i32 = 8;

/// 任务栏上可放置胶囊的连续空段 [x0, x1)，结果缓存 `SEG_CACHE`。
/// 用像素扫描找视觉空段；失败时回退到托盘左侧的空档。
/// 扫描要抓整条任务栏位图，开销不小，不宜每 500ms 都做一遍。
const SEG_CACHE: std::time::Duration = std::time::Duration::from_secs(10);

fn taskbar_free_segment(state: &mut AppState) -> Option<(i32, i32)> {
    let tr = taskbar_rect();
    let key = tr.map(|t| (t.left, t.top, t.right, t.bottom));
    // 缓存有效条件：未过期且任务栏矩形未变（分辨率/任务栏方向变化时立即重算）
    if state.seg_at.is_some_and(|t| t.elapsed() < SEG_CACHE) && state.seg_rect == key {
        return state.seg;
    }
    let seg = match tr {
        Some(tr) => taskbar_free_segment_uncached(state, &tr),
        None => None,
    };
    state.seg = seg;
    state.seg_rect = key;
    state.seg_at = Some(Instant::now());
    seg
}

fn taskbar_free_segment_uncached(state: &mut AppState, tr: &RECT) -> Option<(i32, i32)> {
    if let Some(mut free) = taskbar_free_columns(tr) {
        // 首次落位：把三环自身覆盖的列视为空（它本来就该待在空段里）
        if let Some(r) = state.rings.as_ref() {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(r.hwnd, &mut rc);
            }
            let n = free.len() as i32;
            let l = (rc.left - tr.left).clamp(0, n) as usize;
            let rr = (rc.right - tr.left).clamp(0, n) as usize;
            if l < rr {
                free[l..rr].fill(true);
            }
        }
        if let Some((s, e)) = longest_free_run(&free) {
            let seg = (tr.left + s as i32, tr.left + e as i32);
            if seg.1 - seg.0 >= PIN_NEED {
                return Some(seg);
            }
        }
    }
    // 兜底：紧靠托盘左侧（任务按钮与托盘之间通常为空）
    let right = taskbar_tray_left(tr);
    let left = (right - PIN_GAP - CAPSULE_W as i32).max(taskbar_rebar_right(tr) + PIN_GAP);
    (right - left >= CAPSULE_W as i32).then_some((left, right))
}

/// 三环可放置的横向范围 [x0, x1)：整条任务栏（任务栏左缘 → 托盘左缘）。
/// 位置交给用户拖动决定，不再被像素扫描出的“空段”限制；扫描只用于首次落位。
fn taskbar_span(tr: &RECT) -> Option<(i32, i32)> {
    let x0 = tr.left + PIN_GAP;
    let x1 = taskbar_tray_left(tr) - PIN_GAP - TRAY_MARGIN_EDGE;
    (x1 - x0 >= CAPSULE_W as i32).then_some((x0, x1))
}

/// 任务栏右端托盘区前的让位（托盘溢出按钮 ^ 等不在 TrayNotifyWnd 内）。
const TRAY_MARGIN_EDGE: i32 = 8;

/// 在可用段 [x0, x1) 内为宽度 CAPSULE_W 的胶囊选一个合法左缘。
/// `prefer_x` 为用户拖动选定的左缘（None 表示取最左可用位置）。
fn pin_fit(x0: i32, x1: i32, prefer_x: Option<i32>) -> i32 {
    let w = CAPSULE_W as i32;
    let max_x = (x1 - w - PIN_GAP).max(x0 + PIN_GAP);
    if let Some(px) = prefer_x {
        return px.clamp(x0 + PIN_GAP, max_x);
    }
    x0 + PIN_GAP
}

/// 采样任务栏左端空白处颜色，判断任务栏是否为浅色（决定透明融合时的文字配色）。
fn taskbar_is_light(tr: &RECT) -> bool {
    let dc = unsafe { GetDC(HWND(null_mut())) };
    if dc.0.is_null() {
        return true;
    }
    let c = unsafe { GetPixel(dc, tr.left + 4, (tr.top + tr.bottom) / 2) };
    unsafe {
        let _ = ReleaseDC(HWND(null_mut()), dc);
    }
    if c.0 == u32::MAX {
        return true; // CLR_INVALID：取不到按浅色处理
    }
    let r = (c.0 & 0xFF) as u32;
    let g = ((c.0 >> 8) & 0xFF) as u32;
    let b = ((c.0 >> 16) & 0xFF) as u32;
    (r * 299 + g * 587 + b * 114) / 1000 > 128
}

/// 同步“固定在任务栏”的界面状态：任务栏内三环窗口的创建/定位/配色；无空段时隐藏三环。
fn sync_taskbar_state(state: &mut AppState) {
    // 拖动三环的过程中由拖动逻辑接管定位，避免周期重排把它拽回
    if state.rings.as_ref().is_some_and(|r| r.dragging) {
        return;
    }
    // 小屏模式：500ms 定时重排也不得把三环 / 主窗口重新显示出来
    if screen_mode_active(state) {
        hide_for_fullscreen(state);
        return;
    }
    // 展开态（面板浮在任务栏上方）：三环保持原位，跳过重算
    if state.view.expanded() {
        return;
    }
    let pinned = state.config.capsule.taskbar_pin;
    let mut tb_h = 0i32;
    let mut light = true;
    let mut up = false;
    let mut anchor: Option<(i32, i32, bool)> = None;
    let mut fits = false;
    if pinned {
        if let Some(tr) = taskbar_rect() {
            tb_h = tr.bottom - tr.top;
            light = taskbar_is_light(&tr);
            let horizontal = (tr.right - tr.left) >= tb_h;
            let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
            if horizontal {
                // 位置策略：整条任务栏都是可用范围（拖动可放任意处）；
                // 优先级 = 用户拖动保存的位置 > 当前位置 > 首次用像素扫描挑一个空位。
                // 一旦有了位置就不再重算，避免透明任务栏下"任务栏后面内容变化"把三环带跑。
                if let Some((sx0, sx1)) = taskbar_span(&tr) {
                    fits = true;
                    let cur = rings_current_x(state);
                    // 用户位置：拖动保存的位置优先，没有就用当前位置
                    let base = state.config.capsule.taskbar_x.or(cur);
                    // 遮挡兜底：只在“用户位置被任务栏内容挤住”时才搬，且连续两次判定一致才生效。
                    // 透明任务栏下像素判定会被壁纸带偏，连续确认 + 必须存在不重叠的空位，可挡掉误判。
                    if let Some(bx) = base {
                        if state.pin_check_at.is_none_or(|t| t.elapsed() >= SEG_CACHE) {
                            state.pin_check_at = Some(Instant::now());
                            if let Some(free) = taskbar_free_columns(&tr) {
                                if crowded_at(&free, bx, tr.left) {
                                    if state.pin_avoid_x.is_none() {
                                        match avoid_candidate(&free, bx, tr.left) {
                                            Some(cx) => {
                                                let same = state.pin_avoid_cand.is_some_and(|p| {
                                                    (p - cx).abs() <= PIN_DEADZONE
                                                });
                                                state.pin_avoid_hits = if same {
                                                    state.pin_avoid_hits.saturating_add(1)
                                                } else {
                                                    1
                                                };
                                                state.pin_avoid_cand = Some(cx);
                                                if state.pin_avoid_hits >= 2 {
                                                    state.pin_avoid_x = Some(cx);
                                                    state.pin_avoid_hits = 0;
                                                }
                                            }
                                            None => {
                                                state.pin_avoid_cand = None;
                                                state.pin_avoid_hits = 0;
                                            }
                                        }
                                    }
                                } else {
                                    // 不再拥挤：撤销兜底，回到用户位置
                                    state.pin_avoid_cand = None;
                                    state.pin_avoid_hits = 0;
                                    state.pin_avoid_x = None;
                                }
                            }
                        }
                    }
                    let prefer = match state.pin_avoid_x.or(base) {
                        Some(px) => Some(px),
                        // 首次落位：取扫描空段的左缘（扫描结果不可信时会走兜底）
                        None => taskbar_free_segment(state).map(|(fx0, _)| fx0 + PIN_GAP),
                    };
                    let mut ax = pin_fit(sx0, sx1, prefer);
                    if state.pin_avoid_x.is_none() {
                        if let Some(cx) = cur {
                            if (ax - cx).abs() < PIN_DEADZONE {
                                ax = cx; // 差异极小：保持原位，不做微调
                            }
                        }
                    }
                    // 三环高与任务栏等高，纵向铺满任务栏条
                    let y = tr.top + (tb_h - capsule_view::RINGS_H as i32) / 2;
                    // 任务栏在屏幕下半部时面板向上展开，避免展开后跑出屏幕
                    up = (y + CAPSULE_H as i32 / 2) > screen_h / 2;
                    anchor = Some((ax, y, up));
                }
            } else {
                // 竖直任务栏：贴最上端、水平居中
                let cw = CAPSULE_W as i32;
                anchor = Some((tr.left + ((tr.right - tr.left) - cw) / 2, tr.top + 6, false));
                fits = true;
            }
        }
    }
    {
        let mut sh = match state.shared.write() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[App] RwLock poisoned in sync_taskbar_state: {:?}", e);
                return;
            }
        };
        if sh.pinned != pinned || sh.taskbar_light != light || sh.expand_up != (pinned && up) {
            sh.pinned = pinned;
            sh.taskbar_light = light;
            sh.expand_up = pinned && up;
            sh.bump_seq();
        }
    }
    let mut dirty = false;
    if let Some(a) = anchor {
        if state.pin_anchor != Some(a) {
            state.pin_anchor = Some(a);
            dirty = true;
        }
    }
    if state.view.set_taskbar_style(tb_h, false) {
        dirty = true;
    }
    // 固定但任务栏放不下 → 整体隐藏（托盘图标仍可查看/操作）
    if pinned {
        // 三环常驻任务栏内（Shell_TrayWnd 子窗口）；主窗口收起态隐藏，只作展开面板用
        if let Some((ax, ay, _)) = anchor {
            if rings_ensure(state) {
                rings_place(state, ax, ay);
                rings_paint(state, false);
            }
        }
        if !fits {
            if let Some(r) = state.rings.as_ref() {
                unsafe {
                    let _ = ShowWindow(r.hwnd, SW_HIDE);
                }
            }
        }
        state.pin_hidden = !fits;
        unsafe {
            let _ = ShowWindow(state.hwnd, SW_HIDE);
        }
        // 收起态不显示磨砂背景层（否则桌面残留无内容灰底）
        acrylic_show(state, false);
    } else {
        rings_destroy(state);
        state.pin_hidden = false;
        unsafe {
            let _ = ShowWindow(state.hwnd, SW_SHOWNA);
        }
        if dirty {
            resize_window(state);
            paint_frame(state, true);
        }
    }
}

/// 全屏应用检测：前台窗口若占满整块显示器、且与本窗口在同一块屏上，返回 true。
///
/// 边界用 DWM 的「扩展边框」而不是 GetWindowRect——游戏 / UWP 窗口的不可见边框
/// 和阴影会让普通矩形偏大，扩展边框才是肉眼看到的实际边界。
/// 桌面 / 任务栏铺满整屏但不是"应用"，按窗口类名排除；本程序自己的窗口也排除。
fn fullscreen_on_same_monitor(state: &AppState) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == state.hwnd {
            return false;
        }
        if !state.settings_hwnd.0.is_null() && fg == state.settings_hwnd {
            return false;
        }
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf);
        if n > 0 {
            let name = String::from_utf16_lossy(&buf[..n as usize]);
            if matches!(
                name.as_str(),
                "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
            ) {
                return false;
            }
        }
        let mut rc = RECT::default();
        let ok = DwmGetWindowAttribute(
            fg,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if !ok {
            let _ = GetWindowRect(fg, &mut rc);
        }
        if rc.right <= rc.left || rc.bottom <= rc.top {
            return false;
        }
        let mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if mon.0.is_null() {
            return false;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        // 允许 2px 误差：个别窗口的边缘会差一两个像素
        const TOL: i32 = 2;
        let m = mi.rcMonitor;
        let covers = rc.left <= m.left + TOL
            && rc.top <= m.top + TOL
            && rc.right >= m.right - TOL
            && rc.bottom >= m.bottom - TOL;
        if !covers {
            return false;
        }
        // 只在"全屏应用与本窗口在同一块屏"时隐藏：副屏打游戏不该把主屏的胶囊也藏掉
        let own = MonitorFromWindow(own_visible_hwnd(state), MONITOR_DEFAULTTONEAREST);
        own.0 == mon.0
    }
}

/// 当前代表悬浮窗的句柄：固定在任务栏时取三环窗口（此时主窗口常处于隐藏态）。
fn own_visible_hwnd(state: &AppState) -> HWND {
    if state.config.capsule.taskbar_pin {
        if let Some(r) = state.rings.as_ref() {
            return r.hwnd;
        }
    }
    state.hwnd
}

/// 切换显示模式（胶囊 / 三环 / 小屏）：三环＝固定到任务栏，小屏＝隐藏悬浮窗与三环。
fn set_display_mode(state: &mut AppState, mode: &str) {
    state.config.screen.mode = mode.to_string();
    state.config.capsule.taskbar_pin = mode == crate::config::SCREEN_MODE_RINGS;
    let _ = crate::config::save(&state.config);
    apply_screen_mode(state);
    apply_taskbar_pin(state);
}

/// 是否处于「机箱小屏模式」：悬浮胶囊 / 面板 / 任务栏三环全部隐藏，只留托盘与设置窗。
fn screen_mode_active(state: &AppState) -> bool {
    state.config.screen.mode == crate::config::SCREEN_MODE_SCREEN
}

/// 应用显示模式：小屏模式复用全屏隐藏逻辑；切回胶囊模式复用全屏恢复逻辑。
fn apply_screen_mode(state: &mut AppState) {
    if screen_mode_active(state) {
        hide_for_fullscreen(state);
        return;
    }
    // 切回胶囊模式时若前台仍是全屏应用，保持隐藏，交给 500ms 全屏检测恢复
    if state.config.capsule.hide_on_fullscreen && fullscreen_on_same_monitor(state) {
        return;
    }
    restore_after_fullscreen(state);
}

/// 每 500ms 评估一次：全屏应用运行时隐藏悬浮窗，退出全屏后按原形态恢复。
fn sync_fullscreen_state(state: &mut AppState) {
    if !state.config.capsule.hide_on_fullscreen {
        restore_after_fullscreen(state);
        return;
    }
    // 设置窗开着时不做判定：用户正在调设置，别把窗口藏了
    if !state.settings_hwnd.0.is_null() {
        return;
    }
    let fullscreen = fullscreen_on_same_monitor(state);
    if fullscreen == state.fs_hidden {
        return;
    }
    if fullscreen {
        hide_for_fullscreen(state);
    } else {
        restore_after_fullscreen(state);
    }
}

/// 隐藏悬浮窗（主窗口 + 任务栏三环 + 磨砂层）。
fn hide_for_fullscreen(state: &mut AppState) {
    state.fs_hidden = true;
    mouse_hook_remove(); // 面板已被藏起来，钩子留着只会误收起
    unsafe {
        let _ = ShowWindow(state.hwnd, SW_HIDE);
        if let Some(r) = state.rings.as_ref() {
            let _ = ShowWindow(r.hwnd, SW_HIDE);
        }
    }
    acrylic_show(state, false);
}

/// 退出全屏后恢复：固定态恢复三环（展开中则连面板一起），普通态恢复胶囊 / 面板。
fn restore_after_fullscreen(state: &mut AppState) {
    // 小屏模式：任何"恢复"都不得把胶囊 / 三环重新显示出来
    if screen_mode_active(state) {
        hide_for_fullscreen(state);
        return;
    }
    if !state.fs_hidden {
        return;
    }
    state.fs_hidden = false;
    if state.pin_hidden {
        return; // 任务栏没有空段，本来就该保持隐藏
    }
    if state.config.capsule.taskbar_pin {
        if let Some((ax, ay, _)) = state.pin_anchor {
            rings_place(state, ax, ay); // 带 SWP_SHOWWINDOW
            rings_paint(state, true);
        }
        if state.view.expanded() {
            resize_window(state);
            unsafe {
                let _ = ShowWindow(state.hwnd, SW_SHOWNA);
            }
            paint_frame(state, true);
            if state.config.capsule.click_outside_collapse {
                mouse_hook_install();
            }
        } else {
            sync_taskbar_state(state);
        }
    } else {
        resize_window(state);
        unsafe {
            let _ = ShowWindow(state.hwnd, SW_SHOWNA);
        }
        paint_frame(state, true);
        if state.view.expanded() && state.config.capsule.click_outside_collapse {
            mouse_hook_install();
        }
    }
}

/// 应用/取消“固定在任务栏”：三环挂成任务栏的从属窗口常驻其上方，展开面板为独立浮窗。
fn apply_taskbar_pin(state: &mut AppState) {
    if !state.config.capsule.taskbar_pin {
        state.pin_anchor = None;
        state.view.set_hovered(false);
        unsafe {
            let _ = KillTimer(state.hwnd, IDT_PIN);
        }
        // 取消固定：销毁任务栏内的三环子窗口，收起面板，恢复普通胶囊
        state.view.set_expanded(false);
        state.view.jump_anim();
        sync_taskbar_state(state); // 恢复普通布局与配色，并显示主窗口
        resize_window(state); // 先收回到收起态尺寸
                              // 再回到该方向的默认落点：固定期间主窗口是隐藏的，矩形还停在面板/三环的残留几何上，
                              // 直接沿用会压在屏幕右上角——正好是最大化窗口的最小化/关闭按钮那一块。
        let vertical = state.config.capsule.orientation_hint() == Some(true);
        let (cw, _) = collapsed_main_size(vertical);
        let (dx, dy) = default_capsule_pos(cw as i32, vertical);
        {
            let mut sh = match state.shared.write() {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("[App] RwLock poisoned in apply_taskbar_pin: {:?}", e);
                    return;
                }
            };
            if sh.vertical != vertical || sh.panel_left {
                sh.vertical = vertical;
                sh.panel_left = false;
                sh.bump_seq();
            }
        }
        state.config.capsule.x = Some(dx);
        state.config.capsule.y = Some(dy);
        let _ = crate::config::save(&state.config);
        unsafe {
            let _ = SetWindowPos(
                state.hwnd,
                None,
                dx,
                dy,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        resize_window(state);
        paint_frame(state, true);
        // 小屏模式：取消固定的收尾也不得显示主窗口
        if screen_mode_active(state) {
            hide_for_fullscreen(state);
        }
        return;
    }
    if taskbar_rect().is_none() {
        state.pin_anchor = None;
        return;
    }
    // 固定到任务栏：先收起面板（不做形变），再由三环子窗口接管收起态显示
    state.view.set_expanded(false);
    state.view.jump_anim();
    sync_taskbar_state(state); // 计算槽位、创建并定位任务栏内的三环子窗口
    unsafe {
        let _ = SetTimer(state.hwnd, IDT_PIN, 500, None);
    }
    // 小屏模式：三环 / 面板一律保持隐藏（切回胶囊模式时由恢复逻辑重新归位）
    if screen_mode_active(state) {
        hide_for_fullscreen(state);
    }
}

fn show_tray_menu(state: &mut AppState) {
    let menu = unsafe { CreatePopupMenu().unwrap() };
    unsafe {
        // 三种互斥模式：胶囊 / 三环 / 小屏，勾选当前项
        let active = if screen_mode_active(state) {
            2
        } else if state.config.capsule.taskbar_pin {
            1
        } else {
            0
        };
        let labels = ["胶囊模式", "三环模式", "小屏模式"];
        let ids = [
            ID_TRAY_MODE_CAPSULE,
            ID_TRAY_MODE_RINGS,
            ID_TRAY_MODE_SCREEN,
        ];
        for (i, label) in labels.iter().enumerate() {
            let flags = MF_STRING
                | if active == i {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                };
            let _ = AppendMenuW(menu, flags, ids[i] as usize, pcwstr(*label));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_SETTINGS as usize, pcwstr("设置…"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_EXIT as usize, pcwstr("退出"));
    }
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(state.hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            state.hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

// ---- 拖动吸附：靠近工作区边缘自动贴齐 ----

const SNAP_PX: i32 = 12;

fn snap_to_work_area(hwnd: HWND, w: i32, h: i32, nx: &mut i32, ny: &mut i32) {
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    if hmon.is_invalid() {
        return;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let wa = info.rcWork;
        if (*nx - wa.left).abs() < SNAP_PX {
            *nx = wa.left;
        }
        if ((*nx + w) - wa.right).abs() < SNAP_PX {
            *nx = wa.right - w;
        }
        if (*ny - wa.top).abs() < SNAP_PX {
            *ny = wa.top;
        }
        if ((*ny + h) - wa.bottom).abs() < SNAP_PX {
            *ny = wa.bottom - h;
        }
    }
}

// ---- 设置窗口：NAS 地址输入 ----

const SETTINGS_CLASS: &str = "HeTaoCapsuleSettings";
const IDC_ADDR_EDIT: usize = 101;
const IDC_TOKEN_EDIT: usize = 102;
const IDC_TEST_BUTTON: usize = 103;
const IDC_TEST_RESULT: usize = 104;
/// 点击面板外自动收起（默认开启）
const IDC_CLICK_OUTSIDE_CHK: usize = 106;
/// 读胶囊主题卡片当前选中的主题 id（无选中回落 light）。
fn read_capsule_theme(hwnd: HWND) -> String {
    (0..crate::theme::options().len())
        .find(|&pos| is_checked(hwnd, IDC_CAPTHEME_CARD_BASE + pos))
        .and_then(crate::ui::theme_preview::theme_id_for_card)
        .unwrap_or_else(|| "light".to_string())
}

/// 把胶囊主题卡片切到指定主题 id（找不到时回到第一张）。
fn set_capsule_theme_cards(hwnd: HWND, theme_id: &str) {
    let options = crate::theme::options();
    let sel = options.iter().position(|(id, _)| id == theme_id);
    for pos in 0..options.len() {
        set_check_state(hwnd, IDC_CAPTHEME_CARD_BASE + pos, sel == Some(pos));
    }
}
/// 两个分组小标题（只有它们用系统灰色绘制）
const IDC_SEC_CONN: usize = 107;
const IDC_SEC_CARDS: usize = 108;
/// 卡片选择提示行（全部取消时提示"请至少保留一张卡片"）
const IDC_CARDS_HINT: usize = 110;
/// 全屏应用时自动隐藏悬浮窗（默认开启）
const IDC_FS_CHK: usize = 111;
/// 六个卡片复选（顺序同 CardVis::all：CPU/内存/显卡/网络/硬盘读写/存储状态）
const IDC_CARD_BASE: usize = 120;
const CARD_COUNT: usize = 6;
const CARD_LABELS: [&str; CARD_COUNT] = ["CPU", "内存", "显卡", "网络", "硬盘读写", "存储状态"];
/// 透明度滑条 + 右侧百分比数值
const IDC_OPACITY_SLIDER: usize = 130;
const IDC_OPACITY_VALUE: usize = 131;
/// 小屏亮度滑条 + 右侧百分比数值（10% ~ 100%）
const IDC_BRIGHT_SLIDER: usize = 132;
const IDC_BRIGHT_VALUE: usize = 133;
const BRIGHT_MIN: u32 = 10;
const BRIGHT_MAX: u32 = 100;
/// 显示方向 3 档单选（顺序同 config::ORIENTATIONS：自动 / 横向 / 竖向）
const IDC_ORIENT_BASE: usize = 140;
/// 展开样式单选（小面板 / 大面板）
const IDC_STYLE_BASE: usize = 160;
/// 小屏方向单选（竖屏 / 竖屏翻转 / 横屏 / 横屏翻转）
const IDC_SCREEN_BASE: usize = 180;
/// 显示模式单选（胶囊模式 / 机箱小屏模式，顺序同 config::SCREEN_MODES）
const IDC_SCREEN_MODE_BASE: usize = 190;
const ORIENT_LABELS: [&str; 3] = ["自动", "横向", "竖向"];
/// 展开样式档位（顺序同 config::EXPAND_STYLES）
const STYLE_LABELS: [&str; 2] = ["小面板", "大面板"];
/// 小屏方向档位（顺序同 config::SCREEN_ORIENTATIONS）
const SCREEN_LABELS: [&str; 4] = ["竖屏", "竖屏翻转", "横屏", "横屏翻转"];
/// 小屏接在哪一端（顺序同 config::SCREEN_POSITIONS）
const SCREEN_POS_LABELS: [&str; 2] = ["电脑端", "NAS 端"];
/// 显示模式档位（顺序同 config::SCREEN_MODES）
const SCREEN_MODE_LABELS: [&str; 3] = ["胶囊模式", "三环模式", "机箱小屏模式"];
/// 小屏主题档位（顺序同 config::SCREEN_THEMES）
const SCREEN_THEME_LABELS: [&str; 8] = [
    "Dark",
    "白色双显",
    "Light",
    "黑色双显",
    "PulseCore 深色",
    "PulseCore 白色",
    "月轮",
    "云阶",
];
/// 主题页卡片的显示顺序（按 config::SCREEN_THEMES 下标），两列四行，每行一白一黑：
/// 第一行 Light / Dark，第二行 白色双显 / 黑色双显，第三行 PulseCore 白色 / PulseCore 深色，
/// 第四行 月轮 / 云阶（新拟态双主题，背景已烘焙、只填数值）。
const THEME_CARD_ORDER: [usize; 8] = [2, 0, 1, 3, 5, 4, 6, 7];

/// 小屏刷新频率档位（顺序同 config::SCREEN_INTERVALS）
const SCREEN_REFRESH_LABELS: [&str; 4] = ["1 秒", "2 秒", "3 秒", "5 秒"];

/// 顶部标签页按钮（连接 / 胶囊 / 胶囊主题 / 小屏 / 小屏主题 / 关于，一次只显示一页）
const IDC_TAB_BASE: usize = 200;
const TAB_LABELS: [&str; 6] = ["连接", "胶囊", "胶囊主题", "小屏", "小屏主题", "关于"];
/// 连接页内的纯标签：给了唯一 ID 才能在切页时按 ID 显隐
const IDC_CONN_LBL_ADDR: usize = 210;
const IDC_CONN_LBL_TOKEN: usize = 211;
/// 连接页「界面」分组小标题
const IDC_CONN_LBL_UI: usize = 214;
/// 服务器卡片右上角的连接状态（已连接 / 连接中 …）
const IDC_CONN_STATUS: usize = 215;
/// 令牌输入框的显示 / 隐藏按钮
const IDC_TOKEN_EYE: usize = 272;
/// NAS 账号授权：授权 / 重新授权 / 取消授权
const IDC_FNOS_LOGIN: usize = 273;
const IDC_FNOS_LOGOUT: usize = 274;
const IDC_FNOS_REAUTH: usize = 279;
/// 连接页「NAS 账号授权」卡片：标题 / 标题旁 ⓘ / 底部提示 / 状态徽标 / 中部提示 / 身份块
const IDC_SEC_FNOS: usize = 218;
/// 标题旁的 ⓘ：悬停显示「用于核桃胶囊通过 FN Connect 建立外网连接」（沿用旧说明控件 ID）
const IDC_FNOS_INFO: usize = 219;
const IDC_FNOS_DESC2: usize = 220;
const IDC_FNOS_STATUS: usize = 277;
const IDC_FNOS_DETAIL: usize = 278;
/// 已授权时居中的「飞牛圆形标识 + NAS 设备名」（高位 ID，避开 200–322）
const IDC_FNOS_IDENTITY: usize = 0x9303;
/// 编辑框密码字符（windows crate 未导出时自己给值）
const EM_SETPASSWORDCHAR_MSG: u32 = 0x00CC;
const EM_GETPASSWORDCHAR_MSG: u32 = 0x00D2;
const EM_SETSEL_MSG: u32 = 0x00B1;
const WM_COPY_MSG: u32 = 0x0301;
/// 编辑框左右内边距（低字左 / 高字右）
const EM_SETMARGINS_MSG: u32 = 0x00D3;
/// 胶囊页内的纯标签 / 分隔线
const IDC_CAP_LBL_OPACITY: usize = 221;
const IDC_CAP_LBL_ORIENT: usize = 222;
const IDC_CAP_LBL_STYLE: usize = 223;
/// 「显示卡片」标题右侧的说明（开启后将在胶囊中展示）
const IDC_CARDS_HINT_RIGHT: usize = 224;
/// 外观卡里两行之间的细分隔线（比卡片边框更淡）
const IDC_CAP_ROWSEP1: usize = 226;
const IDC_CAP_ROWSEP2: usize = 227;
/// 小屏页内的纯标签
const IDC_SCREEN_LBL_DIR: usize = 240;
/// 「当前小屏」标签与「· 自动识别型号 / 分辨率」浅灰提示
const IDC_SCREEN_LBL_CURRENT: usize = 295;
const IDC_SCREEN_LBL_MODEL: usize = 293;
/// 「显示项目」右侧的点击提示
const IDC_SCREEN_ITEMS_HINT: usize = 292;
/// 卡三「支持的小屏」小标题
const IDC_SCREEN_LBL_SUPPORT_HEAD: usize = 294;
const IDC_SCREEN_LBL_ITEMS: usize = 242;
/// 小屏连接状态（读 screen.ps1 的心跳文件）：标题 / 状态文本
const IDC_SCREEN_LBL_STATUS: usize = 246;
const IDC_SCREEN_STATUS: usize = 247;
/// 小屏主题页：4 张主题卡片
const IDC_SCREEN_THEME_CARD_BASE: usize = 256;
/// 胶囊主题页：小标题 / 滚动容器 / 滚动条 / 卡片（ID 按 theme::options() 顺序递增）
const IDC_CAPTHEME_LBL: usize = 318;
const IDC_CAPTHEME_VIEW: usize = 320;
const IDC_CAPTHEME_SCROLL: usize = 321;
const IDC_CAPTHEME_CARD_BASE: usize = 322;
/// 关于页：logo / 应用名 / 版本号 / 作者
const IDC_ABOUT_LOGO: usize = 280;
const IDC_ABOUT_NAME: usize = 281;
const IDC_ABOUT_VERSION: usize = 282;
const IDC_ABOUT_HINT: usize = 284;
/// 关于页 hero 里的竖分隔线 / 作者文字
const IDC_ABOUT_META_SEP: usize = 288;
/// 作者与官网链接之间的竖分隔线
const IDC_ABOUT_BLOG_SEP: usize = 0x9301;
const IDC_ABOUT_AUTHOR: usize = 289;
/// 关于页：隐藏的 EDIT，仅用于「复制群号」走 WM_COPY
/// 取高位区，避开 200–322 与含重号的历史 ID
const IDC_ABOUT_CLIP_EDIT: usize = 0x9300;
/// 关于页的官方网站卡片地址（可点击打开浏览器）
const IDC_ABOUT_BLOG: usize = 285;
/// 关于页 hero 行作者之后的博客链接（与卡片 ID 必须独立）
const IDC_ABOUT_SITE_LINK: usize = 0x9302;
/// 关于页问题反馈 QQ 群
const IDC_ABOUT_QQ: usize = 286;
/// 关于页：更新状态（可点击：有新版本时弹出更新弹窗，失败时重试）
const IDC_ABOUT_UPDATE: usize = 287;
/// 更新弹窗：立即下载 / 稍后 / 更新日志（只读多行 EDIT）
const IDC_UPD_DOWNLOAD: usize = 0x9310;
const IDC_UPD_LATER: usize = 0x9311;
const IDC_UPD_NOTES: usize = 0x9312;
/// 更新弹窗窗口类与客户区尺寸
const UPDATE_DLG_CLASS: &str = "HeTaoCapsuleUpdateDlg";
const UPDATE_DLG_W: i32 = 480;
const UPDATE_DLG_H: i32 = 392;
/// 关于页信息卡片的小标题
const IDC_ABOUT_LBL_UPDATE: usize = 314;
const IDC_ABOUT_LBL_POSITION: usize = 315;
const IDC_ABOUT_LBL_BLOG: usize = 316;
const IDC_ABOUT_LBL_QQ: usize = 317;
/// 关于页官方网站（信息卡片）
const ABOUT_WEBSITE_URL: &str = "https://hetao.mzl.cc/";
/// 关于页博客（hero 行作者之后）
const ABOUT_BLOG_URL: &str = "https://blog.mzl.cc/";
/// 版本检查周期：6 小时（启动时另有一次立即检查）
const UPDATE_INTERVAL_MS: u32 = 6 * 60 * 60 * 1000;
/// 小屏刷新频率：标题 + 自绘选择框（点击弹出下拉菜单）
const IDC_SCREEN_LBL_REFRESH: usize = 275;
const IDC_SCREEN_REFRESH_SELECT: usize = 276;
/// 刷新频率下拉菜单项 ID 基址（弹出自绘菜单时用，避开控件 ID）
const IDM_REFRESH_BASE: usize = 0x9100;
/// 小屏开关：开启 / 关闭 / 重新连接
const IDC_SCREEN_BTN_ON: usize = 266;
const IDC_SCREEN_BTN_OFF: usize = 267;
const IDC_SCREEN_BTN_RE: usize = 268;
/// 设置窗内刷新小屏状态用的定时器
const IDT_SETTINGS_STATUS: usize = 0x4A14;
/// 关于页「已复制」气泡的消失定时器
const IDT_ABOUT_COPIED: usize = 0x4A15;
/// 「已复制」气泡停留时长
const ABOUT_COPIED_MS: u32 = 1600;
/// 「测试连接」后台线程完成后通知设置窗（wparam 1=成功 0=失败 2=认证失败）
/// 设置窗自定义消息已占用 0x0400+1..+8，这里顺延到 +9
const WM_SETTINGS_TEST_DONE: u32 = 0x0400 + 9;
/// 浏览器确权成功后设置窗要执行的动作
const FNOS_PURPOSE_TEST: u8 = 1;
const FNOS_PURPOSE_SAVE: u8 = 2;
/// 浏览器确权后台线程的失败原因，随 WM_SETTINGS_TEST_DONE 一起交回设置窗
static BRIDGE_TEST_MSG: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
/// 小屏显示项目开关（独立于胶囊面板的卡片开关，写在 config.screen 里）
const IDC_SCREEN_ITEM_BASE: usize = 250;
const SCREEN_ITEM_COUNT: usize = 5;
const SCREEN_ITEM_LABELS: [&str; SCREEN_ITEM_COUNT] = ["CPU", "内存", "显卡", "网络", "硬盘"];
/// 显示项目下限：少于 3 项时布局放大已经封顶，再减只会留下大片空白。
const MIN_SCREEN_ITEMS: usize = 3;

/// 设置窗口客户区尺寸（左侧导航 + 页内容 + 底部按钮）
const SETTINGS_CLIENT_W: i32 = 760;
const SETTINGS_CLIENT_H: i32 = 640;
/// 左侧导航栏宽度 / 内容区左内边距
const SETTINGS_SIDEBAR_W: i32 = 176;
const SETTINGS_PAD: i32 = 216;

/// 设置窗配色（对齐设计稿：墨青主色 + 中性灰阶）。
fn settings_rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(((b as u32) << 16) | ((g as u32) << 8) | r as u32)
}
fn set_side_bg() -> COLORREF {
    settings_rgb(0xF8, 0xF9, 0xFB)
}
fn set_card_bg() -> COLORREF {
    settings_rgb(255, 255, 255)
}
/// 主色（开关开启 / 确定按钮 / 选中态）：墨青 #0B4F4A。
fn set_teal() -> COLORREF {
    settings_rgb(0x0B, 0x4F, 0x4A)
}
fn set_line() -> COLORREF {
    settings_rgb(0xE6, 0xE9, 0xEE)
}
/// 更浅的分隔线 / 卡片内软边框 #F0F2F5。
fn set_line_soft() -> COLORREF {
    settings_rgb(0xF0, 0xF2, 0xF5)
}
fn set_text() -> COLORREF {
    settings_rgb(0x1F, 0x29, 0x37)
}
/// 次级文字（导航未激活 / 值文本）#4B5563。
fn set_text2() -> COLORREF {
    settings_rgb(0x4B, 0x55, 0x63)
}
fn set_hint() -> COLORREF {
    settings_rgb(0x6F, 0x79, 0x86)
}
/// 选中项浅墨青底 #E8F3F1（侧栏导航选中 / chip 选中）
fn set_accent_soft() -> COLORREF {
    settings_rgb(0xE8, 0xF3, 0xF1)
}
/// 悬停浅底 #EFF2F5
fn set_hover_soft() -> COLORREF {
    settings_rgb(0xEF, 0xF2, 0xF5)
}
/// 输入框底色 #FCFDFD / 描边 #DDE2E8
fn set_input_bg() -> COLORREF {
    settings_rgb(0xFC, 0xFD, 0xFD)
}
fn set_input_line() -> COLORREF {
    settings_rgb(0xDD, 0xE2, 0xE8)
}
/// 更浅的说明文字（(host:port) 小字）#939BA5
fn set_hint_light() -> COLORREF {
    settings_rgb(0x93, 0x9B, 0xA5)
}
/// 连接正常的绿点 #22A559 / 柔光底 #EAF7EE
fn set_ok() -> COLORREF {
    settings_rgb(0x22, 0xA5, 0x59)
}
fn set_ok_soft() -> COLORREF {
    settings_rgb(0xEA, 0xF7, 0xEE)
}
/// 次按钮描边 #E2E6EB / 测试连接浅主色描边 #D3E6E2
fn set_btn_line() -> COLORREF {
    settings_rgb(0xE2, 0xE6, 0xEB)
}
fn set_btn_primary_line() -> COLORREF {
    settings_rgb(0xD3, 0xE6, 0xE2)
}

/// 连接页「NAS 账号授权」卡片外框与左右内边距（控件布局与卡片边框共用同一组常量）。
const FNOS_CARD_X: i32 = 200;
const FNOS_CARD_Y: i32 = 230;
const FNOS_CARD_W: i32 = 552;
const FNOS_CARD_H: i32 = 170;
const FNOS_CARD_PAD: i32 = 16;
/// 卡片内部内容宽（左内边距到右内边距）。
const FNOS_CARD_INNER_W: i32 = FNOS_CARD_W - FNOS_CARD_PAD * 2;

/// 每页卡片外框（x, y, w, h）：白底 + 1px 边框 + 12px 圆角。
fn settings_page_cards(page: usize) -> &'static [(i32, i32, i32, i32)] {
    match page {
        // 连接：服务器 / NAS 账号授权 / 界面
        0 => &[
            (200, 72, 552, 152),
            (FNOS_CARD_X, FNOS_CARD_Y, FNOS_CARD_W, FNOS_CARD_H),
            (200, 406, 552, 168),
        ],
        // 胶囊：显示卡片 / 外观 / 行为
        1 => &[
            (200, 72, 552, 169),
            (200, 251, 552, 162),
            (200, 423, 552, 88),
        ],
        // 小屏：连接状态 / 方向与显示项目 / 刷新亮度与接口
        3 => &[
            (200, 76, 552, 92),
            (200, 176, 552, 156),
            (200, 342, 552, 138),
        ],
        // 关于：hero + 2×2
        5 => &[
            (200, 72, 552, 116),
            (200, 200, 270, 78),
            (482, 200, 270, 78),
            (200, 290, 270, 78),
            (482, 290, 270, 78),
        ],
        _ => &[],
    }
}

/// 画当前页的卡片边框（白底卡片与白底内容区只靠边框区分）。
fn settings_draw_cards(hdc: HDC, page: usize) {
    let cards = settings_page_cards(page);
    if cards.is_empty() {
        return;
    }
    unsafe {
        for (i, &(x, y, w, h)) in cards.iter().enumerate() {
            // 关于页 hero：浅青底 + 主色描边，其余卡片保持白底细边
            if page == 5 && i == 0 {
                let brush = cached_brush("set_about_hero", settings_rgb(0xF1, 0xF8, 0xF6));
                let pen = cached_pen("set_about_hero_line", set_btn_primary_line());
                let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
                let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
                let _ = RoundRect(hdc, x, y, x + w, y + h, 28, 28);
                let _ = SelectObject(hdc, old_brush);
                let _ = SelectObject(hdc, old_pen);
                continue;
            }
            let pen = cached_pen("set_card_line", set_line());
            let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
            let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
            let _ = RoundRect(hdc, x, y, x + w, y + h, 24, 24);
            let _ = SelectObject(hdc, old_brush);
            let _ = SelectObject(hdc, old_pen);
        }
    }
}

/// 侧栏品牌分隔线（随背景一起擦除重画）。
fn settings_draw_chrome(hdc: HDC) {
    unsafe {
        let divider = RECT {
            left: 16,
            top: 128,
            right: SETTINGS_SIDEBAR_W - 16,
            bottom: 129,
        };
        let _ = FillRect(
            hdc,
            &divider,
            cached_brush("set_line_soft", set_line_soft()),
        );
    }
}

/// 侧栏 logo（不属于任何一页，切页时也常显）
const IDC_SIDEBAR_TITLE: usize = 270;
/// 侧栏应用名（logo 下方）
const IDC_SIDEBAR_NAME: usize = 271;
/// 侧栏版本号（应用名下方的小灰字）
const IDC_SIDEBAR_VERSION: usize = 296;
/// 页头标题（切页时改文字）
const IDC_PAGE_TITLE: usize = 290;
/// 页头右上角「恢复默认」
const IDC_PAGE_RESET: usize = 291;
/// 页头下方的 1px 分隔线
const IDC_HEAD_SEP: usize = 297;
/// 说明提示：7 个ⓘ图标 + 1 个气泡（悬停显示）
const IDC_HINT_ICON_BASE: usize = 298;
const HINT_COUNT: usize = 7;
const IDC_TOOLTIP: usize = 313;
/// 所有说明图标控件 ID：前 6 个连续排在 IDC_HINT_ICON_BASE 之后，
/// 第 7 个是 NAS 账号授权卡片标题旁的 ⓘ（IDC_FNOS_INFO）。
const HINT_ICON_IDS: [usize; HINT_COUNT] = [
    IDC_HINT_ICON_BASE,
    IDC_HINT_ICON_BASE + 1,
    IDC_HINT_ICON_BASE + 2,
    IDC_HINT_ICON_BASE + 3,
    IDC_HINT_ICON_BASE + 4,
    IDC_HINT_ICON_BASE + 5,
    IDC_FNOS_INFO,
];

/// 说明图标控件 ID → HINT_TEXTS 下标（不是说明图标返回 None）。
fn hint_index(icon_id: usize) -> Option<usize> {
    HINT_ICON_IDS.iter().position(|&id| id == icon_id)
}
/// 小屏主题页左上角的小标题
const IDC_SCREEN_LBL_COLOR: usize = 304;
/// 小屏页「亮度」标题
const IDC_SCREEN_LBL_BRIGHT: usize = 305;
/// 小屏页「亮度」下方的设备支持说明
const IDC_SCREEN_LBL_SUPPORT: usize = 308;
/// 小屏页「小屏接在」标题 / 电脑端·NAS 端两个选项
const IDC_SCREEN_LBL_POS: usize = 309;
const IDC_SCREEN_POS_BASE: usize = 310;
/// 主题页可滚动容器（子窗口，负责裁剪卡片）
const IDC_THEME_VIEW: usize = 306;
/// 主题页垂直滚动条
const IDC_THEME_SCROLL: usize = 307;
/// 提示文案，顺序与 IDC_HINT_ICON_BASE 下标一致
const HINT_TEXTS: [&str; HINT_COUNT] = [
    "点“确定”后连接设置才会保存并立即生效",
    "勾选顺序即面板排列顺序（后勾的排到后面）；收起态不受影响",
    "与胶囊面板的卡片开关相互独立。\n注意：PulseCore 深色 / 白色、月轮、云阶是固定版式，增减项目不会生效；白色双显 / 黑色双显不显示硬盘读写。\n显示项目至少保留 3 项。",
    "选好后点“确定”保存，小屏下一帧生效。白色双显 / 黑色双显会同时显示 NAS 与电脑本机的信息",
    "配对令牌在 NAS 管理页可以查看和复制，粘贴到这里后点「测试连接」验证",
    "选「NAS 端」后本机不再占用屏幕（设备需插在 NAS 上）",
    "用于核桃胶囊通过 FN Connect 建立外网连接",
];
/// 胶囊页新增的两个分组小标题
const IDC_CAP_LBL_LOOK: usize = 112;
const IDC_CAP_LBL_BEHAVIOR: usize = 113;
/// STATIC 图标样式 / 图标赋值消息（windows crate 未导出时自己给值）
const SS_ICON_STYLE: u32 = 0x0003;
const SS_CENTER_STYLE: u32 = 0x0001;
/// 左对齐静态文本（SS_LEFT = 0）
const SS_LEFT_STYLE: u32 = 0x0000;
const SS_CENTERIMAGE_STYLE: u32 = 0x0200;
/// SS_NOTIFY：静态控件被点击时给父窗口发 STN_CLICKED
const SS_NOTIFY_STYLE: u32 = 0x0100;
const STM_SETIMAGE_MSG: u32 = 0x0172;
const IMAGE_ICON_TYPE: usize = 1;

/// 各标签页包含的控件 ID（切页时按这份清单统一 ShowWindow）
const PAGE_CONN_IDS: [usize; 24] = [
    IDC_SEC_CONN,
    IDC_CONN_STATUS,
    IDC_CONN_LBL_ADDR,
    IDC_ADDR_EDIT,
    IDC_CONN_LBL_TOKEN,
    IDC_TOKEN_EDIT,
    IDC_TOKEN_EYE,
    IDC_TEST_BUTTON,
    IDC_TEST_RESULT,
    IDC_SEC_FNOS,
    IDC_FNOS_INFO,
    IDC_FNOS_IDENTITY,
    IDC_FNOS_DESC2,
    IDC_FNOS_STATUS,
    IDC_FNOS_DETAIL,
    IDC_FNOS_LOGIN,
    IDC_FNOS_REAUTH,
    IDC_FNOS_LOGOUT,
    IDC_SCREEN_MODE_BASE,
    IDC_SCREEN_MODE_BASE + 1,
    IDC_SCREEN_MODE_BASE + 2,
    IDC_CONN_LBL_UI,
    IDC_HINT_ICON_BASE,
    IDC_HINT_ICON_BASE + 4,
];
const PAGE_CAP_IDS: [usize; 26] = [
    IDC_SEC_CARDS,
    IDC_HINT_ICON_BASE + 1,
    IDC_CARDS_HINT_RIGHT,
    IDC_CARDS_HINT,
    IDC_CARD_BASE,
    IDC_CARD_BASE + 1,
    IDC_CARD_BASE + 2,
    IDC_CARD_BASE + 3,
    IDC_CARD_BASE + 4,
    IDC_CARD_BASE + 5,
    IDC_CAP_LBL_OPACITY,
    IDC_OPACITY_SLIDER,
    IDC_OPACITY_VALUE,
    IDC_CAP_ROWSEP1,
    IDC_CAP_LBL_ORIENT,
    IDC_ORIENT_BASE,
    IDC_ORIENT_BASE + 1,
    IDC_ORIENT_BASE + 2,
    IDC_CAP_ROWSEP2,
    IDC_CAP_LBL_STYLE,
    IDC_STYLE_BASE,
    IDC_STYLE_BASE + 1,
    IDC_CLICK_OUTSIDE_CHK,
    IDC_FS_CHK,
    IDC_CAP_LBL_LOOK,
    IDC_CAP_LBL_BEHAVIOR,
];
const PAGE_SCREEN_IDS: [usize; 31] = [
    IDC_SCREEN_BTN_ON,
    IDC_SCREEN_BTN_OFF,
    IDC_SCREEN_LBL_STATUS,
    IDC_SCREEN_STATUS,
    IDC_SCREEN_BTN_RE,
    IDC_SCREEN_LBL_CURRENT,
    IDC_SCREEN_LBL_MODEL,
    IDC_SCREEN_LBL_DIR,
    IDC_SCREEN_BASE,
    IDC_SCREEN_BASE + 1,
    IDC_SCREEN_BASE + 2,
    IDC_SCREEN_BASE + 3,
    IDC_SCREEN_LBL_ITEMS,
    IDC_SCREEN_ITEMS_HINT,
    IDC_HINT_ICON_BASE + 2,
    IDC_SCREEN_ITEM_BASE,
    IDC_SCREEN_ITEM_BASE + 1,
    IDC_SCREEN_ITEM_BASE + 2,
    IDC_SCREEN_ITEM_BASE + 3,
    IDC_SCREEN_ITEM_BASE + 4,
    IDC_SCREEN_LBL_REFRESH,
    IDC_SCREEN_REFRESH_SELECT,
    IDC_SCREEN_LBL_BRIGHT,
    IDC_BRIGHT_SLIDER,
    IDC_BRIGHT_VALUE,
    IDC_SCREEN_LBL_SUPPORT_HEAD,
    IDC_SCREEN_LBL_SUPPORT,
    IDC_SCREEN_LBL_POS,
    IDC_SCREEN_POS_BASE,
    IDC_SCREEN_POS_BASE + 1,
    IDC_HINT_ICON_BASE + 5,
];
/// 胶囊主题页：小标题 + 滚动容器 + 滚动条（卡片挂在容器里，随容器显隐）
const PAGE_CAPTHEME_IDS: [usize; 3] = [IDC_CAPTHEME_LBL, IDC_CAPTHEME_VIEW, IDC_CAPTHEME_SCROLL];
/// 小屏主题页：滚动容器 + 滚动条 + 6 张主题卡片 + 说明
const PAGE_THEME_IDS: [usize; 10] = [
    IDC_SCREEN_LBL_COLOR,
    IDC_THEME_VIEW,
    IDC_THEME_SCROLL,
    IDC_SCREEN_THEME_CARD_BASE,
    IDC_SCREEN_THEME_CARD_BASE + 1,
    IDC_SCREEN_THEME_CARD_BASE + 2,
    IDC_SCREEN_THEME_CARD_BASE + 3,
    IDC_SCREEN_THEME_CARD_BASE + 4,
    IDC_SCREEN_THEME_CARD_BASE + 5,
    IDC_HINT_ICON_BASE + 3,
];
const PAGE_ABOUT_IDS: [usize; 15] = [
    IDC_ABOUT_LOGO,
    IDC_ABOUT_NAME,
    IDC_ABOUT_VERSION,
    IDC_ABOUT_META_SEP,
    IDC_ABOUT_BLOG_SEP,
    IDC_ABOUT_AUTHOR,
    IDC_ABOUT_SITE_LINK,
    IDC_ABOUT_UPDATE,
    IDC_ABOUT_HINT,
    IDC_ABOUT_BLOG,
    IDC_ABOUT_QQ,
    IDC_ABOUT_LBL_UPDATE,
    IDC_ABOUT_LBL_POSITION,
    IDC_ABOUT_LBL_BLOG,
    IDC_ABOUT_LBL_QQ,
];
/// 按钮通知码 BN_CLICKED = 0（不依赖 crate 常量类型）
const BN_CLICKED_CODE: u32 = 0;
/// 输入框内容变化通知码 EN_CHANGE = 0x0300（同上）
const EN_CHANGE_CODE: u32 = 0x0300;
/// 静态控件的自绘样式（SS_OWNERDRAW）：用来画 1px 分隔线
const SS_OWNERDRAW_STYLE: u32 = 0x000D;
/// 静态文本右对齐（SS_RIGHT）
const SS_RIGHT_STYLE: u32 = 0x0002;

/// 开关类控件（自绘 iOS 风格开关）：勾选态存在控件属性里，
/// 因为 BS_OWNERDRAW 不保证维护 BM_GETCHECK 的原生状态。
fn is_switch_id(id: usize) -> bool {
    (IDC_CARD_BASE..IDC_CARD_BASE + CARD_COUNT).contains(&id)
        || id == IDC_CLICK_OUTSIDE_CHK
        || id == IDC_FS_CHK
        || (IDC_SCREEN_ITEM_BASE..IDC_SCREEN_ITEM_BASE + SCREEN_ITEM_COUNT).contains(&id)
}

/// 分段控件：返回（组内第一颗 ID，档位数）。顺序与设置窗一致。
fn segment_group(id: usize) -> Option<(usize, usize)> {
    match id {
        i if (IDC_ORIENT_BASE..IDC_ORIENT_BASE + 3).contains(&i) => Some((IDC_ORIENT_BASE, 3)),
        i if (IDC_STYLE_BASE..IDC_STYLE_BASE + 2).contains(&i) => Some((IDC_STYLE_BASE, 2)),
        i if (IDC_SCREEN_BASE..IDC_SCREEN_BASE + 4).contains(&i) => Some((IDC_SCREEN_BASE, 4)),
        i if (IDC_SCREEN_POS_BASE..IDC_SCREEN_POS_BASE + 2).contains(&i) => {
            Some((IDC_SCREEN_POS_BASE, 2))
        }
        i if (IDC_SCREEN_MODE_BASE..IDC_SCREEN_MODE_BASE + 3).contains(&i) => {
            Some((IDC_SCREEN_MODE_BASE, 3))
        }
        _ => None,
    }
}

/// 设置窗定位锚点：决定窗口从哪里长出来（两种入口都尽量让用户少移动鼠标）。
#[derive(Clone, Copy)]
enum SettingsAnchor {
    /// 贴展开面板左侧、纵向对齐齿轮（面板里点齿轮打开）
    Panel,
    /// 在光标处弹出（从托盘菜单打开，鼠标就在托盘上）
    Cursor,
}

/// 指定显示器的工作区（已排除任务栏）；拿不到时回退主屏工作区。
fn monitor_work_area(mon: HMONITOR) -> RECT {
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            return mi.rcWork;
        }
        let mut wa = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut wa as *mut RECT as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        wa
    }
}

fn open_settings(state: &mut AppState, anchor: SettingsAnchor) {
    if !state.settings_hwnd.0.is_null() {
        unsafe {
            let _ = SetForegroundWindow(state.settings_hwnd);
        }
        return;
    }
    let instance = unsafe { GetModuleHandleW(None).unwrap_or_default() };

    // 注册设置窗口类（只注册一次）
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let wc = WNDCLASSW {
            lpfnWndProc: Some(settings_wndproc),
            hInstance: instance.into(),
            lpszClassName: {
                let v: Vec<u16> = SETTINGS_CLASS.encode_utf16().chain(Some(0)).collect();
                PCWSTR(Box::leak(v.into_boxed_slice()).as_ptr())
            },
            hIcon: app_icons().0,
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as *mut c_void),
            ..Default::default()
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
    });

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE;

    // 子控件字体：系统 UI 字体（Win11 上 Segoe UI，中文回退微软雅黑），
    // 比 DEFAULT_GUI_FONT 的老式点阵更贴近系统原生观感。
    state.settings_font = create_ui_font();
    state.about_title_font = create_about_title_font();
    state.nav_icon_font = create_nav_icon_font();
    state.page_title_font = create_page_title_font();
    state.label_font = create_label_font();
    state.mono_font = create_mono_font();
    state.strong_font = create_scaled_font(-12, 600);
    state.fnos_name_font = create_scaled_font(-15, 700);

    // 按客户区尺寸反推窗口外框（客户区尺寸固定，标题栏/边框由系统加上）
    let mut frame = RECT {
        left: 0,
        top: 0,
        right: SETTINGS_CLIENT_W,
        bottom: SETTINGS_CLIENT_H,
    };
    unsafe {
        let _ = AdjustWindowRect(&mut frame, style, BOOL(0));
    }
    let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);

    // 定位：托盘来的在光标处弹出（底边贴光标，像弹出菜单那样往上长）；
    // 面板齿轮来的贴面板左侧、纵向对齐齿轮——两种入口都尽量让用户少移动鼠标。
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    let (x, y) = match anchor {
        SettingsAnchor::Cursor => {
            let wa = monitor_work_area(unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) });
            let max_x = (wa.right - w).max(wa.left);
            let max_y = (wa.bottom - h).max(wa.top);
            (pt.x.clamp(wa.left, max_x), (pt.y - h).clamp(wa.top, max_y))
        }
        SettingsAnchor::Panel => {
            let wa = monitor_work_area(unsafe {
                MonitorFromWindow(state.hwnd, MONITOR_DEFAULTTONEAREST)
            });
            let mut rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(state.hwnd, &mut rc);
            }
            let gap = 12;
            let max_x = (wa.right - w).max(wa.left);
            let max_y = (wa.bottom - h).max(wa.top);
            let mut x = rc.left - w - gap;
            if x < wa.left {
                x = rc.right + gap;
            }
            let x = x.clamp(wa.left, max_x);
            // 竖排展开：面板本身就从窗口顶部开始长，此时按"纵向居中于齿轮"会把设置窗
            // 夹到屏幕最上沿、比面板还高一截；改成顶边对齐面板顶边，两块从同一条水平线开始。
            let vertical_panel = {
                let sh = match state.shared.read() {
                    Ok(g) => g,
                    Err(e) => {
                        eprintln!(
                            "[App] RwLock poisoned in show_settings vertical_panel: {:?}",
                            e
                        );
                        return;
                    }
                };
                sh.vertical && state.view.expanded()
            };
            let y = if vertical_panel {
                rc.top
            } else {
                // 齿轮一行的纵向中心（与标题行绘制位置对应）
                let expand_up = match state.shared.read() {
                    Ok(g) => g.expand_up,
                    Err(e) => {
                        eprintln!("[App] RwLock poisoned in show_settings expand_up: {:?}", e);
                        return;
                    }
                };
                let pinned = state.config.capsule.taskbar_pin;
                let gear_cy = if !pinned {
                    rc.top + CAPSULE_H as i32 / 2
                } else if expand_up {
                    rc.bottom - capsule_view::HEADER_ROW_CY
                } else {
                    rc.top + capsule_view::HEADER_ROW_CY
                };
                gear_cy - h / 2
            };
            (x, y.clamp(wa.top, max_y))
        }
    };

    let class_wide: Vec<u16> = SETTINGS_CLASS.encode_utf16().chain(Some(0)).collect();
    // 勾选顺序的起点：面板里当前的卡片顺序，之后每勾一张就挪到末尾
    state.settings_card_order = state.config.capsule.cards.order;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME | WS_EX_TOPMOST,
            PCWSTR(class_wide.as_ptr()),
            pcwstr("设置"),
            style,
            x,
            y,
            w,
            h,
            state.hwnd,
            None,
            instance,
            Some(state as *mut AppState as *const c_void),
        )
        .unwrap_or_default()
    };
    if hwnd.is_invalid() {
        // 创建失败：立刻释放刚建好的字体，避免句柄泄漏
        if !state.settings_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.settings_font.0));
            }
            state.settings_font = HFONT(null_mut());
        }
        if !state.about_title_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.about_title_font.0));
            }
            state.about_title_font = HFONT(null_mut());
        }
        if !state.nav_icon_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.nav_icon_font.0));
            }
            state.nav_icon_font = HFONT(null_mut());
        }
        if !state.page_title_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.page_title_font.0));
            }
            state.page_title_font = HFONT(null_mut());
        }
        if !state.label_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.label_font.0));
            }
            state.label_font = HFONT(null_mut());
        }
        if !state.mono_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.mono_font.0));
            }
            state.mono_font = HFONT(null_mut());
        }
        if !state.strong_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.strong_font.0));
            }
            state.strong_font = HFONT(null_mut());
        }
        if !state.fnos_name_font.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(state.fnos_name_font.0));
            }
            state.fnos_name_font = HFONT(null_mut());
        }
    }
    state.settings_hwnd = hwnd;
    if !hwnd.is_invalid() {
        // 标题栏配色：浅色底（系统标题文字默认深色，避免自定义底色把标题吃掉）
        unsafe {
            let dark: BOOL = BOOL(0);
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(20), // DWMWA_USE_IMMERSIVE_DARK_MODE
                &dark as *const BOOL as *const c_void,
                std::mem::size_of::<BOOL>() as u32,
            );
            let caption = set_side_bg().0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(35), // DWMWA_CAPTION_COLOR
                &caption as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let caption_text = set_text().0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(36), // DWMWA_TEXT_COLOR
                &caption_text as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let border = set_line().0;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(34), // DWMWA_BORDER_COLOR
                &border as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let _ = SetForegroundWindow(hwnd);
        }
    }
}

/// 系统 UI 字体：SPI_GETNONCLIENTMETRICS 的 lfMessageFont。失败返回空句柄
/// （子控件退回系统默认字体，不影响可用性）。
fn create_ui_font() -> HFONT {
    unsafe {
        let mut ncm: NONCLIENTMETRICSW = std::mem::zeroed();
        ncm.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        let ok = SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut NONCLIENTMETRICSW as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        if ok {
            return CreateFontIndirectW(&ncm.lfMessageFont);
        }
        HFONT(null_mut())
    }
}

/// 页头大标题 / 关于页应用名：沿用系统 UI 字体家族，放大到 22px 并加粗。
fn create_about_title_font() -> HFONT {
    create_scaled_font(-22, 600)
}

/// 页头标题 18px / 600。
fn create_page_title_font() -> HFONT {
    create_scaled_font(-18, 600)
}

/// 卡片小标题 11px / 400。
fn create_label_font() -> HFONT {
    create_scaled_font(-11, 400)
}

/// 输入框等宽字体：Consolas 13px（地址 / 令牌对齐设计稿的 mono 观感）。
fn create_mono_font() -> HFONT {
    unsafe {
        let mut lf = LOGFONTW::default();
        lf.lfHeight = -13;
        lf.lfWeight = 400;
        lf.lfCharSet = DEFAULT_CHARSET;
        let face: Vec<u16> = "Consolas".encode_utf16().collect();
        lf.lfFaceName[..face.len()].copy_from_slice(&face);
        CreateFontIndirectW(&lf)
    }
}

/// 按系统 UI 字体家族创建指定像素高度与字重的字体。
fn create_scaled_font(height: i32, weight: i32) -> HFONT {
    unsafe {
        let mut ncm: NONCLIENTMETRICSW = std::mem::zeroed();
        ncm.cbSize = std::mem::size_of::<NONCLIENTMETRICSW>() as u32;
        let ok = SystemParametersInfoW(
            SPI_GETNONCLIENTMETRICS,
            ncm.cbSize,
            Some(&mut ncm as *mut NONCLIENTMETRICSW as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        if !ok {
            return HFONT(null_mut());
        }
        let mut lf = ncm.lfMessageFont;
        lf.lfHeight = height;
        lf.lfWeight = weight;
        CreateFontIndirectW(&lf)
    }
}

/// 给子控件套用设置窗字体（没有自建字体时退回系统 GUI 字体）。
fn child_font(hwnd: HWND, font: HFONT) {
    let f = if font.is_invalid() {
        unsafe { GetStockObject(DEFAULT_GUI_FONT) }
    } else {
        HGDIOBJ(font.0)
    };
    unsafe {
        let _ = SendMessageW(hwnd, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(1));
    }
}

/// 在设置窗里找控件：先直接查，再依次找两个滚动容器（主题卡片挂在容器里）。
fn find_settings_ctl(hwnd: HWND, id: usize) -> Option<HWND> {
    unsafe {
        if let Ok(ctl) = GetDlgItem(hwnd, id as i32) {
            if !ctl.is_invalid() {
                return Some(ctl);
            }
        }
        for view_id in [IDC_CAPTHEME_VIEW, IDC_THEME_VIEW] {
            if let Ok(view) = GetDlgItem(hwnd, view_id as i32) {
                if let Ok(ctl) = GetDlgItem(view, id as i32) {
                    if !ctl.is_invalid() {
                        return Some(ctl);
                    }
                }
            }
        }
        None
    }
}

/// 读取复选 / 分段控件的勾选态（自绘控件用窗口属性存状态）。
fn is_checked(hwnd: HWND, id: usize) -> bool {
    match find_settings_ctl(hwnd, id) {
        Some(ctl) => ctl_checked(ctl),
        None => false,
    }
}

/// 勾选态属性名（固定宽字符串，避免反复分配）。
fn check_prop() -> PCWSTR {
    static WIDE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let v = WIDE.get_or_init(|| "htc_chk".encode_utf16().chain(Some(0)).collect());
    PCWSTR(v.as_ptr())
}

fn ctl_checked(ctl: HWND) -> bool {
    if ctl.is_invalid() {
        return false;
    }
    unsafe { GetPropW(ctl, check_prop()).0 as isize != 0 }
}

/// 透明度滑条的值属性名（千分比，300 ~ 1000）。
fn opacity_prop() -> PCWSTR {
    static WIDE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let v = WIDE.get_or_init(|| "htc_opm".encode_utf16().chain(Some(0)).collect());
    PCWSTR(v.as_ptr())
}

/// 设置勾选态（同时保留 BM_SETCHECK，键盘/辅助工具读到的状态也一致）。
fn set_check_state(hwnd: HWND, id: usize, on: bool) {
    unsafe {
        if let Some(ctl) = find_settings_ctl(hwnd, id) {
            let flag = if on {
                1 as *mut c_void
            } else {
                null_mut::<c_void>()
            };
            let _ = SetPropW(ctl, check_prop(), HANDLE(flag));
            let _ = SendMessageW(ctl, BM_SETCHECK, WPARAM(on as usize), LPARAM(0));
            let _ = InvalidateRect(ctl, None, TRUE);
        }
    }
}

/// 读取设置窗里六个卡片开关。
fn read_cards(hwnd: HWND) -> CardVis {
    let v: [bool; CARD_COUNT] = std::array::from_fn(|i| is_checked(hwnd, IDC_CARD_BASE + i));
    let mut cv = CardVis::default();
    cv.set_all(v);
    cv
}

/// 透明度滑条的当前值（千分比）。
fn opacity_per_mille(hwnd: HWND) -> u32 {
    unsafe {
        match GetDlgItem(hwnd, IDC_OPACITY_SLIDER as i32) {
            Ok(ctl) if !ctl.is_invalid() => {
                let v = GetPropW(ctl, opacity_prop()).0 as usize as u32;
                v.clamp(OPACITY_MIN_PER_MILLE, OPACITY_MAX_PER_MILLE)
            }
            _ => OPACITY_MAX_PER_MILLE,
        }
    }
}

/// 写入滑条值，并同步右侧百分比文字。
fn set_opacity_per_mille(hwnd: HWND, v: u32) {
    unsafe {
        if let Ok(ctl) = GetDlgItem(hwnd, IDC_OPACITY_SLIDER as i32) {
            let v = v.clamp(OPACITY_MIN_PER_MILLE, OPACITY_MAX_PER_MILLE);
            let _ = SetPropW(ctl, opacity_prop(), HANDLE(v as *mut c_void));
            let _ = InvalidateRect(ctl, None, TRUE);
            if let Ok(lbl) = GetDlgItem(hwnd, IDC_OPACITY_VALUE as i32) {
                let text: Vec<u16> = format!("{}%", v / 10)
                    .encode_utf16()
                    .chain(Some(0))
                    .collect();
                let _ = SetWindowTextW(lbl, PCWSTR(text.as_ptr()));
            }
        }
    }
}

/// 读取透明度滑条（0.30 ~ 1.00）。
fn read_opacity(hwnd: HWND) -> f32 {
    opacity_per_mille(hwnd) as f32 / 1000.0
}

/// 小屏亮度滑条的值属性名（百分比，10 ~ 100）。
fn brightness_prop() -> PCWSTR {
    static WIDE: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
    let v = WIDE.get_or_init(|| "htc_brg".encode_utf16().chain(Some(0)).collect());
    PCWSTR(v.as_ptr())
}

/// 小屏亮度滑条的当前值（10 ~ 100，默认 100）。
fn brightness_percent(hwnd: HWND) -> u32 {
    unsafe {
        match GetDlgItem(hwnd, IDC_BRIGHT_SLIDER as i32) {
            Ok(ctl) if !ctl.is_invalid() => {
                let v = GetPropW(ctl, brightness_prop()).0 as usize as u32;
                v.clamp(BRIGHT_MIN, BRIGHT_MAX)
            }
            _ => BRIGHT_MAX,
        }
    }
}

/// 写入亮度滑条值，并同步右侧百分比文字。
fn set_brightness_percent(hwnd: HWND, v: u32) {
    unsafe {
        if let Ok(ctl) = GetDlgItem(hwnd, IDC_BRIGHT_SLIDER as i32) {
            let v = v.clamp(BRIGHT_MIN, BRIGHT_MAX);
            let _ = SetPropW(ctl, brightness_prop(), HANDLE(v as *mut c_void));
            let _ = InvalidateRect(ctl, None, TRUE);
            if let Ok(lbl) = GetDlgItem(hwnd, IDC_BRIGHT_VALUE as i32) {
                let text: Vec<u16> = format!("{v}%").encode_utf16().chain(Some(0)).collect();
                let _ = SetWindowTextW(lbl, PCWSTR(text.as_ptr()));
            }
        }
    }
}

/// 读取设置窗里小屏的 5 个显示项目开关（CPU/内存/显卡/网络/硬盘）。
fn read_screen_items(hwnd: HWND) -> [bool; SCREEN_ITEM_COUNT] {
    std::array::from_fn(|i| is_checked(hwnd, IDC_SCREEN_ITEM_BASE + i))
}

/// 已到显示项目下限时的提示（拒绝再关一项）。
unsafe fn show_min_items_hint(hwnd: HWND) {
    let msg: Vec<u16> = "小屏显示项目至少保留 3 项。\n如需精简，请先勾选其他项目，再取消当前项。"
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let title: Vec<u16> = "核桃胶囊".encode_utf16().chain(Some(0)).collect();
    let _ = MessageBoxW(
        hwnd,
        PCWSTR(msg.as_ptr()),
        PCWSTR(title.as_ptr()),
        MB_OK | MB_ICONINFORMATION,
    );
}

/// 推送桥跟随开关：只有小屏启用且由本机驱动时才推送快照。
/// 选「NAS 端」时 NAS 自己采集，本机推送没有意义，也避免误占用设备。
fn sync_screen_bridge(
    shared: &std::sync::Arc<std::sync::RwLock<SharedState>>,
    cfg: &crate::config::ScreenConfig,
) {
    if cfg.enabled && cfg.position != crate::config::SCREEN_POSITION_NAS {
        crate::screen_bridge::start(shared.clone(), cfg.interval);
    } else {
        crate::screen_bridge::stop();
    }
}

/// 拉起小屏进程并同步推送桥。选「NAS 端」时本机让位，不拉起。
fn start_screen_engine(
    shared: &std::sync::Arc<std::sync::RwLock<SharedState>>,
    cfg: &crate::config::ScreenConfig,
) {
    if cfg.position == crate::config::SCREEN_POSITION_NAS {
        stop_screen_engine();
        return;
    }
    crate::screen_native::stop();
    crate::screen_native::start(cfg);
    sync_screen_bridge(shared, cfg);
}

fn stop_screen_engine() {
    crate::screen_native::stop();
    crate::screen_bridge::stop();
}

/// 小屏进程只在启动时读配置，改主题/卡片/方向后必须重启才生效。
fn restart_native_screen(
    shared: &std::sync::Arc<std::sync::RwLock<SharedState>>,
    cfg: &crate::config::ScreenConfig,
) {
    if cfg.enabled && cfg.position != crate::config::SCREEN_POSITION_NAS {
        crate::screen_native::stop();
        crate::screen_native::start(cfg);
        sync_screen_bridge(shared, cfg);
    }
}

/// 小屏接在哪一端：电脑端 / NAS 端（分段控件，未选中时按电脑端处理）。
fn read_screen_position(hwnd: HWND) -> String {
    let idx = (0..SCREEN_POS_LABELS.len())
        .find(|&i| is_checked(hwnd, IDC_SCREEN_POS_BASE + i))
        .unwrap_or(0);
    crate::config::SCREEN_POSITIONS[idx].to_string()
}

/// 小屏刷新间隔（秒）：选择框把当前档位存在 GWLP_USERDATA，读出来映射到 config::SCREEN_INTERVALS。
fn read_screen_interval(hwnd: HWND) -> u32 {
    let sel = unsafe { GetDlgItem(hwnd, IDC_SCREEN_REFRESH_SELECT as i32) }.unwrap_or_default();
    let raw = unsafe { GetWindowLongPtrW(sel, GWLP_USERDATA) };
    let idx = if raw >= 0 {
        (raw as usize).min(SCREEN_REFRESH_LABELS.len() - 1)
    } else {
        1
    };
    crate::config::SCREEN_INTERVALS[idx]
}

/// 自绘按钮的 DRAWITEMSTRUCT（windows crate 把它放在 Win32_UI_Controls 里，
/// 这里只需前几个字段，本地声明一份避免为它单独开 feature）。
#[repr(C)]
struct SettingsDrawItem {
    _ctl_type: u32,
    ctl_id: u32,
    _item_id: u32,
    _item_action: u32,
    _item_state: u32,
    _hwnd_item: HWND,
    hdc: HDC,
    rc_item: RECT,
}

fn settings_update_screen_status(hwnd: HWND, cfg: &crate::config::ScreenConfig) {
    let text = if cfg.position == crate::config::SCREEN_POSITION_NAS {
        // 设备插在 NAS 上：本机不打开串口，状态不再看本机设备
        "由 NAS 端驱动（本机不占用设备）"
    } else if !cfg.enabled {
        "未启用"
    } else {
        match crate::screen_native::device_connected() {
            Some(true) => "已连接",
            Some(false) => "未连接（请检查 USB）",
            None => "已启用（等待小屏）",
        }
    };
    set_dlg_text(hwnd, IDC_SCREEN_STATUS as i32, text);
}

/// 启动时用已保存的网关会话做一次真实 `/health` 校验，结果投递回 UI 线程。
static ACCOUNT_CHECK_RESULT: std::sync::Mutex<Option<(String, String, usize)>> =
    std::sync::Mutex::new(None);

fn cookie_fingerprint(cookie: &str) -> String {
    let mut s = crate::sha256::Sha256::new();
    s.update(cookie.as_bytes());
    s.finish_hex()
}

fn spawn_account_check(hwnd: HWND, addr: String, token: String, cookie: String) {
    let hwnd_isize = hwnd.0 as isize;
    std::thread::spawn(move || {
        let cookie_hash = cookie_fingerprint(&cookie);
        // 网络刚切换（如热点 / 局域网切换）或刚开机时 DNS/网关可能尚未就绪，
        // 短暂重试几次再判定；鉴权拒绝也先重试，避免把仍有效的授权误清掉。
        let mut code = 0usize;
        let mut saw_rejected = false;
        for attempt in 0..4u32 {
            match crate::gateway::verify_gateway_cookie(&addr, &token, &cookie) {
                Ok(true) => {
                    crate::app::dbg_log("account check: gateway session verified by /health");
                    code = 1usize;
                    break;
                }
                Ok(false) => {
                    saw_rejected = true;
                    if attempt + 1 < 4 {
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                    } else {
                        crate::app::dbg_log("account check: gateway session rejected by /health");
                    }
                }
                Err(e) => {
                    if attempt + 1 < 4 {
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                    } else {
                        crate::app::dbg_log(&format!("account check: unable to verify ({e})"));
                    }
                }
            }
        }
        if code == 0 && saw_rejected {
            code = 2usize;
        }
        if let Ok(mut g) = ACCOUNT_CHECK_RESULT.lock() {
            *g = Some((addr, cookie_hash, code));
        }
        let win = HWND(hwnd_isize as *mut _);
        unsafe {
            let _ = PostMessageW(win, WM_APP_ACCOUNT_CHECK, WPARAM(code), LPARAM(0));
        }
    });
}

/// 账号卡片文案：右上角状态徽标 + 卡片中部单行提示（空串表示不显示中部文字）。
/// 与真实凭据验证结果一一对应，不包含内部技术信息。
/// 已授权状态不再重复说明「已验证，可用于 FN Connect」——右上角徽标已经表达。
fn account_status_copy(
    gateway: bool,
    kind: crate::gateway::AddrKind,
    status: AccountStatus,
) -> (&'static str, &'static str) {
    if !gateway {
        use crate::gateway::AddrKind;
        return match kind {
            AddrKind::LanIp => ("无需授权", "当前通过局域网内网连接，无需 NAS 账号授权"),
            AddrKind::PublicIp => ("禁止连接", crate::gateway::PUBLIC_IP_BLOCKED_MSG),
            AddrKind::Domain => ("无需授权", "当前通过域名直连，无需 NAS 账号授权"),
        };
    }
    match status {
        AccountStatus::LoggedOut => ("未授权", ""),
        AccountStatus::Checking => ("正在验证…", ""),
        AccountStatus::LoggingIn => ("正在授权…", "请在飞牛登录窗口中完成 NAS 账号授权"),
        AccountStatus::LoggedIn => ("已授权", ""),
        AccountStatus::Expired => ("授权已失效", ""),
        AccountStatus::Unverified => ("无法验证", "暂时无法验证授权状态，请检查网络后重试"),
    }
}

/// 设置窗「NAS 账号授权」卡片是否按网关模式展示：以输入框里当前地址为准，
/// 已保存为局域网地址时输入 FN ID 也能出现「授权 NAS 账号」入口。
fn settings_input_is_gateway(saved: &crate::config::NasConfig, typed: &str) -> bool {
    let mut probe = saved.clone();
    if !typed.trim().is_empty() && probe.set_addr(typed) {
        probe.is_gateway()
    } else {
        saved.is_gateway()
    }
}

/// 授权卡片上展示的 NAS 设备名：优先 NAS 上报的主机名，未收到快照时回退 FN ID / 地址。
fn fnos_device_name(state: &AppState) -> String {
    let snap_host = state
        .shared
        .read()
        .ok()
        .and_then(|g| g.snap.hostname.clone())
        .unwrap_or_default();
    let host = snap_host.trim();
    if !host.is_empty() {
        host.to_string()
    } else {
        state.config.nas.display_host()
    }
}

/// 定时刷新已授权卡片上的 NAS 设备名（快照 hostname 到达后替换回退的 FN ID）。
fn settings_refresh_fnos_device(hwnd: HWND, state: &AppState) {
    unsafe {
        let Ok(ctl) = GetDlgItem(hwnd, IDC_FNOS_IDENTITY as i32) else {
            return;
        };
        if !IsWindowVisible(ctl).as_bool() {
            return;
        }
    }
    let device = fnos_device_name(state);
    if get_dlg_text(hwnd, IDC_FNOS_IDENTITY as i32) != device {
        set_dlg_text(hwnd, IDC_FNOS_IDENTITY as i32, &device);
        if let Ok(ctl) = unsafe { GetDlgItem(hwnd, IDC_FNOS_IDENTITY as i32) } {
            unsafe {
                let _ = InvalidateRect(ctl, None, TRUE);
            }
        }
    }
}

/// 用指定字体量一段文字的像素宽（无可用字体时返回 0）。
fn measure_text_w(font: HFONT, text: &str) -> i32 {
    if font.is_invalid() {
        return 0;
    }
    unsafe {
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return 0;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let _ = GetTextExtentPoint32W(hdc, &wide, &mut size);
        let _ = SelectObject(hdc, old);
        let _ = ReleaseDC(None, hdc);
        size.cx
    }
}

/// NAS 账号授权卡片状态与操作：状态以真实验证/连接结果为准，不展示 Cookie / Token / 路径。
fn settings_update_account_status(hwnd: HWND, state: &AppState) {
    let typed = get_dlg_text(hwnd, IDC_ADDR_EDIT as i32);
    let gateway = settings_input_is_gateway(&state.config.nas, &typed);
    let kind_addr = if typed.trim().is_empty() {
        state.config.nas.addr()
    } else {
        typed.trim().to_string()
    };
    let kind = crate::gateway::addr_kind(&kind_addr);
    let blocked = crate::gateway::is_public_ip_addr(&kind_addr);
    let (status_text, msg_default) = if blocked {
        ("禁止连接", crate::gateway::PUBLIC_IP_BLOCKED_MSG)
    } else {
        account_status_copy(gateway, kind, state.account_status)
    };
    let msg = if blocked {
        crate::gateway::PUBLIC_IP_BLOCKED_MSG.to_string()
    } else if gateway {
        state
            .account_note
            .as_deref()
            .unwrap_or(msg_default)
            .to_string()
    } else {
        msg_default.to_string()
    };
    if get_dlg_text(hwnd, IDC_FNOS_STATUS as i32) != status_text {
        set_dlg_text(hwnd, IDC_FNOS_STATUS as i32, status_text);
    }
    let foot = if blocked {
        "请改用域名地址，通过飞牛统一网关授权连接"
    } else if gateway {
        "NAS 账号授权连接，登录会话加密保存在本机"
    } else {
        match kind {
            crate::gateway::AddrKind::LanIp => "局域网连接无需授权，不影响正常使用",
            crate::gateway::AddrKind::PublicIp => "公网 IP 禁止连接，请改用域名地址",
            crate::gateway::AddrKind::Domain => "域名连接通过飞牛统一网关授权",
        }
    };
    if get_dlg_text(hwnd, IDC_FNOS_DESC2 as i32) != foot {
        set_dlg_text(hwnd, IDC_FNOS_DESC2 as i32, foot);
    }
    let logged_in = state.account_status == AccountStatus::LoggedIn;
    let logging_in = state.account_status == AccountStatus::LoggingIn;
    let expired = state.account_status == AccountStatus::Expired;
    let reauth_in_progress = logging_in
        && (state.account_prev == AccountStatus::LoggedIn
            || state.account_prev == AccountStatus::Expired);
    let use_reauth = logged_in || expired || reauth_in_progress;
    // 仅在「连接」标签页显示卡片内动态控件：切到其他标签页（如胶囊）时全部隐藏，避免残影
    let on_conn = state.settings_tab == 0;
    let show_login = on_conn && gateway && !blocked && !use_reauth;
    let show_reauth = on_conn && gateway && !blocked && use_reauth;
    // 取消授权：已授权或正在授权时出现，点击即取消登录并清除本地授权
    let show_logout = on_conn && gateway && !blocked && (logged_in || logging_in);
    let login_enabled = gateway
        && !blocked
        && matches!(
            state.account_status,
            AccountStatus::LoggedOut | AccountStatus::Unverified
        );
    let reauth_enabled = gateway && !blocked && (logged_in || expired);
    let logout_enabled = show_logout;
    let login_label = if logging_in && !reauth_in_progress {
        "授权中…"
    } else {
        "授权 NAS 账号"
    };
    let reauth_label = if logging_in && reauth_in_progress {
        "授权中…"
    } else {
        "重新授权"
    };

    // 已授权时中间展示「飞牛圆形标识 + NAS 设备名」；其余状态只显示一行提示（如有）
    let show_identity = on_conn && gateway && !blocked && logged_in && state.account_note.is_none();
    // 提示静态文本只在「连接」页显示，切到其他页后后台回调刷新状态也不能把它弹出来
    let show_msg = fnos_msg_visible(on_conn, show_identity, &msg);
    if get_dlg_text(hwnd, IDC_FNOS_DETAIL as i32) != msg {
        set_dlg_text(hwnd, IDC_FNOS_DETAIL as i32, &msg);
    }
    if show_identity {
        let device = fnos_device_name(state);
        if get_dlg_text(hwnd, IDC_FNOS_IDENTITY as i32) != device {
            set_dlg_text(hwnd, IDC_FNOS_IDENTITY as i32, &device);
        }
    }

    // 按钮横向居中：两个按钮并排（重新授权/授权中… + 取消授权）或单个按钮居中。
    // 已授权 / 授权中：按钮行在身份块下方；其余状态：单个按钮在卡片中部。
    let card_center = FNOS_CARD_X + FNOS_CARD_W / 2;
    let gap = 10;
    let login_w = 132;
    let reauth_w = 108;
    let logout_w = 100;
    let single_y = if show_msg {
        FNOS_CARD_Y + 74
    } else {
        FNOS_CARD_Y + 64
    };
    let pair_y = FNOS_CARD_Y + 97;
    let pair_reauth_x = card_center - (reauth_w + gap + logout_w) / 2;
    let pair_login_x = card_center - (login_w + gap + logout_w) / 2;
    let login_x = if show_logout {
        pair_login_x
    } else {
        card_center - login_w / 2
    };
    let reauth_x = if show_logout {
        pair_reauth_x
    } else {
        card_center - reauth_w / 2
    };
    let logout_x = if show_login {
        pair_login_x + login_w + gap
    } else {
        pair_reauth_x + reauth_w + gap
    };
    let login_y = if show_logout { pair_y } else { single_y };
    let reauth_y = if show_logout { pair_y } else { single_y };
    unsafe {
        let identity_hwnd = GetDlgItem(hwnd, IDC_FNOS_IDENTITY as i32);
        if let Ok(ctl) = identity_hwnd {
            let _ = ShowWindow(ctl, if show_identity { SW_SHOW } else { SW_HIDE });
            let _ = InvalidateRect(ctl, None, TRUE);
        }
        if let Ok(ctl) = GetDlgItem(hwnd, IDC_FNOS_DETAIL as i32) {
            let _ = ShowWindow(ctl, if show_msg { SW_SHOW } else { SW_HIDE });
            let _ = InvalidateRect(ctl, None, TRUE);
        }
        if let Ok(btn) = GetDlgItem(hwnd, IDC_FNOS_LOGIN as i32) {
            let _ = ShowWindow(btn, if show_login { SW_SHOW } else { SW_HIDE });
            let _ = SetWindowPos(
                btn,
                None,
                login_x,
                login_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if get_dlg_text(hwnd, IDC_FNOS_LOGIN as i32) != login_label {
                let wide: Vec<u16> = login_label.encode_utf16().chain(Some(0)).collect();
                let _ = SetWindowTextW(btn, PCWSTR(wide.as_ptr()));
            }
            let _ = EnableWindow(btn, login_enabled);
            let _ = InvalidateRect(btn, None, TRUE);
        }
        if let Ok(btn) = GetDlgItem(hwnd, IDC_FNOS_REAUTH as i32) {
            let _ = ShowWindow(btn, if show_reauth { SW_SHOW } else { SW_HIDE });
            let _ = SetWindowPos(
                btn,
                None,
                reauth_x,
                reauth_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if get_dlg_text(hwnd, IDC_FNOS_REAUTH as i32) != reauth_label {
                let wide: Vec<u16> = reauth_label.encode_utf16().chain(Some(0)).collect();
                let _ = SetWindowTextW(btn, PCWSTR(wide.as_ptr()));
            }
            let _ = EnableWindow(btn, reauth_enabled);
            let _ = InvalidateRect(btn, None, TRUE);
        }
        if let Ok(btn) = GetDlgItem(hwnd, IDC_FNOS_LOGOUT as i32) {
            let _ = ShowWindow(btn, if show_logout { SW_SHOW } else { SW_HIDE });
            let _ = SetWindowPos(
                btn,
                None,
                logout_x,
                pair_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = EnableWindow(btn, logout_enabled);
            let _ = InvalidateRect(btn, None, TRUE);
        }
        if let Ok(ctl) = GetDlgItem(hwnd, IDC_FNOS_STATUS as i32) {
            let _ = InvalidateRect(ctl, None, TRUE);
        }
    }
}

/// 服务器卡片右上角状态：与桌面胶囊共用同一套权威五态文案。
fn settings_update_conn_status(hwnd: HWND, state: &AppState) {
    let text = match state.shared.read() {
        Ok(g) => g.conn.display_text(),
        Err(_) => ConnStatus::Connecting.display_text(),
    };
    // 每秒一次：文字没变就别再触发重绘
    if get_dlg_text(hwnd, IDC_CONN_STATUS as i32) == text {
        return;
    }
    set_dlg_text(hwnd, IDC_CONN_STATUS as i32, text);
}

/// 圆角按钮子类化：保存原窗口过程，子类过程里转发消息。
fn old_wndprocs() -> &'static std::sync::Mutex<std::collections::HashMap<isize, isize>> {
    static M: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<isize, isize>>> =
        std::sync::OnceLock::new();
    M.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 当前鼠标悬停的按钮 ID（0 = 没有），同一时刻只会有一个。
static HOT_BTN: AtomicUsize = AtomicUsize::new(0);

/// 所有圆角自绘按钮：确定 / 取消 / 测试连接 / 令牌显隐 / 飞牛登录·退出 / 小屏开关·重连 / 恢复默认
const ROUND_BTN_IDS: [usize; 11] = [
    1,
    2,
    IDC_TEST_BUTTON,
    IDC_TOKEN_EYE,
    IDC_FNOS_LOGIN,
    IDC_FNOS_REAUTH,
    IDC_FNOS_LOGOUT,
    IDC_SCREEN_BTN_ON,
    IDC_SCREEN_BTN_OFF,
    IDC_SCREEN_BTN_RE,
    IDC_PAGE_RESET,
];

/// 自绘按钮没有系统悬停反馈，这里自己跟一下鼠标进出：
/// 进入 → 记下 ID 并请求 WM_MOUSELEAVE；离开 → 清掉，两边都触发重绘。
unsafe extern "system" fn rounded_btn_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let id = GetDlgCtrlID(hwnd) as usize;
    match msg {
        WM_MOUSEMOVE => {
            if HOT_BTN.swap(id, Ordering::Relaxed) != id {
                let _ = InvalidateRect(hwnd, None, TRUE);
            }
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
        }
        WM_MOUSELEAVE => {
            // 用比较交换：鼠标直接从这个按钮滑到另一个时，不能把新按钮的悬停态清掉
            if HOT_BTN
                .compare_exchange(id, 0, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                let _ = InvalidateRect(hwnd, None, TRUE);
            }
        }
        // 按下 / 松开立刻重绘，让 ODS_SELECTED 的深色态即时出现
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            let _ = InvalidateRect(hwnd, None, TRUE);
        }
        _ => {}
    }
    let old = old_wndprocs()
        .lock()
        .ok()
        .and_then(|m| m.get(&(hwnd.0 as isize)).copied())
        .unwrap_or(0);
    let prev: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
    CallWindowProcW(prev, hwnd, msg, wparam, lparam)
}

/// 给透明度滑条挂上子类过程（每个控件只挂一次）。
fn subclass_slider(
    ctl: HWND,
    proc_: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) {
    unsafe {
        if ctl.is_invalid() {
            return;
        }
        let key = ctl.0 as isize;
        let mut map = match old_wndprocs().lock() {
            Ok(m) => m,
            Err(_) => return,
        };
        if map.contains_key(&key) {
            return;
        }
        let old = SetWindowLongPtrW(ctl, GWLP_WNDPROC, proc_ as usize as isize);
        map.insert(key, old);
    }
}

/// 给圆角按钮挂上鼠标跟踪（每个控件只挂一次）。
fn subclass_round_buttons(hwnd: HWND) {
    unsafe {
        for id in ROUND_BTN_IDS {
            let Ok(ctl) = GetDlgItem(hwnd, id as i32) else {
                continue;
            };
            if ctl.is_invalid() {
                continue;
            }
            let key = ctl.0 as isize;
            let mut map = match old_wndprocs().lock() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if map.contains_key(&key) {
                continue;
            }
            let old = SetWindowLongPtrW(ctl, GWLP_WNDPROC, rounded_btn_proc as usize as isize);
            map.insert(key, old);
        }
    }
}

/// 连接页输入框：去掉系统边框后补 8px 圆角描边。
/// 单行 EDIT 默认把文字贴顶；这里收缩客户区，让一行文字在框内垂直居中，
/// 圆角框与底色改在窗口 DC 上绘制（WM_NCPAINT + 每次 WM_PAINT 补画）。
/// 地址输入框为空且未聚焦时，在框内自绘占位提示（EDIT 的 cue banner 需要 comctl v6 清单）。
const ADDR_PLACEHOLDER: &str = "请输入域名或内网 IP";

unsafe fn draw_addr_placeholder(hwnd: HWND) {
    if GetDlgCtrlID(hwnd) as usize != IDC_ADDR_EDIT {
        return;
    }
    if GetWindowTextLengthW(hwnd) > 0 || GetFocus() == hwnd {
        return;
    }
    let hdc = GetDC(hwnd);
    if hdc.is_invalid() {
        return;
    }
    let mut rc = RECT::default();
    if GetClientRect(hwnd, &mut rc).is_ok() && rc.right > rc.left {
        // 与 EM_SETMARGINS 的 10px 左内边距对齐，视觉上与输入的文字同一起点
        rc.left += 10;
        rc.right = (rc.right - 2).max(rc.left);
        let hfont = SendMessageW(hwnd, WM_GETFONT, WPARAM(0), LPARAM(0));
        let old = if hfont.0 != 0 {
            SelectObject(hdc, HGDIOBJ(hfont.0 as *mut c_void))
        } else {
            HGDIOBJ(null_mut())
        };
        let _ = SetBkMode(hdc, TRANSPARENT);
        let _ = SetTextColor(hdc, set_hint_light());
        let mut text: Vec<u16> = ADDR_PLACEHOLDER.encode_utf16().collect();
        let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
        let _ = DrawTextW(hdc, &mut text, &mut rc, fmt);
        if hfont.0 != 0 {
            let _ = SelectObject(hdc, old);
        }
    }
    let _ = ReleaseDC(hwnd, hdc);
}

unsafe extern "system" fn input_edit_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let old = old_wndprocs()
        .lock()
        .ok()
        .and_then(|m| m.get(&(hwnd.0 as isize)).copied())
        .unwrap_or(0);
    let prev: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
    let res = CallWindowProcW(prev, hwnd, msg, wparam, lparam);
    match msg {
        WM_NCCALCSIZE => {
            let line_h = edit_line_height(hwnd);
            if line_h > 0 {
                if wparam.0 != 0 {
                    let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                    center_edit_rect(&mut params.rgrc[0], line_h);
                } else {
                    let rc = &mut *(lparam.0 as *mut RECT);
                    center_edit_rect(rc, line_h);
                }
            }
            res
        }
        WM_NCPAINT => {
            paint_input_frame(hwnd);
            res
        }
        WM_PAINT => {
            paint_input_frame(hwnd);
            draw_addr_placeholder(hwnd);
            res
        }
        // 客户区上下留了空白但仍在窗口内：任何位置点击都应落到输入框上
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_SETFOCUS | WM_KILLFOCUS => {
            // 域名输入失焦自动补全 https://；内网 IP 保持直连写法不补协议
            if msg == WM_KILLFOCUS && GetDlgCtrlID(hwnd) as usize == IDC_ADDR_EDIT {
                let len = GetWindowTextLengthW(hwnd) as usize;
                let mut buf = vec![0u16; len + 1];
                GetWindowTextW(hwnd, &mut buf);
                let cur = String::from_utf16_lossy(&buf[..len]);
                if let Some(done) = crate::gateway::auto_complete_https_input(&cur) {
                    if done != cur {
                        let wide: Vec<u16> = done.encode_utf16().chain(Some(0)).collect();
                        let _ = SetWindowTextW(hwnd, PCWSTR(wide.as_ptr()));
                    }
                }
            }
            let _ = InvalidateRect(hwnd, None, TRUE);
            res
        }
        _ => res,
    }
}

/// 当前字体下一行文字的高度（含外部行距）。
unsafe fn edit_line_height(hwnd: HWND) -> i32 {
    let hfont = SendMessageW(hwnd, WM_GETFONT, WPARAM(0), LPARAM(0));
    let hdc = GetDC(hwnd);
    if hdc.is_invalid() {
        return 0;
    }
    let old = if hfont.0 != 0 {
        SelectObject(hdc, HGDIOBJ(hfont.0 as *mut c_void))
    } else {
        HGDIOBJ(null_mut())
    };
    let mut tm = TEXTMETRICW::default();
    let ok = GetTextMetricsW(hdc, &mut tm);
    if hfont.0 != 0 {
        let _ = SelectObject(hdc, old);
    }
    let _ = ReleaseDC(hwnd, hdc);
    if ok.as_bool() {
        tm.tmHeight + tm.tmExternalLeading
    } else {
        0
    }
}

/// 把客户区收缩为一行文字高并上下居中；左右各留 1px 给圆角描边。
unsafe fn center_edit_rect(rc: &mut RECT, line_h: i32) {
    rc.left += 1;
    rc.right -= 1;
    let h = rc.bottom - rc.top;
    if h > line_h {
        let extra = h - line_h;
        rc.top += extra / 2;
        rc.bottom -= extra - extra / 2;
    }
}

/// 用窗口 DC 给输入框整框铺底色并描 8px 圆角边（含圆角外侧的卡片白底）。
/// 只铺非客户区（上下留白和左右描边位），客户区里的文字保持默认绘制。
unsafe fn paint_input_frame(hwnd: HWND) {
    let hdc = GetWindowDC(hwnd);
    if hdc.is_invalid() {
        return;
    }
    let mut wr = RECT::default();
    let mut cr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_err() || GetClientRect(hwnd, &mut cr).is_err() {
        let _ = ReleaseDC(hwnd, hdc);
        return;
    }
    let (w, h) = (wr.right - wr.left, wr.bottom - wr.top);
    let ch = cr.bottom - cr.top;
    if w > 4 && h > 4 {
        let full = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        let top_off = ((h - ch) / 2).max(0);
        if ch > 0 {
            let _ = ExcludeClipRect(hdc, 1, top_off, w - 1, top_off + ch);
        }
        let _ = FillRect(hdc, &full, cached_brush("set_input", set_input_bg()));
        let _ = SelectClipRgn(hdc, HRGN(null_mut()));
        // 编辑框本体是方角：圆角以外的四角恢复成卡片白底
        let outer = CreateRectRgn(0, 0, w, h);
        let inner = CreateRoundRectRgn(0, 0, w + 1, h + 1, 16, 16);
        let outside = CreateRectRgn(0, 0, 0, 0);
        if CombineRgn(outside, outer, inner, RGN_DIFF) != RGN_ERROR {
            let _ = SelectClipRgn(hdc, outside);
            let _ = FillRect(hdc, &full, cached_brush("set_card", set_card_bg()));
            let _ = SelectClipRgn(hdc, HRGN(null_mut()));
        }
        let pen = CreatePen(PS_SOLID, 1, set_input_line());
        let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
        let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
        let _ = RoundRect(hdc, 0, 0, w, h, 16, 16);
        let _ = SelectObject(hdc, old_brush);
        let _ = SelectObject(hdc, old_pen);
        let _ = DeleteObject(HGDIOBJ(pen.0));
        let _ = DeleteObject(HGDIOBJ(outer.0));
        let _ = DeleteObject(HGDIOBJ(inner.0));
        let _ = DeleteObject(HGDIOBJ(outside.0));
    }
    let _ = ReleaseDC(hwnd, hdc);
}

/// 给连接页的地址 / 令牌输入框挂上圆角绘制（每个控件只挂一次）。
fn subclass_inputs(hwnd: HWND) {
    unsafe {
        for id in [IDC_ADDR_EDIT, IDC_TOKEN_EDIT] {
            let Ok(ctl) = GetDlgItem(hwnd, id as i32) else {
                continue;
            };
            if ctl.is_invalid() {
                continue;
            }
            let key = ctl.0 as isize;
            {
                let mut map = match old_wndprocs().lock() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if map.contains_key(&key) {
                    continue;
                }
                let old = SetWindowLongPtrW(ctl, GWLP_WNDPROC, input_edit_proc as usize as isize);
                map.insert(key, old);
            }
            // 挂上子类后才能按字体收缩客户区；需主动触发一次 WM_NCCALCSIZE
            // （锁必须在触发前释放，子类里还会再取同一把锁）
            let _ = SetWindowPos(
                ctl,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
}

/// 单条闭合路径的圆角矩形：四角半径可分别指定（0 即直角）。
fn round_rect_path(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    tl: f32,
    tr: f32,
    br: f32,
    bl: f32,
) -> Option<tiny_skia::Path> {
    let (x2, y2) = (x + w, y + h);
    let lim = (w / 2.0).min(h / 2.0).max(0.0);
    let (tl, tr, br, bl) = (
        tl.min(lim).max(0.0),
        tr.min(lim).max(0.0),
        br.min(lim).max(0.0),
        bl.min(lim).max(0.0),
    );
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(x + tl, y);
    pb.line_to(x2 - tr, y);
    if tr > 0.0 {
        pb.cubic_to(x2 - tr / 2.0, y, x2, y + tr / 2.0, x2, y + tr);
    }
    pb.line_to(x2, y2 - br);
    if br > 0.0 {
        pb.cubic_to(x2, y2 - br / 2.0, x2 - br / 2.0, y2, x2 - br, y2);
    }
    pb.line_to(x + bl, y2);
    if bl > 0.0 {
        pb.cubic_to(x + bl / 2.0, y2, x, y2 - bl / 2.0, x, y2 - bl);
    }
    pb.line_to(x, y + tl);
    if tl > 0.0 {
        pb.cubic_to(x, y + tl / 2.0, x + tl / 2.0, y, x + tl, y);
    }
    pb.close();
    pb.finish()
}

fn fill_solid(pm: &mut tiny_skia::Pixmap, path: &tiny_skia::Path, rgba: (u8, u8, u8, u8)) {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(rgba.0, rgba.1, rgba.2, rgba.3);
    paint.anti_alias = true;
    pm.fill_path(
        path,
        &paint,
        tiny_skia::FillRule::Winding,
        tiny_skia::Transform::identity(),
        None,
    );
}

fn stroke_solid(
    pm: &mut tiny_skia::Pixmap,
    path: &tiny_skia::Path,
    rgba: (u8, u8, u8, u8),
    width: f32,
) {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color_rgba8(rgba.0, rgba.1, rgba.2, rgba.3);
    paint.anti_alias = true;
    let stroke = tiny_skia::Stroke {
        width,
        ..Default::default()
    };
    pm.stroke_path(
        path,
        &paint,
        &stroke,
        tiny_skia::Transform::identity(),
        None,
    );
}

/// 椭圆路径（存储状态图标的圆筒用）。
fn ellipse_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Option<tiny_skia::Path> {
    let k = 0.5523;
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(cx + rx, cy);
    pb.cubic_to(cx + rx, cy + ry * k, cx + rx * k, cy + ry, cx, cy + ry);
    pb.cubic_to(cx - rx * k, cy + ry, cx - rx, cy + ry * k, cx - rx, cy);
    pb.cubic_to(cx - rx, cy - ry * k, cx - rx * k, cy - ry, cx, cy - ry);
    pb.cubic_to(cx + rx * k, cy - ry, cx + rx, cy - ry * k, cx + rx, cy);
    pb.close();
    pb.finish()
}

/// 飞牛品牌标识矢量路径（官方 fnos-logo.svg，viewBox 74 × 57.8838，仅绝对指令）。
const FNOS_LOGO_PATH: &str = "M68.7275 2.16504C72.0911 5.31167 74 9.71238 74 14.3184C73.9998 19.3871 69.8901 23.4961 64.8213 23.4961H27.1064C26.228 23.4963 25.5157 24.2084 25.5156 25.0869V48.5352C25.5156 49.5075 26.304 50.2967 27.2764 50.2969H29.6836C30.6561 50.2969 31.4443 49.5077 31.4443 48.5352V44.3516C31.4443 41.8509 33.472 39.8233 35.9727 39.8232H41.6182C42.1587 39.8231 42.5966 39.3853 42.5967 38.8447V34.6328C42.5967 32.1321 44.6243 30.1045 47.125 30.1045H65.0322L64.6982 30.5391C61.2343 35.0485 55.8709 37.6913 50.1846 37.6914V42.8828C50.1846 45.3835 48.1569 47.4111 45.6562 47.4111H39.0322V53.3555C39.0322 55.8562 37.0046 57.8838 34.5039 57.8838H24.9043C21.0519 57.8838 17.9287 54.7606 17.9287 50.9082V25.0869C17.9288 20.0181 22.0377 15.9094 27.1064 15.9092H62.374C65.0661 15.9092 67.5226 13.3802 68.3701 11.2588C70.0255 7.11442 66.4121 0 66.4121 0L68.7275 2.16504ZM7.58691 0.0351562C7.5679 0.0726458 3.97796 7.16054 5.62891 11.2939C6.37691 13.1666 8.36751 15.3548 14.3369 15.8428C12.5236 17.876 11.42 20.5565 11.4199 23.4951V23.5312H9.17773C4.1091 23.531 0.000216688 19.4222 0 14.3535C9.40085e-06 9.7475 1.90882 5.34683 5.27246 2.2002L7.58691 0.0351562Z";

/// 读取一个 SVG 数字（支持小数、正负号与科学计数法），失败返回 None。
fn parse_svg_number(bytes: &[u8], i: &mut usize) -> Option<f32> {
    while *i < bytes.len() && matches!(bytes[*i], b' ' | b',' | b'\t' | b'\n' | b'\r') {
        *i += 1;
    }
    let start = *i;
    if *i < bytes.len() && matches!(bytes[*i], b'-' | b'+') {
        *i += 1;
    }
    while *i < bytes.len() && bytes[*i].is_ascii_digit() {
        *i += 1;
    }
    if *i < bytes.len() && bytes[*i] == b'.' {
        *i += 1;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
    }
    if *i < bytes.len() && matches!(bytes[*i], b'e' | b'E') {
        *i += 1;
        if *i < bytes.len() && matches!(bytes[*i], b'-' | b'+') {
            *i += 1;
        }
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
    }
    if *i == start {
        return None;
    }
    std::str::from_utf8(&bytes[start..*i]).ok()?.parse().ok()
}

/// 下一个非空白字符是否是数字（用于识别命令后的隐式连续坐标）。
fn peek_svg_number(bytes: &[u8], mut i: usize) -> bool {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i < bytes.len() && (bytes[i].is_ascii_digit() || matches!(bytes[i], b'-' | b'+' | b'.'))
}

/// 把 SVG 路径（仅绝对指令 M/L/H/V/C/Z）按 scale 缩放并平移到 tiny-skia 路径。
fn parse_svg_mark_path(d: &str, scale: f32, dx: f32, dy: f32) -> Option<tiny_skia::Path> {
    let b = d.as_bytes();
    let mut i = 0usize;
    let mut pb = tiny_skia::PathBuilder::new();
    let (mut cx, mut cy, mut sx, mut sy) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let cmd = b[i];
        i += 1;
        match cmd {
            b'M' => {
                let mut x = parse_svg_number(b, &mut i)?;
                let mut y = parse_svg_number(b, &mut i)?;
                pb.move_to(dx + x * scale, dy + y * scale);
                cx = x;
                cy = y;
                sx = x;
                sy = y;
                while peek_svg_number(b, i) {
                    x = parse_svg_number(b, &mut i)?;
                    y = parse_svg_number(b, &mut i)?;
                    pb.line_to(dx + x * scale, dy + y * scale);
                    cx = x;
                    cy = y;
                }
            }
            b'L' => {
                while peek_svg_number(b, i) {
                    let x = parse_svg_number(b, &mut i)?;
                    let y = parse_svg_number(b, &mut i)?;
                    pb.line_to(dx + x * scale, dy + y * scale);
                    cx = x;
                    cy = y;
                }
            }
            b'H' => {
                while peek_svg_number(b, i) {
                    let x = parse_svg_number(b, &mut i)?;
                    pb.line_to(dx + x * scale, dy + cy * scale);
                    cx = x;
                }
            }
            b'V' => {
                while peek_svg_number(b, i) {
                    let y = parse_svg_number(b, &mut i)?;
                    pb.line_to(dx + cx * scale, dy + y * scale);
                    cy = y;
                }
            }
            b'C' => {
                while peek_svg_number(b, i) {
                    let x1 = parse_svg_number(b, &mut i)?;
                    let y1 = parse_svg_number(b, &mut i)?;
                    let x2 = parse_svg_number(b, &mut i)?;
                    let y2 = parse_svg_number(b, &mut i)?;
                    let x = parse_svg_number(b, &mut i)?;
                    let y = parse_svg_number(b, &mut i)?;
                    pb.cubic_to(
                        dx + x1 * scale,
                        dy + y1 * scale,
                        dx + x2 * scale,
                        dy + y2 * scale,
                        dx + x * scale,
                        dy + y * scale,
                    );
                    cx = x;
                    cy = y;
                }
            }
            b'Z' | b'z' => {
                pb.close();
                cx = sx;
                cy = sy;
            }
            _ => return None,
        }
    }
    pb.finish()
}

/// 胶囊卡片格左侧的 14px 线性图标（按位图实际尺寸等比缩放，透明底）。
/// idx：0 CPU / 1 内存 / 2 显卡 / 3 网络 / 4 硬盘读写 / 5 存储状态。
fn draw_device_icon(pm: &mut tiny_skia::Pixmap, idx: usize) {
    let w = pm.width() as f32;
    let h = pm.height() as f32;
    let s = w.min(h) / 14.0;
    let ink = (0x78, 0x85, 0x92, 255);
    let sc = |v: f32| v * s;
    let thin = (1.0 * s).max(0.8);
    let line = (1.2 * s).max(1.0);
    let cx = w / 2.0;

    match idx {
        0 => {
            if let Some(p) = round_rect_path(
                sc(3.6),
                sc(3.6),
                sc(6.8),
                sc(6.8),
                sc(1.4),
                sc(1.4),
                sc(1.4),
                sc(1.4),
            ) {
                stroke_solid(pm, &p, ink, line);
            }
            if let Some(p) = round_rect_path(
                sc(5.9),
                sc(5.9),
                sc(2.2),
                sc(2.2),
                sc(0.6),
                sc(0.6),
                sc(0.6),
                sc(0.6),
            ) {
                stroke_solid(pm, &p, ink, thin);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            for t in [5.1f32, 7.0, 8.9] {
                pb.move_to(sc(t), sc(1.6));
                pb.line_to(sc(t), sc(3.6));
                pb.move_to(sc(t), sc(10.4));
                pb.line_to(sc(t), sc(12.4));
                pb.move_to(sc(1.6), sc(t));
                pb.line_to(sc(3.6), sc(t));
                pb.move_to(sc(10.4), sc(t));
                pb.line_to(sc(12.4), sc(t));
            }
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
        }
        1 => {
            if let Some(p) = round_rect_path(
                sc(1.6),
                sc(4.0),
                sc(10.8),
                sc(6.0),
                sc(1.2),
                sc(1.2),
                sc(1.2),
                sc(1.2),
            ) {
                stroke_solid(pm, &p, ink, line);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            for t in [4.0f32, 7.0, 10.0] {
                pb.move_to(sc(t), sc(10.0));
                pb.line_to(sc(t), sc(11.8));
            }
            pb.move_to(sc(3.4), sc(6.3));
            pb.line_to(sc(10.6), sc(6.3));
            pb.move_to(sc(3.4), sc(8.0));
            pb.line_to(sc(7.0), sc(8.0));
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
        }
        2 => {
            if let Some(p) = round_rect_path(
                sc(1.8),
                sc(3.4),
                sc(10.4),
                sc(7.4),
                sc(1.2),
                sc(1.2),
                sc(1.2),
                sc(1.2),
            ) {
                stroke_solid(pm, &p, ink, line);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(sc(5.4), sc(7.0), sc(1.9));
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(sc(5.4), sc(7.0), sc(0.55));
            if let Some(p) = pb.finish() {
                fill_solid(pm, &p, ink);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(sc(9.0), sc(8.1));
            pb.line_to(sc(11.2), sc(8.1));
            pb.move_to(sc(9.0), sc(9.7));
            pb.line_to(sc(11.2), sc(9.7));
            pb.move_to(sc(3.0), sc(11.2));
            pb.line_to(sc(3.0), sc(12.0));
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
        }
        3 => {
            let mut pb = tiny_skia::PathBuilder::new();
            for (x, y) in [(7.0f32, 3.2f32), (3.2, 10.6), (10.8, 10.6)] {
                pb.push_circle(sc(x), sc(y), sc(1.5));
            }
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(sc(7.0), sc(4.7));
            pb.line_to(sc(7.0), sc(7.2));
            pb.move_to(sc(3.9), sc(9.5));
            pb.line_to(sc(6.2), sc(7.2));
            pb.move_to(sc(10.1), sc(9.5));
            pb.line_to(sc(7.8), sc(7.2));
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
        }
        4 => {
            if let Some(p) = round_rect_path(
                sc(1.8),
                sc(2.6),
                sc(10.4),
                sc(8.8),
                sc(1.4),
                sc(1.4),
                sc(1.4),
                sc(1.4),
            ) {
                stroke_solid(pm, &p, ink, line);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(sc(6.3), sc(7.0), sc(2.7));
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(sc(6.3), sc(7.0), sc(0.6));
            if let Some(p) = pb.finish() {
                fill_solid(pm, &p, ink);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(sc(10.6), sc(3.9));
            pb.line_to(sc(7.0), sc(5.8));
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
        }
        _ => {
            if let Some(p) = ellipse_path(cx, sc(3.4), sc(4.6), sc(1.7)) {
                stroke_solid(pm, &p, ink, thin);
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(sc(2.4), sc(3.4));
            pb.line_to(sc(2.4), sc(10.6));
            pb.move_to(sc(11.6), sc(3.4));
            pb.line_to(sc(11.6), sc(10.6));
            if let Some(p) = pb.finish() {
                stroke_solid(pm, &p, ink, thin);
            }
            if let Some(p) = ellipse_path(cx, sc(7.0), sc(4.6), sc(1.7)) {
                stroke_solid(pm, &p, ink, thin);
            }
            if let Some(p) = ellipse_path(cx, sc(10.6), sc(4.6), sc(1.7)) {
                stroke_solid(pm, &p, ink, thin);
            }
        }
    }
}

/// 控件位图类型（`kind` 的低位含义）：
/// - 0/1：开关关闭 / 开启
/// - 8 + bit0(选中) + bit1(左圆角) + bit2(右圆角)：分段控件
/// - 16/17：收起 / 展开箭头
const CTL_KIND_SWITCH: u8 = 0;
const CTL_KIND_SEGMENT: u8 = 8;
const CTL_KIND_CHEVRON: u8 = 16;
/// 滑条滑块（透明底，需 AlphaBlend）
const CTL_KIND_KNOB: u8 = 24;
/// 小屏主题卡片底：28/29 = 未选中/选中
const CTL_KIND_CARD: u8 = 28;
/// 卡片名称旁的圆形对勾（透明底）
const CTL_KIND_CHECK: u8 = 30;
/// 说明提示图标（圆圈感叹号）
const CTL_KIND_INFO: u8 = 32;
/// 说明气泡底（白底圆角 + 细边，尺寸随内容）
const CTL_KIND_TOOLTIP: u8 = 34;
/// 显示模式卡片底：36/37 = 未选中/选中
const CTL_KIND_MODE: u8 = 36;
/// 显示模式示意缩略图：38 胶囊 / 39 三环 / 40 小屏
const CTL_KIND_MODE_SKETCH: u8 = 38;
/// 胶囊卡片格左侧的线性小图标：48 CPU / 49 内存 / 50 显卡 / 51 网络 / 52 硬盘读写 / 53 存储状态
const CTL_KIND_DEVICE_ICON: u8 = 48;
/// 飞牛圆形标识（授权卡片已授权态，透明底需 AlphaBlend）
const CTL_KIND_FNOS_LOGO: u8 = 56;

/// 用 tiny-skia 离屏画一张抗锯齿控件位图（白底不透明，可直接 BitBlt）。
fn render_ctl_pixmap(w: i32, h: i32, kind: u8) -> Option<tiny_skia::Pixmap> {
    let wu = w.max(2) as u32;
    let hu = h.max(2) as u32;
    let mut pm = tiny_skia::Pixmap::new(wu, hu)?;
    // 滑块 / 对勾 / 线性小图标要保留透明背景（AlphaBlend 上屏），其余控件铺白底后直接 BitBlt
    let translucent = kind == CTL_KIND_KNOB
        || kind == CTL_KIND_CHECK
        || kind == CTL_KIND_FNOS_LOGO
        || (CTL_KIND_DEVICE_ICON..CTL_KIND_DEVICE_ICON + 6).contains(&kind);
    if !translucent {
        pm.fill(tiny_skia::Color::WHITE);
    }
    let (fw, fh) = (wu as f32, hu as f32);
    match kind {
        k if k < CTL_KIND_SEGMENT => {
            let on = k == 1;
            if let Some(p) =
                round_rect_path(0.0, 0.0, fw, fh, fh / 2.0, fh / 2.0, fh / 2.0, fh / 2.0)
            {
                let track = if on {
                    (11, 79, 74, 255)
                } else {
                    (214, 219, 226, 255)
                };
                fill_solid(&mut pm, &p, track);
            }
            let d = fh - 4.0;
            let kx = if on { fw - 2.0 - d } else { 2.0 };
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(kx + d / 2.0, fh / 2.0, d / 2.0);
            if let Some(p) = pb.finish() {
                fill_solid(&mut pm, &p, (255, 255, 255, 255));
            }
        }
        k if (CTL_KIND_SEGMENT..CTL_KIND_CHEVRON).contains(&k) => {
            let checked = k & 1 != 0;
            let r = if k & 2 != 0 { fh / 2.0 } else { 0.0 };
            let rr = if k & 4 != 0 { fh / 2.0 } else { 0.0 };
            if let Some(p) = round_rect_path(0.0, 0.0, fw, fh, r, rr, rr, r) {
                fill_solid(&mut pm, &p, (241, 243, 246, 255));
            }
            if checked {
                let inner = 3.0;
                let (iw, ih) = (fw - inner * 2.0, fh - inner * 2.0);
                let (ir, irr) = (ih / 2.0, ih / 2.0);
                if let Some(p) = round_rect_path(inner, inner, iw, ih, ir, irr, irr, ir) {
                    fill_solid(&mut pm, &p, (255, 255, 255, 255));
                }
            }
        }
        CTL_KIND_KNOB => {
            let c = (fw / 2.0, fh / 2.0);
            let r = fw / 2.0 - 1.5;
            // 阴影（透明底，AlphaBlend 时可透出轨道）
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(c.0, c.1 + 0.8, r);
            if let Some(p) = pb.finish() {
                fill_solid(&mut pm, &p, (15, 23, 42, 30));
            }
            // 白色滑块 + 2px 墨青描边（设计稿 slider thumb）
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(c.0, c.1, r);
            if let Some(p) = pb.finish() {
                fill_solid(&mut pm, &p, (255, 255, 255, 255));
                stroke_solid(&mut pm, &p, (11, 79, 74, 255), 2.0);
            }
        }
        k if (CTL_KIND_CARD..CTL_KIND_CARD + 2).contains(&k) => {
            let checked = k == CTL_KIND_CARD + 1;
            if let Some(p) = round_rect_path(1.0, 1.0, fw - 2.0, fh - 2.0, 11.0, 11.0, 11.0, 11.0) {
                fill_solid(&mut pm, &p, (255, 255, 255, 255));
            }
            let (bw, color) = if checked {
                (2.0, (11, 79, 74, 255))
            } else {
                (1.0, (230, 233, 238, 255))
            };
            if let Some(p) = round_rect_path(1.5, 1.5, fw - 3.0, fh - 3.0, 10.0, 10.0, 10.0, 10.0) {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(color.0, color.1, color.2, 255);
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: bw,
                    ..Default::default()
                };
                pm.stroke_path(&p, &paint, &stroke, tiny_skia::Transform::identity(), None);
            }
        }
        CTL_KIND_CHECK => {
            let (cx, cy, r) = (fw / 2.0, fh / 2.0, fw / 2.0 - 1.0);
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(cx, cy, r);
            if let Some(p) = pb.finish() {
                fill_solid(&mut pm, &p, (11, 79, 74, 255));
            }
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(cx - r * 0.45, cy);
            pb.line_to(cx - r * 0.1, cy + r * 0.35);
            pb.line_to(cx + r * 0.5, cy - r * 0.4);
            if let Some(p) = pb.finish() {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(255, 255, 255, 255);
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: (r * 0.28).max(1.2),
                    ..Default::default()
                };
                pm.stroke_path(&p, &paint, &stroke, tiny_skia::Transform::identity(), None);
            }
        }
        CTL_KIND_INFO => {
            let (cx, cy, r) = (fw / 2.0, fh / 2.0, fw / 2.0 - 1.0);
            let ink = (154, 163, 175, 255);
            // 细圆环
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(cx, cy, r);
            if let Some(p) = pb.finish() {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(ink.0, ink.1, ink.2, 255);
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: 1.2,
                    ..Default::default()
                };
                pm.stroke_path(&p, &paint, &stroke, tiny_skia::Transform::identity(), None);
            }
            // i 的点（实心圆）
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(cx, cy - r * 0.44, 1.0);
            if let Some(p) = pb.finish() {
                fill_solid(&mut pm, &p, ink);
            }
            // i 的竖条（圆角小条，比描边更干净）
            let bar_w = 1.8;
            let bar_top = cy - r * 0.10;
            let bar_h = r * 0.72;
            if let Some(p) = round_rect_path(
                cx - bar_w / 2.0,
                bar_top,
                bar_w,
                bar_h,
                bar_w / 2.0,
                bar_w / 2.0,
                bar_w / 2.0,
                bar_w / 2.0,
            ) {
                fill_solid(&mut pm, &p, ink);
            }
        }
        CTL_KIND_TOOLTIP => {
            if let Some(p) = round_rect_path(0.5, 0.5, fw - 1.0, fh - 1.0, 8.0, 8.0, 8.0, 8.0) {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(219, 223, 229, 255);
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: 1.0,
                    ..Default::default()
                };
                pm.stroke_path(&p, &paint, &stroke, tiny_skia::Transform::identity(), None);
            }
        }
        k if (CTL_KIND_MODE..CTL_KIND_MODE + 2).contains(&k) => {
            let checked = k == CTL_KIND_MODE + 1;
            if let Some(p) = round_rect_path(1.0, 1.0, fw - 2.0, fh - 2.0, 9.0, 9.0, 9.0, 9.0) {
                fill_solid(&mut pm, &p, (255, 255, 255, 255));
            }
            let (bw, color) = if checked {
                (2.0, (11, 79, 74, 255))
            } else {
                (1.0, (230, 233, 238, 255))
            };
            if let Some(p) = round_rect_path(1.5, 1.5, fw - 3.0, fh - 3.0, 8.0, 8.0, 8.0, 8.0) {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(color.0, color.1, color.2, 255);
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: bw,
                    ..Default::default()
                };
                pm.stroke_path(&p, &paint, &stroke, tiny_skia::Transform::identity(), None);
            }
        }
        k if (CTL_KIND_MODE_SKETCH..CTL_KIND_MODE_SKETCH + 3).contains(&k) => {
            let idx = (k - CTL_KIND_MODE_SKETCH) as usize;
            if let Some(p) = round_rect_path(0.0, 0.0, fw, fh, 6.0, 6.0, 6.0, 6.0) {
                fill_solid(&mut pm, &p, (237, 242, 247, 255));
            }
            match idx {
                // 胶囊模式：悬浮药丸 + 展开面板
                0 => {
                    if let Some(p) = round_rect_path(44.0, 10.0, 52.0, 16.0, 8.0, 8.0, 8.0, 8.0) {
                        fill_solid(&mut pm, &p, (31, 41, 55, 255));
                    }
                    if let Some(p) = round_rect_path(32.0, 32.0, 76.0, 24.0, 4.0, 4.0, 4.0, 4.0) {
                        fill_solid(&mut pm, &p, (255, 255, 255, 255));
                        let mut paint = tiny_skia::Paint::default();
                        paint.set_color_rgba8(213, 222, 232, 255);
                        paint.anti_alias = true;
                        let stroke = tiny_skia::Stroke {
                            width: 1.0,
                            ..Default::default()
                        };
                        pm.stroke_path(&p, &paint, &stroke, tiny_skia::Transform::identity(), None);
                    }
                    if let Some(p) = round_rect_path(40.0, 38.0, 26.0, 3.0, 1.5, 1.5, 1.5, 1.5) {
                        fill_solid(&mut pm, &p, (203, 213, 225, 255));
                    }
                    if let Some(p) = round_rect_path(40.0, 45.0, 40.0, 3.0, 1.5, 1.5, 1.5, 1.5) {
                        fill_solid(&mut pm, &p, (226, 232, 240, 255));
                    }
                }
                // 三环模式：任务栏 + 三个彩色圆环
                1 => {
                    if let Some(p) = round_rect_path(10.0, 40.0, 120.0, 14.0, 5.0, 5.0, 5.0, 5.0) {
                        fill_solid(&mut pm, &p, (31, 41, 55, 255));
                    }
                    let rings = [
                        (52.0, (34, 211, 238, 255)),
                        (70.0, (52, 211, 153, 255)),
                        (88.0, (251, 191, 36, 255)),
                    ];
                    for (cx, color) in rings {
                        let mut pb = tiny_skia::PathBuilder::new();
                        pb.push_circle(cx, 47.0, 4.2);
                        if let Some(p) = pb.finish() {
                            let mut paint = tiny_skia::Paint::default();
                            paint.set_color_rgba8(color.0, color.1, color.2, 255);
                            paint.anti_alias = true;
                            let stroke = tiny_skia::Stroke {
                                width: 2.0,
                                ..Default::default()
                            };
                            pm.stroke_path(
                                &p,
                                &paint,
                                &stroke,
                                tiny_skia::Transform::identity(),
                                None,
                            );
                        }
                    }
                }
                // 机箱小屏模式：竖屏 + 内部数据条
                _ => {
                    if let Some(p) = round_rect_path(56.0, 4.0, 28.0, 56.0, 3.0, 3.0, 3.0, 3.0) {
                        fill_solid(&mut pm, &p, (31, 41, 55, 255));
                    }
                    for (i, w) in [16.0f32, 12.0, 18.0].iter().enumerate() {
                        if let Some(p) = round_rect_path(
                            62.0,
                            16.0 + i as f32 * 9.0,
                            *w,
                            3.0,
                            1.5,
                            1.5,
                            1.5,
                            1.5,
                        ) {
                            fill_solid(&mut pm, &p, (100, 116, 139, 255));
                        }
                    }
                    if let Some(p) = round_rect_path(62.0, 8.0, 9.0, 2.0, 1.0, 1.0, 1.0, 1.0) {
                        fill_solid(&mut pm, &p, (148, 163, 184, 255));
                    }
                }
            }
        }
        k if (CTL_KIND_DEVICE_ICON..CTL_KIND_DEVICE_ICON + 6).contains(&k) => {
            draw_device_icon(&mut pm, (k - CTL_KIND_DEVICE_ICON) as usize);
        }
        CTL_KIND_FNOS_LOGO => {
            // 飞牛标识：品牌蓝圆底 + 白色矢量标（路径取自官方 fnos-logo.svg）
            let (cx, cy) = (fw / 2.0, fh / 2.0);
            let r = fw.min(fh) / 2.0;
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(cx, cy, r);
            if let Some(p) = pb.finish() {
                fill_solid(&mut pm, &p, (0, 102, 255, 255));
            }
            let mark_w = fw.min(fh) * 0.56;
            let scale = mark_w / 74.0;
            let mark_h = 57.8838 * scale;
            let dx = cx - mark_w / 2.0;
            let dy = cy - mark_h / 2.0;
            if let Some(p) = parse_svg_mark_path(FNOS_LOGO_PATH, scale, dx, dy) {
                fill_solid(&mut pm, &p, (255, 255, 255, 255));
            }
        }
        _ => {
            let up = kind == CTL_KIND_CHEVRON + 1;
            let (cx, cy) = (fw / 2.0, fh / 2.0);
            let dy = if up { -2.0 } else { 2.0 };
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(cx - 5.0, cy - dy);
            pb.line_to(cx, cy + dy);
            pb.line_to(cx + 5.0, cy - dy);
            if let Some(p) = pb.finish() {
                let mut paint = tiny_skia::Paint::default();
                paint.set_color_rgba8(122, 130, 142, 255);
                paint.anti_alias = true;
                let stroke = tiny_skia::Stroke {
                    width: 1.6,
                    ..Default::default()
                };
                pm.stroke_path(&p, &paint, &stroke, tiny_skia::Transform::identity(), None);
            }
        }
    }
    Some(pm)
}

/// 控件位图缓存：(宽, 高, 类型) → DIB。进程内只画一次。
fn ctl_bitmap(w: i32, h: i32, kind: u8) -> HBITMAP {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<HashMap<(i32, i32, u8), isize>>> = OnceLock::new();
    let mut g = MAP
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    if let Some(&v) = g.get(&(w, h, kind)) {
        return HBITMAP(v as *mut c_void);
    }
    let hbm = match render_ctl_pixmap(w, h, kind) {
        Some(pm) => hbitmap_from_rgba(pm.width() as i32, pm.height() as i32, pm.data()),
        None => HBITMAP(null_mut()),
    };
    g.insert((w, h, kind), hbm.0 as isize);
    hbm
}

/// 把缓存的控件位图贴到目标 DC（抗锯齿边缘已在位图里算好）。
unsafe fn blit_ctl_bitmap(hdc: HDC, hbm: HBITMAP, x: i32, y: i32, w: i32, h: i32) {
    if hbm.is_invalid() {
        return;
    }
    let mem = CreateCompatibleDC(hdc);
    if mem.is_invalid() {
        return;
    }
    let old = SelectObject(mem, HGDIOBJ(hbm.0));
    let _ = BitBlt(hdc, x, y, w, h, mem, 0, 0, SRCCOPY);
    let _ = SelectObject(mem, old);
    let _ = DeleteDC(mem);
}

/// 保留 alpha 的位图（滑块用）：RGBA（预乘）→ 32bpp DIB。
fn hbitmap_from_pixmap_alpha(pm: &tiny_skia::Pixmap) -> HBITMAP {
    unsafe {
        let (w, h) = (pm.width() as i32, pm.height() as i32);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = null_mut();
        let hbm = CreateDIBSection(
            HDC::default(),
            &bi,
            DIB_RGB_COLORS,
            &mut bits,
            HANDLE(null_mut()),
            0,
        )
        .unwrap_or_default();
        if bits.is_null() {
            return hbm;
        }
        let src = pm.data();
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        for i in (0..dst.len()).step_by(4) {
            dst[i] = src[i + 2];
            dst[i + 1] = src[i + 1];
            dst[i + 2] = src[i];
            dst[i + 3] = src[i + 3];
        }
        hbm
    }
}

/// 带 alpha 的控件位图缓存（只给滑块用）。
fn ctl_bitmap_alpha(w: i32, h: i32, kind: u8) -> HBITMAP {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<HashMap<(i32, i32, u8), isize>>> = OnceLock::new();
    let mut g = MAP
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    if let Some(&v) = g.get(&(w, h, kind)) {
        return HBITMAP(v as *mut c_void);
    }
    let hbm = match render_ctl_pixmap(w, h, kind) {
        Some(pm) => hbitmap_from_pixmap_alpha(&pm),
        None => HBITMAP(null_mut()),
    };
    g.insert((w, h, kind), hbm.0 as isize);
    hbm
}

/// 关于页图标颜色：与主色一致的墨青，比原先的灰蓝线和链接文字更协调。
const ABOUT_ICON_RGB: (u8, u8, u8, u8) = (0x0B, 0x4F, 0x4A, 0xFF);

/// 关于页 24×24 小按钮的线性图标：渲染一次后缓存 HBITMAP（设置页配色固定）。
unsafe fn about_icon(
    key: &'static str,
    make: impl FnOnce() -> Option<tiny_skia::Pixmap>,
) -> HBITMAP {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static MAP: OnceLock<Mutex<HashMap<&'static str, isize>>> = OnceLock::new();
    let mut g = MAP
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap();
    if let Some(v) = g.get(key) {
        return HBITMAP(*v as *mut c_void);
    }
    let hbm = make()
        .map(|pm| hbitmap_from_pixmap_alpha(&pm))
        .unwrap_or_default();
    g.insert(key, hbm.0 as isize);
    hbm
}

/// 带 alpha 的贴图（AlphaBlend，滑块阴影/圆角能透出轨道）。
unsafe fn blit_ctl_bitmap_alpha(hdc: HDC, hbm: HBITMAP, x: i32, y: i32, w: i32, h: i32) {
    if hbm.is_invalid() {
        return;
    }
    let mem = CreateCompatibleDC(hdc);
    if mem.is_invalid() {
        return;
    }
    let old = SelectObject(mem, HGDIOBJ(hbm.0));
    let bf = BLENDFUNCTION {
        BlendOp: 0, // AC_SRC_OVER
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: 1, // AC_SRC_ALPHA
    };
    let _ = AlphaBlend(hdc, x, y, w, h, mem, 0, 0, w, h, bf);
    let _ = SelectObject(mem, old);
    let _ = DeleteDC(mem);
}

/// 显示模式卡片：上图下名；选中时蓝框（主色） + 名称右侧圆形对勾。
const MODE_CARD_W: i32 = 168;
const MODE_CARD_H: i32 = 96;
const MODE_CARD_TOTAL_H: i32 = 122;

unsafe fn draw_mode_card(
    hdc: HDC,
    rc: RECT,
    label: &str,
    checked: bool,
    mode_idx: usize,
    font: HFONT,
) {
    let kind = if checked {
        CTL_KIND_MODE + 1
    } else {
        CTL_KIND_MODE
    };
    blit_ctl_bitmap(
        hdc,
        ctl_bitmap(MODE_CARD_W, MODE_CARD_H, kind),
        rc.left,
        rc.top,
        MODE_CARD_W,
        MODE_CARD_H,
    );

    // 示意缩略图 140×64 居中
    let (sw, sh) = (140, 64);
    let sx = rc.left + (MODE_CARD_W - sw) / 2;
    let sy = rc.top + (MODE_CARD_H - sh) / 2;
    blit_ctl_bitmap(
        hdc,
        ctl_bitmap(sw, sh, CTL_KIND_MODE_SKETCH + mode_idx as u8),
        sx,
        sy,
        sw,
        sh,
    );

    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, if checked { set_text() } else { set_hint() });
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &text, &mut size);
    let tw = size.cx.max(0);
    let check_w = if checked { 22 } else { 0 };
    let center = (rc.left + rc.right) / 2;
    let name_left = center - (tw + check_w) / 2;
    let name_top = rc.top + MODE_CARD_H + 4;
    let mut trc = RECT {
        left: name_left,
        top: name_top,
        right: name_left + tw,
        bottom: name_top + 20,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);
    if checked {
        let d = 16;
        blit_ctl_bitmap_alpha(
            hdc,
            ctl_bitmap_alpha(d, d, CTL_KIND_CHECK),
            name_left + tw + 6,
            name_top + (20 - d) / 2,
            d,
            d,
        );
    }
}

/// 小屏主题卡片：上图下名；选中时蓝框 + 名称右侧圆形对勾。
const SCREEN_THEME_CARD_H: i32 = 176;
const SCREEN_THEME_CARD_TOTAL_H: i32 = 202;
/// 卡片行距（两行卡片顶边之差）
const SCREEN_THEME_CARD_SPACING: i32 = 216;
/// 滚动容器的可视高度
const THEME_VIEW_H: i32 = 486;
/// 主题页滚动范围：4 行 × 216 + 单卡总高 202 − 可视高 486
const THEME_SCROLL_MAX: i32 =
    4 * SCREEN_THEME_CARD_SPACING + SCREEN_THEME_CARD_TOTAL_H - THEME_VIEW_H;
/// 主题页自绘滚动条：5px 圆角滑块、上下留 2px、最短 36px（对齐设计稿，只画滑块不画轨道）。
const SB_THUMB_W: i32 = 5;
const SB_PAD: i32 = 2;
const SB_MIN_THUMB_H: i32 = 36;
/// 两个滚动条共用的状态：[0] 胶囊主题页，[1] 小屏主题页（只在 UI 线程读写）。
static SB_POS: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static SB_MAX: [AtomicI32; 2] = [AtomicI32::new(0), AtomicI32::new(0)];
static SB_DRAG: AtomicUsize = AtomicUsize::new(usize::MAX);
static SB_DRAG_OFF: AtomicI32 = AtomicI32::new(0);
static SB_HOT: AtomicIsize = AtomicIsize::new(0);

/// 主题页滚动容器的原窗口过程（子类化后用于把消息转回设置窗）
static mut THEME_VIEW_PROC: isize = 0;

/// 容器子类化：卡片是容器子窗口，`WM_DRAWITEM` / `WM_COMMAND` / 滚轮会先发给容器，
/// 这里原样转给设置窗，保持原有的自绘与点击逻辑不变。
unsafe extern "system" fn theme_view_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(msg, WM_DRAWITEM | WM_COMMAND | WM_MOUSEWHEEL) {
        let parent = GetParent(hwnd).unwrap_or_default();
        return SendMessageW(parent, msg, wparam, lparam);
    }
    // STATIC 控件默认不擦背景：滚动移动卡片后旧位置会留下残影（红框里那种重影）。
    // 用内容区底色重刷整块容器，子卡片区域由 WS_CLIPCHILDREN 自动跳过。
    if msg == WM_ERASEBKGND {
        let hdc = HDC(wparam.0 as *mut c_void);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
        return LRESULT(1);
    }
    let proc: WNDPROC = std::mem::transmute(THEME_VIEW_PROC);
    CallWindowProcW(proc, hwnd, msg, wparam, lparam)
}

/// 自绘滚动条的槽位（0 = 胶囊主题页，1 = 小屏主题页）。
unsafe fn scrollbar_slot(hwnd: HWND) -> Option<usize> {
    match GetDlgCtrlID(hwnd) as usize {
        IDC_CAPTHEME_SCROLL => Some(0),
        IDC_THEME_SCROLL => Some(1),
        _ => None,
    }
}

/// 滑块在控件内的纵向范围：(top, height)，按内容比例缩放。
fn scrollbar_thumb(h: i32, max: i32, pos: i32) -> (i32, i32) {
    let usable = (h - SB_PAD * 2).max(1);
    if max <= 0 {
        return (SB_PAD, usable);
    }
    let ratio = THEME_VIEW_H as f32 / (THEME_VIEW_H + max) as f32;
    let th = ((usable as f32 * ratio) as i32).clamp(SB_MIN_THUMB_H.min(usable), usable);
    let travel = (usable - th).max(1);
    let t = pos.clamp(0, max) as f32 / max as f32;
    (SB_PAD + (travel as f32 * t) as i32, th)
}

/// 把拖动后的偏移转给父窗口（由父窗口统一移动卡片、重绘容器）。
unsafe fn scrollbar_notify(hwnd: HWND, next: i32) {
    let msg = if GetDlgCtrlID(hwnd) as usize == IDC_CAPTHEME_SCROLL {
        WM_SETTINGS_CAPTHEME_SCROLL
    } else {
        WM_SETTINGS_THEME_SCROLL
    };
    if let Ok(parent) = GetParent(hwnd) {
        let _ = SendMessageW(parent, msg, WPARAM(next as usize), LPARAM(0));
    }
}

/// 主题页自绘滚动条：细圆角滑块，悬停加深、可拖动，点击空白处翻一屏。
/// 原生 SCROLLBAR 的箭头与灰槽在浅色卡片上太突兀，这里按设计稿改为 5px 滑块。
unsafe extern "system" fn theme_scrollbar_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(slot) = scrollbar_slot(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    let id = GetDlgCtrlID(hwnd) as usize;
    match msg {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
            let max = SB_MAX[slot].load(Ordering::Relaxed);
            if max > 0 {
                let pos = SB_POS[slot].load(Ordering::Relaxed);
                let (top, th) = scrollbar_thumb(rc.bottom, max, pos);
                let x = (rc.right - SB_THUMB_W) / 2;
                let hot = SB_HOT.load(Ordering::Relaxed) == hwnd.0 as isize;
                let dragging = SB_DRAG.load(Ordering::Relaxed) == id;
                let (key, color) = if dragging {
                    ("set_sb_thumb_drag", settings_rgb(0xB4, 0xBD, 0xC8))
                } else if hot {
                    ("set_sb_thumb_hot", settings_rgb(0xC8, 0xD0, 0xD9))
                } else {
                    ("set_sb_thumb", settings_rgb(0xDC, 0xE1, 0xE7))
                };
                let old_brush = SelectObject(hdc, HGDIOBJ(cached_brush(key, color).0));
                let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
                let _ = RoundRect(
                    hdc,
                    x,
                    top,
                    x + SB_THUMB_W,
                    top + th,
                    SB_THUMB_W,
                    SB_THUMB_W,
                );
                let _ = SelectObject(hdc, old_brush);
                let _ = SelectObject(hdc, old_pen);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let y = (lparam.0 >> 16) as i16 as i32;
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let max = SB_MAX[slot].load(Ordering::Relaxed);
            if max > 0 {
                let pos = SB_POS[slot].load(Ordering::Relaxed);
                let (top, th) = scrollbar_thumb(rc.bottom, max, pos);
                if y >= top && y < top + th {
                    SB_DRAG.store(id, Ordering::Relaxed);
                    SB_DRAG_OFF.store(y - top, Ordering::Relaxed);
                    let _ = SetCapture(hwnd);
                    let _ = InvalidateRect(hwnd, None, FALSE);
                } else {
                    let next = if y < top {
                        pos - THEME_VIEW_H
                    } else {
                        pos + THEME_VIEW_H
                    };
                    scrollbar_notify(hwnd, next);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let dragging = SB_DRAG.load(Ordering::Relaxed) == id;
            if dragging {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let max = SB_MAX[slot].load(Ordering::Relaxed);
                if max > 0 {
                    let y = (lparam.0 >> 16) as i16 as i32;
                    let usable = (rc.bottom - SB_PAD * 2).max(1);
                    let (_, th) = scrollbar_thumb(rc.bottom, max, 0);
                    let travel = (usable - th).max(1);
                    let top =
                        (y - SB_DRAG_OFF.load(Ordering::Relaxed)).clamp(SB_PAD, SB_PAD + travel);
                    let pos = ((top - SB_PAD) as f32 / travel as f32 * max as f32).round() as i32;
                    scrollbar_notify(hwnd, pos);
                }
            } else {
                let me = hwnd.0 as isize;
                if SB_HOT.swap(me, Ordering::Relaxed) != me {
                    let _ = InvalidateRect(hwnd, None, FALSE);
                }
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if SB_DRAG.load(Ordering::Relaxed) == id {
                SB_DRAG.store(usize::MAX, Ordering::Relaxed);
                let _ = ReleaseCapture();
                let _ = InvalidateRect(hwnd, None, FALSE);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let me = hwnd.0 as isize;
            if SB_HOT
                .compare_exchange(me, 0, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                let _ = InvalidateRect(hwnd, None, FALSE);
            }
            LRESULT(0)
        }
        // 鼠标停在滚动条上滚轮：仍交给父窗口按当前页滚动
        WM_MOUSEWHEEL => {
            if let Ok(parent) = GetParent(hwnd) {
                let _ = SendMessageW(parent, msg, wparam, lparam);
            }
            LRESULT(0)
        }
        _ => {
            let old = old_wndprocs()
                .lock()
                .ok()
                .and_then(|m| m.get(&(hwnd.0 as isize)).copied())
                .unwrap_or(0);
            let prev: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
            CallWindowProcW(prev, hwnd, msg, wparam, lparam)
        }
    }
}

/// 给主题页滚动条挂自绘过程，并记录滚动范围（每个控件只挂一次）。
fn subclass_scrollbar(ctl: HWND, slot: usize, max: i32) {
    unsafe {
        if ctl.is_invalid() {
            return;
        }
        SB_MAX[slot].store(max, Ordering::Relaxed);
        SB_POS[slot].store(0, Ordering::Relaxed);
        let key = ctl.0 as isize;
        let mut map = match old_wndprocs().lock() {
            Ok(m) => m,
            Err(_) => return,
        };
        if map.contains_key(&key) {
            return;
        }
        let old = SetWindowLongPtrW(
            ctl,
            GWLP_WNDPROC,
            theme_scrollbar_proc as *const () as usize as isize,
        );
        map.insert(key, old);
    }
}

unsafe fn draw_screen_theme_card(
    hdc: HDC,
    rc: RECT,
    title: &str,
    checked: bool,
    theme_idx: usize,
    font: HFONT,
) {
    let card_w = rc.right - rc.left;
    let kind = if checked {
        CTL_KIND_CARD + 1
    } else {
        CTL_KIND_CARD
    };
    blit_ctl_bitmap(
        hdc,
        ctl_bitmap(card_w, SCREEN_THEME_CARD_H, kind),
        rc.left,
        rc.top,
        card_w,
        SCREEN_THEME_CARD_H,
    );

    // 预览缩略图 96×144，居中
    if let Some(&hbm) = screen_preview_bitmaps().get(theme_idx) {
        if hbm != 0 {
            let mem = CreateCompatibleDC(hdc);
            if !mem.is_invalid() {
                let old = SelectObject(mem, HGDIOBJ(hbm as *mut c_void));
                let _ = SetStretchBltMode(hdc, HALFTONE);
                let (dw, dh) = (96, 144);
                let dx = rc.left + (card_w - dw) / 2;
                let dy = rc.top + (SCREEN_THEME_CARD_H - dh) / 2;
                let _ = StretchBlt(hdc, dx, dy, dw, dh, mem, 0, 0, 192, 288, SRCCOPY);
                let _ = SelectObject(mem, old);
                let _ = DeleteDC(mem);
            }
        }
    }

    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, if checked { set_text() } else { set_hint() });
    let mut text: Vec<u16> = title.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &text, &mut size);
    let tw = size.cx.max(0);
    let check_w = if checked { 22 } else { 0 };
    let center = (rc.left + rc.right) / 2;
    let name_left = center - (tw + check_w) / 2;
    let name_top = rc.top + SCREEN_THEME_CARD_H + 6;
    let mut trc = RECT {
        left: name_left,
        top: name_top,
        right: name_left + tw,
        bottom: name_top + 20,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);
    if checked {
        let d = 16;
        blit_ctl_bitmap_alpha(
            hdc,
            ctl_bitmap_alpha(d, d, CTL_KIND_CHECK),
            name_left + tw + 6,
            name_top + (20 - d) / 2,
            d,
            d,
        );
    }
}

/// 胶囊主题卡片：画法与 `draw_screen_theme_card` 一致，预览换成本地绘制的位图。
unsafe fn draw_capsule_theme_card(
    hdc: HDC,
    rc: RECT,
    title: &str,
    checked: bool,
    theme_id: &str,
    font: HFONT,
) {
    let card_w = rc.right - rc.left;
    let kind = if checked {
        CTL_KIND_CARD + 1
    } else {
        CTL_KIND_CARD
    };
    blit_ctl_bitmap(
        hdc,
        ctl_bitmap(card_w, SCREEN_THEME_CARD_H, kind),
        rc.left,
        rc.top,
        card_w,
        SCREEN_THEME_CARD_H,
    );

    let hbm = capsule_theme_preview_bitmap(theme_id);
    if hbm != 0 {
        let mem = CreateCompatibleDC(hdc);
        if !mem.is_invalid() {
            let old = SelectObject(mem, HGDIOBJ(hbm as *mut c_void));
            let _ = SetStretchBltMode(hdc, HALFTONE);
            let (dw, dh) = (96, 144);
            let dx = rc.left + (card_w - dw) / 2;
            let dy = rc.top + (SCREEN_THEME_CARD_H - dh) / 2;
            let _ = StretchBlt(
                hdc,
                dx,
                dy,
                dw,
                dh,
                mem,
                0,
                0,
                crate::ui::theme_preview::PREVIEW_W as i32,
                crate::ui::theme_preview::PREVIEW_H as i32,
                SRCCOPY,
            );
            let _ = SelectObject(mem, old);
            let _ = DeleteDC(mem);
        }
    }

    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, if checked { set_text() } else { set_hint() });
    let mut text: Vec<u16> = title.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &text, &mut size);
    let tw = size.cx.max(0);
    let check_w = if checked { 22 } else { 0 };
    let center = (rc.left + rc.right) / 2;
    let name_left = center - (tw + check_w) / 2;
    let name_top = rc.top + SCREEN_THEME_CARD_H + 6;
    let mut trc = RECT {
        left: name_left,
        top: name_top,
        right: name_left + tw,
        bottom: name_top + 20,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);
    if checked {
        let d = 16;
        blit_ctl_bitmap_alpha(
            hdc,
            ctl_bitmap_alpha(d, d, CTL_KIND_CHECK),
            name_left + tw + 6,
            name_top + (20 - d) / 2,
            d,
            d,
        );
    }
}

/// 透明度滑条：灰轨道 + 蓝色已选段 + 圆形滑块（无极）。
unsafe fn draw_opacity_slider(hdc: HDC, rc: RECT, value: u32) {
    draw_level_slider(hdc, rc, value, OPACITY_MIN_PER_MILLE, OPACITY_MAX_PER_MILLE);
}

/// 无极滑条：灰轨道 + 已选段 + 圆形滑块，`min..max` 决定两端。
unsafe fn draw_level_slider(hdc: HDC, rc: RECT, value: u32, min: u32, max: u32) {
    let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
    let pad = 10;
    let l = rc.left + pad;
    let r = rc.right - pad;
    if r <= l || max <= min {
        return;
    }
    let cy = (rc.top + rc.bottom) / 2;
    let ratio = (value.clamp(min, max) - min) as f32 / (max - min) as f32;
    let cx = l + (ratio * (r - l) as f32).round() as i32;

    let th = 5;
    let old_brush = SelectObject(
        hdc,
        HGDIOBJ(cached_brush("set_sl_track", settings_rgb(0xE3, 0xE7, 0xEC)).0),
    );
    let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
    let _ = RoundRect(hdc, l, cy - th / 2, r, cy + th / 2, th, th);
    if cx > l {
        let _ = SelectObject(hdc, HGDIOBJ(cached_brush("set_sl_fill", set_teal()).0));
        let _ = RoundRect(hdc, l, cy - th / 2, cx.max(l + 1), cy + th / 2, th, th);
    }
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);

    let d = 14;
    blit_ctl_bitmap_alpha(
        hdc,
        ctl_bitmap_alpha(d, d, CTL_KIND_KNOB),
        cx - d / 2,
        cy - d / 2,
        d,
        d,
    );
}

/// 滑条子类化：把鼠标位置换算成区间值并通知父窗口。
unsafe extern "system" fn opacity_slider_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(r) = level_slider_common(
        hwnd,
        msg,
        wparam,
        lparam,
        OPACITY_MIN_PER_MILLE,
        OPACITY_MAX_PER_MILLE,
        IDC_OPACITY_VALUE,
        10,
        WM_SETTINGS_OPACITY,
        WM_SETTINGS_OPACITY_DONE,
        opacity_prop(),
    ) {
        return r;
    }
    let old = old_wndprocs()
        .lock()
        .ok()
        .and_then(|m| m.get(&(hwnd.0 as isize)).copied())
        .unwrap_or(0);
    let prev: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
    CallWindowProcW(prev, hwnd, msg, wparam, lparam)
}

/// 小屏亮度滑条子类化（10% ~ 100%）。
unsafe extern "system" fn brightness_slider_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(r) = level_slider_common(
        hwnd,
        msg,
        wparam,
        lparam,
        BRIGHT_MIN,
        BRIGHT_MAX,
        IDC_BRIGHT_VALUE,
        1,
        WM_SETTINGS_BRIGHTNESS,
        WM_SETTINGS_BRIGHTNESS_DONE,
        brightness_prop(),
    ) {
        return r;
    }
    let old = old_wndprocs()
        .lock()
        .ok()
        .and_then(|m| m.get(&(hwnd.0 as isize)).copied())
        .unwrap_or(0);
    let prev: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
    CallWindowProcW(prev, hwnd, msg, wparam, lparam)
}

/// 滑条通用拖动逻辑：换算数值、写属性、更新百分比文字并通知父窗口。
#[allow(clippy::too_many_arguments)]
unsafe fn level_slider_common(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    min: u32,
    max: u32,
    label_id: usize,
    label_div: u32,
    notify: u32,
    done: u32,
    prop: PCWSTR,
) -> Option<LRESULT> {
    match msg {
        WM_LBUTTONDOWN | WM_MOUSEMOVE => {
            let down = (wparam.0 & 1) != 0 || msg == WM_LBUTTONDOWN;
            if down {
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let x = (lparam.0 as i16) as i32; // LOWORD
                let pad = 10;
                let (l, r) = (pad, (rc.right - pad).max(pad + 1));
                let t = ((x - l) as f32 / (r - l) as f32).clamp(0.0, 1.0);
                let v = min + (t * (max - min) as f32).round() as u32;
                let _ = SetPropW(hwnd, prop, HANDLE(v as *mut c_void));
                let _ = InvalidateRect(hwnd, None, TRUE);
                // 同步父窗口里的百分比文字 + 即时预览
                if let Ok(parent) = GetParent(hwnd) {
                    if let Ok(lbl) = GetDlgItem(parent, label_id as i32) {
                        let text: Vec<u16> = format!("{}%", v / label_div)
                            .encode_utf16()
                            .chain(Some(0))
                            .collect();
                        let _ = SetWindowTextW(lbl, PCWSTR(text.as_ptr()));
                    }
                    let _ = SendMessageW(parent, notify, WPARAM(v as usize), LPARAM(0));
                }
                if msg == WM_LBUTTONDOWN {
                    let _ = SetCapture(hwnd);
                }
                return Some(LRESULT(0));
            }
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            // 松手才落盘：拖动期间只做即时预览，避免每帧写配置文件
            if let Ok(parent) = GetParent(hwnd) {
                let _ = SendMessageW(parent, done, WPARAM(0), LPARAM(0));
            }
            return Some(LRESULT(0));
        }
        _ => {}
    }
    None
}

/// 分段控件某一颗的左右圆角：每组首尾各圆外角，中间保持直角，拼成一条完整轨道。
fn segment_corners(id: usize) -> (bool, bool) {
    match segment_group(id) {
        Some((base, n)) => (id == base, id == base + n - 1),
        None => (true, true),
    }
}

/// 胶囊页卡片格：浅底小卡 + 左侧图标与名称 + 右侧 30×18 小开关。
unsafe fn draw_card_tile(hdc: HDC, rc: RECT, label: &str, on: bool, font: HFONT) {
    let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
    let bg = cached_brush("set_tile_bg", settings_rgb(0xFC, 0xFD, 0xFD));
    let pen = cached_pen("set_tile_line", settings_rgb(0xE9, 0xEC, 0xF0));
    let old_brush = SelectObject(hdc, HGDIOBJ(bg.0));
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(
        hdc,
        rc.left + 1,
        rc.top + 1,
        rc.right - 1,
        rc.bottom - 1,
        16,
        16,
    );
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);

    // 左侧 14px 线性图标（CPU / 内存 / 显卡 / 网络 / 硬盘读写 / 存储状态）
    let icon = 14;
    let idx = CARD_LABELS.iter().position(|l| *l == label).unwrap_or(0);
    blit_ctl_bitmap_alpha(
        hdc,
        ctl_bitmap_alpha(icon, icon, CTL_KIND_DEVICE_ICON + idx as u8),
        rc.left + 10,
        rc.top + (rc.bottom - rc.top - icon) / 2,
        icon,
        icon,
    );

    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, settings_rgb(0x3D, 0x47, 0x53));
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left + 10 + icon + 7,
        top: rc.top,
        right: rc.right - 42,
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);

    let (tw, th) = (30, 18);
    let left = rc.right - 9 - tw;
    let top = rc.top + (rc.bottom - rc.top - th) / 2;
    let kind = if on { 1 } else { CTL_KIND_SWITCH };
    blit_ctl_bitmap(hdc, ctl_bitmap(tw, th, kind), left, top, tw, th);
}

/// 小屏「显示项目」chip：选中浅主色底 + 主色文字 + 右侧对勾。
unsafe fn draw_chip(hdc: HDC, rc: RECT, label: &str, on: bool, font: HFONT) {
    let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
    let (bg, line) = if on {
        (set_accent_soft(), settings_rgb(0xD3, 0xE6, 0xE2))
    } else {
        (
            settings_rgb(0xF7, 0xF9, 0xFA),
            settings_rgb(0xE2, 0xE6, 0xEB),
        )
    };
    let brush = cached_brush(if on { "set_chip_on" } else { "set_chip_off" }, bg);
    let pen = cached_pen(
        if on {
            "set_chip_line_on"
        } else {
            "set_chip_line"
        },
        line,
    );
    let old_brush = SelectObject(hdc, HGDIOBJ(brush.0));
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(
        hdc,
        rc.left + 1,
        rc.top + 1,
        rc.right - 1,
        rc.bottom - 1,
        16,
        16,
    );
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);

    // 左侧 14px 设备图标（CPU / 内存 / 显卡 / 网络 / 硬盘）
    let icon = 14;
    let idx = SCREEN_ITEM_LABELS
        .iter()
        .position(|l| *l == label)
        .unwrap_or(0);
    blit_ctl_bitmap_alpha(
        hdc,
        ctl_bitmap_alpha(icon, icon, CTL_KIND_DEVICE_ICON + idx as u8),
        rc.left + 10,
        rc.top + (rc.bottom - rc.top - icon) / 2,
        icon,
        icon,
    );

    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, if on { set_teal() } else { set_text2() });
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left + 10 + icon + 6,
        top: rc.top,
        right: if on { rc.right - 30 } else { rc.right - 10 },
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);

    if on {
        let (cw, ch) = (14, 14);
        let left = rc.right - 8 - cw;
        let top = rc.top + (rc.bottom - rc.top - ch) / 2;
        blit_ctl_bitmap_alpha(
            hdc,
            ctl_bitmap_alpha(cw, ch, CTL_KIND_CHECK),
            left,
            top,
            cw,
            ch,
        );
    }
}

/// 开关行：左侧标签 + 右侧 iOS 风格开关（整行可点）。
unsafe fn draw_switch_row(hdc: HDC, rc: RECT, label: &str, on: bool, font: HFONT) {
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, set_text2());
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left + 2,
        top: rc.top,
        right: rc.right - 50,
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);

    let tw = 34;
    let th = 20;
    let left = rc.right - 2 - tw;
    let top = rc.top + (rc.bottom - rc.top - th) / 2;
    let kind = if on { 1 } else { CTL_KIND_SWITCH };
    blit_ctl_bitmap(hdc, ctl_bitmap(tw, th, kind), left, top, tw, th);
}

/// 自绘「选择框」：扁平白底 + 细边 + 右侧向下箭头（小屏刷新频率）。
unsafe fn draw_select(hdc: HDC, rc: RECT, label: &str, font: HFONT) {
    let bg = cached_brush("set_select_bg", settings_rgb(0xFF, 0xFF, 0xFF));
    let pen = cached_pen("set_select_line", settings_rgb(0xDD, 0xE2, 0xE8));
    let old_brush = SelectObject(hdc, HGDIOBJ(bg.0));
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 16, 16);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);

    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, set_text());
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left + 12,
        top: rc.top,
        right: rc.right - 28,
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);

    // 右侧向下箭头
    let chev_pen = cached_pen("set_select_chev", settings_rgb(0x8B, 0x94, 0x9F));
    let old_pen = SelectObject(hdc, HGDIOBJ(chev_pen.0));
    let cx = rc.right - 18;
    let cy = (rc.top + rc.bottom) / 2 - 1;
    let _ = MoveToEx(hdc, cx - 5, cy - 2, None);
    let _ = LineTo(hdc, cx, cy + 3);
    let _ = LineTo(hdc, cx + 5, cy - 2);
    let _ = SelectObject(hdc, old_pen);
}

/// 关于页标签前的 13px 小图标：0 ✓ / 1 ⓘ / 2 地球 / 3 对话气泡。
unsafe fn draw_about_label_icon(hdc: HDC, kind: usize, x: i32, y: i32) {
    let pen = cached_pen("set_about_icon", set_hint_light());
    let old_pen = SelectObject(hdc, HGDIOBJ(pen.0));
    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
    match kind {
        0 => {
            let _ = MoveToEx(hdc, x + 2, y + 7, None);
            let _ = LineTo(hdc, x + 5, y + 10);
            let _ = LineTo(hdc, x + 11, y + 3);
        }
        1 => {
            let _ = Ellipse(hdc, x + 1, y + 1, x + 12, y + 12);
            let _ = MoveToEx(hdc, x + 7, y + 5, None);
            let _ = LineTo(hdc, x + 7, y + 6);
            let _ = MoveToEx(hdc, x + 7, y + 7, None);
            let _ = LineTo(hdc, x + 7, y + 10);
        }
        2 => {
            let _ = Ellipse(hdc, x + 1, y + 1, x + 12, y + 12);
            let _ = MoveToEx(hdc, x + 1, y + 6, None);
            let _ = LineTo(hdc, x + 12, y + 6);
            let _ = Ellipse(hdc, x + 4, y + 1, x + 9, y + 12);
        }
        _ => {
            let _ = RoundRect(hdc, x + 1, y + 2, x + 12, y + 10, 6, 6);
            let _ = MoveToEx(hdc, x + 4, y + 10, None);
            let _ = LineTo(hdc, x + 3, y + 12);
            let _ = LineTo(hdc, x + 6, y + 10);
            let _ = MoveToEx(hdc, x + 4, y + 5, None);
            let _ = LineTo(hdc, x + 9, y + 5);
            let _ = MoveToEx(hdc, x + 4, y + 7, None);
            let _ = LineTo(hdc, x + 7, y + 7);
        }
    }
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
}

/// 关于页卡片小标题：13px 图标 + 11px 浅灰文字。
unsafe fn draw_about_label(hdc: HDC, rc: RECT, text: &str, kind: usize, font: HFONT) {
    let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
    let icon = 13;
    let cy = (rc.top + rc.bottom) / 2;
    draw_about_label_icon(hdc, kind, rc.left, cy - icon / 2);
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, set_hint_light());
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left + icon + 6,
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
}

/// 关于页版本药丸：白底 + 主色描边 + 主色小字。
unsafe fn draw_about_pill(hdc: HDC, rc: RECT, text: &str, font: HFONT) {
    let _ = FillRect(
        hdc,
        &rc,
        cached_brush("set_about_hero", settings_rgb(0xF1, 0xF8, 0xF6)),
    );
    let old_brush = SelectObject(hdc, HGDIOBJ(cached_brush("set_pill_bg", set_card_bg()).0));
    let old_pen = SelectObject(
        hdc,
        HGDIOBJ(cached_pen("set_pill_line", set_btn_primary_line()).0),
    );
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, 22, 22);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, set_teal());
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut trc = rc;
    let fmt = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
}

/// 关于页更新状态：圆点 + 状态文字 + 右侧「检查更新」。
unsafe fn draw_about_update(hdc: HDC, rc: RECT, text: &str, font: HFONT, small: HFONT) {
    let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
    let (dot_key, dot, ink) = if text.contains("已是最新") {
        ("set_dot_ok", set_ok(), set_text())
    } else if text.contains("失败") || text.contains("无法") {
        (
            "set_dot_bad",
            settings_rgb(0xD9, 0x4A, 0x4A),
            settings_rgb(0xC0, 0x39, 0x39),
        )
    } else if text.contains("正在") {
        ("set_dot_warn", settings_rgb(0xD9, 0x9A, 0x2B), set_text())
    } else {
        ("set_dot_teal", set_teal(), set_teal())
    };
    let cy = (rc.top + rc.bottom) / 2;
    let cx = rc.left + 8;
    // 已是最新：绿点外加一圈浅绿柔光
    if text.contains("已是最新") {
        let old_brush = SelectObject(hdc, HGDIOBJ(cached_brush("set_ok_soft", set_ok_soft()).0));
        let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
        let _ = Ellipse(hdc, cx - 7, cy - 7, cx + 7, cy + 7);
        let _ = SelectObject(hdc, old_brush);
        let _ = SelectObject(hdc, old_pen);
    }
    let old_brush = SelectObject(hdc, HGDIOBJ(cached_brush(dot_key, dot).0));
    let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
    let _ = Ellipse(hdc, cx - 3, cy - 3, cx + 4, cy + 4);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, ink);
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    // 右侧操作文字由更新状态决定；没有操作时不占位，左侧状态文字可用满整行
    let action_label = crate::update::action_text();
    let action_w = if action_label.is_empty() { 0 } else { 60 };
    let mut trc = RECT {
        left: rc.left + 20,
        top: rc.top,
        right: rc.right - action_w,
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(
        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0,
    );
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
    if action_label.is_empty() {
        return;
    }
    if !small.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(small.0));
    }
    let _ = SetTextColor(hdc, set_teal());
    let mut action: Vec<u16> = action_label.encode_utf16().collect();
    let mut arc = RECT {
        left: rc.right - 58,
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
    };
    let afmt = DRAW_TEXT_FORMAT(DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut action, &mut arc, afmt);
}

/// 关于页右上角 24×24 小方按钮（外链 / 复制共用外壳）。
unsafe fn draw_about_icon_button(hdc: HDC, bx: i32, by: i32) {
    let old_brush = SelectObject(
        hdc,
        HGDIOBJ(cached_brush("set_about_btn_bg", settings_rgb(0xFA, 0xFB, 0xFC)).0),
    );
    let old_pen = SelectObject(
        hdc,
        HGDIOBJ(cached_pen("set_about_btn_line", set_btn_line()).0),
    );
    let _ = RoundRect(hdc, bx, by, bx + 24, by + 24, 12, 12);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
}

/// 关于页官方网站卡片：青色链接 + 浅青下划线 + 右侧外链按钮。
unsafe fn draw_about_blog(hdc: HDC, rc: RECT, url: &str, font: HFONT) {
    let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
    let by = (rc.top + rc.bottom) / 2 - 12;
    draw_about_icon_button(hdc, rc.right - 24, by);
    let icon = about_icon("about_icon_external", || {
        crate::icons::external_link(16, ABOUT_ICON_RGB)
    });
    blit_ctl_bitmap_alpha(hdc, icon, rc.right - 20, by + 4, 16, 16);
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, set_teal());
    let mut buf: Vec<u16> = url.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &buf, &mut size);
    let mut trc = RECT {
        left: rc.left,
        top: rc.top,
        right: rc.right - 32,
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
    let underline = cached_pen("set_about_link_line", settings_rgb(0xA9, 0xCF, 0xC9));
    let underline_old_pen = SelectObject(hdc, HGDIOBJ(underline.0));
    let cy = (rc.top + rc.bottom) / 2 + 8;
    let _ = MoveToEx(hdc, rc.left, cy, None);
    let _ = LineTo(hdc, rc.left + size.cx, cy);
    let _ = SelectObject(hdc, underline_old_pen);
}

/// 关于页 hero 行官网：灰标签 + 青色地址 + 浅青下划线，整块可点击。
unsafe fn draw_about_hero_link(hdc: HDC, rc: RECT, label: &str, url: &str, font: HFONT) {
    let _ = FillRect(
        hdc,
        &rc,
        cached_brush("set_about_hero", settings_rgb(0xF1, 0xF8, 0xF6)),
    );
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let mut lab: Vec<u16> = label.encode_utf16().collect();
    let mut lsize = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &lab, &mut lsize);
    let mut lrc = RECT {
        left: rc.left,
        top: rc.top,
        right: rc.left + lsize.cx,
        bottom: rc.bottom,
    };
    let _ = SetTextColor(hdc, set_text2());
    let _ = DrawTextW(hdc, &mut lab, &mut lrc, fmt);
    let mut buf: Vec<u16> = url.encode_utf16().collect();
    let mut size = SIZE::default();
    let _ = GetTextExtentPoint32W(hdc, &buf, &mut size);
    // 标签与地址之间留 6px，避免贴在一起
    let x = rc.left + lsize.cx + 6;
    let mut trc = RECT {
        left: x,
        top: rc.top,
        right: rc.right,
        bottom: rc.bottom,
    };
    let _ = SetTextColor(hdc, set_teal());
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
    let underline = cached_pen("set_about_link_line", settings_rgb(0xA9, 0xCF, 0xC9));
    let old_pen = SelectObject(hdc, HGDIOBJ(underline.0));
    let cy = (rc.top + rc.bottom) / 2 + 8;
    let _ = MoveToEx(hdc, x, cy, None);
    let _ = LineTo(hdc, x + size.cx, cy);
    let _ = SelectObject(hdc, old_pen);
}

/// 关于页问题反馈：群号 + 右侧复制按钮。
unsafe fn draw_about_qq(hdc: HDC, rc: RECT, text: &str, font: HFONT) {
    let _ = FillRect(hdc, &rc, cached_brush("set_card", set_card_bg()));
    let by = (rc.top + rc.bottom) / 2 - 12;
    draw_about_icon_button(hdc, rc.right - 24, by);
    let icon = about_icon("about_icon_copy", || crate::icons::copy(16, ABOUT_ICON_RGB));
    blit_ctl_bitmap_alpha(hdc, icon, rc.right - 20, by + 4, 16, 16);
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, set_text());
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left,
        top: rc.top,
        right: rc.right - 32,
        bottom: rc.bottom,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
}

/// 关于页「已复制」气泡：复制按钮左侧，深色胶囊底 + 白字，短暂停留。
unsafe fn draw_about_copied(hdc: HDC, rc: RECT, font: HFONT) {
    let (w, h) = (64, 24);
    let x = rc.right - 24 - 8 - w;
    let y = (rc.top + rc.bottom) / 2 - h / 2;
    let old_brush = SelectObject(
        hdc,
        HGDIOBJ(cached_brush("set_about_copied_bg", settings_rgb(0x2F, 0x36, 0x3E)).0),
    );
    let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
    let _ = RoundRect(hdc, x, y, x + w, y + h, 12, 12);
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, settings_rgb(0xFF, 0xFF, 0xFF));
    let mut buf: Vec<u16> = "已复制".encode_utf16().collect();
    let mut trc = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
}

/// 分段控件的一颗：灰底轨道 + 选中项白底小卡（参考图样式，抗锯齿）。
unsafe fn draw_segment(hdc: HDC, rc: RECT, label: &str, checked: bool, font: HFONT, id: usize) {
    let (round_l, round_r) = segment_corners(id);
    let mut kind = CTL_KIND_SEGMENT | if checked { 1 } else { 0 };
    if round_l {
        kind |= 2;
    }
    if round_r {
        kind |= 4;
    }
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    blit_ctl_bitmap(hdc, ctl_bitmap(w, h, kind), rc.left, rc.top, w, h);
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, if checked { set_text() } else { set_hint() });
    let mut text: Vec<u16> = label.encode_utf16().collect();
    let mut trc = rc;
    let fmt = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut text, &mut trc, fmt);
}

/// 悬停 / 按下时的按钮底色：主按钮（确定）用墨青的亮暗两档，次按钮用浅灰两档。
fn settings_btn_fill(primary: bool, hot: bool, down: bool) -> (&'static str, COLORREF) {
    if primary {
        if down {
            ("set_teal_down", settings_rgb(0x00, 0x2A, 0x2A))
        } else if hot {
            ("set_teal_hot", settings_rgb(0x00, 0x5A, 0x5A))
        } else {
            ("set_teal", set_teal())
        }
    } else if down {
        ("set_btn2_down", settings_rgb(226, 229, 234))
    } else if hot {
        ("set_btn2_hot", settings_rgb(240, 242, 245))
    } else {
        ("set_btn2", settings_rgb(246, 247, 249))
    }
}

/// 药丸图标（导航「胶囊」用）：18×10 的横放胶囊，左半实心、右半描边，像 💊。
unsafe fn draw_pill_icon(hdc: HDC, left: i32, top: i32, color: COLORREF) {
    let (w, h) = (18, 10);
    let rgn = CreateRoundRectRgn(left, top, left + w + 1, top + h + 1, h, h);
    if rgn.is_invalid() {
        return;
    }
    let brush = CreateSolidBrush(color);
    if brush.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(rgn.0));
        return;
    }
    // 左半：填充
    let saved = SaveDC(hdc);
    let _ = SelectClipRgn(hdc, rgn);
    let _ = IntersectClipRect(hdc, left, top, left + w / 2, top + h + 1);
    let half = RECT {
        left,
        top,
        right: left + w / 2,
        bottom: top + h + 1,
    };
    let _ = FillRect(hdc, &half, brush);
    let _ = RestoreDC(hdc, saved);
    // 整个药丸轮廓：1px 描边
    let _ = FrameRgn(hdc, rgn, brush, 1, 1);
    let _ = DeleteObject(HGDIOBJ(brush.0));
    let _ = DeleteObject(HGDIOBJ(rgn.0));
}

/// 左侧导航图标（Segoe 图标字体的码位）：地球 / 卡片 / 显示器 / 调色板 / 信息
const NAV_ICONS: [u16; 6] = [0xE774, 0xE7B8, 0xE790, 0xE7F4, 0xE790, 0xE946];

/// 导航图标字体：优先 Segoe Fluent Icons（Win11），回退 Segoe MDL2 Assets（Win10）。
fn create_nav_icon_font() -> HFONT {
    for face in ["Segoe Fluent Icons", "Segoe MDL2 Assets"] {
        let f = unsafe { make_icon_font(face) };
        if f.is_invalid() {
            continue;
        }
        if unsafe { font_face_is(f, face) } {
            return f;
        }
        unsafe {
            let _ = DeleteObject(HGDIOBJ(f.0));
        }
    }
    HFONT(null_mut())
}

unsafe fn make_icon_font(face: &str) -> HFONT {
    let mut lf: LOGFONTW = std::mem::zeroed();
    lf.lfHeight = -17;
    lf.lfWeight = 400;
    lf.lfCharSet = DEFAULT_CHARSET;
    lf.lfQuality = CLEARTYPE_QUALITY;
    for (i, ch) in face.encode_utf16().take(31).enumerate() {
        lf.lfFaceName[i] = ch;
    }
    CreateFontIndirectW(&lf)
}

/// 字体是否真的落到了目标字体家族（字体不存在时 GDI 会悄悄换成别的字体）。
unsafe fn font_face_is(font: HFONT, want: &str) -> bool {
    let hdc = GetDC(None);
    if hdc.is_invalid() {
        return false;
    }
    let old = SelectObject(hdc, HGDIOBJ(font.0));
    let mut buf = [0u16; 64];
    let n = GetTextFaceW(hdc, Some(&mut buf));
    let _ = SelectObject(hdc, old);
    ReleaseDC(None, hdc);
    let len = (n.max(0) as usize).saturating_sub(1).min(buf.len());
    String::from_utf16_lossy(&buf[..len]) == want
}

/// 「开启 / 关闭」按钮按小屏进程是否在跑切换可用态。
/// 选「NAS 端」时本机不参与，开屏 / 重连一并禁用。
fn settings_refresh_screen_buttons(hwnd: HWND, cfg: &crate::config::ScreenConfig) {
    let running = crate::screen_native::is_running();
    let nas = cfg.position == crate::config::SCREEN_POSITION_NAS;
    unsafe {
        if let Ok(b) = GetDlgItem(hwnd, IDC_SCREEN_BTN_ON as i32) {
            let _ = EnableWindow(b, !running && !nas);
            let _ = InvalidateRect(b, None, TRUE);
        }
        if let Ok(b) = GetDlgItem(hwnd, IDC_SCREEN_BTN_OFF as i32) {
            let _ = EnableWindow(b, running);
            let _ = InvalidateRect(b, None, TRUE);
        }
        if let Ok(b) = GetDlgItem(hwnd, IDC_SCREEN_BTN_RE as i32) {
            let _ = EnableWindow(b, running && !nas);
            let _ = InvalidateRect(b, None, TRUE);
        }
    }
}

/// 切页：只显示 `page` 那一页的控件，其余页整组隐藏。
/// 覆盖静态标签、编辑框、复选框、单选钮与分隔线（都按 ID 定位）。
/// 卡片小标题 / 说明行：统一切成 11px 小字（不逐处 WM_SETFONT）。
const LABEL_FONT_IDS: [usize; 18] = [
    IDC_SEC_CONN,
    IDC_SEC_FNOS,
    IDC_FNOS_DESC2,
    IDC_SEC_CARDS,
    IDC_CONN_LBL_UI,
    IDC_CAP_LBL_LOOK,
    IDC_CAP_LBL_BEHAVIOR,
    IDC_CAPTHEME_LBL,
    IDC_CARDS_HINT,
    IDC_CARDS_HINT_RIGHT,
    IDC_OPACITY_VALUE,
    IDC_ABOUT_LBL_UPDATE,
    IDC_ABOUT_LBL_POSITION,
    IDC_ABOUT_LBL_BLOG,
    IDC_ABOUT_LBL_QQ,
    IDC_SCREEN_LBL_MODEL,
    IDC_SCREEN_ITEMS_HINT,
    IDC_SCREEN_LBL_SUPPORT_HEAD,
];

fn apply_settings_label_fonts(hwnd: HWND, font: HFONT) {
    if font.is_invalid() {
        return;
    }
    for id in LABEL_FONT_IDS {
        if let Ok(ctl) = unsafe { GetDlgItem(hwnd, id as i32) } {
            if !ctl.is_invalid() {
                let _ =
                    unsafe { SendMessageW(ctl, WM_SETFONT, WPARAM(font.0 as usize), LPARAM(1)) };
            }
        }
    }
}

fn settings_show_page(hwnd: HWND, page: usize) {
    let pages: [&[usize]; 6] = [
        &PAGE_CONN_IDS,
        &PAGE_CAP_IDS,
        &PAGE_CAPTHEME_IDS,
        &PAGE_SCREEN_IDS,
        &PAGE_THEME_IDS,
        &PAGE_ABOUT_IDS,
    ];
    for (i, ids) in pages.iter().enumerate() {
        let cmd = if i == page { SW_SHOW } else { SW_HIDE };
        for &id in ids.iter() {
            unsafe {
                if let Ok(ctl) = GetDlgItem(hwnd, id as i32) {
                    if !ctl.is_invalid() {
                        let _ = ShowWindow(ctl, cmd);
                    }
                }
            }
        }
    }
}

/// 页头：标题跟着页签走；「恢复默认」只在胶囊 / 胶囊主题 / 小屏 / 小屏主题页出现。
fn settings_apply_page_header(hwnd: HWND, page: usize) {
    let title = TAB_LABELS.get(page).copied().unwrap_or(TAB_LABELS[0]);
    set_dlg_text(hwnd, IDC_PAGE_TITLE as i32, title);
    let show_reset = matches!(page, 1 | 2 | 3 | 4);
    unsafe {
        if let Ok(btn) = GetDlgItem(hwnd, IDC_PAGE_RESET as i32) {
            let _ = ShowWindow(btn, if show_reset { SW_SHOW } else { SW_HIDE });
        }
    }
}

/// 说明气泡宽度（像素）
const TOOLTIP_W: i32 = 320;

/// 悬停说明图标：按当前图标下标显示气泡（位置随图标，超出底部则翻到上方）。
fn settings_show_hint(state: &mut AppState, hwnd: HWND, icon_id: usize) {
    unsafe {
        let Some(idx) = hint_index(icon_id) else {
            return;
        };
        let Ok(tip) = GetDlgItem(hwnd, IDC_TOOLTIP as i32) else {
            return;
        };
        let Ok(icon) = GetDlgItem(hwnd, icon_id as i32) else {
            return;
        };

        // 先量出换行后的文字高度
        let hdc = GetDC(None);
        if hdc.is_invalid() {
            return;
        }
        if !state.settings_font.is_invalid() {
            let _ = SelectObject(hdc, HGDIOBJ(state.settings_font.0));
        }
        let mut text: Vec<u16> = HINT_TEXTS[idx].encode_utf16().collect();
        let mut calc = RECT {
            left: 0,
            top: 0,
            right: TOOLTIP_W - 24,
            bottom: 0,
        };
        let calc_fmt = DRAW_TEXT_FORMAT(DT_CALCRECT.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0);
        let _ = DrawTextW(hdc, &mut text, &mut calc, calc_fmt);
        let _ = ReleaseDC(None, hdc);
        let h = (calc.bottom + 24).max(44);

        // 气泡贴着图标：默认向下展开，放不下就翻到上方
        let mut rc = RECT::default();
        let _ = GetWindowRect(icon, &mut rc);
        let mut origin = POINT::default();
        let _ = ClientToScreen(hwnd, &mut origin);
        let icon_left = rc.left - origin.x;
        let icon_top = rc.top - origin.y;
        let icon_bottom = rc.bottom - origin.y;
        let max_x = (SETTINGS_CLIENT_W - TOOLTIP_W - 16).max(16);
        let x = (icon_left - 12).clamp(16, max_x);
        let footer = SETTINGS_CLIENT_H - 60;
        let mut y = icon_bottom + 8;
        if y + h > footer {
            y = (icon_top - h - 8).max(16);
        }
        let _ = SetWindowPos(
            tip,
            HWND_TOP,
            x,
            y,
            TOOLTIP_W,
            h,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        state.settings_hint_on = idx;
        let _ = InvalidateRect(tip, None, TRUE);
    }
}

/// 鼠标离开说明图标：收起气泡。
fn settings_hide_hint(state: &mut AppState, hwnd: HWND) {
    if state.settings_hint_on == usize::MAX {
        return;
    }
    state.settings_hint_on = usize::MAX;
    unsafe {
        if let Ok(tip) = GetDlgItem(hwnd, IDC_TOOLTIP as i32) {
            let _ = ShowWindow(tip, SW_HIDE);
        }
    }
}

/// 说明图标子类化：进入发「显示气泡」、离开发「收起气泡」，其余消息转回原窗口过程。
unsafe extern "system" fn hint_icon_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEMOVE {
        if let Ok(parent) = GetParent(hwnd) {
            let id = GetDlgCtrlID(hwnd) as usize;
            let _ = SendMessageW(parent, WM_SETTINGS_HINT_SHOW, WPARAM(id), LPARAM(0));
        }
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
    } else if msg == WM_MOUSELEAVE {
        if let Ok(parent) = GetParent(hwnd) {
            let _ = SendMessageW(parent, WM_SETTINGS_HINT_HIDE, WPARAM(0), LPARAM(0));
        }
    }
    let old = old_wndprocs()
        .lock()
        .ok()
        .and_then(|m| m.get(&(hwnd.0 as isize)).copied())
        .unwrap_or(0);
    let prev: WNDPROC = std::mem::transmute::<isize, WNDPROC>(old);
    CallWindowProcW(prev, hwnd, msg, wparam, lparam)
}

/// 给全部说明图标挂子类过程。
fn subclass_hint_icons(hwnd: HWND) {
    unsafe {
        for &icon_id in HINT_ICON_IDS.iter() {
            let Ok(ctl) = GetDlgItem(hwnd, icon_id as i32) else {
                continue;
            };
            if ctl.is_invalid() {
                continue;
            }
            let key = ctl.0 as isize;
            let mut map = match old_wndprocs().lock() {
                Ok(m) => m,
                Err(_) => continue,
            };
            if map.contains_key(&key) {
                continue;
            }
            let old = SetWindowLongPtrW(ctl, GWLP_WNDPROC, hint_icon_proc as usize as isize);
            map.insert(key, old);
        }
    }
}

/// 说明气泡绘制：白底圆角 + 细边 + 自动换行的灰字。
unsafe fn draw_tooltip(hdc: HDC, rc: RECT, text: &str, font: HFONT) {
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    blit_ctl_bitmap(
        hdc,
        ctl_bitmap(w, h, CTL_KIND_TOOLTIP),
        rc.left,
        rc.top,
        w,
        h,
    );
    if !font.is_invalid() {
        let _ = SelectObject(hdc, HGDIOBJ(font.0));
    }
    let _ = SetBkMode(hdc, TRANSPARENT);
    let _ = SetTextColor(hdc, settings_rgb(58, 66, 78));
    let mut buf: Vec<u16> = text.encode_utf16().collect();
    let mut trc = RECT {
        left: rc.left + 12,
        top: rc.top + 12,
        right: rc.right - 12,
        bottom: rc.bottom - 12,
    };
    let fmt = DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_WORDBREAK.0 | DT_NOPREFIX.0);
    let _ = DrawTextW(hdc, &mut buf, &mut trc, fmt);
}

/// 应用主题页滚动偏移：移动容器里的卡片并同步滚动条位置。
fn apply_theme_scroll(state: &mut AppState, hwnd: HWND, offset: i32) {
    let off = offset.clamp(0, THEME_SCROLL_MAX);
    state.theme_scroll = off;
    unsafe {
        let Ok(view) = GetDlgItem(hwnd, IDC_THEME_VIEW as i32) else {
            return;
        };
        for pos in 0..THEME_CARD_ORDER.len() {
            let Ok(card) = GetDlgItem(view, (IDC_SCREEN_THEME_CARD_BASE + pos) as i32) else {
                continue;
            };
            let x = 8 + (pos % 2) as i32 * 272;
            let y = (pos / 2) as i32 * 216 - off;
            // NOCOPYBITS：不让系统把旧位置的像素拷到新位置，避免滚动残影
            let _ = SetWindowPos(
                card,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOCOPYBITS,
            );
        }
        // 旧位置露出的区域需要按底色重刷；TRUE = 连背景一起擦
        let _ = InvalidateRect(view, None, TRUE);
        SB_POS[1].store(off, Ordering::Relaxed);
        if let Ok(sb) = GetDlgItem(hwnd, IDC_THEME_SCROLL as i32) {
            let _ = InvalidateRect(sb, None, FALSE);
        }
    }
}

/// 胶囊主题页的滚动上限：按实际行数与卡片总高算，避免滚动到底后留大片空白。
fn capsule_theme_scroll_max(count: usize) -> i32 {
    if count == 0 {
        return 0;
    }
    let rows = (count - 1) / 2 + 1;
    (rows as i32 * SCREEN_THEME_CARD_SPACING + SCREEN_THEME_CARD_TOTAL_H - THEME_VIEW_H).max(0)
}

/// 应用胶囊主题页滚动偏移：移动容器里的卡片并同步滚动条位置。
fn apply_capsule_theme_scroll(state: &mut AppState, hwnd: HWND, offset: i32) {
    let off = offset.clamp(0, capsule_theme_scroll_max(state.capsule_theme_count));
    state.capsule_theme_scroll = off;
    unsafe {
        let Ok(view) = GetDlgItem(hwnd, IDC_CAPTHEME_VIEW as i32) else {
            return;
        };
        for pos in 0..state.capsule_theme_count {
            let Ok(card) = GetDlgItem(view, (IDC_CAPTHEME_CARD_BASE + pos) as i32) else {
                continue;
            };
            let x = 8 + (pos % 2) as i32 * 272;
            let y = (pos / 2) as i32 * 216 - off;
            let _ = SetWindowPos(
                card,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOCOPYBITS,
            );
        }
        let _ = InvalidateRect(view, None, TRUE);
        SB_POS[0].store(off, Ordering::Relaxed);
        if let Ok(sb) = GetDlgItem(hwnd, IDC_CAPTHEME_SCROLL as i32) {
            let _ = InvalidateRect(sb, None, FALSE);
        }
    }
}

/// 页头「恢复默认」：只改当前页的控件状态（胶囊页连主题 / 透明度一起即时预览）。
fn settings_restore_defaults(state: &mut AppState, hwnd: HWND) {
    match state.settings_tab {
        1 => {
            state.config.capsule.theme = crate::config::THEMES[0].to_string();
            set_capsule_theme_cards(hwnd, crate::config::THEMES[0]);
            set_opacity_per_mille(hwnd, OPACITY_MAX_PER_MILLE);
            for i in 0..ORIENT_LABELS.len() {
                set_check_state(hwnd, IDC_ORIENT_BASE + i, i == 0);
            }
            for i in 0..STYLE_LABELS.len() {
                set_check_state(hwnd, IDC_STYLE_BASE + i, i == 0);
            }
            for i in 0..CARD_COUNT {
                set_check_state(hwnd, IDC_CARD_BASE + i, true);
            }
            set_check_state(hwnd, IDC_CLICK_OUTSIDE_CHK, true);
            set_check_state(hwnd, IDC_FS_CHK, true);
            state.settings_card_order = crate::config::DEFAULT_CARD_ORDER;
            let names: Vec<&str> = CARD_LABELS.to_vec();
            set_dlg_text(
                hwnd,
                IDC_CARDS_HINT as i32,
                &format!("面板顺序：{}", names.join(" → ")),
            );
            apply_settings_preview(state, hwnd);
        }
        2 => {
            state.config.capsule.theme = crate::config::THEMES[0].to_string();
            set_capsule_theme_cards(hwnd, crate::config::THEMES[0]);
            apply_settings_preview(state, hwnd);
        }
        3 => {
            for i in 0..SCREEN_LABELS.len() {
                set_check_state(hwnd, IDC_SCREEN_BASE + i, i == 0);
            }
            for i in 0..SCREEN_POS_LABELS.len() {
                set_check_state(hwnd, IDC_SCREEN_POS_BASE + i, i == 0);
            }
            let defaults = [true, true, true, true, true];
            for (i, on) in defaults.iter().enumerate() {
                set_check_state(hwnd, IDC_SCREEN_ITEM_BASE + i, *on);
            }
            unsafe {
                if let Ok(sel) = GetDlgItem(hwnd, IDC_SCREEN_REFRESH_SELECT as i32) {
                    SetWindowLongPtrW(sel, GWLP_USERDATA, 1);
                    let _ = InvalidateRect(sel, None, TRUE);
                }
            }
            set_brightness_percent(hwnd, 50);
        }
        4 => {
            let default_theme = crate::config::DEFAULT_SCREEN_THEME.to_string();
            state.config.screen.theme = default_theme.clone();
            let idx = crate::config::SCREEN_THEMES
                .iter()
                .position(|v| *v == default_theme)
                .unwrap_or(0);
            let pos = THEME_CARD_ORDER.iter().position(|&t| t == idx).unwrap_or(0);
            for i in 0..SCREEN_THEME_LABELS.len() {
                set_check_state(hwnd, IDC_SCREEN_THEME_CARD_BASE + i, i == pos);
            }
        }
        _ => {}
    }
}

/// 设置窗即时预览：把窗里当前选中的主题/透明度写进**内存**配置并立刻重绘，不写盘。
/// 主题是"按主题构建面板"的，所以还要 bump_seq 让后台线程按新主题重建一份。
fn apply_settings_preview(state: &mut AppState, hwnd: HWND) {
    state.config.capsule.theme = read_capsule_theme(hwnd);
    state.config.capsule.opacity = read_opacity(hwnd);
    // 调色板即时生效：胶囊/三环下一帧就按新配色画
    crate::ui::apply_capsule_theme(&state.config.capsule.theme);
    let dark = state.config.capsule.theme_dark();
    {
        let mut sh = match state.shared.write() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("[App] RwLock poisoned in apply_settings_preview: {:?}", e);
                return;
            }
        };
        sh.dark = dark;
        sh.bump_seq();
    }
    paint_frame(state, true);
    rings_paint(state, true); // 任务栏三环是独立窗口，单独刷一次
}

/// 小屏运行时相关的配置是否有变化（显示模式只影响胶囊，不需要重启小屏进程）。
/// 只有「必须重启小屏进程才能生效」的字段变化才返回 true。
/// 亮度与刷新间隔是热更新项（小屏每拍重读配置），不在此列——重启会重新初始化设备并闪屏。
fn screen_runtime_changed(
    a: &crate::config::ScreenConfig,
    b: &crate::config::ScreenConfig,
) -> bool {
    a.enabled != b.enabled
        || a.orientation != b.orientation
        || a.theme != b.theme
        || a.position != b.position
        || a.cpu != b.cpu
        || a.memory != b.memory
        || a.gpu != b.gpu
        || a.network != b.network
        || a.disk != b.disk
        || a.storage != b.storage
        || a.temp != b.temp
        || a.clock != b.clock
}

/// 屏接在 NAS 时把设置下发过去。
///
/// NAS 收到后写入 `screen/config.toml` 并重启 `hetao-screen-nas`——
/// 与电脑端「写本地配置 + 重启本地进程」同构。放后台线程执行：
/// 下发要走网络且 NAS 会重启进程，不能阻塞设置窗口。
fn push_screen_to_nas(cfg: &crate::config::Config) {
    if !cfg.screen.enabled || cfg.screen.position != crate::config::SCREEN_POSITION_NAS {
        return;
    }
    let nas = cfg.nas.clone();
    let screen = cfg.screen.clone();
    std::thread::spawn(move || {
        if let Err(err) = crate::screen_remote::push(&nas, &screen) {
            eprintln!("小屏设置下发到 NAS 失败：{err}");
        }
    });
}

/// 把设置窗里的开关 / 分段 / 卡片 / 小屏项目 / 刷新间隔写进配置，**立即落盘并生效**。
/// 地址与令牌是文本输入，仍由「确定」提交。
fn settings_commit_options(state: &mut AppState, hwnd: HWND) {
    let was_pinned = state.config.capsule.taskbar_pin;
    let was_big = state.config.capsule.expand_big();
    let old_screen = state.config.screen.clone();

    state.config.capsule.theme = read_capsule_theme(hwnd);
    state.config.capsule.opacity = read_opacity(hwnd);
    state.config.capsule.click_outside_collapse = is_checked(hwnd, IDC_CLICK_OUTSIDE_CHK);
    state.config.capsule.hide_on_fullscreen = is_checked(hwnd, IDC_FS_CHK);
    let orient_idx = (0..ORIENT_LABELS.len())
        .find(|&i| is_checked(hwnd, IDC_ORIENT_BASE + i))
        .unwrap_or(0);
    state.config.capsule.orientation = crate::config::ORIENTATIONS[orient_idx].to_string();
    let style_idx = (0..STYLE_LABELS.len())
        .find(|&i| is_checked(hwnd, IDC_STYLE_BASE + i))
        .unwrap_or(0);
    state.config.capsule.expand_style = crate::config::EXPAND_STYLES[style_idx].to_string();
    let screen_idx = (0..SCREEN_LABELS.len())
        .find(|&i| is_checked(hwnd, IDC_SCREEN_BASE + i))
        .unwrap_or(0);
    state.config.screen.orientation = crate::config::SCREEN_ORIENTATIONS[screen_idx].to_string();
    // 小屏配色：卡片位置按 THEME_CARD_ORDER 映射回 SCREEN_THEMES 下标。
    // 没有卡片被选中说明当前用的是自定义主题（如 pulsecore），此时保持原值不改写。
    if let Some(theme_pos) =
        (0..SCREEN_THEME_LABELS.len()).find(|&i| is_checked(hwnd, IDC_SCREEN_THEME_CARD_BASE + i))
    {
        let screen_theme_idx = THEME_CARD_ORDER.get(theme_pos).copied().unwrap_or(0);
        state.config.screen.theme = crate::config::SCREEN_THEMES[screen_theme_idx].to_string();
    }
    // 显示模式：胶囊模式 / 三环模式 / 机箱小屏模式（决定是否隐藏悬浮胶囊与任务栏三环）
    let mode_idx = (0..SCREEN_MODE_LABELS.len())
        .find(|&i| is_checked(hwnd, IDC_SCREEN_MODE_BASE + i))
        .unwrap_or(0);
    state.config.screen.mode = crate::config::SCREEN_MODES[mode_idx].to_string();
    // 三环模式＝固定到任务栏；小屏模式＝取消固定（悬浮窗整体隐藏）
    if state.config.screen.mode == crate::config::SCREEN_MODE_RINGS {
        state.config.capsule.taskbar_pin = true;
    } else if state.config.screen.mode == crate::config::SCREEN_MODE_SCREEN {
        state.config.capsule.taskbar_pin = false;
    }
    // 小屏显示项目：独立于 config.capsule.cards，单独读写
    let items = read_screen_items(hwnd);
    state.config.screen.cpu = items[0];
    state.config.screen.memory = items[1];
    state.config.screen.gpu = items[2];
    state.config.screen.network = items[3];
    state.config.screen.disk = items[4];
    // 存储 / 温度 / 时钟 已从设置页移除，固定关闭
    state.config.screen.storage = false;
    state.config.screen.temp = false;
    state.config.screen.clock = false;
    state.config.screen.interval = read_screen_interval(hwnd);
    state.config.screen.brightness = brightness_percent(hwnd) as u8;
    state.config.screen.position = read_screen_position(hwnd);
    // 展开样式只影响展开形态：切换时先收起，避免旧面板几何残留
    if was_big != state.config.capsule.expand_big() && state.view.expanded() {
        collapse(state);
    }
    let mut picked = read_cards(hwnd);
    // 兜底：手改配置把六项全关掉时，按"至少保留一张卡片"回到全开
    if !picked.any() {
        picked = CardVis::default();
    } else {
        // 顺序取设置窗里记录的勾选先后
        picked.order = state.settings_card_order;
    }
    state.config.capsule.cards = picked;

    // 方向变了：先落到该方向的默认位置（竖条贴右缘 / 横条贴顶边），
    // 免得横竖互相"卡"在对方的位置上；再统一应用布局
    let want_v = state.config.capsule.orientation_hint() == Some(true);
    let cur_v = match state.shared.read() {
        Ok(g) => g.vertical,
        Err(e) => {
            eprintln!("[App] RwLock poisoned in settings_commit_options: {:?}", e);
            return;
        }
    };
    if want_v != cur_v {
        let (cw, _) = collapsed_main_size(want_v);
        let (dx, dy) = default_capsule_pos(cw as i32, want_v);
        state.config.capsule.x = Some(dx);
        state.config.capsule.y = Some(dy);
        let _ = unsafe {
            SetWindowPos(
                state.hwnd,
                None,
                dx,
                dy,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
    }
    let _ = crate::config::save(&state.config);

    // 小屏配置变化：重启进程才会读取新配置（未启用时收掉残留进程）
    if screen_runtime_changed(&old_screen, &state.config.screen) {
        // 选「NAS 端」时本机让位：不拉起、不占用设备
        if state.config.screen.enabled
            && state.config.screen.position != crate::config::SCREEN_POSITION_NAS
        {
            restart_native_screen(&state.shared, &state.config.screen);
        } else {
            stop_screen_engine();
            // 屏接在 NAS：设置下发过去，由 NAS 落盘并重启自己的小屏进程
            push_screen_to_nas(&state.config);
        }
        settings_update_screen_status(hwnd, &state.config.screen);
        settings_refresh_screen_buttons(hwnd, &state.config.screen);
    } else if old_screen.interval != state.config.screen.interval
        || old_screen.brightness != state.config.screen.brightness
    {
        // 热更新项：只重写配置文件，小屏运行期自己重读，不重启进程（避免设备重新初始化闪屏）
        crate::screen_native::rewrite_config(&state.config.screen);
        push_screen_to_nas(&state.config);
    }

    // "点击面板外自动收起"即时生效：面板正开着就立刻挂/撤全局鼠标钩子
    if state.view.expanded() {
        if state.config.capsule.click_outside_collapse {
            mouse_hook_install();
        } else {
            mouse_hook_remove();
        }
    }

    // 立即生效：主题/掩码/卡片同步给渲染侧并强制重绘一帧
    {
        let mut sh = match state.shared.write() {
            Ok(g) => g,
            Err(e) => {
                eprintln!(
                    "[App] RwLock poisoned in settings_commit_options final sync: {:?}",
                    e
                );
                return;
            }
        };
        sh.dark = state.config.capsule.theme_dark();
        sh.cards = state.config.capsule.cards;
        sh.big = state.config.capsule.expand_big();
        sh.bump_seq();
    }
    // 主题配色即时切到渲染层（自定义主题不走暗色反相，靠调色板着色）
    crate::ui::apply_capsule_theme(&state.config.capsule.theme);
    // 任务栏三环是独立窗口，paint_frame 在固定态会提前返回，这里单独刷一次
    rings_paint(state, true);
    if state.config.capsule.taskbar_pin != was_pinned {
        apply_taskbar_pin(state);
    } else {
        // 方向/位置变化在这里落定，再强制重绘一帧
        apply_layout(state, true);
        resize_window(state);
        paint_frame(state, true);
    }

    // 刚关掉"全屏应用时自动隐藏"时，若此前正被全屏藏起来，这里立刻恢复
    sync_fullscreen_state(state);

    // 显示模式：小屏模式隐藏悬浮窗/三环，切回胶囊模式按当前固定/展开状态恢复
    apply_screen_mode(state);
}

fn settings_wndproc_impl(
    state: &mut AppState,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_CREATE => {
                // 每次打开设置窗都回到实时连接状态，不沿用上次的测试结果
                state.conn_test_status = None;
                const PAD: i32 = SETTINGS_PAD;
                const CW: i32 = SETTINGS_CLIENT_W - PAD - 16; // 内容宽（392）
                let font = state.settings_font;
                let mk_child = |class: &str,
                                text: &str,
                                style: WINDOW_STYLE,
                                x: i32,
                                y: i32,
                                w: i32,
                                h: i32,
                                id: usize| {
                    let h = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        pcwstr(class),
                        pcwstr(text),
                        WS_CHILD | WS_VISIBLE | style,
                        x,
                        y,
                        w,
                        h,
                        hwnd,
                        HMENU(id as *mut c_void),
                        GetModuleHandleW(None).unwrap_or_default(),
                        None,
                    )
                    .unwrap_or_default();
                    child_font(h, font);
                    h
                };
                let set_check = |id: usize, on: bool| {
                    set_check_state(hwnd, id, on);
                };
                /// 指定父窗口创建子控件（滚动容器里的卡片用）
                let mk_in = |parent: HWND,
                             class: &str,
                             text: &str,
                             style: WINDOW_STYLE,
                             x: i32,
                             y: i32,
                             w: i32,
                             h: i32,
                             id: usize| {
                    let h = CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        pcwstr(class),
                        pcwstr(text),
                        WS_CHILD | WS_VISIBLE | style,
                        x,
                        y,
                        w,
                        h,
                        parent,
                        HMENU(id as *mut c_void),
                        GetModuleHandleW(None).unwrap_or_default(),
                        None,
                    )
                    .unwrap_or_default();
                    child_font(h, font);
                    h
                };

                // 左侧导航栏：logo + 应用名 + 版本 + 按域分组的入口
                let logo = mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_ICON_STYLE | SS_CENTERIMAGE_STYLE),
                    (SETTINGS_SIDEBAR_W - 56) / 2,
                    18,
                    56,
                    56,
                    IDC_SIDEBAR_TITLE,
                );
                let icon = app_icon_at(56);
                if !icon.is_invalid() {
                    let _ = SendMessageW(
                        logo,
                        STM_SETIMAGE_MSG,
                        WPARAM(IMAGE_ICON_TYPE),
                        LPARAM(icon.0 as isize),
                    );
                }
                mk_child(
                    "STATIC",
                    "核桃胶囊",
                    WINDOW_STYLE(SS_CENTER_STYLE),
                    0,
                    80,
                    SETTINGS_SIDEBAR_W,
                    20,
                    IDC_SIDEBAR_NAME,
                );
                mk_child(
                    "STATIC",
                    concat!("v", env!("CARGO_PKG_VERSION")),
                    WINDOW_STYLE(SS_CENTER_STYLE),
                    0,
                    102,
                    SETTINGS_SIDEBAR_W,
                    16,
                    IDC_SIDEBAR_VERSION,
                );
                // 导航四项平铺（不再显示「设备 / 扩展 / 应用」分组标题）
                for (i, label) in TAB_LABELS.iter().enumerate() {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        12,
                        138 + i as i32 * 42,
                        SETTINGS_SIDEBAR_W - 24,
                        36,
                        IDC_TAB_BASE + i,
                    );
                }
                state.settings_tab = 0;

                // 页头：大标题 + 右上角「恢复默认」+ 1px 分隔线
                let title = mk_child(
                    "STATIC",
                    TAB_LABELS[0],
                    WINDOW_STYLE(0),
                    PAD,
                    16,
                    320,
                    28,
                    IDC_PAGE_TITLE,
                );
                if !state.page_title_font.is_invalid() {
                    let _ = SendMessageW(
                        title,
                        WM_SETFONT,
                        WPARAM(state.page_title_font.0 as usize),
                        LPARAM(1),
                    );
                }
                mk_child(
                    "BUTTON",
                    "恢复默认",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    SETTINGS_CLIENT_W - 28 - 96,
                    24,
                    96,
                    28,
                    IDC_PAGE_RESET,
                );
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    PAD,
                    62,
                    CW,
                    1,
                    IDC_HEAD_SEP,
                );

                // 底部按钮所在 y（内容区到 594 为止）
                let btn_y = SETTINGS_CLIENT_H - 16 - 30;

                // ---- 页一：连接（按设计稿：86px 标签列 + 34px 圆角输入框）----
                let c0 = 86; // 连接页基准 y
                mk_child(
                    "STATIC",
                    "服务器",
                    WINDOW_STYLE(0),
                    PAD,
                    c0 - 2,
                    200,
                    16,
                    IDC_SEC_CONN,
                );
                // 卡片右上角的连接状态：绿点 + 墨青小字，由 1s 定时器刷新
                // 宽度按最长文案「NAS 已关闭外网连接」预留（右对齐锚定卡片右缘 736）
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    536,
                    c0 - 3,
                    200,
                    18,
                    IDC_CONN_STATUS,
                );
                let field_x = PAD + 98;
                mk_child(
                    "STATIC",
                    "FN ID/地址",
                    WINDOW_STYLE(0),
                    PAD,
                    c0 + 25,
                    86,
                    18,
                    IDC_CONN_LBL_ADDR,
                );
                let addr_edit = mk_child(
                    "EDIT",
                    &state.config.nas.input_addr(),
                    WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    field_x,
                    c0 + 22,
                    CW - 98,
                    34,
                    IDC_ADDR_EDIT,
                );
                mk_child(
                    "STATIC",
                    "配对令牌",
                    WINDOW_STYLE(0),
                    PAD,
                    c0 + 74,
                    86,
                    18,
                    IDC_CONN_LBL_TOKEN,
                );
                // 令牌说明收进 ⓘ：悬停显示「在 NAS 管理页查看 / 复制」
                mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 52,
                    c0 + 75,
                    16,
                    16,
                    IDC_HINT_ICON_BASE + 4,
                );
                // 令牌框右侧留出「显示 / 测试连接」两个小按钮
                let token_w = CW - 98 - 8 - 52 - 8 - 76;
                // 令牌默认打码（圆点）；「显示 / 测试连接」与输入框同一行
                let token_edit = mk_child(
                    "EDIT",
                    &state.config.nas.token,
                    WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                    field_x,
                    c0 + 66,
                    token_w,
                    34,
                    IDC_TOKEN_EDIT,
                );
                let _ = SendMessageW(
                    token_edit,
                    EM_SETPASSWORDCHAR_MSG,
                    WPARAM(0x2022),
                    LPARAM(0),
                );
                for ctl in [addr_edit, token_edit] {
                    if !state.mono_font.is_invalid() {
                        let _ = SendMessageW(
                            ctl,
                            WM_SETFONT,
                            WPARAM(state.mono_font.0 as usize),
                            LPARAM(1),
                        );
                    }
                    let _ = SendMessageW(ctl, EM_SETMARGINS_MSG, WPARAM(0x000A_000A), LPARAM(0));
                }
                mk_child(
                    "BUTTON",
                    "显示",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    field_x + token_w + 8,
                    c0 + 66,
                    52,
                    34,
                    IDC_TOKEN_EYE,
                );
                mk_child(
                    "BUTTON",
                    "测试连接",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    field_x + token_w + 8 + 52 + 8,
                    c0 + 66,
                    76,
                    34,
                    IDC_TEST_BUTTON,
                );
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(0),
                    PAD,
                    c0 + 108,
                    CW,
                    18,
                    IDC_TEST_RESULT,
                );

                // ---- NAS 账号授权卡片：左上标题+ⓘ、右上状态、中部身份/提示、按钮、底部提示 ----
                let f0 = c0 + 144; // 230：卡片上沿
                mk_child(
                    "STATIC",
                    "NAS 账号授权",
                    WINDOW_STYLE(0),
                    PAD,
                    f0 + 12,
                    160,
                    16,
                    IDC_SEC_FNOS,
                );
                // 标题旁 ⓘ：悬停显示「用于核桃胶囊通过 FN Connect 建立外网连接」
                let fnos_title_w = measure_text_w(state.label_font, "NAS 账号授权").max(60);
                mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + fnos_title_w + 5,
                    f0 + 14,
                    16,
                    16,
                    IDC_FNOS_INFO,
                );
                // 右上角状态徽标（与服务器卡片右上角同款）
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    FNOS_CARD_X + FNOS_CARD_W - FNOS_CARD_PAD - 200,
                    f0 + 10,
                    200,
                    20,
                    IDC_FNOS_STATUS,
                );
                // 已授权时中部居中：飞牛圆形标识 + NAS 设备名
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    PAD,
                    f0 + 36,
                    FNOS_CARD_INNER_W,
                    50,
                    IDC_FNOS_IDENTITY,
                );
                // 中部单行提示（未授权 / 授权失效 / 正在授权等状态或失败原因）
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_CENTER_STYLE),
                    PAD,
                    f0 + 44,
                    FNOS_CARD_INNER_W,
                    20,
                    IDC_FNOS_DETAIL,
                );
                let fnos_center = FNOS_CARD_X + FNOS_CARD_W / 2;
                mk_child(
                    "BUTTON",
                    "授权 NAS 账号",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    fnos_center - 132 / 2,
                    f0 + 64,
                    132,
                    34,
                    IDC_FNOS_LOGIN,
                );
                mk_child(
                    "BUTTON",
                    "重新授权",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    fnos_center - 108 / 2,
                    f0 + 64,
                    108,
                    34,
                    IDC_FNOS_REAUTH,
                );
                mk_child(
                    "BUTTON",
                    "取消授权",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    fnos_center - 100 / 2,
                    f0 + 64,
                    100,
                    34,
                    IDC_FNOS_LOGOUT,
                );
                // 底部居中提示
                mk_child(
                    "STATIC",
                    "局域网连接无需授权，不影响正常使用",
                    WINDOW_STYLE(SS_CENTER_STYLE),
                    PAD,
                    f0 + 141,
                    FNOS_CARD_INNER_W,
                    16,
                    IDC_FNOS_DESC2,
                );

                // ---- 界面卡片（整体下移，避免与授权区域挤在一起）----
                let ui_top = c0 + 320; // 406：卡片上沿
                mk_child(
                    "STATIC",
                    "界面",
                    WINDOW_STYLE(0),
                    PAD,
                    ui_top + 12,
                    200,
                    16,
                    IDC_CONN_LBL_UI,
                );
                // 显示模式：三张示意图卡片（胶囊 / 三环 / 小屏）
                for (i, label) in SCREEN_MODE_LABELS.iter().enumerate() {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        PAD + i as i32 * 180,
                        ui_top + 34,
                        MODE_CARD_W,
                        MODE_CARD_TOTAL_H,
                        IDC_SCREEN_MODE_BASE + i,
                    );
                }
                let mode_idx = crate::config::SCREEN_MODES
                    .iter()
                    .position(|v| *v == state.config.screen.mode)
                    .unwrap_or(0);
                set_check(IDC_SCREEN_MODE_BASE + mode_idx, true);
                // 连接页说明：改为「服务器」标题旁的 ⓘ，悬停显示
                mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 40,
                    c0,
                    16,
                    16,
                    IDC_HINT_ICON_BASE,
                );

                // ---- 页二：胶囊（显示卡片 + 外观 + 行为）----
                let k0 = 85; // 胶囊页基准 y（卡片内边距 13）
                mk_child(
                    "STATIC",
                    "显示卡片",
                    WINDOW_STYLE(0),
                    PAD,
                    k0,
                    200,
                    16,
                    IDC_SEC_CARDS,
                );
                // 「显示卡片」标题旁的 ⓘ：悬停查看勾选顺序说明
                mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 49,
                    k0 + 2,
                    12,
                    12,
                    IDC_HINT_ICON_BASE + 1,
                );
                // 卡片右上角的说明（设计稿 card-head 右侧 hint）；
                // 只占右半段，避免静态控件底色盖住左侧标题
                mk_child(
                    "STATIC",
                    "开启后将在胶囊中展示",
                    WINDOW_STYLE(SS_RIGHT_STYLE),
                    PAD + 200,
                    k0,
                    CW - 200,
                    16,
                    IDC_CARDS_HINT_RIGHT,
                );
                // 3 列格子：图标 + 名称 + 右侧小开关（与设计稿一致）
                for (i, label) in CARD_LABELS.iter().enumerate() {
                    let col = (i % 3) as i32;
                    let row = (i / 3) as i32;
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        PAD + col * 176,
                        k0 + 26 + row * 42,
                        168,
                        34,
                        IDC_CARD_BASE + i,
                    );
                    set_check(IDC_CARD_BASE + i, state.config.capsule.cards.all()[i]);
                }
                // 面板顺序信息条：浅青底 + ⓘ + 说明（与点击开关后的回显一致）
                let names: Vec<&str> = state
                    .config
                    .capsule
                    .cards
                    .ordered()
                    .iter()
                    .map(|&i| CARD_LABELS[i])
                    .collect();
                mk_child(
                    "STATIC",
                    &format!("面板顺序：{}", names.join(" → ")),
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    PAD,
                    k0 + 112,
                    521,
                    30,
                    IDC_CARDS_HINT,
                );
                // 外观：透明度 / 方向 / 展开样式（分段控件）；主题选择在「胶囊主题」页
                let l0 = 264; // 外观卡内容起点
                mk_child(
                    "STATIC",
                    "外观",
                    WINDOW_STYLE(0),
                    PAD,
                    l0,
                    200,
                    16,
                    IDC_CAP_LBL_LOOK,
                );
                mk_child(
                    "STATIC",
                    "透明度",
                    WINDOW_STYLE(0),
                    PAD,
                    l0 + 35,
                    86,
                    18,
                    IDC_CAP_LBL_OPACITY,
                );
                // 透明度：无极滑条（30% ~ 100%），右侧实时百分比
                let per_mille = ((state.config.capsule.opacity.clamp(0.30, 1.00) * 1000.0).round()
                    as u32)
                    .clamp(OPACITY_MIN_PER_MILLE, OPACITY_MAX_PER_MILLE);
                let slider = mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 251,
                    l0 + 28,
                    234,
                    32,
                    IDC_OPACITY_SLIDER,
                );
                let _ = SetPropW(slider, opacity_prop(), HANDLE(per_mille as *mut c_void));
                mk_child(
                    "STATIC",
                    &format!("{}%", per_mille / 10),
                    WINDOW_STYLE(SS_RIGHT_STYLE),
                    PAD + 491,
                    l0 + 35,
                    30,
                    18,
                    IDC_OPACITY_VALUE,
                );
                subclass_slider(slider, opacity_slider_proc);
                // 行间细分隔线（设计稿 set-row + set-row 的 border-top）
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    PAD,
                    l0 + 62,
                    521,
                    1,
                    IDC_CAP_ROWSEP1,
                );
                mk_child(
                    "STATIC",
                    "显示方向",
                    WINDOW_STYLE(0),
                    PAD,
                    l0 + 72,
                    86,
                    18,
                    IDC_CAP_LBL_ORIENT,
                );
                let orient_w = [52, 52, 52];
                let mut orient_x = PAD + 251;
                for (i, label) in ORIENT_LABELS.iter().enumerate() {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        orient_x,
                        l0 + 65,
                        orient_w[i],
                        32,
                        IDC_ORIENT_BASE + i,
                    );
                    orient_x += orient_w[i];
                }
                let orient_idx = crate::config::ORIENTATIONS
                    .iter()
                    .position(|v| *v == state.config.capsule.orientation)
                    .unwrap_or(0);
                set_check(IDC_ORIENT_BASE + orient_idx, true);
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    PAD,
                    l0 + 99,
                    521,
                    1,
                    IDC_CAP_ROWSEP2,
                );
                mk_child(
                    "STATIC",
                    "展开样式",
                    WINDOW_STYLE(0),
                    PAD,
                    l0 + 109,
                    86,
                    18,
                    IDC_CAP_LBL_STYLE,
                );
                let style_w = [62, 62];
                let mut style_x = PAD + 251;
                for (i, label) in STYLE_LABELS.iter().enumerate() {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        style_x,
                        l0 + 102,
                        style_w[i],
                        32,
                        IDC_STYLE_BASE + i,
                    );
                    style_x += style_w[i];
                }
                let style_idx = crate::config::EXPAND_STYLES
                    .iter()
                    .position(|v| *v == state.config.capsule.expand_style)
                    .unwrap_or(0);
                set_check(IDC_STYLE_BASE + style_idx, true);
                // 行为：两个开关并排（设计稿 two-col）
                let b0 = 436; // 行为卡内容起点
                mk_child(
                    "STATIC",
                    "行为",
                    WINDOW_STYLE(0),
                    PAD,
                    b0,
                    200,
                    16,
                    IDC_CAP_LBL_BEHAVIOR,
                );
                mk_child(
                    "BUTTON",
                    "面板自动收起",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD,
                    b0 + 26,
                    251,
                    36,
                    IDC_CLICK_OUTSIDE_CHK,
                );
                set_check(
                    IDC_CLICK_OUTSIDE_CHK,
                    state.config.capsule.click_outside_collapse,
                );
                mk_child(
                    "BUTTON",
                    "全屏应用时自动隐藏",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 271,
                    b0 + 26,
                    251,
                    36,
                    IDC_FS_CHK,
                );
                set_check(IDC_FS_CHK, state.config.capsule.hide_on_fullscreen);

                // ---- 页三：小屏（连接状态 / 方向与显示项目 / 刷新亮度与设备）----
                mk_child(
                    "STATIC",
                    "连接状态",
                    WINDOW_STYLE(0),
                    PAD,
                    90,
                    80,
                    18,
                    IDC_SCREEN_LBL_STATUS,
                );
                // 卡片右上角：圆点 + 状态小字（自绘，1s 定时器刷新）
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    PAD + CW - 260,
                    90,
                    260,
                    18,
                    IDC_SCREEN_STATUS,
                );
                // 当前小屏行：左侧自动识别说明，右侧 开屏 / 关屏 / 重连
                mk_child(
                    "STATIC",
                    "当前小屏",
                    WINDOW_STYLE(0),
                    PAD,
                    122,
                    72,
                    18,
                    IDC_SCREEN_LBL_CURRENT,
                );
                mk_child(
                    "STATIC",
                    "· 自动识别型号 / 分辨率",
                    WINDOW_STYLE(0),
                    PAD + 58,
                    122,
                    220,
                    18,
                    IDC_SCREEN_LBL_MODEL,
                );
                let screen_btns = [
                    ("开屏", 60, IDC_SCREEN_BTN_ON),
                    ("关屏", 60, IDC_SCREEN_BTN_OFF),
                    ("重连", 76, IDC_SCREEN_BTN_RE),
                ];
                let mut screen_btn_x = PAD + CW - (60 + 6 + 60 + 6 + 76);
                for (label, w, id) in screen_btns {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        screen_btn_x,
                        118,
                        w,
                        30,
                        id,
                    );
                    screen_btn_x += w + 6;
                }
                // 外接小屏（图灵智显）显示方向：卡二顶部整行四等分
                mk_child(
                    "STATIC",
                    "小屏方向",
                    WINDOW_STYLE(0),
                    PAD,
                    191,
                    124,
                    18,
                    IDC_SCREEN_LBL_DIR,
                );
                let dir_w = 130;
                for (i, label) in SCREEN_LABELS.iter().enumerate() {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        PAD + i as i32 * dir_w,
                        213,
                        dir_w,
                        32,
                        IDC_SCREEN_BASE + i,
                    );
                }
                let screen_idx = crate::config::SCREEN_ORIENTATIONS
                    .iter()
                    .position(|v| *v == state.config.screen.orientation)
                    .unwrap_or(0);
                set_check(IDC_SCREEN_BASE + screen_idx, true);
                mk_child(
                    "STATIC",
                    "显示项目",
                    WINDOW_STYLE(0),
                    PAD,
                    259,
                    80,
                    18,
                    IDC_SCREEN_LBL_ITEMS,
                );
                // 「显示项目」标题旁的 ⓘ：悬停查看与卡片开关的关系
                mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 60,
                    261,
                    16,
                    16,
                    IDC_HINT_ICON_BASE + 2,
                );
                mk_child(
                    "STATIC",
                    "点击标签切换显示",
                    WINDOW_STYLE(SS_RIGHT_STYLE),
                    PAD + CW - 260,
                    259,
                    260,
                    18,
                    IDC_SCREEN_ITEMS_HINT,
                );
                let screen_items = [
                    state.config.screen.cpu,
                    state.config.screen.memory,
                    state.config.screen.gpu,
                    state.config.screen.network,
                    state.config.screen.disk,
                ];
                // 5 个项目：单行 chip（图标 + 选中浅主色底 + 对勾）
                for (i, label) in SCREEN_ITEM_LABELS.iter().enumerate() {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        PAD + i as i32 * 102,
                        287,
                        96,
                        32,
                        IDC_SCREEN_ITEM_BASE + i,
                    );
                    set_check(IDC_SCREEN_ITEM_BASE + i, screen_items[i]);
                }

                // 卡三：刷新频率 / 亮度两列
                mk_child(
                    "STATIC",
                    "刷新频率",
                    WINDOW_STYLE(0),
                    PAD,
                    355,
                    100,
                    18,
                    IDC_SCREEN_LBL_REFRESH,
                );
                let refresh_idx = crate::config::SCREEN_INTERVALS
                    .iter()
                    .position(|v| *v == state.config.screen.interval)
                    .unwrap_or(1);
                let refresh_sel = mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD,
                    377,
                    250,
                    32,
                    IDC_SCREEN_REFRESH_SELECT,
                );
                SetWindowLongPtrW(refresh_sel, GWLP_USERDATA, refresh_idx as isize);
                // 亮度：无极滑条（10% ~ 100%），渲染端按百分比调暗整帧
                mk_child(
                    "STATIC",
                    "亮度",
                    WINDOW_STYLE(0),
                    PAD + 270,
                    355,
                    120,
                    18,
                    IDC_SCREEN_LBL_BRIGHT,
                );
                let bright = state.config.screen.brightness.clamp(10, 100);
                let bright_slider = mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 270,
                    377,
                    250,
                    32,
                    IDC_BRIGHT_SLIDER,
                );
                let _ = SetPropW(
                    bright_slider,
                    brightness_prop(),
                    HANDLE(bright as *mut c_void),
                );
                mk_child(
                    "STATIC",
                    &format!("{bright}%"),
                    WINDOW_STYLE(SS_RIGHT_STYLE),
                    PAD + CW - 60,
                    355,
                    60,
                    18,
                    IDC_BRIGHT_VALUE,
                );
                subclass_slider(bright_slider, brightness_slider_proc);
                // 小屏接在哪一端：设备插在 NAS 上时客户端无法自行判断（跨机器），
                // 由用户声明；选 NAS 端后本机让位，避免两端抢同一个串口。
                mk_child(
                    "STATIC",
                    "小屏接在",
                    WINDOW_STYLE(0),
                    PAD,
                    423,
                    124,
                    18,
                    IDC_SCREEN_LBL_POS,
                );
                // 「小屏接在」旁的 ⓘ：悬停查看 NAS 端说明
                mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 60,
                    424,
                    16,
                    16,
                    IDC_HINT_ICON_BASE + 5,
                );
                let pos_w = [82, 96];
                let mut pos_x = PAD + CW - 178;
                for (i, label) in SCREEN_POS_LABELS.iter().enumerate() {
                    mk_child(
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        pos_x,
                        416,
                        pos_w[i],
                        32,
                        IDC_SCREEN_POS_BASE + i,
                    );
                    pos_x += pos_w[i];
                }
                let pos_idx = crate::config::SCREEN_POSITIONS
                    .iter()
                    .position(|v| *v == state.config.screen.position)
                    .unwrap_or(0);
                set_check(IDC_SCREEN_POS_BASE + pos_idx, true);
                // 支持的小屏：放在卡片外的页脚说明
                mk_child(
                    "STATIC",
                    "支持的小屏",
                    WINDOW_STYLE(0),
                    PAD,
                    492,
                    120,
                    18,
                    IDC_SCREEN_LBL_SUPPORT_HEAD,
                );
                mk_child(
                    "STATIC",
                    "图灵智显 3.5 英寸 320×480",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    PAD,
                    514,
                    230,
                    28,
                    IDC_SCREEN_LBL_SUPPORT,
                );
                settings_refresh_screen_buttons(hwnd, &state.config.screen);

                // ---- 页三：胶囊主题（2 列滚动卡片，预览图按主题配色离屏绘制）----
                mk_child(
                    "STATIC",
                    "胶囊配色",
                    WINDOW_STYLE(0),
                    PAD,
                    78,
                    100,
                    18,
                    IDC_CAPTHEME_LBL,
                );
                let cap_themes = crate::theme::options();
                state.capsule_theme_count = cap_themes.len();
                let cap_view = mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(WS_CLIPCHILDREN.0),
                    PAD - 8,
                    96,
                    544,
                    486,
                    IDC_CAPTHEME_VIEW,
                );
                let cap_sb = mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_NOTIFY_STYLE),
                    748,
                    96,
                    12,
                    486,
                    IDC_CAPTHEME_SCROLL,
                );
                subclass_scrollbar(cap_sb, 0, capsule_theme_scroll_max(cap_themes.len()));
                // 两个滚动容器共用同一个子类化过程，原过程只记录一次。
                let old_view_proc =
                    SetWindowLongPtrW(cap_view, GWLP_WNDPROC, theme_view_proc as usize as isize);
                if THEME_VIEW_PROC == 0 {
                    THEME_VIEW_PROC = old_view_proc;
                }
                for (pos, (_, label)) in cap_themes.iter().enumerate() {
                    let _ = mk_in(
                        cap_view,
                        "BUTTON",
                        label,
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        8 + (pos % 2) as i32 * 272,
                        (pos / 2) as i32 * 216,
                        256,
                        SCREEN_THEME_CARD_TOTAL_H,
                        IDC_CAPTHEME_CARD_BASE + pos,
                    );
                }
                set_capsule_theme_cards(hwnd, &state.config.capsule.theme);

                // ---- 页五：小屏主题（2×2 卡片，选中蓝框 + 圆形对勾）----
                mk_child(
                    "STATIC",
                    "小屏配色",
                    WINDOW_STYLE(0),
                    PAD,
                    78,
                    100,
                    18,
                    IDC_SCREEN_LBL_COLOR,
                );
                mk_child(
                    "BUTTON",
                    "",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    PAD + 60,
                    79,
                    16,
                    16,
                    IDC_HINT_ICON_BASE + 3,
                );
                // 当前主题不在内置列表（自定义主题）时，所有卡片都不选中，
                // 这样保存设置不会被默默改回 dark。
                let theme_idx = crate::config::SCREEN_THEMES
                    .iter()
                    .position(|v| *v == state.config.screen.theme);
                // 可滚动容器：卡片是它的子窗口，超出部分自动裁剪，不会盖住页头和底部按钮
                let theme_view = mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(WS_CLIPCHILDREN.0),
                    PAD - 8,
                    96,
                    544,
                    486,
                    IDC_THEME_VIEW,
                );
                // 右侧自绘垂直滚动条：内容高 634，可视 486，最大偏移 148
                let theme_sb = mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_NOTIFY_STYLE),
                    748,
                    96,
                    12,
                    486,
                    IDC_THEME_SCROLL,
                );
                subclass_scrollbar(theme_sb, 1, THEME_SCROLL_MAX);
                // 子类化容器：把卡片的绘制 / 点击 / 滚轮消息转回设置窗。
                // 胶囊主题页的容器已先记下原过程（同为 STATIC 过程），这里不覆盖。
                let old_view_proc =
                    SetWindowLongPtrW(theme_view, GWLP_WNDPROC, theme_view_proc as usize as isize);
                if THEME_VIEW_PROC == 0 {
                    THEME_VIEW_PROC = old_view_proc;
                }
                for (pos, theme_pos) in THEME_CARD_ORDER.iter().enumerate() {
                    let _ = mk_in(
                        theme_view,
                        "BUTTON",
                        SCREEN_THEME_LABELS[*theme_pos],
                        WINDOW_STYLE(BS_OWNERDRAW as u32),
                        8 + (pos % 2) as i32 * 272,
                        (pos / 2) as i32 * 216,
                        256,
                        SCREEN_THEME_CARD_TOTAL_H,
                        IDC_SCREEN_THEME_CARD_BASE + pos,
                    );
                    set_check(
                        IDC_SCREEN_THEME_CARD_BASE + pos,
                        Some(*theme_pos) == theme_idx,
                    );
                }

                // ---- 页六：关于（hero + 2×2 信息卡片）----
                let about_logo = mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_ICON_STYLE | SS_CENTERIMAGE_STYLE),
                    224,
                    98,
                    64,
                    64,
                    IDC_ABOUT_LOGO,
                );
                let about_icon = app_icon_at(64);
                if !about_icon.is_invalid() {
                    let _ = SendMessageW(
                        about_logo,
                        STM_SETIMAGE_MSG,
                        WPARAM(IMAGE_ICON_TYPE),
                        LPARAM(about_icon.0 as isize),
                    );
                }
                let about_name = mk_child(
                    "STATIC",
                    "核桃胶囊",
                    WINDOW_STYLE(SS_LEFT_STYLE),
                    304,
                    100,
                    420,
                    30,
                    IDC_ABOUT_NAME,
                );
                if !state.about_title_font.is_invalid() {
                    let _ = SendMessageW(
                        about_name,
                        WM_SETFONT,
                        WPARAM(state.about_title_font.0 as usize),
                        LPARAM(1),
                    );
                }
                // hero meta：版本药丸 + 竖分隔线 + 作者 + 竖分隔线 + 官方网站
                mk_child(
                    "STATIC",
                    &format!("v{}", env!("CARGO_PKG_VERSION")),
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    304,
                    130,
                    72,
                    22,
                    IDC_ABOUT_VERSION,
                );
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    386,
                    135,
                    1,
                    12,
                    IDC_ABOUT_META_SEP,
                );
                mk_child(
                    "STATIC",
                    "作者：蓝胖纸",
                    WINDOW_STYLE(SS_LEFT_STYLE),
                    397,
                    130,
                    90,
                    22,
                    IDC_ABOUT_AUTHOR,
                );
                mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    495,
                    135,
                    1,
                    12,
                    IDC_ABOUT_BLOG_SEP,
                );
                mk_child(
                    "STATIC",
                    ABOUT_BLOG_URL,
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE | SS_NOTIFY_STYLE),
                    505,
                    130,
                    232,
                    22,
                    IDC_ABOUT_SITE_LINK,
                );
                // 2×2 卡片：更新状态 / 产品定位 / 官方网站 / 问题反馈
                mk_child(
                    "STATIC",
                    "更新状态",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    215,
                    213,
                    240,
                    14,
                    IDC_ABOUT_LBL_UPDATE,
                );
                mk_child(
                    "STATIC",
                    &crate::update::display_text(),
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE | SS_NOTIFY_STYLE),
                    215,
                    236,
                    240,
                    20,
                    IDC_ABOUT_UPDATE,
                );
                mk_child(
                    "STATIC",
                    "产品定位",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    497,
                    213,
                    240,
                    14,
                    IDC_ABOUT_LBL_POSITION,
                );
                mk_child(
                    "STATIC",
                    "让 NAS 状态一目了然",
                    WINDOW_STYLE(SS_LEFT_STYLE),
                    497,
                    236,
                    240,
                    20,
                    IDC_ABOUT_HINT,
                );
                mk_child(
                    "STATIC",
                    "官方网站",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    215,
                    303,
                    240,
                    14,
                    IDC_ABOUT_LBL_BLOG,
                );
                mk_child(
                    "STATIC",
                    ABOUT_WEBSITE_URL,
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE | SS_NOTIFY_STYLE),
                    215,
                    326,
                    240,
                    20,
                    IDC_ABOUT_BLOG,
                );
                mk_child(
                    "STATIC",
                    "问题反馈",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    497,
                    303,
                    240,
                    14,
                    IDC_ABOUT_LBL_QQ,
                );
                mk_child(
                    "STATIC",
                    "QQ 群 2153084440",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE | SS_NOTIFY_STYLE),
                    497,
                    326,
                    240,
                    20,
                    IDC_ABOUT_QQ,
                );
                // 复制群号：隐藏 EDIT 承接 WM_COPY（不新增依赖）
                let clip_edit = mk_child(
                    "EDIT",
                    "2153084440",
                    WINDOW_STYLE(0),
                    0,
                    0,
                    10,
                    10,
                    IDC_ABOUT_CLIP_EDIT,
                );
                if !clip_edit.is_invalid() {
                    let _ = ShowWindow(clip_edit, SW_HIDE);
                }

                // ---- 底部按钮（右下角：取消＝浅灰，确定＝蓝实心，均自绘）----
                let btn_w = 96;
                let ok_x = SETTINGS_CLIENT_W - 28 - btn_w;
                let cancel_x = ok_x - 12 - btn_w;
                mk_child(
                    "BUTTON",
                    "取消",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    cancel_x,
                    btn_y,
                    btn_w,
                    30,
                    2,
                ); // IDCANCEL
                mk_child(
                    "BUTTON",
                    "确定",
                    WINDOW_STYLE(BS_OWNERDRAW as u32),
                    ok_x,
                    btn_y,
                    btn_w,
                    30,
                    1,
                ); // IDOK

                // 说明气泡：最后创建，保证盖在其他控件之上（默认隐藏）
                let tip = mk_child(
                    "STATIC",
                    "",
                    WINDOW_STYLE(SS_OWNERDRAW_STYLE),
                    0,
                    0,
                    TOOLTIP_W,
                    44,
                    IDC_TOOLTIP,
                );
                let _ = ShowWindow(tip, SW_HIDE);

                apply_settings_label_fonts(hwnd, state.label_font);
                // 建完控件先只显示当前页（连接），其余页隐藏
                settings_show_page(hwnd, state.settings_tab);
                settings_apply_page_header(hwnd, state.settings_tab);
                // 自绘按钮挂鼠标跟踪，补上悬停/按下的交互反馈
                subclass_round_buttons(hwnd);
                subclass_hint_icons(hwnd);
                subclass_inputs(hwnd);
                // 小屏连接状态：先填一次，再每秒刷新（脚本 2s 一帧心跳）
                settings_update_screen_status(hwnd, &state.config.screen);
                settings_update_account_status(hwnd, state);
                settings_update_conn_status(hwnd, state);
                let _ = SetTimer(hwnd, IDT_SETTINGS_STATUS, 1000, None);
                LRESULT(0)
            }
            // 小屏连接状态：定时读脚本心跳刷新，切页时也立刻刷一次
            WM_TIMER if wparam.0 == IDT_SETTINGS_STATUS => {
                settings_update_screen_status(hwnd, &state.config.screen);
                settings_update_conn_status(hwnd, state);
                settings_refresh_fnos_device(hwnd, state);
                refresh_about_update(hwnd);
                LRESULT(0)
            }
            // 「测试连接」/ 浏览器确权完成：服务器卡片右上角同步显示结果
            WM_SETTINGS_TEST_DONE => {
                let purpose = state.bridge_pending;
                state.bridge_pending = 0;
                match wparam.0 {
                    3 => {
                        // 飞牛网关登录态过期（典型表现是返回 200 invalid token）：
                        // 丢弃安全存储里的旧会话，提示用户点击「飞牛账号登录」重新登录。
                        let _ = crate::secure_store::clear();
                        state.config.nas.gateway_cookie.clear();
                        state.config.nas.gateway_token.clear();
                        let _ = crate::config::save(&state.config);
                        state.account_status = AccountStatus::Expired;
                        state.account_note = None;
                        set_dlg_text(
                            hwnd,
                            IDC_TEST_RESULT as i32,
                            "NAS 账号授权已过期，请点击「重新授权」",
                        );
                    }
                    1 => {
                        if purpose == FNOS_PURPOSE_SAVE {
                            let addr_text = get_dlg_text(hwnd, IDC_ADDR_EDIT as i32);
                            let token_text = get_dlg_text(hwnd, IDC_TOKEN_EDIT as i32);
                            if settings_apply_and_reconnect(state, hwnd, &addr_text, &token_text) {
                                let _ = DestroyWindow(hwnd);
                            }
                        } else {
                            let addr_text = get_dlg_text(hwnd, IDC_ADDR_EDIT as i32);
                            let mut probe = state.config.nas.clone();
                            let unsaved = probe.set_addr(&addr_text)
                                && probe.addr() != state.config.nas.addr();
                            let msg = if unsaved {
                                "测试连接成功，点击「确定」保存并连接"
                            } else {
                                "测试连接成功"
                            };
                            set_dlg_text(hwnd, IDC_TEST_RESULT as i32, msg);
                        }
                    }
                    _ => {
                        let msg = BRIDGE_TEST_MSG
                            .lock()
                            .ok()
                            .and_then(|mut g| g.take())
                            .unwrap_or_else(|| {
                                "连接失败：请核对配对令牌，或检查 NAS 地址与网络".to_string()
                            });
                        set_dlg_text(hwnd, IDC_TEST_RESULT as i32, &msg);
                    }
                }
                settings_update_account_status(hwnd, state);
                settings_update_conn_status(hwnd, state);
                LRESULT(0)
            }
            // 「已复制」气泡到点消失
            WM_TIMER if wparam.0 == IDT_ABOUT_COPIED => {
                let _ = KillTimer(hwnd, IDT_ABOUT_COPIED);
                state.about_copied_until = None;
                if let Ok(btn) = GetDlgItem(hwnd, IDC_ABOUT_QQ as i32) {
                    let _ = InvalidateRect(btn, None, TRUE);
                }
                LRESULT(0)
            }
            // 透明度滑条被拖动：即时预览（不写盘）；松手后由 WM_SETTINGS_OPACITY_DONE 落盘
            WM_SETTINGS_OPACITY => {
                apply_settings_preview(state, hwnd);
                LRESULT(0)
            }
            // 透明度滑条松手：立即保存并生效
            WM_SETTINGS_OPACITY_DONE => {
                settings_commit_options(state, hwnd);
                LRESULT(0)
            }
            // 亮度滑条拖动：百分比文字已由滑条更新，松手再统一落盘
            WM_SETTINGS_BRIGHTNESS => LRESULT(0),
            WM_SETTINGS_BRIGHTNESS_DONE => {
                settings_commit_options(state, hwnd);
                LRESULT(0)
            }
            // 悬停说明图标：显示 / 收起气泡
            // 主题页滚动：自绘滚动条拖动 / 点击空白 / 滚轮
            WM_SETTINGS_CAPTHEME_SCROLL => {
                apply_capsule_theme_scroll(state, hwnd, wparam.0 as i32);
                LRESULT(0)
            }
            WM_SETTINGS_THEME_SCROLL => {
                apply_theme_scroll(state, hwnd, wparam.0 as i32);
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) as i16) as i32;
                let step = if delta > 0 { -40 } else { 40 };
                match state.settings_tab {
                    2 => {
                        let next = state.capsule_theme_scroll + step;
                        apply_capsule_theme_scroll(state, hwnd, next);
                    }
                    4 => {
                        let next = state.theme_scroll + step;
                        apply_theme_scroll(state, hwnd, next);
                    }
                    _ => {}
                }
                LRESULT(0)
            }
            WM_SETTINGS_HINT_SHOW => {
                settings_show_hint(state, hwnd, wparam.0);
                LRESULT(0)
            }
            WM_SETTINGS_HINT_HIDE => {
                settings_hide_hint(state, hwnd);
                LRESULT(0)
            }
            // 背景：左侧浅灰导航栏 + 右侧白色内容卡 + 1px 分隔线
            WM_ERASEBKGND => {
                let hdc = HDC(wparam.0 as *mut c_void);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let side = RECT {
                    left: 0,
                    top: 0,
                    right: SETTINGS_SIDEBAR_W,
                    bottom: rc.bottom,
                };
                let _ = FillRect(hdc, &side, cached_brush("set_side", set_side_bg()));
                let card = RECT {
                    left: SETTINGS_SIDEBAR_W,
                    top: 0,
                    right: rc.right,
                    bottom: rc.bottom,
                };
                let _ = FillRect(hdc, &card, cached_brush("set_card", set_card_bg()));
                settings_draw_cards(hdc, state.settings_tab);
                settings_draw_chrome(hdc);
                let line = RECT {
                    left: SETTINGS_SIDEBAR_W,
                    top: 0,
                    right: SETTINGS_SIDEBAR_W + 1,
                    bottom: rc.bottom,
                };
                let _ = FillRect(hdc, &line, cached_brush("set_line", set_line()));
                LRESULT(1)
            }
            // 侧栏用侧栏底色；内容区：分组小标题与提示行用灰、博客链接用蓝、其余深灰
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(wparam.0 as *mut c_void);
                let ctl = HWND(lparam.0 as *mut c_void);
                let _ = SetBkMode(hdc, TRANSPARENT);
                let same = |id: usize| GetDlgItem(hwnd, id as i32).ok() == Some(ctl);
                if same(IDC_SIDEBAR_TITLE) || same(IDC_SIDEBAR_NAME) || same(IDC_SIDEBAR_VERSION) {
                    let color = if same(IDC_SIDEBAR_NAME) {
                        set_text()
                    } else {
                        set_hint()
                    };
                    let _ = SetTextColor(hdc, color);
                    return LRESULT(cached_brush("set_side", set_side_bg()).0 as isize);
                }
                // 关于页 hero 里的文字：底色跟着浅青 hero 走，不能铺白
                if same(IDC_ABOUT_NAME) || same(IDC_ABOUT_AUTHOR) {
                    let _ = SetTextColor(
                        hdc,
                        if same(IDC_ABOUT_NAME) {
                            set_text()
                        } else {
                            set_text2()
                        },
                    );
                    return LRESULT(
                        cached_brush("set_about_hero", settings_rgb(0xF1, 0xF8, 0xF6)).0 as isize,
                    );
                }
                if same(IDC_CARDS_HINT_RIGHT)
                    || same(IDC_SCREEN_LBL_MODEL)
                    || same(IDC_SCREEN_ITEMS_HINT)
                    || same(IDC_FNOS_DESC2)
                {
                    let _ = SetTextColor(hdc, set_hint_light());
                    return LRESULT(cached_brush("set_card", set_card_bg()).0 as isize);
                }
                let is_text2 = same(IDC_CONN_LBL_ADDR)
                    || same(IDC_CONN_LBL_TOKEN)
                    || same(IDC_CAP_LBL_OPACITY)
                    || same(IDC_CAP_LBL_ORIENT)
                    || same(IDC_CAP_LBL_STYLE)
                    || same(IDC_ABOUT_AUTHOR);
                let is_link =
                    same(IDC_ABOUT_BLOG) || same(IDC_ABOUT_SITE_LINK) || same(IDC_ABOUT_UPDATE);
                let is_hint = same(IDC_SEC_CONN)
                    || same(IDC_SEC_FNOS)
                    || same(IDC_SEC_CARDS)
                    || same(IDC_CONN_LBL_UI)
                    || same(IDC_FNOS_DETAIL)
                    || same(IDC_CAP_LBL_LOOK)
                    || same(IDC_CAP_LBL_BEHAVIOR)
                    || same(IDC_SCREEN_LBL_COLOR)
                    || same(IDC_CAPTHEME_LBL)
                    || same(IDC_CARDS_HINT)
                    || same(IDC_OPACITY_VALUE)
                    || same(IDC_SCREEN_STATUS)
                    || same(IDC_ABOUT_VERSION)
                    || same(IDC_ABOUT_HINT)
                    || same(IDC_ABOUT_LBL_UPDATE)
                    || same(IDC_ABOUT_LBL_POSITION)
                    || same(IDC_ABOUT_LBL_BLOG)
                    || same(IDC_ABOUT_LBL_QQ)
                    || same(IDC_SCREEN_LBL_SUPPORT_HEAD);
                let _ = SetTextColor(
                    hdc,
                    if is_link {
                        set_teal()
                    } else if is_hint {
                        set_hint()
                    } else if is_text2 {
                        set_text2()
                    } else {
                        set_text()
                    },
                );
                LRESULT(cached_brush("set_card", set_card_bg()).0 as isize)
            }
            // 地址 / 令牌输入框：自绘圆角描边，这里只给底色，方角由子类过程补圆
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                let _ = SetBkColor(hdc, set_input_bg());
                let _ = SetTextColor(hdc, set_text());
                LRESULT(cached_brush("set_input", set_input_bg()).0 as isize)
            }
            // 自绘：左侧导航项 + 底部按钮（墨绿主按钮 / 浅灰次按钮）
            WM_DRAWITEM => {
                let dis = &*(lparam.0 as *const SettingsDrawItem);
                let rc = dis.rc_item;
                let id = dis.ctl_id as usize;

                // ---- 说明图标 ⓘ ----
                if hint_index(id).is_some() {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                    blit_ctl_bitmap(
                        dis.hdc,
                        ctl_bitmap(w, h, CTL_KIND_INFO),
                        rc.left,
                        rc.top,
                        w,
                        h,
                    );
                    return LRESULT(1);
                }

                // ---- 说明气泡 ----
                if id == IDC_TOOLTIP {
                    if let Some(text) = HINT_TEXTS.get(state.settings_hint_on) {
                        draw_tooltip(dis.hdc, rc, text, state.settings_font);
                    }
                    return LRESULT(1);
                }

                // ---- 关于页：版本药丸 / hero 竖分隔线 ----
                if id == IDC_ABOUT_VERSION {
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    draw_about_pill(dis.hdc, rc, &text, state.label_font);
                    return LRESULT(1);
                }
                if id == IDC_ABOUT_META_SEP || id == IDC_ABOUT_BLOG_SEP {
                    let _ = FillRect(
                        dis.hdc,
                        &rc,
                        cached_brush("set_about_hero", settings_rgb(0xF1, 0xF8, 0xF6)),
                    );
                    let _ = FillRect(
                        dis.hdc,
                        &rc,
                        cached_brush("set_about_meta_sep", settings_rgb(0xD8, 0xDE, 0xE5)),
                    );
                    return LRESULT(1);
                }

                // ---- 关于页：2×2 卡片小标题（图标 + 文字）----
                if id == IDC_ABOUT_LBL_UPDATE {
                    draw_about_label(dis.hdc, rc, "更新状态", 0, state.label_font);
                    return LRESULT(1);
                }
                if id == IDC_ABOUT_LBL_POSITION {
                    draw_about_label(dis.hdc, rc, "产品定位", 1, state.label_font);
                    return LRESULT(1);
                }
                if id == IDC_ABOUT_LBL_BLOG {
                    draw_about_label(dis.hdc, rc, "官方网站", 2, state.label_font);
                    return LRESULT(1);
                }
                if id == IDC_ABOUT_LBL_QQ {
                    draw_about_label(dis.hdc, rc, "问题反馈", 3, state.label_font);
                    return LRESULT(1);
                }

                // ---- 关于页：更新状态 / 博客 / 问题反馈 ----
                if id == IDC_ABOUT_UPDATE {
                    let mut buf = [0u16; 160];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    draw_about_update(dis.hdc, rc, &text, state.settings_font, state.label_font);
                    return LRESULT(1);
                }
                if id == IDC_ABOUT_BLOG {
                    let mut buf = [0u16; 160];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    draw_about_blog(dis.hdc, rc, &text, state.settings_font);
                    return LRESULT(1);
                }
                if id == IDC_ABOUT_SITE_LINK {
                    let mut buf = [0u16; 160];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    draw_about_hero_link(dis.hdc, rc, "博客", &text, state.settings_font);
                    return LRESULT(1);
                }
                if id == IDC_ABOUT_QQ {
                    let mut buf = [0u16; 160];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    draw_about_qq(dis.hdc, rc, &text, state.settings_font);
                    let copied = state
                        .about_copied_until
                        .map_or(false, |t| Instant::now() < t);
                    if copied {
                        draw_about_copied(dis.hdc, rc, state.settings_font);
                    }
                    return LRESULT(1);
                }

                // ---- 飞牛账号状态：圆点 + 右对齐状态文字（与服务器卡片右上角同款） ----
                if id == IDC_FNOS_STATUS {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    let (dot_key, dot, txt) = match text.as_str() {
                        "已授权" => ("set_dot_ok", set_ok(), set_teal()),
                        "正在授权…" | "正在验证…" => {
                            ("set_dot_accent", set_teal(), set_text2())
                        }
                        "授权已失效" => (
                            "set_dot_bad",
                            settings_rgb(0xD9, 0x4A, 0x4A),
                            settings_rgb(0xC0, 0x39, 0x39),
                        ),
                        "无法验证" => {
                            ("set_dot_warn", settings_rgb(0xD9, 0x9A, 0x2B), set_text2())
                        }
                        _ => ("set_dot_idle", settings_rgb(0xB6, 0xBD, 0xC7), set_hint()),
                    };
                    if !state.strong_font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(state.strong_font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let mut size = SIZE::default();
                    let _ = GetTextExtentPoint32W(dis.hdc, &buf[..n], &mut size);
                    let cy = (rc.top + rc.bottom) / 2;
                    let dot_cx = rc.right - size.cx - 12;
                    if text == "已授权" {
                        let old_brush = SelectObject(
                            dis.hdc,
                            HGDIOBJ(cached_brush("set_ok_soft", set_ok_soft()).0),
                        );
                        let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                        let _ = Ellipse(dis.hdc, dot_cx - 7, cy - 7, dot_cx + 7, cy + 7);
                        let _ = SelectObject(dis.hdc, old_brush);
                        let _ = SelectObject(dis.hdc, old_pen);
                    }
                    let old_brush = SelectObject(dis.hdc, HGDIOBJ(cached_brush(dot_key, dot).0));
                    let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                    let _ = Ellipse(dis.hdc, dot_cx - 3, cy - 3, dot_cx + 4, cy + 4);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                    let _ = SetTextColor(dis.hdc, txt);
                    let mut trc = rc;
                    trc.left = dot_cx + 4;
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let mut draw_buf = buf[..n].to_vec();
                    let _ = DrawTextW(dis.hdc, &mut draw_buf, &mut trc, fmt);
                    return LRESULT(1);
                }

                // ---- 已授权身份块：飞牛圆形标识 + NAS 设备名（整体水平居中） ----
                if id == IDC_FNOS_IDENTITY {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 160];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let wide = buf[..n].to_vec();
                    if !state.fnos_name_font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(state.fnos_name_font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let mut size = SIZE::default();
                    if !wide.is_empty() {
                        let _ = GetTextExtentPoint32W(dis.hdc, &wide, &mut size);
                    }
                    let logo = 46;
                    let gap = 12;
                    let total = logo + gap + size.cx;
                    let x0 = rc.left + ((rc.right - rc.left) - total) / 2;
                    let cy = (rc.top + rc.bottom) / 2;
                    blit_ctl_bitmap_alpha(
                        dis.hdc,
                        ctl_bitmap_alpha(logo, logo, CTL_KIND_FNOS_LOGO),
                        x0,
                        cy - logo / 2,
                        logo,
                        logo,
                    );
                    let _ = SetTextColor(dis.hdc, set_text());
                    let mut trc = RECT {
                        left: x0 + logo + gap,
                        top: rc.top,
                        right: rc.right,
                        bottom: rc.bottom,
                    };
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let mut draw_buf = wide;
                    let _ = DrawTextW(dis.hdc, &mut draw_buf, &mut trc, fmt);
                    return LRESULT(1);
                }

                // ---- 服务器 / 小屏卡片右上角状态：圆点 + 小字 ----
                if id == IDC_CONN_STATUS || id == IDC_SCREEN_STATUS {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let text = String::from_utf16_lossy(&buf[..n]);
                    let (dot_key, dot, txt) = match text.as_str() {
                        "已连接"
                        | "由 NAS 端驱动（本机不占用设备）"
                        | "连接成功"
                        | "局域网连接"
                        | "公网连接" => ("set_dot_ok", set_ok(), set_teal()),
                        "令牌错误"
                        | "登录已失效"
                        | "未连接（请检查 USB）"
                        | "连接失败"
                        | "NAS 已关闭外网连接" => (
                            "set_dot_bad",
                            settings_rgb(0xD9, 0x4A, 0x4A),
                            settings_rgb(0xC0, 0x39, 0x39),
                        ),
                        "重连中" | "已启用（等待小屏）" | "需要飞牛登录" | "正在连接" => {
                            ("set_dot_warn", settings_rgb(0xD9, 0x9A, 0x2B), set_text2())
                        }
                        _ => ("set_dot_idle", settings_rgb(0xB6, 0xBD, 0xC7), set_hint()),
                    };
                    if !state.strong_font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(state.strong_font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let mut size = SIZE::default();
                    let _ = GetTextExtentPoint32W(dis.hdc, &buf[..n], &mut size);
                    let cy = (rc.top + rc.bottom) / 2;
                    let dot_cx = rc.right - size.cx - 12;
                    // 在线：绿点外加一圈浅绿柔光
                    if matches!(text.as_str(), "已连接" | "局域网连接" | "公网连接") {
                        let old_brush = SelectObject(
                            dis.hdc,
                            HGDIOBJ(cached_brush("set_ok_soft", set_ok_soft()).0),
                        );
                        let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                        let _ = Ellipse(dis.hdc, dot_cx - 7, cy - 7, dot_cx + 7, cy + 7);
                        let _ = SelectObject(dis.hdc, old_brush);
                        let _ = SelectObject(dis.hdc, old_pen);
                    }
                    let old_brush = SelectObject(dis.hdc, HGDIOBJ(cached_brush(dot_key, dot).0));
                    let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                    let _ = Ellipse(dis.hdc, dot_cx - 3, cy - 3, dot_cx + 4, cy + 4);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                    let _ = SetTextColor(dis.hdc, txt);
                    let mut trc = rc;
                    trc.left = dot_cx + 4;
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let mut draw_buf = buf[..n].to_vec();
                    let _ = DrawTextW(dis.hdc, &mut draw_buf, &mut trc, fmt);
                    return LRESULT(1);
                }

                // ---- 信息条：浅青底 + ⓘ + 说明 ----
                if id == IDC_CARDS_HINT {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let old_brush = SelectObject(
                        dis.hdc,
                        HGDIOBJ(cached_brush("set_info_bar", settings_rgb(0xF1, 0xF7, 0xF6)).0),
                    );
                    let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                    let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 16, 16);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                    let d = 13;
                    blit_ctl_bitmap_alpha(
                        dis.hdc,
                        ctl_bitmap_alpha(d, d, CTL_KIND_INFO),
                        rc.left + 9,
                        (rc.top + rc.bottom - d) / 2,
                        d,
                        d,
                    );
                    let mut buf = [0u16; 160];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    if !state.label_font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(state.label_font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let _ = SetTextColor(dis.hdc, settings_rgb(0x4F, 0x6B, 0x68));
                    let mut text = buf[..n].to_vec();
                    let mut trc = RECT {
                        left: rc.left + 9 + d + 6,
                        top: rc.top,
                        right: rc.right - 9,
                        bottom: rc.bottom,
                    };
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
                    return LRESULT(1);
                }

                // ---- 支持的小屏：浅主色药丸 + 绿点 + 名称 / 分辨率 ----
                if id == IDC_SCREEN_LBL_SUPPORT {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let old_brush = SelectObject(
                        dis.hdc,
                        HGDIOBJ(cached_brush("set_support_bg", set_accent_soft()).0),
                    );
                    let old_pen = SelectObject(
                        dis.hdc,
                        HGDIOBJ(cached_pen("set_support_line", set_btn_primary_line()).0),
                    );
                    let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 16, 16);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                    let cy = (rc.top + rc.bottom) / 2;
                    let old_brush =
                        SelectObject(dis.hdc, HGDIOBJ(cached_brush("set_ok", set_ok()).0));
                    let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                    let _ = Ellipse(dis.hdc, rc.left + 10, cy - 3, rc.left + 17, cy + 4);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                    if !state.label_font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(state.label_font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let mut name: Vec<u16> = "图灵智显 3.5 英寸".encode_utf16().collect();
                    let mut size = SIZE::default();
                    let _ = GetTextExtentPoint32W(dis.hdc, &name, &mut size);
                    let mut trc = RECT {
                        left: rc.left + 23,
                        top: rc.top,
                        right: rc.left + 23 + size.cx + 2,
                        bottom: rc.bottom,
                    };
                    let _ = SetTextColor(dis.hdc, set_teal());
                    let _ = DrawTextW(dis.hdc, &mut name, &mut trc, fmt);
                    let mut res: Vec<u16> = "320×480".encode_utf16().collect();
                    let mut trc2 = RECT {
                        left: rc.left + 23 + size.cx + 8,
                        top: rc.top,
                        right: rc.right - 10,
                        bottom: rc.bottom,
                    };
                    let _ = SetTextColor(dis.hdc, settings_rgb(0x5E, 0x8C, 0x86));
                    let _ = DrawTextW(dis.hdc, &mut res, &mut trc2, fmt);
                    return LRESULT(1);
                }

                // ---- 1px 分隔线（SS_OWNERDRAW 静态控件）----
                if id == IDC_HEAD_SEP {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_line", set_line()));
                    return LRESULT(1);
                }

                // ---- 外观卡内的行间细线 ----
                if id == IDC_CAP_ROWSEP1 || id == IDC_CAP_ROWSEP2 {
                    let _ = FillRect(
                        dis.hdc,
                        &rc,
                        cached_brush("set_line_soft", settings_rgb(0xF0, 0xF2, 0xF5)),
                    );
                    return LRESULT(1);
                }

                // ---- 小屏刷新间隔自绘选择框 ----
                if id == IDC_SCREEN_REFRESH_SELECT {
                    let raw = GetWindowLongPtrW(dis._hwnd_item, GWLP_USERDATA);
                    let idx = if raw >= 0 {
                        (raw as usize).min(SCREEN_REFRESH_LABELS.len() - 1)
                    } else {
                        1
                    };
                    draw_select(dis.hdc, rc, SCREEN_REFRESH_LABELS[idx], state.settings_font);
                    return LRESULT(1);
                }

                // ---- 透明度滑条 ----
                if id == IDC_OPACITY_SLIDER {
                    draw_opacity_slider(dis.hdc, rc, opacity_per_mille(hwnd));
                    return LRESULT(1);
                }
                // ---- 小屏亮度滑条 ----
                if id == IDC_BRIGHT_SLIDER {
                    draw_level_slider(
                        dis.hdc,
                        rc,
                        brightness_percent(hwnd),
                        BRIGHT_MIN,
                        BRIGHT_MAX,
                    );
                    return LRESULT(1);
                }

                // ---- 显示模式卡片（胶囊 / 三环 / 小屏）----
                if (IDC_SCREEN_MODE_BASE..IDC_SCREEN_MODE_BASE + SCREEN_MODE_LABELS.len())
                    .contains(&id)
                {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let label = String::from_utf16_lossy(&buf[..n]);
                    draw_mode_card(
                        dis.hdc,
                        rc,
                        &label,
                        ctl_checked(dis._hwnd_item),
                        id - IDC_SCREEN_MODE_BASE,
                        state.settings_font,
                    );
                    return LRESULT(1);
                }

                // ---- 小屏主题卡片（3×2）----
                if (IDC_SCREEN_THEME_CARD_BASE..IDC_SCREEN_THEME_CARD_BASE + THEME_CARD_ORDER.len())
                    .contains(&id)
                {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let label = String::from_utf16_lossy(&buf[..n]);
                    draw_screen_theme_card(
                        dis.hdc,
                        rc,
                        &label,
                        ctl_checked(dis._hwnd_item),
                        THEME_CARD_ORDER
                            .get(id - IDC_SCREEN_THEME_CARD_BASE)
                            .copied()
                            .unwrap_or(0),
                        state.settings_font,
                    );
                    return LRESULT(1);
                }

                // ---- 胶囊主题卡片（动态数量）----
                if (IDC_CAPTHEME_CARD_BASE..IDC_CAPTHEME_CARD_BASE + state.capsule_theme_count)
                    .contains(&id)
                {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let label = String::from_utf16_lossy(&buf[..n]);
                    let theme_id =
                        crate::ui::theme_preview::theme_id_for_card(id - IDC_CAPTHEME_CARD_BASE)
                            .unwrap_or_else(|| "light".to_string());
                    draw_capsule_theme_card(
                        dis.hdc,
                        rc,
                        &label,
                        ctl_checked(dis._hwnd_item),
                        &theme_id,
                        state.settings_font,
                    );
                    return LRESULT(1);
                }

                // ---- 页头「恢复默认」：纯文字按钮，悬停给一层浅蓝底 ----
                if id == IDC_PAGE_RESET {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    if HOT_BTN.load(Ordering::Relaxed) == id {
                        let old_brush = SelectObject(
                            dis.hdc,
                            HGDIOBJ(cached_brush("set_hover_soft", set_hover_soft()).0),
                        );
                        let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                        let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
                        let _ = SelectObject(dis.hdc, old_brush);
                        let _ = SelectObject(dis.hdc, old_pen);
                    }
                    if !state.settings_font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(state.settings_font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let _ = SetTextColor(dis.hdc, set_hint());
                    let mut text: Vec<u16> = "恢复默认".encode_utf16().collect();
                    let mut trc = rc;
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
                    return LRESULT(1);
                }

                // ---- 胶囊页卡片格（3 列）----
                if (IDC_CARD_BASE..IDC_CARD_BASE + CARD_COUNT).contains(&id) {
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let label = String::from_utf16_lossy(&buf[..n]);
                    draw_card_tile(
                        dis.hdc,
                        rc,
                        &label,
                        ctl_checked(dis._hwnd_item),
                        state.settings_font,
                    );
                    return LRESULT(1);
                }

                // ---- 小屏显示项目 chip ----
                if (IDC_SCREEN_ITEM_BASE..IDC_SCREEN_ITEM_BASE + SCREEN_ITEM_COUNT).contains(&id) {
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let label = String::from_utf16_lossy(&buf[..n]);
                    draw_chip(
                        dis.hdc,
                        rc,
                        &label,
                        ctl_checked(dis._hwnd_item),
                        state.settings_font,
                    );
                    return LRESULT(1);
                }

                // ---- 开关行（行为两项）----
                if is_switch_id(id) {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let label = String::from_utf16_lossy(&buf[..n]);
                    draw_switch_row(
                        dis.hdc,
                        rc,
                        &label,
                        ctl_checked(dis._hwnd_item),
                        state.settings_font,
                    );
                    return LRESULT(1);
                }

                // ---- 分段控件（主题 / 透明度 / 方向 / 样式 / 小屏方向 / 显示模式）----
                if segment_group(id).is_some() {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let mut buf = [0u16; 64];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let label = String::from_utf16_lossy(&buf[..n]);
                    let checked = ctl_checked(dis._hwnd_item);
                    // 设计稿：选中项白底 + 深色加粗字，未选中灰字
                    let font = if checked && !state.strong_font.is_invalid() {
                        state.strong_font
                    } else {
                        state.settings_font
                    };
                    draw_segment(dis.hdc, rc, &label, checked, font, id);
                    return LRESULT(1);
                }

                // ---- 底部按钮 ----
                if id == 1 || id == 2 {
                    let primary = id == 1;
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let hot = HOT_BTN.load(Ordering::Relaxed) == id;
                    let down = (dis._item_state & 0x0001) != 0;
                    let (fill_key, fill_rgb) = settings_btn_fill(primary, hot, down);
                    let old_brush =
                        SelectObject(dis.hdc, HGDIOBJ(cached_brush(fill_key, fill_rgb).0));
                    let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                    let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                    if !state.settings_font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(state.settings_font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let _ = SetTextColor(
                        dis.hdc,
                        if primary {
                            settings_rgb(255, 255, 255)
                        } else {
                            set_text()
                        },
                    );
                    let label = if primary { "确定" } else { "取消" };
                    let mut text: Vec<u16> = label.encode_utf16().collect();
                    let mut trc = rc;
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
                    return LRESULT(1);
                }

                // ---- NAS 账号授权按钮：主操作（主题色实心）/ 次操作（低强调描边）----
                if id == IDC_FNOS_LOGIN || id == IDC_FNOS_REAUTH || id == IDC_FNOS_LOGOUT {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    let disabled = (dis._item_state & 0x0004) != 0;
                    let hot = HOT_BTN.load(Ordering::Relaxed) == id;
                    let down = (dis._item_state & 0x0001) != 0;
                    let mut buf = [0u16; 32];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let mut text: Vec<u16> = buf[..n].to_vec();
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    if id == IDC_FNOS_LOGIN || id == IDC_FNOS_REAUTH {
                        // 主操作：实心主题色；登录中 / 验证中为禁用浅灰态
                        let (fill_key, fill_rgb) = if disabled {
                            ("set_btn_dis", settings_rgb(246, 248, 247))
                        } else {
                            settings_btn_fill(true, hot, down)
                        };
                        let old_brush =
                            SelectObject(dis.hdc, HGDIOBJ(cached_brush(fill_key, fill_rgb).0));
                        let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                        let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
                        let _ = SelectObject(dis.hdc, old_brush);
                        let _ = SelectObject(dis.hdc, old_pen);
                        if !state.strong_font.is_invalid() {
                            let _ = SelectObject(dis.hdc, HGDIOBJ(state.strong_font.0));
                        }
                        let _ = SetBkMode(dis.hdc, TRANSPARENT);
                        let _ = SetTextColor(
                            dis.hdc,
                            if disabled {
                                set_hint()
                            } else {
                                settings_rgb(255, 255, 255)
                            },
                        );
                        let mut trc = rc;
                        let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
                    } else {
                        // 次操作：低强调幽灵按钮（白底 + 细描边，悬停浅灰）
                        let (fill_key, fill_rgb, line) = if disabled {
                            ("set_card", set_card_bg(), Some(set_btn_line()))
                        } else if down {
                            (
                                "set_btn2_down",
                                settings_rgb(226, 229, 234),
                                Some(set_btn_line()),
                            )
                        } else if hot {
                            ("set_hover_soft", set_hover_soft(), Some(set_btn_line()))
                        } else {
                            ("set_card", set_card_bg(), Some(set_btn_line()))
                        };
                        let old_brush =
                            SelectObject(dis.hdc, HGDIOBJ(cached_brush(fill_key, fill_rgb).0));
                        let (old_pen, pen) = match line {
                            Some(color) => {
                                let pen = CreatePen(PS_SOLID, 1, color);
                                (SelectObject(dis.hdc, HGDIOBJ(pen.0)), Some(pen))
                            }
                            None => (SelectObject(dis.hdc, GetStockObject(NULL_PEN)), None),
                        };
                        let _ = RoundRect(dis.hdc, rc.left, rc.top, rc.right, rc.bottom, 12, 12);
                        let _ = SelectObject(dis.hdc, old_brush);
                        let _ = SelectObject(dis.hdc, old_pen);
                        if let Some(pen) = pen {
                            let _ = DeleteObject(HGDIOBJ(pen.0));
                        }
                        if !state.settings_font.is_invalid() {
                            let _ = SelectObject(dis.hdc, HGDIOBJ(state.settings_font.0));
                        }
                        let _ = SetBkMode(dis.hdc, TRANSPARENT);
                        let _ =
                            SetTextColor(dis.hdc, if disabled { set_hint() } else { set_text2() });
                        let mut trc = rc;
                        let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
                    }
                    return LRESULT(1);
                }

                // ---- 圆角次按钮：测试连接 / 令牌显隐 / 小屏页开关与重连 ----
                if matches!(
                    id,
                    IDC_TEST_BUTTON
                        | IDC_TOKEN_EYE
                        | IDC_SCREEN_BTN_ON
                        | IDC_SCREEN_BTN_OFF
                        | IDC_SCREEN_BTN_RE
                ) {
                    let _ = FillRect(dis.hdc, &rc, cached_brush("set_card", set_card_bg()));
                    // ODS_DISABLED：小屏已在跑时「开启」不可点，用浅一档的底色 + 灰字
                    let disabled = (dis._item_state & 0x0004) != 0;
                    let hot = HOT_BTN.load(Ordering::Relaxed) == id;
                    let down = (dis._item_state & 0x0001) != 0;
                    // 连接页的小按钮按设计稿：浅灰描边 / 测试连接用浅主色
                    let mini = matches!(id, IDC_TEST_BUTTON | IDC_TOKEN_EYE);
                    let primary = id == IDC_TEST_BUTTON;
                    let (fill_key, fill_rgb, line) = if disabled {
                        (
                            "set_btn_dis",
                            settings_rgb(246, 248, 247),
                            if mini { Some(set_btn_line()) } else { None },
                        )
                    } else if primary {
                        if down {
                            (
                                "set_btn_pri_down",
                                settings_rgb(0xCF, 0xE6, 0xE1),
                                Some(set_btn_primary_line()),
                            )
                        } else if hot {
                            (
                                "set_btn_pri_hot",
                                settings_rgb(0xDC, 0xED, 0xEA),
                                Some(set_btn_primary_line()),
                            )
                        } else {
                            (
                                "set_accent_soft",
                                set_accent_soft(),
                                Some(set_btn_primary_line()),
                            )
                        }
                    } else {
                        let (k, c) = settings_btn_fill(false, hot, down);
                        (k, c, if mini { Some(set_btn_line()) } else { None })
                    };
                    let old_brush =
                        SelectObject(dis.hdc, HGDIOBJ(cached_brush(fill_key, fill_rgb).0));
                    let (old_pen, pen) = match line {
                        Some(color) => {
                            let pen = CreatePen(PS_SOLID, 1, color);
                            (SelectObject(dis.hdc, HGDIOBJ(pen.0)), Some(pen))
                        }
                        None => (SelectObject(dis.hdc, GetStockObject(NULL_PEN)), None),
                    };
                    let radius = if mini { 16 } else { 12 };
                    let _ = RoundRect(
                        dis.hdc, rc.left, rc.top, rc.right, rc.bottom, radius, radius,
                    );
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                    if let Some(pen) = pen {
                        let _ = DeleteObject(HGDIOBJ(pen.0));
                    }
                    let font = if primary {
                        state.strong_font
                    } else {
                        state.settings_font
                    };
                    if !font.is_invalid() {
                        let _ = SelectObject(dis.hdc, HGDIOBJ(font.0));
                    }
                    let _ = SetBkMode(dis.hdc, TRANSPARENT);
                    let _ = SetTextColor(
                        dis.hdc,
                        if disabled {
                            set_hint()
                        } else if primary {
                            set_teal()
                        } else if mini {
                            set_text2()
                        } else {
                            set_text()
                        },
                    );
                    // 文字直接用控件自己的标题，开关状态变化时不用再同步
                    let mut buf = [0u16; 32];
                    let n = GetWindowTextW(dis._hwnd_item, &mut buf).max(0) as usize;
                    let mut text: Vec<u16> = buf[..n].to_vec();
                    let mut trc = rc;
                    let fmt = DRAW_TEXT_FORMAT(
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let _ = DrawTextW(dis.hdc, &mut text, &mut trc, fmt);
                    return LRESULT(1);
                }

                // ---- 左侧导航项 ----
                let tab_idx = (id)
                    .checked_sub(IDC_TAB_BASE)
                    .filter(|&i| i < TAB_LABELS.len());
                let Some(idx) = tab_idx else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                let active = idx == state.settings_tab;
                let _ = FillRect(dis.hdc, &rc, cached_brush("set_side", set_side_bg()));
                if active {
                    // 激活态：浅主色圆角底 + 左侧 3px 主色竖条（无描边）
                    let inner = RECT {
                        left: rc.left + 2,
                        top: rc.top + 2,
                        right: rc.right - 2,
                        bottom: rc.bottom - 2,
                    };
                    let old_brush = SelectObject(
                        dis.hdc,
                        HGDIOBJ(cached_brush("set_accent_soft", set_accent_soft()).0),
                    );
                    let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                    let _ = RoundRect(
                        dis.hdc,
                        inner.left,
                        inner.top,
                        inner.right,
                        inner.bottom,
                        16,
                        16,
                    );
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);

                    let bar = RECT {
                        left: rc.left + 6,
                        top: rc.top + 10,
                        right: rc.left + 9,
                        bottom: rc.bottom - 10,
                    };
                    let old_brush =
                        SelectObject(dis.hdc, HGDIOBJ(cached_brush("set_teal", set_teal()).0));
                    let old_pen = SelectObject(dis.hdc, GetStockObject(NULL_PEN));
                    let _ = RoundRect(dis.hdc, bar.left, bar.top, bar.right, bar.bottom, 6, 6);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                }
                let _ = SetBkMode(dis.hdc, TRANSPARENT);
                let text_color = if active { set_teal() } else { set_text2() };
                let _ = SetTextColor(dis.hdc, text_color);
                // 文字前面画图标：胶囊用药丸形状，其余用图标字体里的字形
                let has_icon = !state.nav_icon_font.is_invalid();
                if idx == 1 {
                    draw_pill_icon(
                        dis.hdc,
                        rc.left + 13,
                        rc.top + (rc.bottom - rc.top - 10) / 2,
                        text_color,
                    );
                } else if has_icon {
                    let _ = SelectObject(dis.hdc, HGDIOBJ(state.nav_icon_font.0));
                    let mut glyph = [NAV_ICONS[idx], 0u16];
                    let mut irc = RECT {
                        left: rc.left + 10,
                        top: rc.top,
                        right: rc.left + 34,
                        bottom: rc.bottom,
                    };
                    let ifmt = DRAW_TEXT_FORMAT(
                        DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0,
                    );
                    let _ = DrawTextW(dis.hdc, &mut glyph, &mut irc, ifmt);
                }
                if !state.settings_font.is_invalid() {
                    let _ = SelectObject(dis.hdc, HGDIOBJ(state.settings_font.0));
                }
                let mut text: Vec<u16> = TAB_LABELS[idx].encode_utf16().collect();
                let mut text_rc = rc;
                // 图标墨迹右缘约在 +27，文字从 +42 起，留出约一个汉字的呼吸位
                text_rc.left += if has_icon || idx == 1 { 42 } else { 16 };
                let fmt =
                    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
                let _ = DrawTextW(dis.hdc, &mut text, &mut text_rc, fmt);
                // 有新版本时，在「关于」导航项右侧点一个红点角标（仅提示，不改变布局）
                if idx == TAB_LABELS.len() - 1 && crate::update::available().is_some() {
                    const DOT_R: i32 = 4;
                    let cx = rc.right - 13;
                    let cy = (rc.top + rc.bottom) / 2;
                    let dot = cached_brush("update_dot", COLORREF(0x0000FF));
                    let dot_pen = cached_pen("update_dot_pen", COLORREF(0x0000FF));
                    let old_brush = SelectObject(dis.hdc, HGDIOBJ(dot.0));
                    let old_pen = SelectObject(dis.hdc, HGDIOBJ(dot_pen.0));
                    let _ = Ellipse(dis.hdc, cx - DOT_R, cy - DOT_R, cx + DOT_R, cy + DOT_R);
                    let _ = SelectObject(dis.hdc, old_brush);
                    let _ = SelectObject(dis.hdc, old_pen);
                }
                LRESULT(1)
            }
            WM_COMMAND => {
                let id = (wparam.0 as u32) & 0xFFFF;
                let code = ((wparam.0 as u32) >> 16) & 0xFFFF;

                // 地址或令牌改过，上次测试结果不再成立，状态回到实时连接
                if code == EN_CHANGE_CODE
                    && (id as usize == IDC_ADDR_EDIT || id as usize == IDC_TOKEN_EDIT)
                {
                    if state.conn_test_status.take().is_some() {
                        settings_update_conn_status(hwnd, state);
                    }
                    // 地址在 FN ID 与局域网之间切换时，授权卡片（及授权按钮）跟着输入变
                    if id as usize == IDC_ADDR_EDIT {
                        settings_update_account_status(hwnd, state);
                    }
                }

                // 自绘控件：BS_OWNERDRAW 不会自动切换选中态，这里先按控件类型维护状态；
                // 开关 / 分段点一下立即写盘生效，不再等「确定」
                if code == BN_CLICKED_CODE {
                    let mut instant = false;
                    if is_switch_id(id as usize) {
                        let cur = is_checked(hwnd, id as usize);
                        let is_screen_item = (IDC_SCREEN_ITEM_BASE
                            ..IDC_SCREEN_ITEM_BASE + SCREEN_ITEM_COUNT)
                            .contains(&(id as usize));
                        // 显示项目至少保留 3 项：已到下限时拒绝关闭并提示
                        let on_count = read_screen_items(hwnd).iter().filter(|v| **v).count();
                        if is_screen_item && cur && on_count <= MIN_SCREEN_ITEMS {
                            show_min_items_hint(hwnd);
                            return LRESULT(0);
                        }
                        set_check_state(hwnd, id as usize, !cur);
                        instant = true;
                    } else if let Some((base, n)) = segment_group(id as usize) {
                        for i in 0..n {
                            set_check_state(hwnd, base + i, base + i == id as usize);
                        }
                        instant = true;
                    }
                    // 卡片开关要等下面的勾选顺序更新完再提交
                    let is_card =
                        (IDC_CARD_BASE..IDC_CARD_BASE + CARD_COUNT).contains(&(id as usize));
                    if instant && !is_card {
                        settings_commit_options(state, hwnd);
                    }
                }

                // 页头「恢复默认」：重置当前页选项并立即生效
                if code == BN_CLICKED_CODE && id as usize == IDC_PAGE_RESET {
                    settings_restore_defaults(state, hwnd);
                    settings_commit_options(state, hwnd);
                    return LRESULT(0);
                }

                // 标签页：只显示被点中的那一页，其余页整组隐藏
                if (IDC_TAB_BASE..IDC_TAB_BASE + TAB_LABELS.len()).contains(&(id as usize))
                    && code == BN_CLICKED_CODE
                {
                    let page = id as usize - IDC_TAB_BASE;
                    state.settings_tab = page;
                    settings_hide_hint(state, hwnd);
                    settings_show_page(hwnd, page);
                    settings_apply_page_header(hwnd, page);
                    // 切回连接页时按当前授权状态恢复卡片内的显隐与按钮位置
                    settings_update_account_status(hwnd, state);
                    settings_update_screen_status(hwnd, &state.config.screen);
                    settings_refresh_screen_buttons(hwnd, &state.config.screen);
                    // 自绘标签按新选中项重画
                    for i in 0..TAB_LABELS.len() {
                        if let Ok(ctl) = GetDlgItem(hwnd, (IDC_TAB_BASE + i) as i32) {
                            let _ = InvalidateRect(ctl, None, TRUE);
                        }
                    }
                    // 整块客户区强制重绘：把上一页残留的自绘像素擦干净
                    let _ = InvalidateRect(hwnd, None, TRUE);
                    return LRESULT(0);
                }

                // 关于页：点更新提示——有新版本弹出更新弹窗（展示版本号与更新日志），否则重新检查
                if code == BN_CLICKED_CODE && id as usize == IDC_ABOUT_UPDATE {
                    match crate::update::available() {
                        Some(_) => match crate::update::download_state() {
                            // 已下载：直接启动安装包；启动失败才退回「打开所在文件夹」
                            crate::update::DownloadState::Done(path) => {
                                launch_downloaded_installer(hwnd, &path);
                            }
                            // 未下载 / 下载中 / 上次失败：弹出更新弹窗，由用户点「立即下载 / 重试下载」
                            _ => open_update_dialog(state, hwnd),
                        },
                        None => {
                            // 重新检查；查到新版本时由主循环自动弹更新弹窗
                            UPDATE_PROMPT_PENDING.store(true, Ordering::SeqCst);
                            crate::update::start_check();
                        }
                    }
                    refresh_about_update(hwnd);
                    return LRESULT(0);
                }

                // 关于页：点官网地址（hero 行或卡片）用默认浏览器打开
                if code == BN_CLICKED_CODE
                    && (id as usize == IDC_ABOUT_BLOG || id as usize == IDC_ABOUT_SITE_LINK)
                {
                    let link = if id as usize == IDC_ABOUT_BLOG {
                        ABOUT_WEBSITE_URL
                    } else {
                        ABOUT_BLOG_URL
                    };
                    let url: Vec<u16> = link.encode_utf16().chain(Some(0)).collect();
                    let _ = ShellExecuteW(
                        hwnd,
                        pcwstr("open"),
                        PCWSTR(url.as_ptr()),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        SW_SHOWNORMAL,
                    );
                    return LRESULT(0);
                }

                // 关于页：点「问题反馈」复制群号，并短暂显示「已复制」
                if code == BN_CLICKED_CODE && id as usize == IDC_ABOUT_QQ {
                    copy_about_qq(hwnd);
                    state.about_copied_until = Some(
                        Instant::now() + std::time::Duration::from_millis(ABOUT_COPIED_MS as u64),
                    );
                    let _ = SetTimer(hwnd, IDT_ABOUT_COPIED, ABOUT_COPIED_MS, None);
                    if let Ok(btn) = GetDlgItem(hwnd, IDC_ABOUT_QQ as i32) {
                        let _ = InvalidateRect(btn, None, TRUE);
                    }
                    return LRESULT(0);
                }

                // 令牌显隐：默认 * 号，点一下明文
                if code == BN_CLICKED_CODE && id as usize == IDC_TOKEN_EYE {
                    let ctl = GetDlgItem(hwnd, IDC_TOKEN_EDIT as i32).unwrap_or_default();
                    let cur =
                        SendMessageW(ctl, EM_GETPASSWORDCHAR_MSG, WPARAM(0), LPARAM(0)).0 as u32;
                    let (ch, label) = if cur != 0 {
                        (0usize, "隐藏")
                    } else {
                        (b'*' as usize, "显示")
                    };
                    let _ = SendMessageW(ctl, EM_SETPASSWORDCHAR_MSG, WPARAM(ch), LPARAM(0));
                    let _ = InvalidateRect(ctl, None, TRUE);
                    if let Ok(eye) = GetDlgItem(hwnd, IDC_TOKEN_EYE as i32) {
                        let wide: Vec<u16> = label.encode_utf16().chain(Some(0)).collect();
                        let _ = SetWindowTextW(eye, PCWSTR(wide.as_ptr()));
                    }
                    return LRESULT(0);
                }

                // 胶囊主题卡片：点一张即切主题，其余取消选中，并立即生效
                if code == BN_CLICKED_CODE
                    && (IDC_CAPTHEME_CARD_BASE..IDC_CAPTHEME_CARD_BASE + state.capsule_theme_count)
                        .contains(&(id as usize))
                {
                    let pos = id as usize - IDC_CAPTHEME_CARD_BASE;
                    for i in 0..state.capsule_theme_count {
                        set_check_state(hwnd, IDC_CAPTHEME_CARD_BASE + i, i == pos);
                    }
                    settings_commit_options(state, hwnd);
                    return LRESULT(0);
                }

                // 小屏主题卡片：点一张即切主题，其余三张取消选中，并立即生效
                if code == BN_CLICKED_CODE
                    && (IDC_SCREEN_THEME_CARD_BASE
                        ..IDC_SCREEN_THEME_CARD_BASE + SCREEN_THEME_LABELS.len())
                        .contains(&(id as usize))
                {
                    let pos = id as usize - IDC_SCREEN_THEME_CARD_BASE;
                    for i in 0..SCREEN_THEME_LABELS.len() {
                        set_check_state(hwnd, IDC_SCREEN_THEME_CARD_BASE + i, i == pos);
                    }
                    // 选中的卡片由 settings_commit_options 统一换算并落盘
                    settings_commit_options(state, hwnd);
                    return LRESULT(0);
                }

                // 「刷新间隔」自绘选择框：点击弹出下拉菜单，选中即生效
                if code == BN_CLICKED_CODE && id as usize == IDC_SCREEN_REFRESH_SELECT {
                    let sel =
                        GetDlgItem(hwnd, IDC_SCREEN_REFRESH_SELECT as i32).unwrap_or_default();
                    let cur = GetWindowLongPtrW(sel, GWLP_USERDATA).max(0) as usize;
                    let menu = CreatePopupMenu().unwrap();
                    for (i, label) in SCREEN_REFRESH_LABELS.iter().enumerate() {
                        let flags = MF_STRING | if i == cur { MF_CHECKED } else { MF_UNCHECKED };
                        let _ = AppendMenuW(menu, flags, IDM_REFRESH_BASE + i, pcwstr(label));
                    }
                    // 菜单贴着选择框左下角弹出
                    let mut rc = RECT::default();
                    let mut pt = POINT::default();
                    if GetWindowRect(sel, &mut rc).is_ok() {
                        pt.x = rc.left;
                        pt.y = rc.bottom;
                    }
                    let _ = SetForegroundWindow(hwnd);
                    let picked = TrackPopupMenu(
                        menu,
                        TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD | TPM_RIGHTBUTTON,
                        pt.x,
                        pt.y,
                        0,
                        hwnd,
                        None,
                    );
                    let _ = DestroyMenu(menu);
                    let cmd = picked.0 as usize;
                    if (IDM_REFRESH_BASE..IDM_REFRESH_BASE + SCREEN_REFRESH_LABELS.len())
                        .contains(&cmd)
                    {
                        SetWindowLongPtrW(sel, GWLP_USERDATA, (cmd - IDM_REFRESH_BASE) as isize);
                        let _ = InvalidateRect(sel, None, TRUE);
                        settings_commit_options(state, hwnd);
                    }
                    return LRESULT(0);
                }

                // 小屏开关：开启 / 关闭 / 重新连接（立即生效，不看「确定」）
                if code == BN_CLICKED_CODE {
                    match id as usize {
                        IDC_SCREEN_BTN_ON => {
                            state.config.screen.enabled = true;
                            start_screen_engine(&state.shared, &state.config.screen);
                            let _ = crate::config::save(&state.config);
                            settings_refresh_screen_buttons(hwnd, &state.config.screen);
                            settings_update_screen_status(hwnd, &state.config.screen);
                            return LRESULT(0);
                        }
                        IDC_SCREEN_BTN_OFF => {
                            state.config.screen.enabled = false;
                            stop_screen_engine();
                            let _ = crate::config::save(&state.config);
                            settings_refresh_screen_buttons(hwnd, &state.config.screen);
                            settings_update_screen_status(hwnd, &state.config.screen);
                            return LRESULT(0);
                        }
                        IDC_SCREEN_BTN_RE => {
                            // 重启小屏进程即可重新打开串口并重做初始化
                            state.config.screen.enabled = true;
                            start_screen_engine(&state.shared, &state.config.screen);
                            let _ = crate::config::save(&state.config);
                            settings_refresh_screen_buttons(hwnd, &state.config.screen);
                            settings_update_screen_status(hwnd, &state.config.screen);
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }

                // 卡片复选：勾选顺序就是面板里的排列顺序（后勾的排到后面）；
                // 取消掉最后一张时回勾并提示（尽量留住卡片）
                if (IDC_CARD_BASE..IDC_CARD_BASE + CARD_COUNT).contains(&(id as usize))
                    && code == BN_CLICKED_CODE
                {
                    if read_cards(hwnd).any() {
                        if is_checked(hwnd, id as usize) {
                            crate::config::touch_order(
                                &mut state.settings_card_order,
                                id as usize - IDC_CARD_BASE,
                            );
                        }
                        // 回显当前顺序，让"勾一张挪到末尾"看得见
                        let mut cv = read_cards(hwnd);
                        cv.order = state.settings_card_order;
                        let names: Vec<&str> =
                            cv.ordered().iter().map(|&i| CARD_LABELS[i]).collect();
                        set_dlg_text(
                            hwnd,
                            IDC_CARDS_HINT as i32,
                            &format!("面板顺序：{}", names.join(" → ")),
                        );
                    } else {
                        set_check_state(hwnd, id as usize, true);
                        set_dlg_text(hwnd, IDC_CARDS_HINT as i32, "请至少保留一张卡片");
                    }
                    // 勾选顺序已更新，立即落盘生效
                    settings_commit_options(state, hwnd);
                    return LRESULT(0);
                }

                if id == 1 {
                    // IDOK：只提交地址 / 令牌；开关类在点击时已即时生效
                    let text = get_dlg_text(hwnd, IDC_ADDR_EDIT as i32);
                    let token_text = get_dlg_text(hwnd, IDC_TOKEN_EDIT as i32);
                    let mut nas = state.config.nas.clone();
                    if !nas.set_addr(&text) {
                        // 只拦地址：窗口留着让用户改地址，其余设置已经保存并生效
                        settings_commit_options(state, hwnd);
                        set_dlg_text(
                            hwnd,
                            IDC_TEST_RESULT as i32,
                            "FN ID 格式无效，连接设置未保存",
                        );
                    } else if nas.is_gateway()
                        && crate::secure_store::load_for(&nas.addr())
                            .unwrap_or_default()
                            .trim()
                            .is_empty()
                        && !lan_direct_reachable(&nas.addr())
                    {
                        nas.token = token_text.trim().to_string();
                        set_dlg_text(
                            hwnd,
                            IDC_TEST_RESULT as i32,
                            "外网连接需要先完成「NAS 账号授权」",
                        );
                        settings_update_conn_status(hwnd, state);
                    } else if settings_apply_and_reconnect(state, hwnd, &text, &token_text) {
                        let _ = DestroyWindow(hwnd);
                    }
                } else if id == 2 {
                    // IDCANCEL
                    let _ = DestroyWindow(hwnd);
                } else if id == IDC_TEST_BUTTON as u32 {
                    let text = get_dlg_text(hwnd, IDC_ADDR_EDIT as i32);
                    let token_text = get_dlg_text(hwnd, IDC_TOKEN_EDIT as i32);
                    let mut nas = state.config.nas.clone();
                    if crate::gateway::is_public_ip_addr(&text) {
                        set_dlg_text(
                            hwnd,
                            IDC_TEST_RESULT as i32,
                            crate::gateway::PUBLIC_IP_BLOCKED_MSG,
                        );
                        settings_update_conn_status(hwnd, state);
                    } else if !nas.set_addr(&text) {
                        set_dlg_text(hwnd, IDC_TEST_RESULT as i32, "FN ID 格式无效，请检查地址");
                        settings_update_conn_status(hwnd, state);
                    } else {
                        nas.token = token_text.trim().to_string();
                        let cookie = crate::secure_store::load_for(&nas.addr()).unwrap_or_default();
                        if nas.is_gateway()
                            && cookie.trim().is_empty()
                            && !lan_direct_reachable(&nas.addr())
                        {
                            set_dlg_text(hwnd, IDC_TEST_RESULT as i32, "请先完成「NAS 账号授权」");
                            settings_update_conn_status(hwnd, state);
                        } else {
                            start_connection_test(state, hwnd, &nas, &cookie);
                        }
                    }
                } else if id == IDC_FNOS_LOGIN as u32 || id == IDC_FNOS_REAUTH as u32 {
                    let text = get_dlg_text(hwnd, IDC_ADDR_EDIT as i32);
                    let token_text = get_dlg_text(hwnd, IDC_TOKEN_EDIT as i32);
                    let mut nas = state.config.nas.clone();
                    if crate::gateway::is_public_ip_addr(&text) {
                        state.account_note =
                            Some(crate::gateway::PUBLIC_IP_BLOCKED_MSG.to_string());
                        settings_update_account_status(hwnd, state);
                    } else if !nas.set_addr(&text) {
                        state.account_note =
                            Some("FN ID 格式无效，请先填写正确的 FN ID".to_string());
                        settings_update_account_status(hwnd, state);
                    } else if !nas.is_gateway() {
                        state.account_note =
                            Some("NAS 账号授权仅用于 FN Connect 外网连接".to_string());
                        settings_update_account_status(hwnd, state);
                    } else if token_text.trim().is_empty() {
                        state.account_note =
                            Some("请先填写配对令牌，再进行 NAS 账号授权".to_string());
                        settings_update_account_status(hwnd, state);
                    } else {
                        nas.token = token_text.trim().to_string();
                        match crate::gateway_login::start(
                            &nas.addr(),
                            &nas.token,
                            state.hwnd.0 as isize,
                            WM_APP_FNOS_LOGIN,
                        ) {
                            Ok(()) => {
                                state.account_prev = state.account_status;
                                state.account_status = AccountStatus::LoggingIn;
                                state.account_note = None;
                                set_dlg_text(hwnd, IDC_TEST_RESULT as i32, "");
                                settings_update_account_status(hwnd, state);
                                settings_update_conn_status(hwnd, state);
                            }
                            Err(e) => {
                                state.account_note = Some(e);
                                settings_update_account_status(hwnd, state);
                            }
                        }
                    }
                } else if id == IDC_FNOS_LOGOUT as u32 {
                    crate::gateway_login::cancel();
                    crate::gateway_login::clear_profile();
                    let _ = crate::secure_store::clear();
                    state.config.nas.gateway_cookie.clear();
                    state.config.nas.gateway_token.clear();
                    if let Err(e) = crate::config::save(&state.config) {
                        eprintln!("[App] 保存退出授权状态失败：{e}");
                    }
                    state.account_status = AccountStatus::LoggedOut;
                    state.account_note = Some("已取消 NAS 账号授权".to_string());
                    state.conn_test_status = None;
                    set_dlg_text(hwnd, IDC_TEST_RESULT as i32, "");
                    settings_update_account_status(hwnd, state);
                    settings_update_conn_status(hwnd, state);
                    let _ = state.cmd_tx.send(SourceCmd::SetTarget(
                        state.config.nas.addr(),
                        state.config.nas.token.clone(),
                        String::new(),
                        String::new(),
                    ));
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_NCDESTROY => {
                // 设置窗关闭时一并关掉从属的更新弹窗（字体随后释放）
                close_update_dialog();
                state.settings_hwnd = HWND(null_mut());
                // 释放设置窗字体（每开一次窗建一个，关窗即回收）
                if !state.settings_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.settings_font.0));
                    state.settings_font = HFONT(null_mut());
                }
                if !state.about_title_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.about_title_font.0));
                    state.about_title_font = HFONT(null_mut());
                }
                if !state.nav_icon_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.nav_icon_font.0));
                    state.nav_icon_font = HFONT(null_mut());
                }
                if !state.page_title_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.page_title_font.0));
                    state.page_title_font = HFONT(null_mut());
                }
                if !state.label_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.label_font.0));
                    state.label_font = HFONT(null_mut());
                }
                if !state.mono_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.mono_font.0));
                    state.mono_font = HFONT(null_mut());
                }
                if !state.strong_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.strong_font.0));
                    state.strong_font = HFONT(null_mut());
                }
                if !state.fnos_name_font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(state.fnos_name_font.0));
                    state.fnos_name_font = HFONT(null_mut());
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = lparam.0 as *const CREATESTRUCTW;
        if !cs.is_null() {
            let ptr = (*cs).lpCreateParams as isize;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr);
        }
        return LRESULT(1);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if ptr == 0 {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let state = &mut *(ptr as *mut AppState);
    settings_wndproc_impl(state, hwnd, msg, wparam, lparam)
}

fn get_dlg_text(hwnd: HWND, id: i32) -> String {
    unsafe {
        let ctl = GetDlgItem(hwnd, id).unwrap_or_default();
        let len = GetWindowTextLengthW(ctl) as usize;
        let mut buf = vec![0u16; len + 1];
        GetWindowTextW(ctl, &mut buf);
        String::from_utf16_lossy(&buf[..len])
    }
}

fn set_dlg_text(hwnd: HWND, id: i32, text: &str) {
    unsafe {
        if let Ok(ctl) = GetDlgItem(hwnd, id) {
            let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
            let _ = SetWindowTextW(ctl, PCWSTR(wide.as_ptr()));
        }
    }
}

/// 测试连接失败原因：区分鉴权失败与其他错误。
enum TestFail {
    Auth,
    /// 飞牛网关登录态失效：需要走浏览器重新确权
    Reauth,
    ExternalDisabled,
    Other(String),
}

/// 保存连接设置并立即重连数据源。地址无效时保留设置窗并提示，返回 false。
fn settings_apply_and_reconnect(
    state: &mut AppState,
    hwnd: HWND,
    addr_text: &str,
    token_text: &str,
) -> bool {
    let old_addr = state.config.nas.addr();
    let mut nas = state.config.nas.clone();
    if crate::gateway::is_public_ip_addr(addr_text) {
        settings_commit_options(state, hwnd);
        set_dlg_text(
            hwnd,
            IDC_TEST_RESULT as i32,
            crate::gateway::PUBLIC_IP_BLOCKED_MSG,
        );
        return false;
    }
    if !nas.set_addr(addr_text) {
        settings_commit_options(state, hwnd);
        set_dlg_text(
            hwnd,
            IDC_TEST_RESULT as i32,
            "FN ID 格式无效，连接设置未保存",
        );
        return false;
    }
    nas.token = token_text.trim().to_string();
    // 旧版明文网关字段不再使用，统一从 DPAPI 安全存储取会话
    nas.gateway_cookie.clear();
    nas.gateway_token.clear();
    let new_addr = nas.addr();
    let addr_changed = old_addr != new_addr;
    let target_session = if crate::gateway::is_gateway_addr(&new_addr) {
        crate::secure_store::load_for(&new_addr)
    } else {
        None
    };
    state.config.nas = nas;
    if addr_changed {
        if target_session.is_none() {
            // 切换目标地址后旧网关会话不再适用，清掉安全存储避免误用
            let _ = crate::secure_store::clear();
            state.account_status = AccountStatus::LoggedOut;
            state.account_note = None;
        } else {
            // 新地址已有独立会话：先标记验证中，并用真实 /health 校验
            state.account_status = AccountStatus::Checking;
            state.account_note = None;
            if !state.config.nas.token.trim().is_empty() {
                spawn_account_check(
                    state.hwnd,
                    new_addr.clone(),
                    state.config.nas.token.clone(),
                    target_session.clone().unwrap_or_default(),
                );
            }
        }
    } else if !state.config.nas.is_gateway() {
        state.account_status = AccountStatus::LoggedOut;
        state.account_note = None;
    }
    settings_commit_options(state, hwnd);

    // 主机名同步给渲染侧并重绘一帧
    {
        let mut sh = match state.shared.write() {
            Ok(g) => g,
            Err(e) => {
                eprintln!(
                    "[App] RwLock poisoned in settings_apply_and_reconnect: {:?}",
                    e
                );
                return false;
            }
        };
        sh.nas_host = state.config.nas.display_host();
        sh.bump_seq();
    }
    let cookie = target_session.unwrap_or_default();
    let _ = state.cmd_tx.send(SourceCmd::SetTarget(
        state.config.nas.addr(),
        state.config.nas.token.clone(),
        cookie.clone(),
        String::new(),
    ));
    if state.config.nas.is_gateway()
        && cookie.trim().is_empty()
        && !lan_direct_reachable(&state.config.nas.addr())
    {
        // 不再自动打开浏览器中继；等待用户在连接页点击「飞牛账号登录」
        dbg_log("gateway session missing after settings apply; need fnos login");
    }
    true
}

/// 网关地址的主机位于局域网且 18765 端口可达：可直连，无需打开浏览器页面确权。
fn lan_direct_reachable(addr: &str) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    let Some(direct) = crate::gateway::lan_direct_addr(addr) else {
        return false;
    };
    let Ok(addrs) = direct.to_socket_addrs() else {
        return false;
    };
    addrs
        .into_iter()
        .any(|a| TcpStream::connect_timeout(&a, std::time::Duration::from_millis(800)).is_ok())
}

/// 授权卡片中部提示是否可见：仅在连接页、非身份块且文案非空时显示。
fn fnos_msg_visible(on_conn: bool, show_identity: bool, msg: &str) -> bool {
    on_conn && !show_identity && !msg.is_empty()
}

/// 「测试连接」鉴权失败文案：内网直连只有配对令牌校验，不提 NAS 账号授权。
fn connection_auth_error(_addr: &str, gateway: bool) -> &'static str {
    if gateway {
        // 公网直连（含 https://公网IP:端口）同样走网关授权，提示需包含账号授权失效
        "配对令牌错误或 NAS 账号授权已失效，请核对配对令牌后重试"
    } else {
        "配对令牌错误，请核对配对令牌后重试"
    }
}

/// 后台测试连接：结果通过 WM_SETTINGS_TEST_DONE 发回（1 成功 / 2 认证失败 / 0 其他失败）。
fn start_connection_test(
    state: &mut AppState,
    hwnd: HWND,
    nas: &crate::config::NasConfig,
    cookie: &str,
) {
    set_dlg_text(hwnd, IDC_TEST_RESULT as i32, "正在测试连接…");
    state.conn_test_status = None;
    settings_update_conn_status(hwnd, state);
    if let Ok(mut g) = BRIDGE_TEST_MSG.lock() {
        *g = None;
    }
    let addr = nas.addr();
    let token = nas.token.clone();
    let cookie = cookie.to_string();
    let fnos = String::new();
    let auth_error = connection_auth_error(&addr, nas.is_gateway());
    let hwnd_isize = hwnd.0 as isize;
    std::thread::spawn(move || {
        let (code, msg) = match test_ws(&addr, &token, &cookie, &fnos) {
            Ok(()) => (1usize, None),
            Err(TestFail::Auth) => (2usize, Some(auth_error.to_string())),
            Err(TestFail::Reauth) => (3usize, None),
            Err(TestFail::ExternalDisabled) => (
                2usize,
                Some("NAS 已关闭外网连接，请在 NAS 管理页开启「允许外网连接」后重试".to_string()),
            ),
            Err(TestFail::Other(m)) => (0usize, Some(m)),
        };
        if let Some(m) = msg {
            if let Ok(mut g) = BRIDGE_TEST_MSG.lock() {
                *g = Some(m);
            }
        }
        let win = HWND(hwnd_isize as *mut _);
        unsafe {
            let _ = PostMessageW(win, WM_SETTINGS_TEST_DONE, WPARAM(code), LPARAM(0));
        }
    });
}

/// 启动浏览器确权：在本机起临时桥接并打开飞牛官方登录页，管理页回跳后完成授权。
/// 授权成功/失败都通过 WM_SETTINGS_TEST_DONE 发回设置窗（1=成功，其余=失败）。
fn start_browser_bridge(
    state: &mut AppState,
    hwnd: HWND,
    nas: &crate::config::NasConfig,
    purpose: u8,
) {
    let base = nas.addr();
    if let Ok(mut g) = BRIDGE_TEST_MSG.lock() {
        *g = None;
    }
    state.bridge_pending = purpose;
    if purpose == FNOS_PURPOSE_SAVE {
        // 浏览器确权交付凭据时 WM_APP_GATEWAY_CRED 以 state.config.nas 匹配目标，先同步新地址与令牌
        state.config.nas = nas.clone();
    }
    // 已经授权过的会话可直接复用，不必重新打开浏览器
    if let Some(b) = crate::bridge::active_for(&base) {
        if b.is_ws_open() {
            state.conn_test_status = Some("连接成功");
            settings_update_conn_status(hwnd, state);
            unsafe {
                let _ = PostMessageW(hwnd, WM_SETTINGS_TEST_DONE, WPARAM(1), LPARAM(0));
            }
            return;
        }
    }
    state.conn_test_status = Some("等待浏览器确认");
    settings_update_conn_status(hwnd, state);
    set_dlg_text(
        hwnd,
        IDC_TEST_RESULT as i32,
        "请在打开的浏览器窗口中完成飞牛官方授权，授权成功后会自动连接",
    );
    let bridge = match crate::bridge::restart(&base) {
        Ok(b) => {
            // 通知 WsSource 醒过来改用新桥接（旧的失败会话停在 AuthFailed 等 SetTarget）
            let _ = state.cmd_tx.send(SourceCmd::SetTarget(
                base.clone(),
                nas.token.clone(),
                nas.gateway_cookie.clone(),
                nas.gateway_token.clone(),
            ));
            b
        }
        Err(e) => {
            if let Ok(mut g) = BRIDGE_TEST_MSG.lock() {
                *g = Some(e);
            }
            state.bridge_pending = 0;
            state.conn_test_status = Some("连接失败");
            unsafe {
                let _ = PostMessageW(hwnd, WM_SETTINGS_TEST_DONE, WPARAM(0), LPARAM(0));
            }
            return;
        }
    };
    if let Err(e) = crate::bridge::open_login(&bridge) {
        if let Ok(mut g) = BRIDGE_TEST_MSG.lock() {
            *g = Some(e);
        }
        state.bridge_pending = 0;
        state.conn_test_status = Some("连接失败");
        unsafe {
            let _ = PostMessageW(hwnd, WM_SETTINGS_TEST_DONE, WPARAM(0), LPARAM(0));
        }
        return;
    }
    let hwnd_isize = hwnd.0 as isize;
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(180);
        let (code, msg) = loop {
            if bridge.is_ws_open() {
                break (1usize, None);
            }
            if let Some(e) = bridge.error() {
                break (2usize, Some(e));
            }
            if bridge.page_abandoned() {
                break (
                    0usize,
                    Some(
                        "浏览器授权页面已关闭，已取消本次授权，请点击「测试连接」重新授权"
                            .to_string(),
                    ),
                );
            }
            if std::time::Instant::now() >= deadline {
                break (
                    0usize,
                    Some("等待浏览器登录超时，请点击「测试连接」重试".to_string()),
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(150));
        };
        if let Some(m) = msg {
            if let Ok(mut g) = BRIDGE_TEST_MSG.lock() {
                *g = Some(m);
            }
        }
        let win = HWND(hwnd_isize as *mut _);
        unsafe {
            let _ = PostMessageW(win, WM_SETTINGS_TEST_DONE, WPARAM(code), LPARAM(0));
        }
    });
}

/// 临时连接 NAS /ws 验证地址与令牌。成功则关闭 socket 返回 Ok；
/// 失败返回简短中文原因，用于设置窗“测试连接”提示。
fn test_ws(addr: &str, token: &str, cookie: &str, fnos_token: &str) -> Result<(), TestFail> {
    if crate::gateway::is_public_ip_addr(addr) {
        return Err(TestFail::Other(
            crate::gateway::PUBLIC_IP_BLOCKED_MSG.to_string(),
        ));
    }
    if crate::gateway::is_gateway_addr(addr) {
        if let Some(direct) = crate::gateway::lan_direct_addr(addr) {
            if lan_direct_reachable(addr) {
                return test_ws_lan(&direct, token);
            }
        }
        return match crate::gateway::ws_connect(addr, token, cookie, fnos_token) {
            Ok(_) => Ok(()),
            Err(e) if e.external_disabled => Err(TestFail::ExternalDisabled),
            Err(e) if e.reauth => Err(TestFail::Reauth),
            Err(e) if e.auth => Err(TestFail::Auth),
            Err(e) => Err(TestFail::Other(e.message)),
        };
    }
    test_ws_lan(addr, token)
}

fn test_ws_lan(addr: &str, token: &str) -> Result<(), TestFail> {
    let base = format!("https://{addr}");
    match crate::gateway::ws_connect(&base, token, "", "") {
        Ok(_) => Ok(()),
        Err(e) if e.external_disabled => Err(TestFail::ExternalDisabled),
        Err(e) if e.auth => Err(TestFail::Auth),
        Err(e) if e.message.contains("连接网关失败") || e.message.contains("网关无响应") => {
            Err(TestFail::Other("无法连接到 NAS，请检查地址".into()))
        }
        Err(e) => Err(TestFail::Other(e.message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnos_detail_hidden_when_switching_away_from_connection_tab() {
        assert!(fnos_msg_visible(true, false, "已取消 NAS 账号授权"));
        assert!(!fnos_msg_visible(false, false, "已取消 NAS 账号授权"));
        assert!(!fnos_msg_visible(true, true, "已取消 NAS 账号授权"));
        assert!(!fnos_msg_visible(true, false, ""));
    }

    #[test]
    fn lan_auth_failure_only_mentions_pairing_token() {
        use crate::gateway::AddrKind;
        for addr in ["192.168.1.200:18765", "8.8.8.8:18765"] {
            assert_eq!(
                connection_auth_error(addr, false),
                "配对令牌错误，请核对配对令牌后重试"
            );
            assert!(!connection_auth_error(addr, false).contains("授权"));
        }
        assert!(
            connection_auth_error("https://demo.5ddd.com/app/hetaocapsule", true)
                .contains("NAS 账号授权已失效")
        );
        // 自建域名直连同样只有配对令牌校验；带 https 的公网 IP 走网关授权
        assert_eq!(
            connection_auth_error("nas.example.com:18765", false),
            "配对令牌错误，请核对配对令牌后重试"
        );
        assert!(connection_auth_error("https://203.0.113.179:11689", true)
            .contains("NAS 账号授权已失效"));
        assert_eq!(
            account_status_copy(false, AddrKind::PublicIp, AccountStatus::LoggedOut),
            ("禁止连接", crate::gateway::PUBLIC_IP_BLOCKED_MSG)
        );
        assert_eq!(
            account_status_copy(false, AddrKind::Domain, AccountStatus::LoggedOut).1,
            "当前通过域名直连，无需 NAS 账号授权"
        );
    }

    #[test]
    fn account_status_copy_matches_states_and_has_no_internal_details() {
        let expected = [
            (AccountStatus::LoggedOut, "未授权", ""),
            (AccountStatus::Checking, "正在验证…", ""),
            (
                AccountStatus::LoggingIn,
                "正在授权…",
                "请在飞牛登录窗口中完成 NAS 账号授权",
            ),
            (AccountStatus::LoggedIn, "已授权", ""),
            (AccountStatus::Expired, "授权已失效", ""),
            (
                AccountStatus::Unverified,
                "无法验证",
                "暂时无法验证授权状态，请检查网络后重试",
            ),
        ];
        for (status, label, msg) in expected {
            let (s, d) = account_status_copy(true, crate::gateway::AddrKind::Domain, status);
            assert_eq!(s, label);
            assert_eq!(d, msg);
            let joined = format!("{s}{d}");
            for forbidden in [
                "Cookie",
                "cookie",
                "Token",
                "token",
                "DPAPI",
                "gateway_session",
            ] {
                assert!(
                    !joined.contains(forbidden),
                    "状态文案泄漏内部信息：{joined}"
                );
            }
        }
        // 已授权不再重复「已验证，可用于 FN Connect」——右上角徽标已经说明
        let (_, logged_in_msg) = account_status_copy(
            true,
            crate::gateway::AddrKind::Domain,
            AccountStatus::LoggedIn,
        );
        assert!(logged_in_msg.is_empty());
        let (s, d) = account_status_copy(
            false,
            crate::gateway::AddrKind::LanIp,
            AccountStatus::LoggedOut,
        );
        assert_eq!(s, "无需授权");
        assert_eq!(d, "当前通过局域网内网连接，无需 NAS 账号授权");
    }

    #[test]
    fn hint_icons_cover_fnos_info_and_fnos_tooltip() {
        for (i, &id) in HINT_ICON_IDS.iter().enumerate() {
            assert_eq!(hint_index(id), Some(i), "说明图标映射错误：{id}");
        }
        assert_eq!(hint_index(IDC_TOOLTIP), None);
        assert_eq!(hint_index(IDC_SEC_FNOS), None);
        let tip = HINT_TEXTS[hint_index(IDC_FNOS_INFO).expect("FNOS ⓘ 应映射到提示文案")];
        assert!(tip.contains("FN Connect") && tip.contains("外网连接"));
        assert_eq!(HINT_ICON_IDS.len(), HINT_TEXTS.len());
    }

    #[test]
    fn fnos_logo_mark_renders_white_on_blue_circle() {
        let pm = render_ctl_pixmap(46, 46, CTL_KIND_FNOS_LOGO).expect("logo pixmap");
        let (mut white, mut blue, mut transparent) = (0usize, 0usize, 0usize);
        for px in pm.data().chunks_exact(4) {
            let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
            if a == 0 {
                transparent += 1;
            } else if a > 200 && r > 180 && g > 180 && b > 180 {
                white += 1;
            } else if a > 200 && b > 180 && r < 80 {
                blue += 1;
            }
        }
        assert!(blue > 500, "蓝色圆底像素过少：{blue}");
        assert!(white > 80, "白色飞牛标识像素过少：{white}");
        assert!(transparent > 0, "圆外应保持透明（AlphaBlend 叠在卡片上）");
    }

    #[test]
    fn connection_page_cards_keep_three_sections_without_overlap() {
        let cards = settings_page_cards(0);
        assert_eq!(
            cards.len(),
            3,
            "连接页应为服务器 / NAS 账号授权 / 界面三张卡片"
        );
        for pair in cards.windows(2) {
            let bottom = pair[0].1 + pair[0].3;
            assert!(bottom <= pair[1].1, "卡片发生重叠：{pair:?}");
            assert!(pair[1].1 - bottom >= 6, "卡片间距过小：{pair:?}");
        }
        let last_bottom = cards[2].1 + cards[2].3;
        assert!(last_bottom <= SETTINGS_CLIENT_H - 16 - 30 - 20);
    }

    #[test]
    fn gateway_input_follows_typed_address_over_saved_one() {
        // 已保存为局域网地址
        let lan = crate::config::NasConfig {
            host: "192.168.1.126".into(),
            port: 18765,
            token: "t".into(),
            gateway_cookie: String::new(),
            gateway_token: String::new(),
        };
        // 输入 FN ID → 展示网关授权卡片
        assert!(settings_input_is_gateway(&lan, "demo"));
        assert!(settings_input_is_gateway(
            &lan,
            "https://demo.5ddd.com/app/hetaocapsule"
        ));
        // 仍为局域网地址 / 清空输入 → 沿用已保存地址
        assert!(!settings_input_is_gateway(&lan, "192.168.1.126:18765"));
        assert!(!settings_input_is_gateway(&lan, ""));

        // 已保存为网关地址
        let gw = crate::config::NasConfig {
            host: "https://demo.5ddd.com/app/hetaocapsule".into(),
            port: 18765,
            token: "t".into(),
            gateway_cookie: String::new(),
            gateway_token: String::new(),
        };
        assert!(settings_input_is_gateway(&gw, "demo"));
        assert!(!settings_input_is_gateway(&gw, "192.168.1.126:18765"));
    }
}
