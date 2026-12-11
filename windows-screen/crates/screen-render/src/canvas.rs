//! tiny-skia 画布封装。只暴露矩形/清屏等基础图元，文本与图片在后续阶段接入。

use screen_core::{Color, FrameBuffer, Rect};
use tiny_skia::{FillRule, Paint, Path, Pixmap, PixmapPaint, Transform};

use crate::error::RenderError;

pub struct Canvas {
    pixmap: Pixmap,
}

impl Canvas {
    pub fn new(width: u32, height: u32) -> Result<Self, RenderError> {
        let pixmap = Pixmap::new(width, height)
            .ok_or_else(|| RenderError::Canvas(format!("无法分配 {width}×{height} 画布")))?;
        Ok(Self { pixmap })
    }

    pub fn width(&self) -> u32 {
        self.pixmap.width()
    }

    pub fn height(&self) -> u32 {
        self.pixmap.height()
    }

    pub fn clear(&mut self, color: Color) {
        self.pixmap.fill(to_color(color));
    }

    pub fn fill_rect(&mut self, rect: Rect, color: Color) -> Result<(), RenderError> {
        let r = tiny_skia::Rect::from_xywh(rect.x, rect.y, rect.w, rect.h)
            .ok_or_else(|| RenderError::Canvas("矩形参数非法".to_string()))?;
        let mut paint = Paint::default();
        paint.set_color(to_color(color));
        paint.anti_alias = false;
        self.pixmap
            .fill_rect(r, &paint, Transform::identity(), None);
        Ok(())
    }

    pub fn fill_path(&mut self, path: &Path, color: Color) -> Result<(), RenderError> {
        let mut paint = Paint::default();
        paint.set_color(to_color(color));
        paint.anti_alias = true;
        self.pixmap
            .fill_path(path, &paint, FillRule::Winding, Transform::identity(), None);
        Ok(())
    }

    /// 用 8 位 alpha 蒙版叠加单色像素（字形位图走这条路径）。
    ///
    /// `alpha` 按行优先存储，长度必须为 `width * height`；超出画布的部分自动裁剪。
    pub fn blend_mask(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        alpha: &[u8],
        color: Color,
    ) -> Result<(), RenderError> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        let expected = width as usize * height as usize;
        if alpha.len() != expected {
            return Err(RenderError::Canvas(format!(
                "蒙版长度不匹配：{} != {width}×{height}",
                alpha.len()
            )));
        }
        let canvas_w = self.pixmap.width() as i32;
        let canvas_h = self.pixmap.height() as i32;
        let data = self.pixmap.data_mut();
        let (cr, cg, cb, ca) = (
            color.r as u32,
            color.g as u32,
            color.b as u32,
            color.a as u32,
        );
        for row in 0..height as i32 {
            let py = y + row;
            if py < 0 || py >= canvas_h {
                continue;
            }
            for col in 0..width as i32 {
                let px = x + col;
                if px < 0 || px >= canvas_w {
                    continue;
                }
                let a = alpha[(row as usize) * (width as usize) + (col as usize)] as u32;
                if a == 0 {
                    continue;
                }
                // 源像素先与颜色 alpha 相乘，再按「源覆盖目标」与预乘目标混合
                let sa = a * ca / 255;
                if sa == 0 {
                    continue;
                }
                let inv = 255 - sa;
                let idx = ((py as u32 * canvas_w as u32 + px as u32) * 4) as usize;
                let blend = |src: u32, dst: u8| -> u8 {
                    ((src * sa / 255 + dst as u32 * inv / 255).min(255)) as u8
                };
                data[idx] = blend(cr, data[idx]);
                data[idx + 1] = blend(cg, data[idx + 1]);
                data[idx + 2] = blend(cb, data[idx + 2]);
                data[idx + 3] = blend(255, data[idx + 3]);
            }
        }
        Ok(())
    }

    /// 按缩放与偏移绘制一张背景图（超出画布部分自动裁剪）。
    pub fn draw_pixmap_scaled(
        &mut self,
        pixmap: &Pixmap,
        dx: f32,
        dy: f32,
        scale: f32,
    ) -> Result<(), RenderError> {
        if !scale.is_finite() || scale <= 0.0 {
            return Err(RenderError::Canvas("背景图缩放非法".to_string()));
        }
        // 1:1 贴图（官方皮肤底图与逻辑画布同尺寸）走整数平移路径：
        // 带 transform 会进入 tiny-skia 的采样分支，每帧多花一次插值开销。
        if (scale - 1.0).abs() < 1e-6 && dx.fract() == 0.0 && dy.fract() == 0.0 {
            let paint = PixmapPaint::default();
            self.pixmap.draw_pixmap(
                dx as i32,
                dy as i32,
                pixmap.as_ref(),
                &paint,
                Transform::identity(),
                None,
            );
            return Ok(());
        }
        let paint = PixmapPaint::default();
        let transform = Transform::from_translate(dx, dy).pre_scale(scale, scale);
        self.pixmap
            .draw_pixmap(0, 0, pixmap.as_ref(), &paint, transform, None);
        Ok(())
    }

    /// 圆环扇区：从 `from_deg` 画到 `to_deg`（0° 在 12 点方向，顺时针）。
    pub fn draw_ring(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        thickness: f32,
        from_deg: f32,
        to_deg: f32,
        color: Color,
    ) -> Result<(), RenderError> {
        if !(radius > 0.0) || !(thickness > 0.0) || !radius.is_finite() {
            return Err(RenderError::Canvas("圆环参数非法".to_string()));
        }
        let sweep = (to_deg - from_deg).clamp(0.0, 360.0);
        if sweep <= 0.0 {
            return Ok(());
        }
        let r_out = radius;
        let r_in = (radius - thickness).max(0.5);
        let steps = ((sweep / 4.0).ceil() as usize).max(6);
        let mut builder = tiny_skia::PathBuilder::new();
        for i in 0..=steps {
            let deg = from_deg + sweep * (i as f32 / steps as f32);
            let rad = (deg - 90.0).to_radians();
            let (s, c) = rad.sin_cos();
            let (x, y) = (cx + r_out * c, cy + r_out * s);
            if i == 0 {
                builder.move_to(x, y);
            } else {
                builder.line_to(x, y);
            }
        }
        for i in (0..=steps).rev() {
            let deg = from_deg + sweep * (i as f32 / steps as f32);
            let rad = (deg - 90.0).to_radians();
            let (s, c) = rad.sin_cos();
            builder.line_to(cx + r_in * c, cy + r_in * s);
        }
        builder.close();
        let path = builder
            .finish()
            .ok_or_else(|| RenderError::Canvas("圆环路径构造失败".to_string()))?;
        let mut paint = Paint::default();
        paint.set_color(to_color(color));
        paint.anti_alias = true;
        self.pixmap.fill_path(
            &path,
            &paint,
            FillRule::EvenOdd,
            Transform::identity(),
            None,
        );
        Ok(())
    }

    pub fn into_frame(self) -> Result<FrameBuffer, RenderError> {
        let width = self.pixmap.width();
        let height = self.pixmap.height();
        let pixels = self.pixmap.data().to_vec();
        FrameBuffer::new(width, height, pixels)
            .map_err(|e| RenderError::InvalidLayout(e.to_string()))
    }
}

