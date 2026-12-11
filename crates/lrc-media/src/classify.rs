//! 内容分类：64×64 tile 网格上的变化/文本/颜色统计（§4.1、§6.2）。
//!
//! 只对调用方给出的脏区 tile 计算哈希；上一帧只保留每 tile 的 u32 哈希与一个
//! 已知标志，不做整帧拷贝。文本检测在每个脏 tile 内按“每 4 像素采样”（step=2）
//! 统计水平/垂直高对比边，避免额外整帧扫描。

use std::collections::HashSet;

use lrc_proto::{Grid, Rect};

use super::{FrameView, TILE_SIZE};

/// 进入视频的 motion 阈值（§4.1）。
pub const ENTER_VIDEO_RATIO: f32 = 0.45;
/// 退出视频的 motion 阈值（§4.1）。
pub const EXIT_VIDEO_RATIO: f32 = 0.10;
/// tile 被判为文本 tile 的 text_score 下限。
pub const TEXT_TILE_SCORE: f32 = 0.10;

const EDGE_LUMA_DELTA: i32 = 32;
const SAMPLE_STEP: usize = 2;
const MAX_COLOR_COUNT: u16 = 256;
const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

/// 一帧的分类结果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameClassification {
    /// 变化 tile 数 / 总 tile 数。
    pub motion_ratio: f32,
    /// 高对比边采样 / 采样数（本帧扫描到的脏区 tile 汇总）。
    pub text_ratio: f32,
    /// 变化 tile 覆盖面积 / 帧面积（tile 边界按帧裁剪）。
    pub dirty_ratio: f32,
    /// 本帧检测到变化的 tile 下标（升序）。
    pub changed_tiles: Vec<u32>,
    /// text_score 达到阈值的 tile 下标（升序）。
    pub text_tiles: Vec<u32>,
    /// 本帧扫描到的 tile 里最大的采样颜色数（上限 256）。
    pub color_count_max: u16,
}

