//! 配置读写：%APPDATA%\hetao-capsule\config.toml
//! 结构按 nas / capsule 分区，其余分区预留。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub nas: NasConfig,
    #[serde(default)]
    pub capsule: CapsuleConfig,
    #[serde(default)]
    pub screen: ScreenConfig,
}

/// 外接小屏（图灵智显）设置。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenConfig {
    /// 显示模式：capsule（悬浮胶囊）| screen（机箱小屏）
    #[serde(default = "default_screen_mode")]
    pub mode: String,
    /// 显示方向：portrait | portrait-flip | landscape | landscape-flip
    #[serde(default = "default_screen_orientation")]
    pub orientation: String,
    /// 小屏配色主题：dark | bignum-light | light | bignum-dark（顺序同 SCREEN_THEMES）
    #[serde(default = "default_screen_theme")]
    pub theme: String,
    /// 小屏刷新间隔（秒）：1 | 2 | 3 | 5
    #[serde(default = "default_screen_interval")]
    pub interval: u32,
    /// 小屏亮度（10 ~ 100）：渲染端按百分比调暗整帧，100 = 原始色彩
    #[serde(default = "default_screen_brightness")]
    pub brightness: u8,
    /// 小屏开关：关闭后不再拉起 screen.ps1。
    /// 默认关闭；旧配置里已有该字段就沿用，升级不会改动用户原来的开关状态。
    #[serde(default)]
    pub enabled: bool,
    /// 小屏引擎：固定 native（Rust 小屏进程 + 快照推送）。
    /// 保留字段只为读旧配置；加载时 legacy 值会被强制归一。
    #[serde(default = "default_screen_engine")]
    pub engine: String,
    /// 小屏显示项目（与胶囊面板的卡片开关相互独立）
    #[serde(default = "default_true")]
    pub cpu: bool,
    #[serde(default = "default_true")]
    pub memory: bool,
    #[serde(default = "default_true")]
    pub gpu: bool,
    #[serde(default = "default_true")]
    pub network: bool,
    #[serde(default = "default_true")]
    pub disk: bool,
    /// 逻辑卷（NAS storage[]）卡片：默认关闭，开启后多出一张「存储」卡
    #[serde(default)]
    pub storage: bool,
    /// 温度卡（CPU/GPU 温度）：默认关闭
    #[serde(default)]
    pub temp: bool,
    /// 时钟卡（本机时间）：默认关闭
    #[serde(default)]
    pub clock: bool,
    /// 小屏接在哪一端：pc（本机渲染并占用设备）| nas（NAS 端驱动，本机不占用设备）。
    ///
    /// 设备插在 NAS 上时客户端无法自行判定（跨机器），只能由用户声明；
    /// 选 nas 后本机不再打开串口、不再拉起 hetao-screen、不再推送快照，避免双端抢设备。
    #[serde(default = "default_screen_position")]
    pub position: String,
}

impl Default for ScreenConfig {
    fn default() -> Self {
        Self {
            mode: default_screen_mode(),
            orientation: default_screen_orientation(),
            theme: default_screen_theme(),
            interval: default_screen_interval(),
            brightness: default_screen_brightness(),
            enabled: false,
            engine: default_screen_engine(),
            cpu: true,
            memory: true,
            gpu: true,
            network: true,
            disk: true,
            storage: false,
            temp: false,
            clock: false,
            position: default_screen_position(),
        }
    }
}

/// 显示模式档位（与设置窗单选顺序一致）：胶囊模式 / 三环模式 / 机箱小屏模式。
pub const SCREEN_MODE_CAPSULE: &str = "capsule";
pub const SCREEN_MODE_RINGS: &str = "rings";
pub const SCREEN_MODE_SCREEN: &str = "screen";
pub const SCREEN_MODES: [&str; 3] = [SCREEN_MODE_CAPSULE, SCREEN_MODE_RINGS, SCREEN_MODE_SCREEN];

/// 小屏方向档位（与设置窗单选顺序一致）。
pub const SCREEN_ORIENTATIONS: [&str; 4] =
    ["portrait", "portrait-flip", "landscape", "landscape-flip"];

