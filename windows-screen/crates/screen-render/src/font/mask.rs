//! 字形位图蒙版与 LRU 缓存。平台无关：Linux 的 FreeType 分支使用，
//! 缓存与坐标语义在本机（Windows）即可通过单元测试覆盖。

use std::collections::HashMap;

/// 单个字形的 8 位灰度位图。
///
/// `left` / `top` 为位图相对笔位置（基线起点）的偏移，语义与 FreeType 的
/// `bitmap_left` / `bitmap_top` 一致：绘制时左上角落在 `(pen + left, baseline - top)`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphMask {
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    /// 水平步进（像素），用于排版与截断判断。
    pub advance: i32,
    /// 行优先 8 位 alpha，长度恒为 `width * height`。
    pub alpha: Vec<u8>,
}

impl GlyphMask {
    /// 空白字形：只占位（空格、缺字降级），不产生像素。
    pub fn blank(advance: i32) -> Self {
        Self {
            width: 0,
            height: 0,
            left: 0,
            top: 0,
            advance,
            alpha: Vec::new(),
        }
    }

    pub fn is_blank(&self) -> bool {
        self.width == 0 || self.height == 0 || self.alpha.is_empty()
    }

    /// 位图字节数，用于缓存容量估算。
    pub fn byte_len(&self) -> usize {
        self.alpha.len()
    }
}

/// 缓存键：字形按字符 + 目标字号分别缓存（同一字符不同字号位图不同）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GlyphKey {
    pub ch: char,
    pub size_px: u16,
}

struct Entry {
    mask: GlyphMask,
    used_at: u64,
}

/// 定容 LRU 字形缓存。超出容量时淘汰最久未使用的条目。
pub struct GlyphMaskCache {
    entries: HashMap<GlyphKey, Entry>,
    capacity: usize,
    clock: u64,
    hits: u32,
    misses: u32,
}

impl GlyphMaskCache {
    /// 设计文档给出的上限：256 个字形，正常界面文本远小于此值。
    pub const DEFAULT_CAPACITY: usize = 256;

    pub fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            clock: 0,
            hits: 0,
            misses: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn hits(&self) -> u32 {
        self.hits
    }

    pub fn misses(&self) -> u32 {
        self.misses
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 命中时刷新最近使用时间；未命中返回 `None`（未命中计数在 `insert` 时累加）。
    pub fn get(&mut self, ch: char, size_px: u16) -> Option<&GlyphMask> {
        let key = GlyphKey { ch, size_px };
        if !self.entries.contains_key(&key) {
            return None;
        }
        self.clock += 1;
        let now = self.clock;
        let entry = self.entries.get_mut(&key).expect("已确认存在");
        entry.used_at = now;
        self.hits += 1;
        Some(&entry.mask)
    }

    pub fn insert(&mut self, ch: char, size_px: u16, mask: GlyphMask) {
        if self.capacity == 0 {
            self.misses += 1;
            return;
        }
        let key = GlyphKey { ch, size_px };
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&key) {
            if let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used_at)
                .map(|(key, _)| *key)
            {
                self.entries.remove(&victim);
            }
        }
        self.clock += 1;
        self.misses += 1;
        self.entries.insert(
            key,
            Entry {
                mask,
                used_at: self.clock,
            },
        );
    }

    /// 当前缓存占用的位图字节数（用于内存预算估算）。
    pub fn byte_len(&self) -> usize {
        self.entries.values().map(|e| e.mask.byte_len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mask(advance: i32) -> GlyphMask {
        GlyphMask {
            width: 2,
            height: 1,
            left: 0,
            top: 2,
            advance,
            alpha: vec![255, 128],
        }
    }

    #[test]
    fn miss_then_hit_updates_counters() {
        let mut cache = GlyphMaskCache::new(4);
        assert!(cache.get('A', 16).is_none());
        assert_eq!(cache.misses(), 0, "未插入前不算未命中");

        cache.insert('A', 16, mask(7));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.misses(), 1);

        let hit = cache.get('A', 16).expect("应命中");
        assert_eq!(hit.advance, 7);
        assert_eq!(cache.hits(), 1);
        assert_eq!(cache.misses(), 1);
    }

    #[test]
    fn same_char_different_size_are_distinct() {
        let mut cache = GlyphMaskCache::new(4);
        cache.insert('中', 12, mask(12));
        cache.insert('中', 24, mask(24));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get('中', 12).map(|m| m.advance), Some(12));
        assert_eq!(cache.get('中', 24).map(|m| m.advance), Some(24));
    }

    #[test]
    fn evicts_least_recently_used() {
        let mut cache = GlyphMaskCache::new(2);
        cache.insert('A', 16, mask(1));
        cache.insert('B', 16, mask(2));
        // 访问 A，使 B 成为最久未使用
        assert!(cache.get('A', 16).is_some());
        cache.insert('C', 16, mask(3));

        assert_eq!(cache.len(), 2);
        assert!(cache.get('B', 16).is_none(), "B 应被淘汰");
        assert!(cache.get('A', 16).is_some(), "A 刚被访问，应保留");
        assert!(cache.get('C', 16).is_some());
    }

    #[test]
    fn zero_capacity_never_stores() {
        let mut cache = GlyphMaskCache::new(0);
        cache.insert('A', 16, mask(1));
        assert_eq!(cache.len(), 0);
        assert!(cache.get('A', 16).is_none());
    }

    #[test]
    fn reinsert_same_key_does_not_grow() {
        let mut cache = GlyphMaskCache::new(2);
        cache.insert('A', 16, mask(1));
        cache.insert('A', 16, mask(2));
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get('A', 16).map(|m| m.advance), Some(2));
    }

    #[test]
    fn byte_len_sums_bitmaps() {
        let mut cache = GlyphMaskCache::new(4);
        cache.insert('A', 16, mask(1));
        cache.insert('B', 16, mask(2));
        assert_eq!(cache.byte_len(), 4);
    }

    #[test]
    fn blank_glyph_has_no_pixels() {
        let blank = GlyphMask::blank(6);
        assert!(blank.is_blank());
        assert_eq!(blank.advance, 6);
        assert_eq!(blank.byte_len(), 0);
    }
}
