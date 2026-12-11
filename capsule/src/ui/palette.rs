//! 胶囊/面板调色板：渲染层唯一的取色入口。
//!
//! 绘制代码仍然按「浅色主题」的固定常量写，真正落笔前统一经过 [`map`]
//! 把已知的基色替换成当前主题色。这样胶囊、展开面板、大卡片、三环
//! 不需要各自改一遍取色逻辑，也不会因为半透明/抗锯齿丢失主题色。
//!
//! 切换主题只改全局调色板并重绘；未识别的颜色（图标内部、状态灯高光等）
//! 原样保留。

use crate::theme::{Rgba as ThemeRgba, ThemeColors};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

/// RGBA 字节颜色（渲染层统一使用的元组类型）。
pub type Rgba = (u8, u8, u8, u8);

// ---- 浅色主题基色：绘制代码直接使用的调色板常量 ----
/// 胶囊/展开面板底（带 242 透明度）
pub const BG: Rgba = (246, 248, 251, 242);
/// 超大卡片底（不透明）
pub const BIG_BG: Rgba = (246, 248, 251, 255);
pub const CARD_BG: Rgba = (255, 255, 255, 250);
/// 大卡内卡片底（不透明）
pub const BIG_CARD_BG: Rgba = (255, 255, 255, 255);
/// 分组/统计小卡底
pub const BIG_SUB_BG: Rgba = (244, 247, 251, 255);
pub const CARD_LINE: Rgba = (224, 228, 235, 255);
pub const FG: Rgba = (30, 34, 42, 255);
pub const FG_DIM: Rgba = (128, 135, 148, 255);
pub const ACCENT: Rgba = (30, 144, 255, 255);
/// 硬盘读取标记 R 的正蓝色
pub const READ_BLUE: Rgba = (0, 102, 255, 255);
pub const WARN: Rgba = (232, 120, 30, 255);
pub const LEVEL_GREEN: Rgba = (38, 168, 92, 255);
pub const LEVEL_RED: Rgba = (224, 72, 60, 255);
/// 网络下行标记 DL 的紫色（上行 UL 复用 TX_LINE 橙）
pub const DL_PURPLE: Rgba = (147, 51, 234, 255);
pub const TRACK: Rgba = (226, 230, 237, 255);
pub const TX_LINE: Rgba = (240, 130, 60, 255);

/// 一份完整的渲染配色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub bg: Rgba,
    pub big_bg: Rgba,
    pub card_bg: Rgba,
    pub big_card_bg: Rgba,
    pub card_sub_bg: Rgba,
    pub card_line: Rgba,
    pub track: Rgba,
    pub fg: Rgba,
    pub fg_dim: Rgba,
    pub accent: Rgba,
    pub read: Rgba,
    pub write: Rgba,
    pub rx: Rgba,
    pub tx: Rgba,
    pub warn: Rgba,
    pub danger: Rgba,
}

impl Palette {
    /// 浅色主题（与上面的常量逐项相等）。
    pub const LIGHT: Self = Self {
        bg: BG,
        big_bg: BIG_BG,
        card_bg: CARD_BG,
        big_card_bg: BIG_CARD_BG,
        card_sub_bg: BIG_SUB_BG,
        card_line: CARD_LINE,
        track: TRACK,
        fg: FG,
        fg_dim: FG_DIM,
        accent: ACCENT,
        read: READ_BLUE,
        write: LEVEL_GREEN,
        rx: DL_PURPLE,
        tx: TX_LINE,
        warn: WARN,
        danger: LEVEL_RED,
    };

    /// 由主题配色生成调色板。大卡卡片底强制不透明，避免整块大面板透出背后窗口。
    pub fn from_colors(colors: &ThemeColors) -> Self {
        let card = tup(colors.card);
        Self {
            bg: tup(colors.surface),
            big_bg: tup(colors.big_surface),
            card_bg: card,
            big_card_bg: (card.0, card.1, card.2, 255),
            card_sub_bg: tup(colors.card_sub),
            card_line: tup(colors.line),
            track: tup(colors.track),
            fg: tup(colors.text_primary),
            fg_dim: tup(colors.text_secondary),
            accent: tup(colors.accent),
            read: tup(colors.read),
            write: tup(colors.write),
            rx: tup(colors.rx),
            tx: tup(colors.tx),
            warn: tup(colors.warn),
            danger: tup(colors.danger),
        }
    }
}

fn tup(c: ThemeRgba) -> Rgba {
    (c.r, c.g, c.b, c.a)
}

static ACTIVE: RwLock<Palette> = RwLock::new(Palette::LIGHT);
/// 调色板版本号：每次 `set` 递增。渲染侧若有按主题着色的缓存位图
/// （如面板顶栏圆角条），据此判断是否需要重建。
static GEN: AtomicU64 = AtomicU64::new(0);