/// 小屏配色主题档位（与设置窗卡片顺序一致）：Dark / 白色双显 / Light / 黑色双显 /
/// PulseCore 深色 / PulseCore 白色 / 月轮 / 云阶（后四个为图片底板主题，
/// 随安装包分发到用户主题目录）。
pub const SCREEN_THEMES: [&str; 8] = [
    "dark",
    "bignum-light",
    "light",
    "bignum-dark",
    "pulsecore-dark",
    "pulsecore-white",
    "l2-rings",
    "l3-masonry",
];

/// 新装机器的小屏默认主题：官方 PulseCore 深色皮肤。
pub const DEFAULT_SCREEN_THEME: &str = "pulsecore-dark";

/// 小屏刷新间隔档位（秒，与设置窗下拉框顺序一致）。
pub const SCREEN_INTERVALS: [u32; 4] = [1, 2, 3, 5];

/// 小屏接在哪一端（与设置窗分段顺序一致）：电脑端 / NAS 端。
/// 选 NAS 端后本机让位：不开串口、不拉起小屏进程、不推送快照。
pub const SCREEN_POSITION_PC: &str = "pc";
pub const SCREEN_POSITION_NAS: &str = "nas";
pub const SCREEN_POSITIONS: [&str; 2] = [SCREEN_POSITION_PC, SCREEN_POSITION_NAS];

/// 小屏引擎（B-10）。兼容引擎（PowerShell）已下线，配置字段仅用于读取旧文件。
pub const SCREEN_ENGINE_NATIVE: &str = "native";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NasConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// 配对令牌：与服务端 CAPSULE_TOKEN / 启动日志中的令牌一致
    #[serde(default)]
    pub token: String,
    /// 飞牛统一网关会话 Cookie（浏览器确权或 NAS 续期所得；局域网连接为空）
    #[serde(default)]
    pub gateway_cookie: String,
    /// 飞牛账号登录令牌（仅旧版外网网关连接使用；新版走浏览器确权桥接）
    #[serde(default)]
    pub gateway_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapsuleConfig {
    /// 窗口左上角；None 表示自动（右上角）。
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
    /// 胶囊整体不透明度 0.30..1.00
    #[serde(default = "default_opacity")]
    pub opacity: f32,
    /// 主题：light（亮色）| dark（暗色）
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 固定在任务栏（显示在任务栏上，位置锁定、始终浮于任务栏之上）
    #[serde(default)]
    pub taskbar_pin: bool,
    /// 固定在任务栏时用户拖动选择的左边缘 x（屏幕坐标）；None 表示自动选取空位
    #[serde(default)]
    pub taskbar_x: Option<i32>,
    /// 显示方向：auto（拖动到左右边缘自动竖排）| h（横向药丸）| v（竖向细长条）
    #[serde(default = "default_orientation")]
    pub orientation: String,
    /// 展开样式：panel（320 小面板）| big（贴屏幕侧边滑出的超大卡片）
    #[serde(default = "default_expand_style")]
    pub expand_style: String,
    /// 展开面板各类卡片的显示开关（收起态与任务栏三环不受影响）
    #[serde(default)]
    pub cards: CardVis,
    /// 点击面板外任意位置自动收起展开面板（默认开启）
    #[serde(default = "default_true")]
    pub click_outside_collapse: bool,
    /// 全屏应用（游戏、放映等）运行时自动隐藏悬浮窗（默认开启）
    #[serde(default = "default_true")]
    pub hide_on_fullscreen: bool,
}

impl Default for CapsuleConfig {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            opacity: 1.0,
            theme: default_theme(),
            taskbar_pin: false,
            taskbar_x: None,
            orientation: default_orientation(),
            expand_style: default_expand_style(),
            cards: CardVis::default(),
            click_outside_collapse: true,
            hide_on_fullscreen: true,
        }
    }
}

/// 主题档位（与设置窗单选顺序一致）。
pub const THEMES: [&str; 2] = ["light", "dark"];

impl CapsuleConfig {
    /// 是否暗色主题（除 "dark" 外都按亮色处理）。
    pub fn theme_dark(&self) -> bool {
        self.theme == THEMES[1]
    }
}

