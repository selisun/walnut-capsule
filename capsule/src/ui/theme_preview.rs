//! 设置页「胶囊主题」卡片的缩略图：按主题配色离屏绘制「胶囊 + 面板」示意。
//!
//! 预览不依赖任何静态图片资产，全部由 `theme::colors_for` 的颜色实时绘制；
//! 暗色主题先按浅色画完再走 `capsule_view::apply_dark`，与主视图的反相口径一致。

use crate::theme::{colors_for, options, Rgba};
use tiny_skia::{FillRule, Paint, Path, PathBuilder, Pixmap, Stroke, Transform};

/// 设计稿尺寸：卡片里按 192×288 显示，再 StretchBlt 缩到 96×144。
pub const PREVIEW_W: u32 = 192;
pub const PREVIEW_H: u32 = 288;

/// 卡片下标 → 主题 id（与 `theme::options()` 顺序一致，越界返回 None）。
pub(crate) fn theme_id_for_card(pos: usize) -> Option<String> {
    options().get(pos).map(|(id, _)| id.clone())
}

/// 生成 `theme_id` 的预览缩略图。`w`/`h` 通常传 `PREVIEW_W`/`PREVIEW_H`。
pub fn capsule_theme_preview(theme_id: &str, w: u32, h: u32) -> Option<Pixmap> {
    if w == 0 || h == 0 {
        return None;
    }
    let mut pm = Pixmap::new(w, h)?;
    let c = colors_for(theme_id);
    // 半透明色统一合成到白底，保证输出 alpha=255（hbitmap_from_rgba 按非预乘处理）。
    let base = Rgba::rgb(255, 255, 255);
    let bg = c.big_surface.over(base);
    pm.fill(to_color(bg));

    // 全部按 192×288 设计坐标绘制，再整体缩放到实际尺寸。
    {
        let ts = Transform::from_scale(w as f32 / PREVIEW_W as f32, h as f32 / PREVIEW_H as f32);
        let mut p = Painter {
            pm: &mut pm,
            ts,
            bg,
        };

        // 顶部胶囊：底 + 描边 + 读写圆点 + 两行文字示意。
        p.round_rect(12.0, 12.0, 168.0, 30.0, 15.0, c.card);
        p.stroke_round_rect(12.0, 12.0, 168.0, 30.0, 15.0, 1.0, c.line);
        p.circle(30.0, 27.0, 3.5, c.read);
        p.circle(42.0, 27.0, 3.5, c.write);
        p.circle(54.0, 27.0, 3.5, c.accent);
        p.round_rect(66.0, 21.5, 44.0, 5.0, 2.5, c.text_primary);
        p.round_rect(66.0, 30.5, 32.0, 4.0, 2.0, c.text_secondary);

        // 展开面板：底 + 描边。
        p.round_rect(12.0, 52.0, 168.0, 224.0, 12.0, c.card);
        p.stroke_round_rect(12.0, 52.0, 168.0, 224.0, 12.0, 1.0, c.line);

        // 面板标题与强调色短条。
        p.round_rect(24.0, 64.0, 56.0, 6.0, 3.0, c.text_primary);
        p.round_rect(24.0, 76.0, 22.0, 4.0, 2.0, c.accent);

        // 两个环形指标（外圈强调色、内圈收发色）。
        p.ring(56.0, 122.0, 26.0, 6.0, c.accent);
        p.ring(136.0, 122.0, 21.0, 5.0, c.tx);
        p.round_rect(44.0, 150.0, 24.0, 5.0, 2.5, c.text_secondary);
        p.round_rect(124.0, 150.0, 24.0, 5.0, 2.5, c.text_secondary);

        // 进度条卡片：底轨 + 强调进度 + 说明线。
        p.round_rect(24.0, 164.0, 144.0, 46.0, 8.0, c.card_sub);
        p.round_rect(34.0, 178.0, 124.0, 7.0, 3.5, c.track);
        p.round_rect(34.0, 178.0, 78.0, 7.0, 3.5, c.accent);
        p.round_rect(34.0, 192.0, 52.0, 5.0, 2.5, c.text_secondary);

        // 状态色卡片：读 / 写 / 告警 / 危险各一条。
        p.round_rect(24.0, 220.0, 144.0, 44.0, 8.0, c.card_sub);
        p.round_rect(34.0, 232.0, 58.0, 6.0, 3.0, c.read);
        p.round_rect(100.0, 232.0, 34.0, 6.0, 3.0, c.write);
        p.round_rect(34.0, 246.0, 44.0, 6.0, 3.0, c.warn);
        p.round_rect(86.0, 246.0, 30.0, 6.0, 3.0, c.danger);
    }
    if theme_id == "dark" {
        crate::ui::capsule_view::apply_dark(&mut pm);
    }
    Some(pm)
}

