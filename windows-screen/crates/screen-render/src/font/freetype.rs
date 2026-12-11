//! Linux（NAS）文字渲染：系统 FreeType 的 8 位灰度字形位图 → 画布蒙版叠加。
//!
//! 约束与取舍：
//! - 不引入任何字体 crate（`freetype-sys`/`ab_glyph`/`swash` 均被驳回），只用
//!   `extern "C"` 声明本文件实际用到的 7 个 FreeType 符号；链接系统 `libfreetype.so`
//! - 字体一律使用系统已安装文件，不随安装包分发
//! - NAS 上没有任何单一字体同时覆盖中文与数字（Droid Sans Fallback 缺拉丁，
//!   DejaVu 缺 CJK），因此按「拉丁优先、CJK 兜底」的顺序做多 face 回退：
//!   数字/单位/箭头取 DejaVu Sans，中文标签取 Droid Sans Fallback
//! - 只声明 `FT_FaceRec` / `FT_GlyphSlotRec` 中「用到字段之前」的结构前缀，
//!   不复制完整结构体，降低布局出错面（该布局已在 NAS 上用 ctypes 实测校验）
//! - 任何一步失败都降级为空白字形（保留 advance），不 panic、不中断整帧渲染

use std::ffi::{c_char, c_void, CString};
use std::path::Path;

use screen_core::Color;

use crate::canvas::Canvas;
use crate::error::RenderError;
use crate::font::mask::{GlyphMask, GlyphMaskCache};
use crate::text::{FontSpec, TextRenderer};

// ---------------------------------------------------------------------------
// FreeType C ABI
// ---------------------------------------------------------------------------

type FtError = i32;
type FtLibrary = *mut c_void;
type FtFace = *mut c_void;
type FtGlyphSlot = *mut c_void;
type FtLong = std::os::raw::c_long;
type FtULong = std::os::raw::c_ulong;
type FtUInt = u32;
type FtInt32 = i32;
type FtPos = std::os::raw::c_long;
type FtPointer = *mut c_void;

const FT_LOAD_RENDER: FtInt32 = 0x4;
/// `FT_PIXEL_MODE_GRAY`：8 位灰度位图。
const FT_PIXEL_MODE_GRAY: u8 = 2;
/// 像素字号上限，避免异常入参申请超大位图。
const MAX_PIXEL_SIZE: u16 = 256;