/// 显示方向档位（与设置窗单选顺序一致）。
pub const ORIENTATIONS: [&str; 3] = ["auto", "h", "v"];

/// 展开样式档位（与设置窗单选顺序一致）：小面板 / 超大卡片。
pub const EXPAND_STYLES: [&str; 2] = ["panel", "big"];

impl CapsuleConfig {
    /// 是否使用超大卡片作为展开形态（"big" 之外都按小面板处理）。
    pub fn expand_big(&self) -> bool {
        self.expand_style == EXPAND_STYLES[1]
    }
}

impl CapsuleConfig {
    /// 方向偏好：Some(true)=竖排，Some(false)=横排，None=自动。
    pub fn orientation_hint(&self) -> Option<bool> {
        match self.orientation.as_str() {
            "v" => Some(true),
            "h" => Some(false),
            _ => None,
        }
    }
}

/// 展开面板的卡片数量：CPU / 内存 / 显卡 / 网络 / 硬盘读写 / 存储。
/// 下标与 `CardVis::all()`、设置窗复选框顺序一致。
pub const CARD_COUNT: usize = 6;

/// 卡片默认显示顺序（下标即默认次序）。
pub const DEFAULT_CARD_ORDER: [u8; CARD_COUNT] = [0, 1, 2, 3, 4, 5];

fn default_card_order() -> [u8; CARD_COUNT] {
    DEFAULT_CARD_ORDER
}

/// 展开面板的卡片显示开关。缺字段一律视为显示，旧配置零迁移。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardVis {
    #[serde(default = "default_true")]
    pub cpu: bool,
    #[serde(default = "default_true")]
    pub memory: bool,
    #[serde(default = "default_true")]
    pub gpu: bool,
    #[serde(default = "default_true")]
    pub network: bool,
    /// 硬盘读写心电图
    #[serde(default = "default_true")]
    pub disk_io: bool,
    /// 存储状态（卷用量 / 盘用量）
    #[serde(default = "default_true")]
    pub storage: bool,
    /// 显示顺序：`CARD_COUNT` 个卡片下标的一个排列，记录用户在设置里的勾选先后
    /// （最近勾选的排最后）。缺字段时用默认顺序。
    #[serde(default = "default_card_order")]
    pub order: [u8; CARD_COUNT],
}

impl Default for CardVis {
    fn default() -> Self {
        Self {
            cpu: true,
            memory: true,
            gpu: true,
            network: true,
            disk_io: true,
            storage: true,
            order: DEFAULT_CARD_ORDER,
        }
    }
}

impl CardVis {
    /// 是否至少留下一张卡片（设置界面禁止全关）。
    pub fn any(&self) -> bool {
        self.cpu || self.memory || self.gpu || self.network || self.disk_io || self.storage
    }
    /// 按设置界面的顺序返回各项当前值，供复选框初始化与"至少保留一项"判定。
    pub fn all(&self) -> [bool; 6] {
        [
            self.cpu,
            self.memory,
            self.gpu,
            self.network,
            self.disk_io,
            self.storage,
        ]
    }
    /// 按设置界面的顺序写入各项。
    pub fn set_all(&mut self, v: [bool; 6]) {
        self.cpu = v[0];
        self.memory = v[1];
        self.gpu = v[2];
        self.network = v[3];
        self.disk_io = v[4];
        self.storage = v[5];
    }
    /// 按用户勾选先后返回**已勾选**卡片的绘制顺序（其余未勾选的跳过）。
    /// `order` 里出现重复或越界下标时自动跳过，缺项按默认顺序补在后面。
    pub fn ordered(&self) -> Vec<usize> {
        let on = self.all();
        let mut seen = [false; CARD_COUNT];
        let mut out = Vec::with_capacity(CARD_COUNT);
        for &raw in self.order.iter() {
            let i = raw as usize;
            if i < CARD_COUNT && on[i] && !seen[i] {
                seen[i] = true;
                out.push(i);
            }
        }
        for i in 0..CARD_COUNT {
            if on[i] && !seen[i] {
                out.push(i);
            }
        }
        out
    }
}

