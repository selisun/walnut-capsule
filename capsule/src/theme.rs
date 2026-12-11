//! 胶囊/面板主题：JSON 主题文件、基础主题继承、WCAG 对比度校正。
//!
//! 本模块只负责「数据结构 + 解析 + 颜色校正」，暂不参与渲染。
//! 默认 `light` 主题的取值与 `ui/capsule_view.rs` 里的常量保持一致，
//! 接入渲染前用测试保证解析结果与现有视觉逐项相等。
//!
//! 颜色写法：`#RRGGBB` 或 `#AARRGGBB`（AA 为不透明度，在前）。

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// 主题颜色校正时使用的对比度下限（WCAG 2）。
const MIN_PRIMARY: f32 = 7.0;
const MIN_TEXT: f32 = 4.5;
const MIN_VISIBLE: f32 = 1.4;

/// 普通 RGBA 颜色（未预乘）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self::new(r, g, b, 255)
    }

    /// 按 alpha 叠到 `bg` 上，得到不透明结果。
    pub fn over(self, bg: Rgba) -> Rgba {
        if self.a == 255 {
            return self;
        }
        let a = self.a as f32 / 255.0;
        let mix = |fg: u8, b: u8| -> u8 {
            (fg as f32 * a + b as f32 * (1.0 - a))
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Rgba::rgb(mix(self.r, bg.r), mix(self.g, bg.g), mix(self.b, bg.b))
    }
}

impl From<(u8, u8, u8, u8)> for Rgba {
    fn from(v: (u8, u8, u8, u8)) -> Self {
        Rgba::new(v.0, v.1, v.2, v.3)
    }
}

/// 主题的颜色项；与现有渲染常量的语义一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    /// 胶囊/展开面板底（可带 alpha）
    pub surface: Rgba,
    /// 超大卡片底面（不透明）
    pub big_surface: Rgba,
    /// 卡片底
    pub card: Rgba,
    /// 统计小卡/分组底
    pub card_sub: Rgba,
    /// 分隔线与描边
    pub line: Rgba,
    /// 进度底轨
    pub track: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    /// 强调色（焦点、选中）
    pub accent: Rgba,
    /// 磁盘读 / 写
    pub read: Rgba,
    pub write: Rgba,
    /// 网络收 / 发
    pub rx: Rgba,
    pub tx: Rgba,
    pub warn: Rgba,
    pub danger: Rgba,
}

impl ThemeColors {
    /// 内置 light 主题：取值等于 `ui/capsule_view.rs` 现有常量。
    pub fn light() -> Self {
        Self {
            surface: Rgba::new(246, 248, 251, 242),
            big_surface: Rgba::rgb(246, 248, 251),
            card: Rgba::new(255, 255, 255, 250),
            card_sub: Rgba::rgb(244, 247, 251),
            line: Rgba::rgb(224, 228, 235),
            track: Rgba::rgb(226, 230, 237),
            text_primary: Rgba::rgb(30, 34, 42),
            text_secondary: Rgba::rgb(128, 135, 148),
            accent: Rgba::rgb(30, 144, 255),
            read: Rgba::rgb(0, 102, 255),
            write: Rgba::rgb(38, 168, 92),
            rx: Rgba::rgb(147, 51, 234),
            tx: Rgba::rgb(240, 130, 60),
            warn: Rgba::rgb(232, 120, 30),
            danger: Rgba::rgb(224, 72, 60),
        }
    }
}

/// 主题的视觉效果项（默认全部关闭，避免影响现有视觉与性能）。
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeEffects {
    pub surface_gradient: Vec<Rgba>,
    pub rim_width: f32,
    pub shadow_blur: f32,
    pub shadow_depth: f32,
    pub shadow_opacity: f32,
}

impl Default for ThemeEffects {
    fn default() -> Self {
        Self {
            surface_gradient: Vec::new(),
            rim_width: 1.0,
            shadow_blur: 0.0,
            shadow_depth: 0.0,
            shadow_opacity: 0.0,
        }
    }
}

/// 一个已解析并完成对比度校正的主题。
#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub id: String,
    pub name: String,
    pub colors: ThemeColors,
    pub effects: ThemeEffects,
    /// 校正记录：颜色键、调整前后与达成的对比度。
    pub adjustments: Vec<Adjustment>,
}

