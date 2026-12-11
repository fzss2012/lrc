//! 补丁层：dirty_pending 跟踪 + 只编码脏 tile 的补丁 blob（§6.4）。
//!
//! DirtyTracker 只保存每个 tile 的首次脏时间与待确认补丁记录；PatchBuilder 只把
//! 脏 tile 的像素拷贝成紧排缓冲后交给 lrc_codec::encode_block，不做整帧回读。

use std::cmp::Ordering;
use std::collections::{HashSet, VecDeque};
use std::fmt;

use lrc_codec::{encode_block, CodecError, Options};
use lrc_proto::media::{encode_patch_blob, frame_id_cmp, PatchTile};
use lrc_proto::{Grid, ProtoError, Rect};

use super::{FrameView, TILE_SIZE};

/// 最老脏 tile 超过该时长就请求锚点 keyframe（§6.4）。
pub const ANCHOR_AGE_MS: u64 = 2_000;
/// 脏 tile 占比超过该值就请求锚点 keyframe（§6.4）。
pub const ANCHOR_DIRTY_RATIO: f32 = 0.50;
/// 单帧补丁编码上限，超过则放弃该补丁并请求锚点（§6.4/§6.5）。
pub const MAX_PATCH_BYTES: usize = lrc_proto::media::MAX_MEDIA_FRAME as usize;
/// 未确认补丁的重发间隔（§6.4）。
pub const PATCH_RESEND_MS: u64 = 100;
/// ANCHOR 未确认的重发间隔（§6.4）。
pub const ANCHOR_RETRY_MS: u64 = 500;

const CLEAN: u64 = u64::MAX;
const MAX_SENT_PATCHES: usize = 64;

#[derive(Clone, Debug)]
struct SentPatch {
    frame_id: u32,
    tiles: Vec<u32>,
}

/// 自基底以来尚未被 feedback 确认的脏 tile 集合。
pub struct DirtyTracker {
    grid: Grid,
    width: u32,
    height: u32,
    /// 每 tile 的首次脏时间；CLEAN 表示干净。
    pending_since: Vec<u64>,
    pending_count: u32,
    total_tiles: u32,
    base_frame_id: u32,
    last_patch_frame_id: u32,
    sent: VecDeque<SentPatch>,
    oversize: bool,
}

impl DirtyTracker {
    pub fn new(grid: Grid, width: u32, height: u32) -> Self {
        let total = grid.count();
        Self {
            grid,
            width,
            height,
            pending_since: vec![CLEAN; total as usize],
            pending_count: 0,
            total_tiles: total,
            base_frame_id: 0,
            last_patch_frame_id: 0,
            sent: VecDeque::new(),
            oversize: false,
        }
    }

    pub fn grid(&self) -> Grid {
        self.grid
    }

    pub fn screen_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn total_tiles(&self) -> u32 {
        self.total_tiles
    }

    pub fn base_frame_id(&self) -> u32 {
        self.base_frame_id
    }

    pub fn last_patch_frame_id(&self) -> u32 {
        self.last_patch_frame_id
    }

    /// 标记 tile 脏；已在 pending 的 tile 保留最早的脏时间。返回新增 tile 数。
    pub fn mark_dirty(&mut self, tiles: &[u32], now_ms: u64) -> u32 {
        let mut added = 0;
        for &tile in tiles {
            let Some(slot) = self.pending_since.get_mut(tile as usize) else {
                continue;
            };
            if *slot == CLEAN {
                *slot = now_ms;
                self.pending_count = self.pending_count.saturating_add(1);
                added += 1;
            }
        }
        added
    }

    /// 把 rects 覆盖的 tile 标脏；返回新增 tile 数。
    pub fn mark_dirty_rects(&mut self, rects: &[Rect], now_ms: u64) -> u32 {
        if rects.is_empty() || self.total_tiles == 0 {
            return 0;
        }
        let mut tiles = Vec::new();
        for idx in 0..self.total_tiles {
            let Some(rect) = self.grid.block_rect(idx, self.width, self.height) else {
                continue;
            };
            if rects.iter().any(|d| !d.intersect(&rect).is_empty()) {
                tiles.push(idx);
            }
        }
        self.mark_dirty(&tiles, now_ms)
    }