impl FrameClassification {
    pub fn is_static(&self) -> bool {
        self.changed_tiles.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct TileScan {
    hash: u32,
    text_score: f32,
    color_count: u16,
    edges: u32,
    samples: u32,
}

/// 有状态分类器：只保存上一帧每 tile 的哈希。
pub struct FrameClassifier {
    grid: Option<Grid>,
    width: u32,
    height: u32,
    prev: Vec<u32>,
    known: Vec<bool>,
    has_prev: bool,
}

impl Default for FrameClassifier {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameClassifier {
    pub fn new() -> Self {
        Self {
            grid: None,
            width: 0,
            height: 0,
            prev: Vec::new(),
            known: Vec::new(),
            has_prev: false,
        }
    }

    /// 清空历史（会话重连 / 分辨率变化 / 强制关键帧时调用）。
    pub fn reset(&mut self) {
        self.grid = None;
        self.width = 0;
        self.height = 0;
        self.prev.clear();
        self.known.clear();
        self.has_prev = false;
    }

    pub fn has_prev(&self) -> bool {
        self.has_prev
    }

    /// 全帧分类（没有采集脏区信息时的回退：只哈希每个 tile，不整帧回读）。
    pub fn classify(&mut self, frame: &FrameView<'_>) -> FrameClassification {
        if frame.grid().is_none() {
            self.reset();
            return FrameClassification::default();
        }
        let full = Rect::new(0, 0, frame.width, frame.height);
        self.classify_inner(frame, &[full])
    }

    /// 只对与 dirty rects 相交的 tile 计算哈希；其余 tile 沿用上一帧哈希。
    pub fn classify_dirty(&mut self, frame: &FrameView<'_>, dirty: &[Rect]) -> FrameClassification {
        self.classify_inner(frame, dirty)
    }

    fn classify_inner(&mut self, frame: &FrameView<'_>, dirty: &[Rect]) -> FrameClassification {
        if !frame.is_valid() {
            self.reset();
            return FrameClassification::default();
        }
        let Some(grid) = frame.grid() else {
            self.reset();
            return FrameClassification::default();
        };
        let total = grid.count();
        if self.grid != Some(grid) || self.width != frame.width || self.height != frame.height {
            self.grid = Some(grid);
            self.width = frame.width;
            self.height = frame.height;
            self.prev.clear();
            self.prev.resize(total as usize, 0);
            self.known.clear();
            self.known.resize(total as usize, false);
            self.has_prev = false;
        }

        let mut out = FrameClassification::default();
        let mut changed_area: u64 = 0;
        let mut edges_total: u64 = 0;
        let mut samples_total: u64 = 0;

        for idx in 0..total {
            let Some(rect) = grid.block_rect(idx, frame.width, frame.height) else {
                continue;
            };
            if !dirty.iter().any(|d| !d.intersect(&rect).is_empty()) {
                continue;
            }
            let scan = scan_tile(frame, &rect);
            let slot = idx as usize;
            let known = self.known[slot];
            let changed = !known || self.prev[slot] != scan.hash;
            self.prev[slot] = scan.hash;
            self.known[slot] = true;
            self.has_prev = true;

            if changed {
                out.changed_tiles.push(idx);
                changed_area += u64::from(rect.w) * u64::from(rect.h);
            }
            if scan.text_score >= TEXT_TILE_SCORE {
                out.text_tiles.push(idx);
            }
            out.color_count_max = out.color_count_max.max(scan.color_count);
            edges_total += u64::from(scan.edges);
            samples_total += u64::from(scan.samples);
        }

        if total > 0 {
            out.motion_ratio = out.changed_tiles.len() as f32 / total as f32;
        }
        let frame_area = u64::from(frame.width) * u64::from(frame.height);
        if frame_area > 0 {
            out.dirty_ratio = changed_area as f32 / frame_area as f32;
        }
        if samples_total > 0 {
            out.text_ratio = edges_total as f32 / samples_total as f32;
        }
        out
    }

    pub fn tile_size(&self) -> u16 {
        TILE_SIZE
    }
}

fn scan_tile(frame: &FrameView<'_>, rect: &Rect) -> TileScan {
    let x0 = rect.x.max(0) as usize;
    let y0 = rect.y.max(0) as usize;
    let w = rect.w as usize;
    let h = rect.h as usize;

    let mut hash = FNV_OFFSET;
    for y in 0..h {
        let start = (y0 + y) * frame.stride + x0 * 4;
        let row = &frame.bgra[start..start + w * 4];
        for &byte in row {
            hash ^= u32::from(byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    }

    let mut colors: HashSet<u32> = HashSet::new();
    let mut edges = 0u32;
    let mut samples = 0u32;
    let mut y = 0usize;
    while y < h {
        let mut x = 0usize;
        while x < w {
            let off = (y0 + y) * frame.stride + (x0 + x) * 4;
            let px = &frame.bgra[off..off + 4];
            let luma = luma_of(px);
            let hdiff = if x + 1 < w {
                (luma - luma_of(&frame.bgra[off + 4..off + 8])).abs()
            } else {
                0
            };
            let vdiff = if y + 1 < h {
                (luma - luma_of(&frame.bgra[off + frame.stride..off + frame.stride + 4])).abs()
            } else {
                0
            };
            let hedge = hdiff >= EDGE_LUMA_DELTA;
            let vedge = vdiff >= EDGE_LUMA_DELTA;
            // 单向高对比 = 边缘；双向都高更像噪声/纹理，不计入文本边。
            if hedge ^ vedge {
                edges += 1;
            }
            if colors.len() < MAX_COLOR_COUNT as usize {
                colors.insert(u32::from_le_bytes([px[0], px[1], px[2], px[3]]));
            }
            samples += 1;
            x += SAMPLE_STEP;
        }
        y += SAMPLE_STEP;
    }

    let color_count = colors.len().min(MAX_COLOR_COUNT as usize) as u16;
    let text_score = if samples == 0 {
        0.0
    } else {
        edges as f32 / samples as f32
    };
    TileScan {
        hash,
        text_score,
        color_count,
        edges,
        samples,
    }
}

#[inline]
fn luma_of(px: &[u8]) -> i32 {
    let b = i32::from(px[0]);
    let g = i32::from(px[1]);
    let r = i32::from(px[2]);
    (r * 77 + g * 150 + b * 29) >> 8
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, px: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            buf.extend_from_slice(&px);
        }
        buf
    }

    fn set_px(buf: &mut [u8], w: usize, x: usize, y: usize, px: [u8; 4]) {
        let i = (y * w + x) * 4;
        buf[i..i + 4].copy_from_slice(&px);
    }

    fn text_frame() -> Vec<u8> {
        let (w, h) = (64usize, 64usize);
        let mut buf = solid(w, h, [30, 30, 30, 255]);
        let mut y = 1usize;
        while y < h {
            for x in 0..w {
                set_px(&mut buf, w, x, y, [235, 235, 235, 255]);
            }
            y += 4;
        }
        buf
    }

    #[test]
    fn static_frame_has_no_motion_after_first() {
        let buf = solid(128, 128, [64, 64, 64, 255]);
        let frame = FrameView::new(&buf, 128 * 4, 128, 128);
        let mut c = FrameClassifier::new();
        let first = c.classify(&frame);
        assert_eq!(first.changed_tiles, vec![0, 1, 2, 3]);
        assert!((first.motion_ratio - 1.0).abs() < 1e-6);
        assert_eq!(first.color_count_max, 1);
        assert!(first.text_tiles.is_empty());

        let second = c.classify(&frame);
        assert!(second.changed_tiles.is_empty());
        assert_eq!(second.motion_ratio, 0.0);
        assert_eq!(second.text_ratio, 0.0);
    }

    #[test]
    fn single_changed_tile_is_reported() {
        let (w, h) = (128usize, 128usize);
        let mut buf = solid(w, h, [64, 64, 64, 255]);
        let frame = FrameView::new(&buf, w * 4, w as u32, h as u32);
        let mut c = FrameClassifier::new();
        let _ = c.classify(&frame);

        set_px(&mut buf, w, 80, 80, [255, 0, 0, 255]);
        let frame = FrameView::new(&buf, w * 4, w as u32, h as u32);
        let out = c.classify(&frame);
        assert_eq!(out.changed_tiles, vec![3]);
        assert!((out.motion_ratio - 0.25).abs() < 1e-6);
        assert!((out.dirty_ratio - 0.25).abs() < 1e-6);
    }

    #[test]
    fn text_tile_is_detected() {
        let buf = text_frame();
        let frame = FrameView::new(&buf, 64 * 4, 64, 64);
        let mut c = FrameClassifier::new();
        let out = c.classify(&frame);
        assert_eq!(out.text_tiles, vec![0]);
        assert!(out.text_ratio > 0.15, "text_ratio={} 太低", out.text_ratio);
    }

    #[test]
    fn classify_dirty_only_scans_given_rects() {
        let (w, h) = (128usize, 128usize);
        let blank = solid(w, h, [64, 64, 64, 255]);
        let frame = FrameView::new(&blank, w * 4, w as u32, h as u32);
        let mut c = FrameClassifier::new();
        let _ = c.classify(&frame);

        let mut changed = blank.clone();
        set_px(&mut changed, w, 10, 10, [255, 0, 0, 255]);
        set_px(&mut changed, w, 80, 80, [0, 255, 0, 255]);

        let dirty = [Rect::new(64, 64, 64, 64)];
        let view = FrameView::new(&changed, w * 4, w as u32, h as u32);
        let out = c.classify_dirty(&view, &dirty);
        assert_eq!(out.changed_tiles, vec![3]);

        // 下一帧才把左上 tile 标脏，此时才检测到它的变化。
        let dirty = [Rect::new(0, 0, 64, 64)];
        let out = c.classify_dirty(&view, &dirty);
        assert_eq!(out.changed_tiles, vec![0]);
    }

    #[test]
    fn dirty_ratio_uses_clipped_tile_area() {
        let (w, h) = (100usize, 100usize);
        let mut buf = solid(w, h, [64, 64, 64, 255]);
        let view = FrameView::new(&buf, w * 4, w as u32, h as u32);
        let mut c = FrameClassifier::new();
        let _ = c.classify(&view);

        let x0 = 64usize;
        let y0 = 64usize;
        for y in y0..h {
            for x in x0..w {
                set_px(&mut buf, w, x, y, [255, 0, 0, 255]);
            }
        }
        let view = FrameView::new(&buf, w * 4, w as u32, h as u32);
        let out = c.classify(&view);
        assert_eq!(out.changed_tiles, vec![3]);
        assert!((out.dirty_ratio - 1296.0 / 10000.0).abs() < 1e-6);
    }

    #[test]
    fn reset_forgets_previous_hashes() {
        let buf = solid(64, 64, [10, 20, 30, 255]);
        let view = FrameView::new(&buf, 64 * 4, 64, 64);
        let mut c = FrameClassifier::new();
        let first = c.classify(&view);
        assert_eq!(first.changed_tiles.len(), 1);
        c.reset();
        let again = c.classify(&view);
        assert_eq!(again.changed_tiles, vec![0]);
    }

    #[test]
    fn invalid_frame_is_empty() {
        let mut c = FrameClassifier::new();
        let out = c.classify(&FrameView::new(&[], 0, 0, 0));
        assert_eq!(out, FrameClassification::default());
    }
}