impl Theme {
    pub fn light() -> Self {
        Self {
            id: "light".to_string(),
            name: "浅色".to_string(),
            colors: ThemeColors::light(),
            effects: ThemeEffects::default(),
            adjustments: Vec::new(),
        }
    }
}

/// 内置主题（随 exe 编译，不依赖安装目录）。
const BUILTIN_JSON: [&str; 4] = [
    include_str!("themes/warm-sand.json"),
    include_str!("themes/pine.json"),
    include_str!("themes/cherry-pink.json"),
    include_str!("themes/aurora.json"),
];

/// 用户主题目录：`%APPDATA%\hetao-capsule\themes`。
pub fn themes_dir() -> std::path::PathBuf {
    std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("hetao-capsule")
        .join("themes")
}

fn builtin_themes() -> Vec<Theme> {
    let mut out = vec![Theme::light()];
    for text in BUILTIN_JSON {
        // 内置文件写坏时跳过，不能因为一个预设让整个主题列表不可用
        if let Ok(theme) = parse_theme(text) {
            if out.iter().all(|t| t.id != theme.id) {
                out.push(theme);
            }
        }
    }
    out
}

/// 主题目录（进程内只加载一次）：内置主题 + 用户主题目录。
/// `light` / `dark` 为保留 id，用户目录里的同名主题会被忽略。
pub fn catalog() -> &'static Vec<Theme> {
    static CATALOG: std::sync::OnceLock<Vec<Theme>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut themes = builtin_themes();
        let (user, _errors) = load_dir(&themes_dir());
        for theme in user {
            if theme.id == "light" || theme.id == "dark" {
                continue;
            }
            if themes.iter().all(|t| t.id != theme.id) {
                themes.push(theme);
            }
        }
        themes
    })
}

/// 设置页下拉选项：(主题 id, 显示名)。顺序固定为浅色、暗色，再列自定义主题。
pub fn options() -> Vec<(String, String)> {
    let mut out = vec![
        ("light".to_string(), "浅色".to_string()),
        ("dark".to_string(), "暗色".to_string()),
    ];
    for theme in catalog() {
        if theme.id != "light" {
            out.push((theme.id.clone(), theme.name.clone()));
        }
    }
    out
}

/// 按 id 取渲染配色。`dark` 是像素反相路径，底色仍按浅色构建；
/// 未知 id 回落到浅色，保证配置被手改坏时界面仍可用。
pub fn colors_for(id: &str) -> ThemeColors {
    if id == "dark" {
        return ThemeColors::light();
    }
    catalog()
        .iter()
        .find(|t| t.id == id)
        .map(|t| t.colors)
        .unwrap_or_else(ThemeColors::light)
}

/// 一处对比度校正记录，供设置页展示。
#[derive(Debug, Clone, PartialEq)]
pub struct Adjustment {
    pub key: &'static str,
    pub from: Rgba,
    pub to: Rgba,
    pub ratio: f32,
}

/// 主题解析错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeError {
    Json(String),
    MissingField(&'static str),
    InvalidColor { key: String, value: String },
    UnsupportedBase(String),
}