    /// 待确认脏 tile 的完整快照（升序）。
    pub fn pending_snapshot(&self) -> Vec<u32> {
        self.pending_since
            .iter()
            .enumerate()
            .filter_map(|(idx, since)| (*since != CLEAN).then_some(idx as u32))
            .collect()
    }

    pub fn pending_len(&self) -> u32 {
        self.pending_count
    }

    pub fn is_empty(&self) -> bool {
        self.pending_count == 0
    }

    /// 待确认 tile 的原始 BGRA 字节数（按帧边界裁剪后的 tile 面积）。
    pub fn pending_bytes(&self) -> usize {
        let mut total = 0u64;
        for idx in 0..self.total_tiles {
            if self.pending_since[idx as usize] == CLEAN {
                continue;
            }
            if let Some(rect) = self.grid.block_rect(idx, self.width, self.height) {
                total += rect.area() * 4;
            }
        }
        usize::try_from(total).unwrap_or(usize::MAX)
    }

    /// 最老脏 tile 的首次脏时间。
    pub fn oldest_dirty_ms(&self) -> Option<u64> {
        self.pending_since
            .iter()
            .copied()
            .filter(|v| *v != CLEAN)
            .min()
    }

    /// §6.4 锚点条件：pending 非空且满足以下之一：
    /// 最老脏 tile > 2s / 脏 tile > 50% / 上次补丁编码 > 8MiB。
    pub fn anchor_due(&self, now_ms: u64) -> bool {
        if self.pending_count == 0 {
            return false;
        }
        if self.oversize {
            return true;
        }
        if u64::from(self.pending_count) * 2 > u64::from(self.total_tiles) {
            return true;
        }
        self.oldest_dirty_ms()
            .map(|oldest| now_ms.saturating_sub(oldest) > ANCHOR_AGE_MS)
            .unwrap_or(false)
    }

    /// PatchBuilder 返回 TooLarge 时记一笔，让 anchor_due 命中第三种条件。
    pub fn note_patch_oversize(&mut self) {
        self.oversize = true;
    }

    pub fn oversize_pending(&self) -> bool {
        self.oversize
    }

    /// 记录一个已发出的补丁快照；feedback 确认后按这些 tile 从 pending 移除。
    pub fn note_patch_sent(&mut self, frame_id: u32, tiles: &[u32]) {
        if frame_id == 0 {
            return;
        }
        self.last_patch_frame_id = frame_id;
        self.sent.push_back(SentPatch {
            frame_id,
            tiles: tiles.to_vec(),
        });
        while self.sent.len() > MAX_SENT_PATCHES {
            self.sent.pop_front();
        }
    }

    /// feedback.frame_id 已确认补丁帧后，把这些帧携带的 tile 从 pending 移除。
    /// 返回移除的 tile 数。
    ///
    /// 若同一 tile 还出现在**更晚的未确认**补丁快照里，说明客户端确认的是旧内容，
    /// 新内容还在途：此时必须保留 pending（§6.4「未确认则重发」），否则丢一个新补丁
    /// 就会让该 tile 停在两台机器的旧画面上。
    pub fn confirmed(&mut self, feedback_frame_id: u32) -> usize {
        let mut confirmed_tiles: Vec<u32> = Vec::new();
        loop {
            let Some(front) = self.sent.front() else {
                break;
            };
            if frame_id_cmp(front.frame_id, feedback_frame_id) == Ordering::Greater {
                break;
            }
            let Some(entry) = self.sent.pop_front() else {
                break;
            };
            confirmed_tiles.extend(entry.tiles);
        }
        if confirmed_tiles.is_empty() {
            return 0;
        }
        // 仍在其后未确认快照里的 tile 不能清（最新内容尚未被 feedback 覆盖）。
        let still_inflight: HashSet<u32> = self
            .sent
            .iter()
            .flat_map(|patch| patch.tiles.iter().copied())
            .collect();
        let mut removed = 0;
        for tile in confirmed_tiles {
            if still_inflight.contains(&tile) {
                continue;
            }
            let Some(slot) = self.pending_since.get_mut(tile as usize) else {
                continue;
            };
            if *slot != CLEAN {
                *slot = CLEAN;
                self.pending_count = self.pending_count.saturating_sub(1);
                removed += 1;
            }
        }
        removed
    }