fn to_color(c: Rgba) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, 255)
}

struct Painter<'a> {
    pm: &'a mut Pixmap,
    ts: Transform,
    bg: Rgba,
}

impl Painter<'_> {
    fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba) {
        let path = rounded_rect(x, y, w, h, r);
        let mut paint = Paint::default();
        paint.set_color(to_color(c.over(self.bg)));
        paint.anti_alias = true;
        self.pm
            .fill_path(&path, &paint, FillRule::Winding, self.ts, None);
    }

    fn stroke_round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, c: Rgba) {
        let path = rounded_rect(x, y, w, h, r);
        let mut paint = Paint::default();
        paint.set_color(to_color(c.over(self.bg)));
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        self.pm.stroke_path(&path, &paint, &stroke, self.ts, None);
    }

    fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Rgba) {
        let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(to_color(c.over(self.bg)));
        paint.anti_alias = true;
        self.pm
            .fill_path(&path, &paint, FillRule::Winding, self.ts, None);
    }

    fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, c: Rgba) {
        let Some(path) = PathBuilder::from_circle(cx, cy, r) else {
            return;
        };
        let mut paint = Paint::default();
        paint.set_color(to_color(c.over(self.bg)));
        paint.anti_alias = true;
        let stroke = Stroke {
            width,
            ..Stroke::default()
        };
        self.pm.stroke_path(&path, &paint, &stroke, self.ts, None);
    }
}

/// 圆角矩形路径（三次贝塞尔近似，半径按半边长钳制）。
fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let fallback = || {
        PathBuilder::from_rect(
            tiny_skia::Rect::from_xywh(x, y, w, h).expect("preview rect is valid"),
        )
    };
    let r = r.min(w / 2.0).min(h / 2.0);
    if r <= 0.0 || !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) {
        return fallback();
    }
    let mut pb = PathBuilder::new();
    let (x2, y2) = (x + w, y + h);
    pb.move_to(x + r, y);
    pb.line_to(x2 - r, y);
    pb.cubic_to(x2 - r / 2.0, y, x2, y + r / 2.0, x2, y + r);
    pb.line_to(x2, y2 - r);
    pb.cubic_to(x2, y2 - r / 2.0, x2 - r / 2.0, y2, x2 - r, y2);
    pb.line_to(x + r, y2);
    pb.cubic_to(x + r / 2.0, y2, x, y2 - r / 2.0, x, y2 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r / 2.0, x + r / 2.0, y, x + r, y);
    pb.close();
    pb.finish().unwrap_or_else(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(id: &str) -> Pixmap {
        capsule_theme_preview(id, PREVIEW_W, PREVIEW_H).expect("preview renders")
    }

    fn mean_luma(pm: &Pixmap) -> f64 {
        let data = pm.data();
        let mut sum = 0u64;
        for px in data.chunks_exact(4) {
            sum += (px[0] as u64 * 299 + px[1] as u64 * 587 + px[2] as u64 * 114) / 1000;
        }
        sum as f64 / (data.len() / 4) as f64
    }

    #[test]
    fn preview_size_and_opaque() {
        let pm = render("light");
        assert_eq!((pm.width(), pm.height()), (PREVIEW_W, PREVIEW_H));
        assert!(pm.data().chunks_exact(4).all(|px| px[3] == 255));
    }

    #[test]
    fn every_option_renders() {
        for (id, label) in options() {
            assert!(
                capsule_theme_preview(&id, PREVIEW_W, PREVIEW_H).is_some(),
                "主题 {label}({id}) 无法渲染预览"
            );
        }
    }

    #[test]
    fn dark_is_darker_than_light() {
        let light = mean_luma(&render("light"));
        let dark = mean_luma(&render("dark"));
        assert!(dark < light, "dark 预览应更暗：dark={dark} light={light}");
    }

    #[test]
    fn distinct_themes_differ() {
        let light = render("light");
        let other = options()
            .into_iter()
            .find(|(id, _)| id != "light" && id != "dark")
            .map(|(id, _)| render(&id));
        if let Some(other) = other {
            assert_ne!(light.data(), other.data(), "不同主题的预览应不同");
        }
    }

    #[test]
    fn unknown_id_falls_back_to_light() {
        let a = render("no-such-theme");
        let b = render("light");
        assert_eq!(a.data(), b.data());
    }

    #[test]
    fn card_positions_match_options() {
        for (pos, (id, _)) in options().into_iter().enumerate() {
            assert_eq!(theme_id_for_card(pos).as_deref(), Some(id.as_str()));
        }
        assert_eq!(theme_id_for_card(options().len()), None);
    }
}