/// 把第 `idx` 张卡片挪到顺序末尾并补全成完整排列（记录勾选先后用）。
pub fn touch_order(order: &mut [u8; CARD_COUNT], idx: usize) {
    let mut v: Vec<u8> = order
        .iter()
        .copied()
        .filter(|&x| x as usize != idx)
        .collect();
    v.push(idx as u8);
    // 补全缺失下标，保证仍是 0..CARD_COUNT 的完整排列
    for i in 0..CARD_COUNT {
        if !v.contains(&(i as u8)) {
            v.push(i as u8);
        }
    }
    order.copy_from_slice(&v[..CARD_COUNT]);
}

impl Default for NasConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            token: String::new(),
            gateway_cookie: String::new(),
            gateway_token: String::new(),
        }
    }
}

fn default_host() -> String {
    "192.168.1.100".to_string()
}
fn default_port() -> u16 {
    18765
}
fn default_opacity() -> f32 {
    1.0
}
fn default_true() -> bool {
    true
}
fn default_orientation() -> String {
    ORIENTATIONS[0].to_string()
}
fn default_expand_style() -> String {
    EXPAND_STYLES[0].to_string()
}
fn default_theme() -> String {
    THEMES[0].to_string()
}
fn default_screen_mode() -> String {
    SCREEN_MODES[0].to_string()
}
fn default_screen_orientation() -> String {
    SCREEN_ORIENTATIONS[0].to_string()
}
fn default_screen_theme() -> String {
    DEFAULT_SCREEN_THEME.to_string()
}
fn default_screen_interval() -> u32 {
    2
}
fn default_screen_brightness() -> u8 {
    50
}
fn default_screen_engine() -> String {
    SCREEN_ENGINE_NATIVE.to_string()
}
fn default_screen_position() -> String {
    SCREEN_POSITION_PC.to_string()
}

impl NasConfig {
    pub fn addr(&self) -> String {
        let h = self.host.trim();
        if crate::gateway::is_gateway_addr(h) {
            return h.trim_end_matches('/').to_string();
        }
        format!("{}:{}", self.host, self.port)
    }
    /// 是否经飞牛统一网关（外网）连接。
    pub fn is_gateway(&self) -> bool {
        crate::gateway::is_gateway_addr(self.addr().as_str())
    }
    /// 顶栏展示用的主机名：飞牛网关主域名显示 FN ID，不暴露完整内部路径。
    pub fn display_host(&self) -> String {
        if self.is_gateway() {
            if let Some(id) = crate::gateway::fn_id_from_gateway_url(self.addr().as_str()) {
                return id;
            }
            if let Ok(u) = crate::gateway::parse_url(self.addr().as_str()) {
                let default_port = if u.secure { 443 } else { 80 };
                let host = if u.host.contains(':') {
                    format!("[{}]", u.host)
                } else {
                    u.host
                };
                return if u.port == default_port {
                    host
                } else {
                    format!("{host}:{}", u.port)
                };
            }
        }
        self.host.clone()
    }
    /// 设置窗连接输入框的回显：FN ID 优先；局域网旧配置仍显示原 host:port。
    pub fn input_addr(&self) -> String {
        if self.is_gateway() {
            if let Some(id) = crate::gateway::fn_id_from_gateway_url(self.addr().as_str()) {
                return id;
            }
        }
        self.addr()
    }
    /// 是否尚未配置：令牌为空，或地址仍是占位默认值。
    /// 注意：端口 18765 是正常默认端口，不能作为“未配置”的判据（否则每次启动都弹设置窗）。
    pub fn needs_setup(&self) -> bool {
        self.token.trim().is_empty() || self.host == default_host()
    }
    /// 解析地址：
    /// - FN ID / FN 域名：解析为飞牛统一网关地址
    /// - 域名：自动补全 `https://`，走飞牛统一网关授权
    /// - 内网 IP（可带端口/协议）：规范为内网直连 `host:port`，不补 `https://`
    /// - 公网 IP：禁止连接，返回 false
    pub fn set_addr(&mut self, s: &str) -> bool {
        let s = s.trim();
        if s.is_empty() {
            return false;
        }
        if let Some(url) = crate::gateway::fn_id_gateway_url(s) {
            // 地址变化则旧会话不再适用
            if url != self.addr() {
                self.gateway_cookie.clear();
                self.gateway_token.clear();
            }
            self.host = url;
            return true;
        }
        use crate::gateway::AddrKind;
        match crate::gateway::addr_kind(s) {
            AddrKind::PublicIp => false,
            AddrKind::LanIp => self.set_lan_addr(s),
            AddrKind::Domain => {
                let Some(url) = crate::gateway::normalize_domain_gateway_url(s) else {
                    return false;
                };
                // 设置窗原样提交网关地址时保留已有会话；地址变化则旧会话不再适用
                if url != self.addr() {
                    self.gateway_cookie.clear();
                    self.gateway_token.clear();
                }
                self.host = url;
                true
            }
        }
    }