    /// 新基底（视频 keyframe / 锚点）确认后切换 base 并清空 pending。
    pub fn set_base(&mut self, frame_id: u32) {
        self.base_frame_id = frame_id;
        self.pending_since.fill(CLEAN);
        self.pending_count = 0;
        self.last_patch_frame_id = 0;
        self.sent.clear();
        self.oversize = false;
    }

    /// 只清空 pending（保留 base 与已发记录），用于放弃本轮补丁。
    pub fn clear_pending(&mut self) {
        self.pending_since.fill(CLEAN);
        self.pending_count = 0;
        self.oversize = false;
    }
}

/// 补丁构建错误。
#[derive(Debug)]
pub enum PatchError {
    /// 没有脏 tile（零变化零发送）。
    Empty,
    /// 单帧补丁编码后超过 8MiB，应请求锚点。
    TooLarge { bytes: usize, max: usize },
    /// 帧视图或网格几何非法。
    BadFrame,
    /// 编码器失败。
    Codec(CodecError),
    /// 补丁 blob 编码失败。
    Proto(ProtoError),
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PatchError::Empty => write!(f, "patch: 无脏 tile"),
            PatchError::TooLarge { bytes, max } => {
                write!(f, "patch: 补丁 {bytes}B 超过上限 {max}B")
            }
            PatchError::BadFrame => write!(f, "patch: 帧几何非法"),
            PatchError::Codec(e) => write!(f, "patch: 编码失败 {e}"),
            PatchError::Proto(e) => write!(f, "patch: blob 非法 {e}"),
        }
    }
}

impl std::error::Error for PatchError {}

impl From<CodecError> for PatchError {
    fn from(e: CodecError) -> Self {
        PatchError::Codec(e)
    }
}

impl From<ProtoError> for PatchError {
    fn from(e: ProtoError) -> Self {
        PatchError::Proto(e)
    }
}

/// 一帧补丁的编码结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PatchFrame {
    pub blob: Vec<u8>,
    /// blob 内 tile 顺序（text_tiles 优先，其余升序）。
    pub tiles: Vec<u32>,
    pub encoded_bytes: usize,
    pub raw_bytes: usize,
}

/// 只对脏 tile 做块编码的补丁构建器。
pub struct PatchBuilder {
    opts: Options,
    max_bytes: usize,
}

impl Default for PatchBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PatchBuilder {
    pub fn new() -> Self {
        Self {
            opts: Options::default(),
            max_bytes: MAX_PATCH_BYTES,
        }
    }

    pub fn with_options(opts: Options) -> Self {
        Self {
            opts,
            max_bytes: MAX_PATCH_BYTES,
        }
    }

