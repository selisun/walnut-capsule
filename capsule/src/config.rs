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
        }
    }
}

fn default_host() -> String {
    "192.168.1.100".to_string()
}
fn default_port() -> u16 {
    8765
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
        format!("{}:{}", self.host, self.port)
    }
    /// 是否尚未配置：令牌为空，或地址仍是占位默认值。
    /// 注意：端口 8765 是正常默认端口，不能作为“未配置”的判据（否则每次启动都弹设置窗）。
    pub fn needs_setup(&self) -> bool {
        self.token.trim().is_empty() || self.host == default_host()
    }
    /// 解析 "host" 或 "host:port"。
    pub fn set_addr(&mut self, s: &str) -> bool {
        let s = s.trim().trim_start_matches("ws://").trim_matches('/');
        if s.is_empty() {
            return false;
        }
        match s.rsplit_once(':') {
            Some((h, p)) if !h.is_empty() => match p.parse::<u16>() {
                Ok(port) => {
                    self.host = h.to_string();
                    self.port = port;
                    true
                }
                Err(_) => {
                    // "host" 中无端口（IPv4/域名不含冒号时 rsplit 不会误判）
                    if s.parse::<u16>().is_err() && !s.contains(':') {
                        self.host = s.to_string();
                        true
                    } else {
                        false
                    }
                }
            },
            _ => {
                self.host = s.to_string();
                true
            }
        }
    }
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
}

pub fn load() -> Config {
    let path = config_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => match toml::from_str::<Config>(&text) {
            Ok(mut cfg) => {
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
    let text = toml::to_string_pretty(cfg).unwrap_or_default();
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
}