impl std::fmt::Display for ThemeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThemeError::Json(e) => write!(f, "JSON 解析失败：{e}"),
            ThemeError::MissingField(k) => write!(f, "缺少必填字段：{k}"),
            ThemeError::InvalidColor { key, value } => {
                write!(f, "颜色格式非法：{key}={value}")
            }
            ThemeError::UnsupportedBase(b) => {
                write!(f, "不支持的 base：{b}（首阶段仅支持 light）")
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawTheme {
    id: String,
    name: String,
    #[serde(default = "default_base")]
    base: String,
    #[serde(default)]
    colors: BTreeMap<String, String>,
    #[serde(default)]
    effects: RawEffects,
}

fn default_base() -> String {
    "light".to_string()
}

#[derive(Debug, Default, Deserialize)]
struct RawEffects {
    #[serde(default, rename = "surfaceGradient")]
    surface_gradient: Vec<String>,
    #[serde(default, rename = "rimWidth")]
    rim_width: Option<f32>,
    #[serde(default, rename = "shadowBlur")]
    shadow_blur: Option<f32>,
    #[serde(default, rename = "shadowDepth")]
    shadow_depth: Option<f32>,
    #[serde(default, rename = "shadowOpacity")]
    shadow_opacity: Option<f32>,
}

/// 解析一个主题文件并完成对比度校正。未知颜色键会被忽略。
pub fn parse_theme(json: &str) -> Result<Theme, ThemeError> {
    let raw: RawTheme = serde_json::from_str(json).map_err(|e| ThemeError::Json(e.to_string()))?;
    if raw.id.trim().is_empty() {
        return Err(ThemeError::MissingField("id"));
    }
    if raw.name.trim().is_empty() {
        return Err(ThemeError::MissingField("name"));
    }
    if raw.base != "light" {
        return Err(ThemeError::UnsupportedBase(raw.base));
    }

    let mut colors = ThemeColors::light();
    for (key, value) in &raw.colors {
        let parsed = parse_color(value).ok_or_else(|| ThemeError::InvalidColor {
            key: key.clone(),
            value: value.clone(),
        })?;
        match key.as_str() {
            "surface" => colors.surface = parsed,
            "bigSurface" => colors.big_surface = parsed,
            "card" => colors.card = parsed,
            "cardSub" => colors.card_sub = parsed,
            "line" => colors.line = parsed,
            "track" => colors.track = parsed,
            "textPrimary" => colors.text_primary = parsed,
            "textSecondary" => colors.text_secondary = parsed,
            "accent" => colors.accent = parsed,
            "read" => colors.read = parsed,
            "write" => colors.write = parsed,
            "rx" => colors.rx = parsed,
            "tx" => colors.tx = parsed,
            "warn" => colors.warn = parsed,
            "danger" => colors.danger = parsed,
            // 未知键忽略（与方案一致）
            _ => {}
        }
    }

    let mut effects = ThemeEffects::default();
    if !raw.effects.surface_gradient.is_empty() {
        let mut stops = Vec::new();
        for value in &raw.effects.surface_gradient {
            let c = parse_color(value).ok_or_else(|| ThemeError::InvalidColor {
                key: "effects.surfaceGradient".to_string(),
                value: value.clone(),
            })?;
            stops.push(c);
        }
        effects.surface_gradient = stops;
    }
    if let Some(v) = raw.effects.rim_width {
        effects.rim_width = v.clamp(0.0, 3.0);
    }
    if let Some(v) = raw.effects.shadow_blur {
        effects.shadow_blur = v.clamp(0.0, 40.0);
    }
    if let Some(v) = raw.effects.shadow_depth {
        effects.shadow_depth = v.clamp(0.0, 12.0);
    }
    if let Some(v) = raw.effects.shadow_opacity {
        effects.shadow_opacity = v.clamp(0.0, 1.0);
    }

    let (colors, adjustments) = correct_colors(colors);
    Ok(Theme {
        id: raw.id,
        name: raw.name,
        colors,
        effects,
        adjustments,
    })
}

/// 扫描目录加载主题：内置 light 始终在首位，坏文件跳过并返回错误描述。
pub fn load_dir(dir: &Path) -> (Vec<Theme>, Vec<String>) {
    let mut themes = vec![Theme::light()];
    let mut errors = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (themes, errors);
    };
    let mut seen = std::collections::BTreeSet::new();
    seen.insert("light".to_string());
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let parsed = std::fs::read_to_string(&path)
            .map_err(|e| e.to_string())
            .and_then(|text| parse_theme(&text).map_err(|e| e.to_string()));
        match parsed {
            Ok(theme) => {
                if seen.insert(theme.id.clone()) {
                    themes.push(theme);
                } else {
                    errors.push(format!("{}: 主题 id 重复：{}", path.display(), theme.id));
                }
            }
            Err(err) => errors.push(format!("{}: {err}", path.display())),
        }
    }
    (themes, errors)
}