    pub fn with_max_bytes(mut self, max_bytes: usize) -> Self {
        self.max_bytes = max_bytes.max(1);
        self
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    /// 编码 dirty_tiles 的完整快照；text_tiles 排在前面（优先全质量）。
    /// 无变化返回 Empty；编码后超过 max_bytes 返回 TooLarge。
    pub fn build(
        &self,
        frame: &FrameView<'_>,
        dirty_tiles: &[u32],
        grid: &Grid,
        text_tiles: &[u32],
    ) -> Result<PatchFrame, PatchError> {
        if !frame.is_valid() {
            return Err(PatchError::BadFrame);
        }
        if grid.count() == 0 {
            return Err(PatchError::BadFrame);
        }
        let dirty_set: HashSet<u32> = dirty_tiles
            .iter()
            .copied()
            .filter(|idx| *idx < grid.count())
            .collect();
        if dirty_set.is_empty() {
            return Err(PatchError::Empty);
        }

        let mut ordered: Vec<u32> = Vec::with_capacity(dirty_set.len());
        let mut seen: HashSet<u32> = HashSet::with_capacity(dirty_set.len());
        for &tile in text_tiles {
            if dirty_set.contains(&tile) && seen.insert(tile) {
                ordered.push(tile);
            }
        }
        let mut rest: Vec<u32> = dirty_set
            .iter()
            .copied()
            .filter(|tile| !seen.contains(tile))
            .collect();
        rest.sort_unstable();
        ordered.extend(rest);

        let mut payloads: Vec<(u32, u8, u16, u16, Vec<u8>)> = Vec::with_capacity(ordered.len());
        let mut raw_bytes = 0usize;
        for &idx in &ordered {
            let Some(rect) = grid.block_rect(idx, frame.width, frame.height) else {
                return Err(PatchError::BadFrame);
            };
            let w = rect.w as usize;
            let h = rect.h as usize;
            let mut tile = vec![0u8; w * h * 4];
            for y in 0..h {
                let src = (rect.y as usize + y) * frame.stride + rect.x as usize * 4;
                let dst = y * w * 4;
                tile[dst..dst + w * 4].copy_from_slice(&frame.bgra[src..src + w * 4]);
            }
            raw_bytes += tile.len();
            let mut encoded = Vec::new();
            let codec = encode_block(&tile, w * 4, rect.w, rect.h, &self.opts, &mut encoded)?;
            payloads.push((idx, codec, rect.w as u16, rect.h as u16, encoded));
        }

        let tiles: Vec<PatchTile<'_>> = payloads
            .iter()
            .map(|(idx, codec, w, h, data)| PatchTile {
                idx: *idx,
                codec: *codec,
                w: *w,
                h: *h,
                data: data.as_slice(),
            })
            .collect();
        let blob = encode_patch_blob(&tiles)?;
        if blob.len() > self.max_bytes {
            return Err(PatchError::TooLarge {
                bytes: blob.len(),
                max: self.max_bytes,
            });
        }
        let encoded_bytes = blob.len();
        Ok(PatchFrame {
            blob,
            tiles: ordered,
            encoded_bytes,
            raw_bytes,
        })
    }

    pub fn tile_size(&self) -> u16 {
        TILE_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_codec::decode_block;
    use lrc_proto::media::decode_patch_blob;

    fn grid_1080() -> Grid {
        Grid::new(64, 1920, 1080).expect("grid")
    }

    fn tracker_1080() -> DirtyTracker {
        DirtyTracker::new(grid_1080(), 1920, 1080)
    }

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

    fn tile_pixels(buf: &[u8], w: usize, rect: Rect) -> Vec<u8> {
        let mut out = Vec::with_capacity(rect.w as usize * rect.h as usize * 4);
        for y in 0..rect.h as usize {
            let start = (rect.y as usize + y) * w * 4 + rect.x as usize * 4;
            out.extend_from_slice(&buf[start..start + rect.w as usize * 4]);
        }
        out
    }

    #[test]
    fn dirty_pending_confirmed_by_feedback() {
        let mut t = tracker_1080();
        assert!(t.is_empty());
        assert_eq!(t.mark_dirty(&[1, 2, 3], 0), 3);
        t.note_patch_sent(5, &[1, 2]);
        assert_eq!(t.last_patch_frame_id(), 5);
        assert_eq!(t.pending_snapshot(), vec![1, 2, 3]);
        assert_eq!(t.confirmed(4), 0);
        assert_eq!(t.confirmed(5), 2);
        assert_eq!(t.pending_snapshot(), vec![3]);
        assert_eq!(t.pending_len(), 1);
    }

    #[test]
    fn confirming_early_patch_removes_only_its_tiles() {
        let mut t = tracker_1080();
        t.mark_dirty(&[1, 2, 3, 4], 0);
        t.note_patch_sent(7, &[1, 2]);
        t.note_patch_sent(9, &[3]);
        assert_eq!(t.confirmed(7), 2);
        assert_eq!(t.pending_snapshot(), vec![3, 4]);
        assert_eq!(t.last_patch_frame_id(), 9);
    }

    #[test]
    fn confirmation_handles_frame_id_wrap() {
        let mut t = tracker_1080();
        t.mark_dirty(&[4, 5], 0);
        t.note_patch_sent(u32::MAX, &[4]);
        t.note_patch_sent(1, &[5]);
        // 回绕后 feedback=1 覆盖 MAX 与 1 两帧。
        assert_eq!(t.confirmed(1), 2);
        assert!(t.is_empty());
    }

    /// 回归（LRC-009）：patch 5 带 tile 1，patch 7 又带 tile 1（新内容在途）。
    /// 只确认 5 时必须保留 tile 1；确认 7 才能清。
    #[test]
    fn confirming_old_snapshot_keeps_tile_resent_with_newer_content() {
        let mut t = tracker_1080();
        t.mark_dirty(&[1, 2], 0);
        t.note_patch_sent(5, &[1, 2]);
        t.note_patch_sent(7, &[1]);
        assert_eq!(t.confirmed(5), 1, "只应清掉不在新快照里的 tile 2");
        assert_eq!(t.pending_snapshot(), vec![1]);
        assert_eq!(t.confirmed(6), 0, "feedback 未覆盖 patch 7 时不能清");
        assert_eq!(t.pending_snapshot(), vec![1]);
        assert_eq!(t.confirmed(7), 1);
        assert!(t.is_empty());
    }

    #[test]
    fn mark_dirty_keeps_oldest_timestamp() {
        let mut t = tracker_1080();
        t.mark_dirty(&[1], 10);
        t.mark_dirty(&[1], 500);
        assert_eq!(t.oldest_dirty_ms(), Some(10));
        assert_eq!(t.pending_len(), 1);
    }

    #[test]
    fn anchor_due_age_threshold() {
        let mut t = tracker_1080();
        t.mark_dirty(&[5], 100);
        assert!(!t.anchor_due(100));
        assert!(!t.anchor_due(2_100)); // 恰好 2s 不算“超过”
        assert!(t.anchor_due(2_101));
    }

    #[test]
    fn anchor_due_dirty_ratio_threshold() {
        let mut t = tracker_1080();
        assert!(!t.anchor_due(0));
        let half: Vec<u32> = (0..255).collect();
        t.mark_dirty(&half, 0);
        assert!(!t.anchor_due(0)); // 255/510 = 50%，必须严格大于
        t.mark_dirty(&[255], 0);
        assert!(t.anchor_due(0));
    }

    #[test]
    fn anchor_due_oversize_and_clear_on_base() {
        let mut t = tracker_1080();
        t.mark_dirty(&[1], 0);
        assert!(!t.anchor_due(0));
        t.note_patch_oversize();
        assert!(t.oversize_pending());
        assert!(t.anchor_due(0));
        t.set_base(42);
        assert_eq!(t.base_frame_id(), 42);
        assert!(t.is_empty());
        assert!(!t.anchor_due(0));
        assert!(!t.oversize_pending());
    }

    #[test]
    fn pending_bytes_clips_edge_tiles() {
        let grid = Grid::new(64, 100, 100).expect("grid");
        let mut t = DirtyTracker::new(grid, 100, 100);
        t.mark_dirty(&[3], 0);
        assert_eq!(t.pending_bytes(), 36 * 36 * 4);
    }

    #[test]
    fn mark_dirty_rects_covers_intersections() {
        let grid = Grid::new(64, 128, 128).expect("grid");
        let mut t = DirtyTracker::new(grid, 128, 128);
        assert_eq!(t.mark_dirty_rects(&[Rect::new(70, 70, 10, 10)], 0), 1);
        assert_eq!(t.pending_snapshot(), vec![3]);
        assert_eq!(t.mark_dirty_rects(&[Rect::new(60, 60, 10, 10)], 0), 3);
        assert_eq!(t.pending_snapshot(), vec![0, 1, 2, 3]);
    }

    fn patch_frame() -> Vec<u8> {
        let (w, h) = (128usize, 128usize);
        let colors = [
            [40u8, 40, 40, 255],
            [200, 200, 200, 255],
            [40, 90, 160, 255],
            [90, 160, 40, 255],
        ];
        let mut buf = solid(w, h, colors[0]);
        for ty in 0..2usize {
            for tx in 0..2usize {
                let color = colors[ty * 2 + tx];
                for y in ty * 64..ty * 64 + 64 {
                    for x in tx * 64..tx * 64 + 64 {
                        set_px(&mut buf, w, x, y, color);
                    }
                }
            }
        }
        // 给 tile 1 加几行“文字”，让它成为文本 tile。
        let mut y = 1usize;
        while y < 64 {
            for x in 64..128 {
                set_px(&mut buf, w, x, y, [250, 250, 250, 255]);
            }
            y += 4;
        }
        buf
    }

    #[test]
    fn build_encodes_only_dirty_tiles_and_text_first() {
        let buf = patch_frame();
        let view = FrameView::new(&buf, 128 * 4, 128, 128);
        let grid = Grid::new(64, 128, 128).expect("grid");
        let builder = PatchBuilder::new();
        let built = builder
            .build(&view, &[0, 1, 2, 3], &grid, &[1])
            .expect("build");
        assert_eq!(built.tiles, vec![1, 0, 2, 3]);
        assert_eq!(built.encoded_bytes, built.blob.len());

        let decoded = decode_patch_blob(&built.blob).expect("decode blob");
        assert_eq!(decoded.len(), 4);
        assert_eq!(decoded[0].idx, 1);
        for tile in &decoded {
            let rect = grid.block_rect(tile.idx, 128, 128).expect("rect");
            assert_eq!(tile.w, rect.w as u16);
            assert_eq!(tile.h, rect.h as u16);
            let mut out = vec![0u8; rect.w as usize * rect.h as usize * 4];
            decode_block(
                tile.codec,
                tile.data,
                tile.w as u32,
                tile.h as u32,
                &mut out,
                rect.w as usize * 4,
            )
            .expect("decode tile");
            let src = tile_pixels(&buf, 128, rect);
            assert_eq!(out, src, "tile {} 像素不一致", tile.idx);
        }
    }

    #[test]
    fn build_single_dirty_tile() {
        let buf = patch_frame();
        let view = FrameView::new(&buf, 128 * 4, 128, 128);
        let grid = Grid::new(64, 128, 128).expect("grid");
        let built = PatchBuilder::new()
            .build(&view, &[2], &grid, &[])
            .expect("build");
        assert_eq!(built.tiles, vec![2]);
        let decoded = decode_patch_blob(&built.blob).expect("decode blob");
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].idx, 2);
    }