fn to_color(c: Color) -> tiny_skia::Color {
    tiny_skia::Color::from_rgba8(c.r, c.g, c.b, c.a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clears_canvas_to_color() {
        let mut canvas = Canvas::new(4, 3).expect("canvas");
        canvas.clear(Color::rgb(10, 20, 30));
        let frame = canvas.into_frame().expect("frame");
        assert_eq!(frame.width(), 4);
        assert_eq!(frame.height(), 3);
        assert_eq!(&frame.pixels()[0..4], &[10, 20, 30, 255]);
    }

    #[test]
    fn fills_rect() {
        let mut canvas = Canvas::new(8, 8).expect("canvas");
        canvas.clear(Color::rgb(0, 0, 0));
        canvas
            .fill_rect(Rect::new(2.0, 2.0, 4.0, 4.0), Color::rgb(255, 0, 0))
            .expect("fill");
        let frame = canvas.into_frame().expect("frame");
        let idx = (2 * 8 + 2) * 4;
        assert_eq!(&frame.pixels()[idx..idx + 4], &[255, 0, 0, 255]);
        let idx = 0;
        assert_eq!(&frame.pixels()[idx..idx + 4], &[0, 0, 0, 255]);
    }

    #[test]
    fn zero_size_canvas_fails() {
        assert!(Canvas::new(0, 10).is_err());
    }

    #[test]
    fn blend_mask_covers_and_mixes_alpha() {
        let mut canvas = Canvas::new(4, 2).expect("canvas");
        canvas.clear(Color::rgb(0, 0, 0));
        // 一行 4 像素：0（跳过）、255（全覆盖）、128（半透明）、64
        canvas
            .blend_mask(0, 0, 4, 1, &[0, 255, 128, 64], Color::rgb(255, 255, 255))
            .expect("blend");
        let frame = canvas.into_frame().expect("frame");
        let px = |i: usize| frame.pixels()[i * 4];
        assert_eq!(px(0), 0, "alpha=0 不应改变目标");
        assert_eq!(px(1), 255, "alpha=255 应为纯白");
        assert!(
            (127..=129).contains(&px(2)),
            "alpha=128 应约为半白，实际 {}",
            px(2)
        );
        assert!(
            (63..=65).contains(&px(3)),
            "alpha=64 应约为 1/4 白，实际 {}",
            px(3)
        );
    }

    #[test]
    fn blend_mask_clips_outside_canvas() {
        let mut canvas = Canvas::new(2, 2).expect("canvas");
        canvas.clear(Color::rgb(0, 0, 0));
        // 蒙版只有右下角 (1,1) 落在画布 (0,0)，其余三个像素在画布外
        canvas
            .blend_mask(-1, -1, 2, 2, &[255, 255, 255, 255], Color::rgb(0, 255, 0))
            .expect("blend");
        let frame = canvas.into_frame().expect("frame");
        assert_eq!(&frame.pixels()[0..4], &[0, 255, 0, 255], "左上应被绘制");
        let idx = (1 * 2 + 1) * 4;
        assert_eq!(
            &frame.pixels()[idx..idx + 4],
            &[0, 0, 0, 255],
            "右下在蒙版范围外，不应被绘制"
        );
    }

    #[test]
    fn blend_mask_rejects_mismatched_len() {
        let mut canvas = Canvas::new(2, 2).expect("canvas");
        assert!(canvas
            .blend_mask(0, 0, 2, 2, &[255], Color::rgb(255, 255, 255))
            .is_err());
    }

    #[test]
    fn zero_sized_mask_is_noop() {
        let mut canvas = Canvas::new(2, 2).expect("canvas");
        canvas.clear(Color::rgb(1, 2, 3));
        canvas
            .blend_mask(0, 0, 0, 0, &[], Color::rgb(255, 255, 255))
            .expect("blend");
        let frame = canvas.into_frame().expect("frame");
        assert_eq!(&frame.pixels()[0..4], &[1, 2, 3, 255]);
    }
}