    /// 内网 IP 直连地址归一：去掉协议与路径，只保留 host 与端口。
    fn set_lan_addr(&mut self, s: &str) -> bool {
        let lower = s.to_ascii_lowercase();
        let has_scheme = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ws://")
            || lower.starts_with("wss://");
        if has_scheme {
            let Ok(u) = crate::gateway::parse_url(s) else {
                return false;
            };
            let port = if u.secure {
                u.port
            } else {
                match u.port {
                    80 => 443,
                    5666 => 5667,
                    p => p,
                }
            };
            let host = if u.host.contains(':') {
                format!("[{}]", u.host)
            } else {
                u.host
            };
            self.gateway_cookie.clear();
            self.gateway_token.clear();
            self.host = host;
            self.port = port;
            return true;
        }
        let s = s.trim_start_matches("ws://").trim_matches('/');
        if s.is_empty() {
            return false;
        }
        // 方括号 IPv6：[host]:port / [host]
        if let Some(rest) = s.strip_prefix('[') {
            let Some(end) = rest.find(']') else {
                return false;
            };
            let host = &rest[..end];
            let tail = &rest[end + 1..];
            let port = if tail.is_empty() {
                self.port
            } else if let Some(p) = tail.strip_prefix(':') {
                match p.parse::<u16>() {
                    Ok(p) => p,
                    Err(_) => return false,
                }
            } else {
                return false;
            };
            self.gateway_cookie.clear();
            self.gateway_token.clear();
            self.host = format!("[{host}]");
            self.port = port;
            return true;
        }
        match s.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() && !h.contains(':') => match p.parse::<u16>() {
                Ok(port) => {
                    self.host = h.to_string();
                    self.port = port;
                    self.gateway_cookie.clear();
                    self.gateway_token.clear();
                    true
                }
                Err(_) => false,
            },
            Some(_) => false,
            None => {
                self.host = s.to_string();
                self.gateway_cookie.clear();
                self.gateway_token.clear();
                true
            }
        }
    }
}

/// 浏览器确权桥接得到的外网飞牛会话凭据，待 UI 线程写入配置并落盘。
static PENDING_GW_CRED: std::sync::Mutex<Option<(String, String, String)>> =
    std::sync::Mutex::new(None);

pub fn queue_gateway_cred(target: String, fnos: String, cookie: String) {
    if let Ok(mut g) = PENDING_GW_CRED.lock() {
        *g = Some((target, fnos, cookie));
    }
}

pub fn take_gateway_cred() -> Option<(String, String, String)> {
    PENDING_GW_CRED.lock().ok().and_then(|mut g| g.take())
}

pub fn config_path() -> PathBuf {
    let dir = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("hetao-capsule");
    let _ = std::fs::create_dir_all(&dir);
    dir.join("config.toml")
}