    #[test]
    fn build_empty_without_dirty_tiles() {
        let buf = patch_frame();
        let view = FrameView::new(&buf, 128 * 4, 128, 128);
        let grid = Grid::new(64, 128, 128).expect("grid");
        match PatchBuilder::new().build(&view, &[], &grid, &[]) {
            Err(PatchError::Empty) => {}
            other => panic!("应返回 Empty，实际 {other:?}"),
        }
    }

    #[test]
    fn build_too_large_when_over_limit() {
        let buf = patch_frame();
        let view = FrameView::new(&buf, 128 * 4, 128, 128);
        let grid = Grid::new(64, 128, 128).expect("grid");
        let builder = PatchBuilder::new().with_max_bytes(1);
        match builder.build(&view, &[0], &grid, &[]) {
            Err(PatchError::TooLarge { max, .. }) => assert_eq!(max, 1),
            other => panic!("应返回 TooLarge，实际 {other:?}"),
        }
    }

    #[test]
    fn build_rejects_bad_frame() {
        let buf = vec![0u8; 16];
        let view = FrameView::new(&buf, 4, 8, 8);
        let grid = Grid::new(64, 8, 8).expect("grid");
        match PatchBuilder::new().build(&view, &[0], &grid, &[]) {
            Err(PatchError::BadFrame) => {}
            other => panic!("应返回 BadFrame，实际 {other:?}"),
        }
    }
}