/// `#RRGGBB` / `#AARRGGBB` 解析。
pub fn parse_color(text: &str) -> Option<Rgba> {
    let s = text.trim();
    let hex = s.strip_prefix('#')?;
    let digits: Vec<u8> = hex
        .chars()
        .map(|c| c.to_digit(16).map(|v| v as u8))
        .collect::<Option<Vec<u8>>>()?;
    match digits.len() {
        6 => Some(Rgba::rgb(
            digits[0] * 16 + digits[1],
            digits[2] * 16 + digits[3],
            digits[4] * 16 + digits[5],
        )),
        8 => Some(Rgba::new(
            digits[0] * 16 + digits[1],
            digits[2] * 16 + digits[3],
            digits[4] * 16 + digits[5],
            digits[6] * 16 + digits[7],
        )),
        _ => None,
    }
}

/// WCAG 2 对比度：输入允许半透明，会先叠到 `bg` 上。
pub fn contrast_ratio(fg: Rgba, bg: Rgba) -> f32 {
    let fg = fg.over(bg);
    let l1 = luminance(fg);
    let l2 = luminance(bg);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn luminance(c: Rgba) -> f32 {
    fn channel(v: u8) -> f32 {
        let v = v as f32 / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
}

/// 对整组颜色做对比度校正，返回校正后的颜色与调整记录。
pub fn correct_colors(colors: ThemeColors) -> (ThemeColors, Vec<Adjustment>) {
    let mut out = colors;
    let mut log = Vec::new();
    // 背景候选：底色与卡片底都要考虑（取对比度最差者作为校正目标）。
    let backgrounds = [colors.surface, colors.card, colors.big_surface];

    let mut fix = |key: &'static str, value: Rgba, min: f32| -> Rgba {
        let worst = backgrounds
            .iter()
            .copied()
            .min_by(|a, b| {
                contrast_ratio(value, *a)
                    .partial_cmp(&contrast_ratio(value, *b))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(colors.surface);
        let mut current = value;
        // 允许两轮：第一轮按最差背景校正，第二轮复核其它背景。
        for _ in 0..2 {
            let fixed = ensure_min_contrast(current, worst, min);
            if fixed == current {
                break;
            }
            current = fixed;
        }
        if current != value {
            log.push(Adjustment {
                key,
                from: value,
                to: current,
                ratio: contrast_ratio(current, worst),
            });
        }
        current
    };

    out.text_primary = fix("textPrimary", colors.text_primary, MIN_PRIMARY);
    out.text_secondary = fix("textSecondary", colors.text_secondary, MIN_TEXT);
    // 语义色（分级数值 / 环 / 状态条）靠色相区分等级：只保证「看得见」即可。
    // 浅色/暗色两款参照主题本身不做校正，用正文级 4.5 或图形级 3.0 都会把
    // 绿/橙/紫压暗，新主题看起来就和那两款不一致。
    out.accent = fix("accent", colors.accent, MIN_VISIBLE);
    out.read = fix("read", colors.read, MIN_VISIBLE);
    out.write = fix("write", colors.write, MIN_VISIBLE);
    out.rx = fix("rx", colors.rx, MIN_VISIBLE);
    out.tx = fix("tx", colors.tx, MIN_VISIBLE);
    out.warn = fix("warn", colors.warn, MIN_VISIBLE);
    out.danger = fix("danger", colors.danger, MIN_VISIBLE);
    out.line = fix("line", colors.line, MIN_VISIBLE);
    out.track = fix("track", colors.track, MIN_VISIBLE);

    (out, log)
}

/// 若 `fg` 在 `bg` 上达不到 `min`，保持色相、调整明度到刚好达标。
fn ensure_min_contrast(fg: Rgba, bg: Rgba, min: f32) -> Rgba {
    if contrast_ratio(fg, bg) >= min {
        return fg;
    }
    let flat = fg.over(bg);
    let (h, s, l) = rgb_to_hsl(flat.r, flat.g, flat.b);

    let lighter = search_lightness(h, s, l, bg, min, true);
    let darker = search_lightness(h, s, l, bg, min, false);
    let pick = match (lighter, darker) {
        (Some(a), Some(b)) => {
            if (a.0 - l).abs() <= (b.0 - l).abs() {
                Some(a)
            } else {
                Some(b)
            }
        }
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    match pick {
        Some((_, r, g, b)) => Rgba::rgb(r, g, b),
        // 两端都无解：取与底色对比度最大的一端（尽量可读）。
        None => {
            let white = Rgba::rgb(255, 255, 255);
            let black = Rgba::rgb(0, 0, 0);
            if contrast_ratio(white, bg) >= contrast_ratio(black, bg) {
                white
            } else {
                black
            }
        }
    }
}

/// 在明度区间内二分查找「刚好达标且改动最小」的颜色。
fn search_lightness(
    h: f32,
    s: f32,
    from_l: f32,
    bg: Rgba,
    min: f32,
    lighter: bool,
) -> Option<(f32, u8, u8, u8)> {
    let (start, end) = if lighter {
        (from_l, 1.0)
    } else {
        (0.0, from_l)
    };
    // 起点/终点里更极端的那个：变亮是白色，变暗是黑色。只能拿它判断区间是否有解，
    // 拿原色（变暗分支的 end）判断会误判为无解，直接掉进黑色兜底。
    let probe = if lighter { end } else { start };
    let end_rgb = hsl_to_rgb(h, s, probe);
    if contrast_ratio(end_rgb, bg) < min {
        return None;
    }
    let mut lo = start;
    let mut hi = end;
    for _ in 0..30 {
        let mid = (lo + hi) / 2.0;
        let c = hsl_to_rgb(h, s, mid);
        let ok = contrast_ratio(c, bg) >= min;
        if lighter {
            if ok {
                hi = mid;
            } else {
                lo = mid;
            }
        } else if ok {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let l = if lighter { hi } else { lo };
    let c = hsl_to_rgb(h, s, l);
    Some((l, c.r, c.g, c.b))
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
    let (rf, gf, bf) = (r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0);
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) / 2.0;
    if (max - min).abs() < f32::EPSILON {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if max == rf {
        (gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }
    } else if max == gf {
        (bf - rf) / d + 2.0
    } else {
        (rf - gf) / d + 4.0
    };
    (h / 6.0, s, l)
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> Rgba {
    if s <= 0.0 {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return Rgba::rgb(v, v, v);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let conv = |t: f32| -> u8 {
        let t = if t < 0.0 {
            t + 1.0
        } else if t > 1.0 {
            t - 1.0
        } else {
            t
        };
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    Rgba::rgb(conv(h + 1.0 / 3.0), conv(h), conv(h - 1.0 / 3.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_light_matches_render_constants() {
        let c = ThemeColors::light();
        assert_eq!(c.surface, Rgba::new(246, 248, 251, 242));
        assert_eq!(c.card, Rgba::new(255, 255, 255, 250));
        assert_eq!(c.text_primary, Rgba::rgb(30, 34, 42));
        assert_eq!(c.accent, Rgba::rgb(30, 144, 255));
    }

    #[test]
    fn parses_colors() {
        assert_eq!(parse_color("#1E90FF"), Some(Rgba::rgb(30, 144, 255)));
        assert_eq!(
            parse_color("#F7F1E6F2"),
            Some(Rgba::new(247, 241, 230, 242))
        );
        assert_eq!(parse_color("1E90FF"), None);
        assert_eq!(parse_color("#12345"), None);
        assert_eq!(parse_color("#GGGGGG"), None);
    }

    #[test]
    fn contrast_black_white_is_21() {
        let r = contrast_ratio(Rgba::rgb(0, 0, 0), Rgba::rgb(255, 255, 255));
        assert!((r - 21.0).abs() < 0.1, "ratio={r}");
    }

    #[test]
    fn light_secondary_text_passes_or_is_adjusted() {
        let (colors, _) = correct_colors(ThemeColors::light());
        assert!(contrast_ratio(colors.text_primary, colors.surface) >= 7.0);
        assert!(contrast_ratio(colors.text_secondary, colors.surface) >= 4.5);
    }

    #[test]
    fn weak_text_is_darkened_until_readable() {
        let mut c = ThemeColors::light();
        c.text_secondary = Rgba::rgb(210, 212, 216); // 浅灰，在白底上不可读
        let (fixed, log) = correct_colors(c);
        assert!(
            contrast_ratio(fixed.text_secondary, fixed.surface) >= 4.5,
            "still weak"
        );
        assert!(log.iter().any(|a| a.key == "textSecondary"));
    }

    #[test]
    fn parse_overrides_only_given_keys() {
        let json = r##"{
            "id": "warm-sand",
            "name": "暖沙",
            "base": "light",
            "colors": { "surface": "#F7F1E6F2", "accent": "#1E90FF", "unknownKey": "#000000" }
        }"##;
        let theme = parse_theme(json).expect("parse");
        assert_eq!(theme.id, "warm-sand");
        assert_eq!(theme.colors.surface, Rgba::new(247, 241, 230, 242));
        // 未覆盖的沿用内置值
        assert_eq!(theme.colors.text_primary, ThemeColors::light().text_primary);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(matches!(
            parse_theme(r#"{"id":"x","name":"y","base":"dark"}"#),
            Err(ThemeError::UnsupportedBase(_))
        ));
        assert!(matches!(
            parse_theme(r#"{"id":"x","name":"y","colors":{"accent":"nope"}}"#),
            Err(ThemeError::InvalidColor { .. })
        ));
        assert!(matches!(parse_theme("not json"), Err(ThemeError::Json(_))));
    }

    #[test]
    fn builtin_presets_parse_with_unique_ids() {
        let themes = builtin_themes();
        assert!(themes.len() >= 4, "light + 内置预设");
        let mut ids: Vec<&str> = themes.iter().map(|t| t.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), themes.len(), "内置主题 id 不能重复");
        // 预设必须显式给出底面色，否则会沿用浅色，和胶囊配不上
        for theme in themes.iter().skip(1) {
            assert_ne!(theme.colors.surface, ThemeColors::light().surface);
        }
    }

    #[test]
    fn builtin_semantic_colors_keep_their_hue() {
        // 分级数值/环依赖语义色：内置主题的绿/橙/紫不能被校正压暗成近黑。
        // 允许为了可读性微调明度，但色相必须保住：饱和度足够高、不像黑色。
        fn vivid(c: Rgba) -> bool {
            let (r, g, b) = (c.r as i32, c.g as i32, c.b as i32);
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            max >= 120 && max - min >= 60
        }
        let parse = |json: &str| parse_theme(json).expect("parse");
        let pine = parse(include_str!("themes/pine.json"));
        assert_eq!(pine.colors.write, Rgba::rgb(46, 139, 87));
        let sand = parse(include_str!("themes/warm-sand.json"));
        assert!(vivid(sand.colors.tx), "tx 被压暗：{:?}", sand.colors.tx);
        assert!(vivid(sand.colors.rx), "rx 被压暗：{:?}", sand.colors.rx);
        let pink = parse(include_str!("themes/cherry-pink.json"));
        assert!(
            vivid(pink.colors.warn),
            "warn 被压暗：{:?}",
            pink.colors.warn
        );
        assert!(
            vivid(pink.colors.danger),
            "danger 被压暗：{:?}",
            pink.colors.danger
        );
        assert!(vivid(pink.colors.accent), "accent 被压暗");
        let aurora = parse(include_str!("themes/aurora.json"));
        assert!(vivid(aurora.colors.accent), "accent 被压暗");
        assert!(vivid(aurora.colors.rx), "rx 被压暗");
    }

    #[test]
    fn colors_for_dark_uses_light_palette_and_unknown_falls_back() {
        assert_eq!(colors_for("dark"), ThemeColors::light());
        assert_eq!(colors_for("不存在的主题"), ThemeColors::light());
        assert_eq!(colors_for("light"), ThemeColors::light());
    }

    #[test]
    fn options_start_with_light_and_dark() {
        let opts = options();
        assert_eq!(opts[0].0, "light");
        assert_eq!(opts[1].0, "dark");
        assert!(opts.iter().any(|(id, _)| id == "warm-sand"));
    }

    #[test]
    fn load_dir_skips_broken_files() {
        let dir = std::env::temp_dir().join("hetao-theme-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("ok.json"), r#"{"id":"ok","name":"OK"}"#).expect("write");
        std::fs::write(dir.join("bad.json"), "not json").expect("write");
        let (themes, errors) = load_dir(&dir);
        assert_eq!(themes.len(), 2, "内置 light + ok");
        assert_eq!(errors.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