/// 旧配置归一：已下线的主题名映射到现有主题；兼容引擎（PowerShell）一律升级为 native。
fn migrate(cfg: &mut Config) {
    // white→light、official（浅色）→bignum-light；forest、nas、tuning（黑绿）已下线，一律回 dark
    if cfg.screen.theme == "white" {
        cfg.screen.theme = "light".to_string();
    } else if cfg.screen.theme == "official" {
        cfg.screen.theme = "bignum-light".to_string();
    } else if cfg.screen.theme == "tuning"
        || cfg.screen.theme == "forest"
        || cfg.screen.theme == "nas"
    {
        cfg.screen.theme = "dark".to_string();
    }
    if cfg.screen.engine != SCREEN_ENGINE_NATIVE {
        cfg.screen.engine = SCREEN_ENGINE_NATIVE.to_string();
    }
    // 手改配置写了未知取值时回落到「电脑端」，避免本机既不驱动也无人驱动
    if !SCREEN_POSITIONS.contains(&cfg.screen.position.as_str()) {
        cfg.screen.position = SCREEN_POSITION_PC.to_string();
    }
    cfg.screen.brightness = cfg.screen.brightness.clamp(10, 100);
    // 网关地址统一强制 https；自定义域名补齐应用入口路径；旧地址变化后旧会话不再适用
    // （公网 IP 配置保持原样，由界面/连接入口统一禁止；内网 IP 直连不变）
    if crate::gateway::is_gateway_addr(&cfg.nas.host) {
        let normalized = crate::gateway::normalize_domain_gateway_url(&cfg.nas.host)
            .unwrap_or_else(|| crate::gateway::force_https(&cfg.nas.host));
        if normalized != cfg.nas.host {
            cfg.nas.host = normalized;
            cfg.nas.gateway_cookie.clear();
            cfg.nas.gateway_token.clear();
        }
    }
}

pub fn load() -> Config {
    let path = config_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => match toml::from_str::<Config>(&text) {
            Ok(mut cfg) => {
                if cfg.nas.token.starts_with("dpapi:") {
                    match crate::secure_store::unprotect_text(&cfg.nas.token) {
                        Some(plain) => cfg.nas.token = plain,
                        None => {
                            // 解密失败时不把密文当令牌使用，按未填写处理
                            cfg.nas.token.clear();
                        }
                    }
                }
                migrate(&mut cfg);
                cfg
            }
            Err(e) => {
                // 配置损坏：记录错误并回退到默认值（避免启动失败）
                eprintln!("警告：配置文件解析失败（{}），使用默认配置", e);
                Config::default()
            }
        },
        Err(_) => {
            // 首次运行：写一份默认配置方便用户手改
            let cfg = Config::default();
            let _ = save(&cfg);
            cfg
        }
    }
}