#[repr(C)]
#[derive(Clone, Copy)]
struct FtGeneric {
    data: FtPointer,
    finalizer: Option<unsafe extern "C" fn(FtPointer)>,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FtVector {
    x: FtPos,
    y: FtPos,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FtBBox {
    x_min: FtPos,
    y_min: FtPos,
    x_max: FtPos,
    y_max: FtPos,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FtGlyphMetrics {
    width: FtPos,
    height: FtPos,
    hori_bearing_x: FtPos,
    hori_bearing_y: FtPos,
    hori_advance: FtPos,
    vert_bearing_x: FtPos,
    vert_bearing_y: FtPos,
    vert_advance: FtPos,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FtBitmap {
    rows: u32,
    width: u32,
    pitch: i32,
    buffer: *mut u8,
    num_grays: u16,
    pixel_mode: u8,
    palette_mode: u8,
    palette: *mut c_void,
}

/// `FT_GlyphSlotRec` 前缀。只读取到 `bitmap_top` 为止。
#[repr(C)]
#[allow(dead_code)]
struct FtGlyphSlotRec {
    library: FtLibrary,
    face: FtFace,
    next: FtGlyphSlot,
    glyph_index: u32,
    generic: FtGeneric,
    metrics: FtGlyphMetrics,
    linear_hori_advance: FtLong,
    linear_vert_advance: FtLong,
    advance: FtVector,
    format: i32,
    bitmap: FtBitmap,
    bitmap_left: i32,
    bitmap_top: i32,
}

/// `FT_FaceRec` 前缀。只读取到 `glyph` 为止，其后的字段不声明也不访问。
#[repr(C)]
#[allow(dead_code)]
struct FtFaceRec {
    num_faces: FtLong,
    face_index: FtLong,
    face_flags: FtLong,
    style_flags: FtLong,
    num_glyphs: FtLong,
    family_name: *mut c_char,
    style_name: *mut c_char,
    num_fixed_sizes: i32,
    available_sizes: FtPointer,
    num_charmaps: i32,
    charmaps: FtPointer,
    generic: FtGeneric,
    bbox: FtBBox,
    units_per_em: u16,
    ascender: i16,
    descender: i16,
    height: i16,
    max_advance_width: i16,
    max_advance_height: i16,
    underline_position: i16,
    underline_thickness: i16,
    glyph: FtGlyphSlot,
}

#[link(name = "freetype")]
extern "C" {
    fn FT_Init_FreeType(library: *mut FtLibrary) -> FtError;
    fn FT_Done_FreeType(library: FtLibrary) -> FtError;
    fn FT_New_Face(
        library: FtLibrary,
        filepathname: *const c_char,
        face_index: FtLong,
        face: *mut FtFace,
    ) -> FtError;
    fn FT_Done_Face(face: FtFace) -> FtError;
    fn FT_Set_Pixel_Sizes(face: FtFace, pixel_width: FtUInt, pixel_height: FtUInt) -> FtError;
    fn FT_Get_Char_Index(face: FtFace, char_code: FtULong) -> FtUInt;
    fn FT_Load_Char(face: FtFace, char_code: FtULong, load_flags: FtInt32) -> FtError;
}

/// 回退链：拉丁/数字/符号优先，中文兜底。
/// NAS 实测：`DejaVuSans` 缺 `内`（glyph 0），`DroidSansFallbackFull` 缺 `A`/`5`/`%`/`°`/`→`。
const DEFAULT_FONTS: [&str; 2] = [
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
];

/// 主题里的 `family` 在 Linux 上没有同名文件：若它本身是绝对路径则排到链首，
/// 否则只用默认链。不调用 fontconfig（本机 `fc-match sans:lang=zh` 会错给 DejaVu）。
fn resolve_font_paths(family: &str) -> Vec<String> {
    let mut paths = Vec::new();
    if family.starts_with('/') && Path::new(family).is_file() {
        paths.push(family.to_string());
    }
    for path in DEFAULT_FONTS {
        if Path::new(path).is_file() && !paths.iter().any(|p| p == path) {
            paths.push(path.to_string());
        }
    }
    paths
}

// ---------------------------------------------------------------------------
// 渲染器
// ---------------------------------------------------------------------------

struct Face {
    ptr: FtFace,
    /// 该 face 当前已设置的像素字号，避免重复 `FT_Set_Pixel_Sizes`。
    loaded_size: Option<u16>,
}

pub struct FreeTypeTextRenderer {
    library: FtLibrary,
    faces: Vec<Face>,
    size_px: f32,
    cache: GlyphMaskCache,
    last_advance: f32,
}

impl FreeTypeTextRenderer {
    pub fn new(spec: &FontSpec) -> Result<Self, RenderError> {
        if !spec.size_px.is_finite() || spec.size_px <= 0.0 {
            return Err(RenderError::Text("字号必须为正数".to_string()));
        }
        let paths = resolve_font_paths(&spec.family);
        if paths.is_empty() {
            return Err(RenderError::Text("未找到可用字体文件".to_string()));
        }

        let mut library: FtLibrary = std::ptr::null_mut();
        let err = unsafe { FT_Init_FreeType(&mut library) };
        if err != 0 || library.is_null() {
            return Err(RenderError::Text(format!("FT_Init_FreeType 失败：{err}")));
        }

        let mut faces = Vec::with_capacity(paths.len());
        for path in paths {
            let Ok(c_path) = CString::new(path.clone()) else {
                continue;
            };
            let mut face: FtFace = std::ptr::null_mut();
            let err = unsafe { FT_New_Face(library, c_path.as_ptr(), 0, &mut face) };
            if err == 0 && !face.is_null() {
                faces.push(Face {
                    ptr: face,
                    loaded_size: None,
                });
            }
        }
        if faces.is_empty() {
            unsafe {
                let _ = FT_Done_FreeType(library);
            }
            return Err(RenderError::Text("所有候选字体都加载失败".to_string()));
        }

        let mut renderer = Self {
            library,
            faces,
            size_px: spec.size_px,
            cache: GlyphMaskCache::new(GlyphMaskCache::DEFAULT_CAPACITY),
            last_advance: 0.0,
        };
        let size = pixel_size(spec.size_px);
        let _ = renderer.set_size(0, size);
        Ok(renderer)
    }

    pub fn glyph_cache_len(&self) -> usize {
        self.cache.len()
    }

    pub fn cache_hits(&self) -> u32 {
        self.cache.hits()
    }

    pub fn cache_misses(&self) -> u32 {
        self.cache.misses()
    }

    pub fn last_advance(&self) -> f32 {
        self.last_advance
    }

    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    fn set_size(&mut self, index: usize, size_px: u16) -> bool {
        let Some(face) = self.faces.get_mut(index) else {
            return false;
        };
        if face.loaded_size == Some(size_px) {
            return true;
        }
        let err = unsafe { FT_Set_Pixel_Sizes(face.ptr, size_px as FtUInt, size_px as FtUInt) };
        if err == 0 {
            face.loaded_size = Some(size_px);
            true
        } else {
            false
        }
    }

    /// 按回退链选字体：第一个能给出非 0 字形索引的 face。
    fn pick_face(&self, ch: char) -> Option<usize> {
        self.faces
            .iter()
            .position(|face| unsafe { FT_Get_Char_Index(face.ptr, ch as u32 as FtULong) } != 0)
    }

    fn glyph(&mut self, ch: char, size_px: u16) -> GlyphMask {
        if let Some(mask) = self.cache.get(ch, size_px) {
            return mask.clone();
        }
        let mask = self.load_glyph(ch, size_px);
        self.cache.insert(ch, size_px, mask.clone());
        mask
    }

    fn load_glyph(&mut self, ch: char, size_px: u16) -> GlyphMask {
        // 缺字/失败一律降级为空白占位：宁可少画字，也不能 panic 或整帧失败
        let blank = GlyphMask::blank((size_px as f32 * 0.3).round() as i32);
        let Some(index) = self.pick_face(ch) else {
            return blank;
        };
        if !self.set_size(index, size_px) {
            return blank;
        }
        let face = self.faces[index].ptr;
        let err = unsafe { FT_Load_Char(face, ch as u32 as FtULong, FT_LOAD_RENDER) };
        if err != 0 {
            return blank;
        }
        let slot = unsafe { (*(face as *mut FtFaceRec)).glyph };
        if slot.is_null() {
            return blank;
        }
        let slot = slot as *mut FtGlyphSlotRec;
        let (advance, bitmap, left, top) = unsafe {
            let slot = &*slot;
            (
                slot.metrics.hori_advance,
                slot.bitmap,
                slot.bitmap_left,
                slot.bitmap_top,
            )
        };
        // `hori_advance` 是 26.6 定点数
        let advance_px = ((advance as f32) / 64.0).max(size_px as f32 * 0.1);
        let advance_i = advance_px.round() as i32;
        if bitmap.buffer.is_null()
            || bitmap.width == 0
            || bitmap.rows == 0
            || bitmap.pixel_mode != FT_PIXEL_MODE_GRAY
        {
            // 空白字形（空格）或非灰度位图：只保留步进
            return GlyphMask::blank(advance_i);
        }
        let width = bitmap.width;
        let height = bitmap.rows;
        let mut alpha = vec![0u8; width as usize * height as usize];
        let pitch = bitmap.pitch as isize;
        for row in 0..height as isize {
            let src = unsafe { bitmap.buffer.offset(row * pitch) };
            if src.is_null() {
                break;
            }
            let start = row as usize * width as usize;
            let line = unsafe { std::slice::from_raw_parts(src, width as usize) };
            alpha[start..start + width as usize].copy_from_slice(line);
        }
        GlyphMask {
            width,
            height,
            left,
            top,
            advance: advance_i,
            alpha,
        }
    }

    /// 文本总宽（像素）。会顺带填充字形缓存，随后的绘制可直接命中。
    fn text_width(&mut self, text: &str, size_px: u16) -> f32 {
        let mut width = 0.0;
        for ch in text.chars() {
            width += self.glyph(ch, size_px).advance as f32;
        }
        width
    }
}

impl TextRenderer for FreeTypeTextRenderer {
    fn draw_text(
        &mut self,
        canvas: &mut Canvas,
        text: &str,
        x: f32,
        y: f32,
        max_width: f32,
        size: f32,
        color: Color,
    ) -> Result<(), RenderError> {
        if text.is_empty() || max_width <= 0.0 {
            self.last_advance = 0.0;
            return Ok(());
        }
        let size = if size.is_finite() && size > 0.0 {
            size
        } else {
            self.size_px
        };
        let pixel = pixel_size(size);
        let baseline = (y + size).round() as i32;
        let fits = self.text_width(text, pixel) <= max_width;

        let mut pen = x;
        for ch in text.chars() {
            let mask = self.glyph(ch, pixel);
            let advance = mask.advance as f32;
            if !fits && pen + advance > x + max_width {
                break;
            }
            if !mask.is_blank() {
                let left = (pen + mask.left as f32).round() as i32;
                let top = baseline - mask.top;
                canvas.blend_mask(left, top, mask.width, mask.height, &mask.alpha, color)?;
            }
            pen += advance;
        }
        self.last_advance = pen - x;
        Ok(())
    }

    fn measure_text(&mut self, text: &str, size: f32) -> Option<f32> {
        let size = if size.is_finite() && size > 0.0 {
            size
        } else {
            self.size_px
        };
        Some(self.text_width(text, pixel_size(size)))
    }
}

impl Drop for FreeTypeTextRenderer {
    fn drop(&mut self) {
        unsafe {
            for face in &self.faces {
                let _ = FT_Done_Face(face.ptr);
            }
            let _ = FT_Done_FreeType(self.library);
        }
    }
}

/// 字号取整并夹到 `1..=MAX_PIXEL_SIZE`。
fn pixel_size(size: f32) -> u16 {
    (size.round().max(1.0) as i32).min(MAX_PIXEL_SIZE as i32) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renderer(size: f32) -> FreeTypeTextRenderer {
        FreeTypeTextRenderer::new(&FontSpec {
            family: "Microsoft YaHei".to_string(),
            size_px: size,
            weight: 400,
        })
        .expect("创建 FreeType 文字渲染器（需系统字体）")
    }

    fn draw(renderer: &mut FreeTypeTextRenderer, w: u32, h: u32, text: &str, max: f32) -> Vec<u8> {
        let mut canvas = Canvas::new(w, h).expect("canvas");
        canvas.clear(Color::rgb(0, 0, 0));
        renderer
            .draw_text(
                &mut canvas,
                text,
                2.0,
                2.0,
                max,
                16.0,
                Color::rgb(255, 255, 255),
            )
            .expect("绘制文字");
        canvas.into_frame().expect("frame").pixels().to_vec()
    }

    #[test]
    fn loads_fallback_chain() {
        let r = renderer(16.0);
        assert!(r.face_count() >= 1);
    }

    #[test]
    fn digits_and_cjk_both_have_glyphs() {
        let mut r = renderer(16.0);
        // 数字用拉丁字体、中文用 Droid：两者都必须有非零步进
        assert!(r.measure_text("42%", 16.0).unwrap_or(0.0) > 0.0);
        assert!(r.measure_text("内存", 16.0).unwrap_or(0.0) > 0.0);
        // 中文与数字宽度应明显不同（同宽说明两个字符都落到同一个字体/缺字）
        let cjk = r.measure_text("中", 16.0).unwrap_or(0.0);
        let digit = r.measure_text("1", 16.0).unwrap_or(0.0);
        assert!(cjk > digit, "CJK {cjk} 应宽于数字 {digit}");
    }

    #[test]
    fn draws_visible_pixels_and_caches_glyphs() {
        let mut r = renderer(16.0);
        let pixels = draw(&mut r, 120, 40, "内存 42%", 116.0);
        assert!(pixels.chunks(4).any(|p| p[0] > 0));
        let len = r.glyph_cache_len();
        assert!(len > 0);
        draw(&mut r, 120, 40, "内存 42%", 116.0);
        assert_eq!(r.glyph_cache_len(), len);
        assert!(r.cache_hits() > 0);
    }

    #[test]
    fn wide_text_is_truncated() {
        let mut r = renderer(16.0);
        draw(&mut r, 240, 24, "CPU 内存 网络 磁盘 12345", 40.0);
        assert!(r.last_advance() <= 40.0);
    }

    #[test]
    fn empty_and_oversized_inputs_do_not_panic() {
        let mut r = renderer(12.0);
        draw(&mut r, 32, 16, "", 32.0);
        let text = "核桃胶囊".repeat(3000);
        draw(&mut r, 64, 16, &text, 30.0);
        let _ = draw(&mut r, 64, 24, "🙂🚀🀄", 60.0);
    }
}