/// 切换到指定主题配色。
pub fn set(colors: &ThemeColors) {
    *ACTIVE.write().unwrap_or_else(|e| e.into_inner()) = Palette::from_colors(colors);
    GEN.fetch_add(1, Ordering::Relaxed);
}

/// 当前调色板版本号（每次 `set` 加一）。
pub fn generation() -> u64 {
    GEN.load(Ordering::Relaxed)
}

/// 当前主题配色。
pub fn get() -> Palette {
    *ACTIVE.read().unwrap_or_else(|e| e.into_inner())
}

/// 把浅色基色替换成当前主题色。
pub fn map(c: Rgba) -> Rgba {
    map_with(c, &get())
}

/// 纯函数版本（测试用，不读全局状态）。
///
/// 规则：
/// - 只认下面这些浅色基色，其它颜色（图标高光、白字、阴影）原样返回；
/// - 语义色保留调用方传入的 alpha（折线面积填充会用 1/6 透明度）；
/// - 三种白色按 alpha 区分：250 = 卡片底、255 = 大卡卡片底、其余保持白色。
pub fn map_with(c: Rgba, p: &Palette) -> Rgba {
    let (r, g, b, a) = c;
    let keep = |to: Rgba| (to.0, to.1, to.2, a);
    match (r, g, b) {
        // 胶囊底（242）与超大卡底（255）共用同一个 RGB
        (246, 248, 251) => {
            if a == 255 {
                p.big_bg
            } else {
                (p.bg.0, p.bg.1, p.bg.2, if a == 242 { p.bg.3 } else { a })
            }
        }
        (255, 255, 255) => match a {
            250 => p.card_bg,
            255 => p.big_card_bg,
            _ => c,
        },
        (244, 247, 251) => keep(p.card_sub_bg),
        (224, 228, 235) => keep(p.card_line),
        (226, 230, 237) => keep(p.track),
        (30, 34, 42) => keep(p.fg),
        (128, 135, 148) => keep(p.fg_dim),
        (30, 144, 255) => keep(p.accent),
        (0, 102, 255) => keep(p.read),
        (38, 168, 92) => keep(p.write),
        (147, 51, 234) => keep(p.rx),
        (240, 130, 60) => keep(p.tx),
        (232, 120, 30) => keep(p.warn),
        (224, 72, 60) => keep(p.danger),
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeColors;

    #[test]
    fn light_palette_is_identity() {
        let p = Palette::from_colors(&ThemeColors::light());
        for c in [
            BG,
            BIG_BG,
            CARD_BG,
            BIG_CARD_BG,
            BIG_SUB_BG,
            CARD_LINE,
            TRACK,
            FG,
            FG_DIM,
            ACCENT,
            READ_BLUE,
            LEVEL_GREEN,
            LEVEL_RED,
            DL_PURPLE,
            TX_LINE,
            WARN,
        ] {
            assert_eq!(map_with(c, &p), c, "light 主题不应改动基色 {c:?}");
        }
    }

    #[test]
    fn maps_surface_and_text_to_theme_colors() {
        let mut colors = ThemeColors::light();
        colors.surface = ThemeRgba::new(247, 241, 230, 242);
        colors.big_surface = ThemeRgba::rgb(247, 241, 230);
        colors.text_primary = ThemeRgba::rgb(46, 42, 36);
        let p = Palette::from_colors(&colors);
        assert_eq!(map_with(BG, &p), (247, 241, 230, 242));
        assert_eq!(map_with(BIG_BG, &p), (247, 241, 230, 255));
        assert_eq!(map_with(FG, &p), (46, 42, 36, 255));
    }

    #[test]
    fn keeps_alpha_for_semantic_colors() {
        let mut colors = ThemeColors::light();
        colors.accent = ThemeRgba::rgb(184, 116, 42);
        let p = Palette::from_colors(&colors);
        assert_eq!(map_with(ACCENT, &p), (184, 116, 42, 255));
        assert_eq!(
            map_with((ACCENT.0, ACCENT.1, ACCENT.2, ACCENT.3 / 6), &p),
            (184, 116, 42, 42)
        );
    }

    #[test]
    fn white_is_split_by_alpha() {
        let mut colors = ThemeColors::light();
        colors.card = ThemeRgba::new(250, 245, 235, 250);
        let p = Palette::from_colors(&colors);
        assert_eq!(map_with(CARD_BG, &p), (250, 245, 235, 250));
        assert_eq!(map_with(BIG_CARD_BG, &p), (250, 245, 235, 255));
        // 白字 / 白色高光不能被当成卡片底
        assert_eq!(map_with((255, 255, 255, 40), &p), (255, 255, 255, 40));
    }

    #[test]
    fn unknown_colors_pass_through() {
        let p = Palette::from_colors(&ThemeColors::light());
        assert_eq!(map_with((7, 8, 9, 255), &p), (7, 8, 9, 255));
    }
}