pub fn save(cfg: &Config) -> std::io::Result<()> {
    let mut out = cfg.clone();
    if !cfg.nas.token.is_empty() && !cfg.nas.token.starts_with("dpapi:") {
        if let Some(enc) = crate::secure_store::protect_text(&cfg.nas.token) {
            out.nas.token = enc;
        }
    }
    let text = toml::to_string_pretty(&out).unwrap_or_default();
    std::fs::write(config_path(), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_powershell_engine_is_upgraded_to_native() {
        let mut cfg = Config::default();
        cfg.screen.engine = "powershell".to_string();
        migrate(&mut cfg);
        assert_eq!(cfg.screen.engine, SCREEN_ENGINE_NATIVE);
    }

    #[test]
    fn unknown_engine_is_upgraded_to_native() {
        let mut cfg = Config::default();
        cfg.screen.engine = "whatever".to_string();
        migrate(&mut cfg);
        assert_eq!(cfg.screen.engine, SCREEN_ENGINE_NATIVE);
    }

    #[test]
    fn legacy_theme_names_are_mapped() {
        for (input, expected) in [
            ("white", "light"),
            ("official", "bignum-light"),
            ("tuning", "dark"),
            ("forest", "dark"),
            ("nas", "dark"),
            ("dark", "dark"),
        ] {
            let mut cfg = Config::default();
            cfg.screen.theme = input.to_string();
            migrate(&mut cfg);
            assert_eq!(cfg.screen.theme, expected, "输入 {input}");
        }
    }

    #[test]
    fn default_config_uses_native_engine() {
        assert_eq!(Config::default().screen.engine, SCREEN_ENGINE_NATIVE);
    }

    #[test]
    fn brightness_defaults_to_half_and_is_clamped() {
        assert_eq!(Config::default().screen.brightness, 50);
        for (input, expected) in [(0u8, 10u8), (5, 10), (60, 60), (200, 100)] {
            let mut cfg = Config::default();
            cfg.screen.brightness = input;
            migrate(&mut cfg);
            assert_eq!(cfg.screen.brightness, expected, "输入 {input}");
        }
    }

    #[test]
    fn screen_position_defaults_to_pc() {
        assert_eq!(Config::default().screen.position, SCREEN_POSITION_PC);
    }

    #[test]
    fn old_config_without_position_loads_as_pc() {
        // 老配置文件没有 position 字段：反序列化必须补默认值，不能拒载
        let cfg: Config = toml::from_str("[screen]\nenabled = true\n").expect("解析旧配置");
        assert_eq!(cfg.screen.position, SCREEN_POSITION_PC);
    }

    #[test]
    fn unknown_position_falls_back_to_pc() {
        let mut cfg = Config::default();
        cfg.screen.position = "server".to_string();
        migrate(&mut cfg);
        assert_eq!(cfg.screen.position, SCREEN_POSITION_PC);

        let mut cfg = Config::default();
        cfg.screen.position = SCREEN_POSITION_NAS.to_string();
        migrate(&mut cfg);
        assert_eq!(cfg.screen.position, SCREEN_POSITION_NAS, "合法值不应被改写");
    }

    #[test]
    fn fn_id_resolves_to_gateway_url() {
        let mut nas = NasConfig {
            token: "t".into(),
            ..NasConfig::default()
        };
        assert!(nas.set_addr("demo"));
        assert_eq!(nas.addr(), "https://demo.5ddd.com/app/hetaocapsule");
        assert!(nas.is_gateway());
        assert_eq!(nas.display_host(), "demo");
        assert_eq!(nas.input_addr(), "demo");
        assert!(!nas.needs_setup());

        // 设置窗原样提交同一 FN ID 时保留会话；换成另一个 FN ID 则清空旧会话
        nas.gateway_cookie = "fnos-token=abc; fnos-long-token=def".into();
        nas.gateway_token = "fnos-token-value".into();
        assert!(nas.set_addr("demo"));
        assert_eq!(nas.gateway_cookie, "fnos-token=abc; fnos-long-token=def");
        assert!(nas.set_addr("demo.5ddd.com"));
        assert_eq!(nas.gateway_cookie, "fnos-token=abc; fnos-long-token=def");
        assert!(nas.set_addr("other"));
        assert_eq!(nas.addr(), "https://other.5ddd.com/app/hetaocapsule");
        assert!(nas.gateway_cookie.is_empty());
        assert!(nas.gateway_token.is_empty());

        // 改成局域网地址同样清空会话
        nas.gateway_cookie = "fnos-token=abc".into();
        nas.gateway_token = "tok".into();
        assert!(nas.set_addr("192.168.1.2:18765"));
        assert!(nas.gateway_cookie.is_empty());
        assert!(nas.gateway_token.is_empty());
        assert_eq!(nas.addr(), "192.168.1.2:18765");
        assert!(!nas.is_gateway());

        // FN Connect 应用子域名直连（不带应用路径）
        assert!(nas.set_addr("https://hetaocapsule.demo.5ddd.com"));
        assert_eq!(nas.addr(), "https://hetaocapsule.demo.5ddd.com");
        assert!(nas.set_addr("hetaocapsule.demo.fnnas.net"));
        assert_eq!(nas.addr(), "https://hetaocapsule.demo.fnnas.net");
    }

    #[test]
    fn legacy_plain_address_still_works() {
        let mut nas = NasConfig::default();
        assert!(nas.set_addr("192.168.1.5"));
        assert_eq!(nas.addr(), "192.168.1.5:18765");
        assert!(nas.set_addr("192.168.1.5:9000"));
        assert_eq!(nas.addr(), "192.168.1.5:9000");
        assert!(nas.set_addr("ws://192.168.1.5:9000"));
        assert_eq!(nas.addr(), "192.168.1.5:9000");
        // 域名自动补全 https:// 并补齐飞牛应用入口路径
        let mut nas = NasConfig::default();
        assert!(nas.set_addr("nas.local"));
        assert_eq!(nas.addr(), "https://nas.local/app/hetaocapsule");
        assert!(nas.is_gateway());
        assert!(!nas.set_addr("  "));
        assert!(!nas.set_addr("host:notaport"));
        // 外网连接码已下线
        assert!(!nas.set_addr("hetao-gw://eyJ1IjoiaHR0cHM6Ly9hLmV4YW1wbGUifQ"));
    }

    #[test]
    fn gateway_addresses_are_forced_to_https() {
        let mut nas = NasConfig::default();
        // 填 http 网关地址归一为 https，端口 5666/80 映射到 5667/443
        assert!(nas.set_addr("http://nas.example.com:5666/app/hetaocapsule"));
        assert_eq!(nas.addr(), "https://nas.example.com:5667/app/hetaocapsule");

        assert!(nas.set_addr("http://nas.example.com:80/app/hetaocapsule"));
        assert_eq!(nas.addr(), "https://nas.example.com/app/hetaocapsule");

        // 裸域名自动补全 https:// 并补齐应用入口路径
        assert!(nas.set_addr("nas.example.com"));
        assert_eq!(nas.addr(), "https://nas.example.com/app/hetaocapsule");
        assert!(nas.is_gateway());
        assert!(nas.set_addr("nas.example.com:8443"));
        assert_eq!(nas.addr(), "https://nas.example.com:8443/app/hetaocapsule");

        // 自定义域名已带 https 但缺应用路径时也补齐（/health 与 /ws 都在该路径下）
        assert!(nas.set_addr("https://fn.mzl.cc"));
        assert_eq!(nas.addr(), "https://fn.mzl.cc/app/hetaocapsule");
        assert!(nas.is_gateway());

        // 内网 IP 保持直连，不补 https://
        assert!(nas.set_addr("http://192.168.1.9:5666/app/hetaocapsule"));
        assert_eq!(nas.addr(), "192.168.1.9:5667");
        assert!(!nas.is_gateway());
        assert!(nas.set_addr("172.20.1.8:18765"));
        assert_eq!(nas.addr(), "172.20.1.8:18765");
        assert!(!nas.is_gateway());

        // 公网 IP 一律禁止连接（裸 IP 或带协议均拒绝）
        assert!(!nas.set_addr("https://203.0.113.179:11689"));
        assert!(!nas.set_addr("203.0.113.179:11689"));
        assert!(!nas.set_addr("8.8.8.8"));
        assert_eq!(nas.addr(), "172.20.1.8:18765");
        assert!(crate::gateway::is_public_ip_addr(
            "https://203.0.113.179:11689"
        ));

        // 旧配置中的 http 网关地址在 migrate 时迁移
        let mut cfg = Config::default();
        cfg.nas.host = "http://nas.example.com:5666/app/hetaocapsule".to_string();
        cfg.nas.gateway_cookie = "old=1".to_string();
        cfg.nas.gateway_token = "oldtok".to_string();
        migrate(&mut cfg);
        assert_eq!(
            cfg.nas.host,
            "https://nas.example.com:5667/app/hetaocapsule"
        );
        assert!(cfg.nas.gateway_cookie.is_empty());
        assert!(cfg.nas.gateway_token.is_empty());

        // 旧配置中的公网 IP 保持原样，但会被识别为禁止连接
        let mut cfg = Config::default();
        cfg.nas.host = "203.0.113.179".to_string();
        cfg.nas.port = 11689;
        migrate(&mut cfg);
        assert_eq!(cfg.nas.addr(), "203.0.113.179:11689");
        assert!(crate::gateway::is_public_ip_addr(&cfg.nas.addr()));

        // 已保存的自定义域名地址迁移时补齐应用入口路径
        let mut cfg = Config::default();
        cfg.nas.host = "https://fn.mzl.cc".to_string();
        migrate(&mut cfg);
        assert_eq!(cfg.nas.addr(), "https://fn.mzl.cc/app/hetaocapsule");

        // 局域网 IP 仍保持直连，不强制网关授权
        let mut cfg = Config::default();
        cfg.nas.host = "192.168.1.5".to_string();
        cfg.nas.port = 18765;
        migrate(&mut cfg);
        assert_eq!(cfg.nas.addr(), "192.168.1.5:18765");
        assert!(!cfg.nas.is_gateway());
    }
}
