use lrc_proto::{codec_tag, BlockEntry, DisplayInfo, Grid, VideoFrame};

use super::{lock, Shared};

type Size = (u32, u32);

#[derive(Default)]
pub(super) struct FrameGeometry {
    full_seq: Option<u32>,
    candidates: Vec<Size>,
}

pub(super) struct GeometryChange {
    size: Size,
    continuation: bool,
}

impl FrameGeometry {
    pub(super) fn observe(
        &mut self,
        frame: &VideoFrame<'_>,
        current: Option<Size>,
        displays: &[DisplayInfo],
    ) -> Option<GeometryChange> {
        if displays.len() < 2 {
            return None;
        }
        let grid = frame.grid()?;
        let block = u32::from(grid.block_size);
        if frame.is_full() {
            self.full_seq = Some(frame.seq);
            self.candidates.clear();
            let advertised = displays
                .iter()
                .map(|display| (display.width, display.height));
            let mut max_grid = (0, 0);
            for size in current.into_iter().chain(advertised) {
                let cols = size.0.div_ceil(block);
                let rows = size.1.div_ceil(block);
                max_grid = (max_grid.0.max(cols), max_grid.1.max(rows));
                if (cols, rows) == (u32::from(grid.blocks_x), u32::from(grid.blocks_y))
                    && !self.candidates.contains(&size)
                {
                    self.candidates.push(size);
                }
            }
            // Windows may send a scaled frame. Its edges land on block boundaries.
            let cols = u32::from(grid.blocks_x);
            let rows = u32::from(grid.blocks_y);
            let padded = (cols * block, rows * block);
            if cols <= max_grid.0 && rows <= max_grid.1 && !self.candidates.contains(&padded) {
                self.candidates.push(padded);
            }
        } else if self.full_seq != Some(frame.seq) {
            self.full_seq = None;
            return None;
        }

        // The existing host reports the native modes in DisplayList and sends the new
        // geometry as blocks, which can span several messages with the same sequence.
        // Check edge blocks to distinguish resolutions that occupy the same grid.
        for entry in &frame.entries {
            let cols = u32::from(grid.blocks_x);
            let last_col = entry.idx % cols == cols - 1;
            let last_row = entry.idx / cols == u32::from(grid.blocks_y) - 1;
            if last_col || last_row {
                self.candidates
                    .retain(|&size| matches_block(&grid, size, entry));
            }
        }
        let &size = self.candidates.first()?;
        (Some(size) != current).then_some(GeometryChange {
            size,
            continuation: !frame.is_full(),
        })
    }
}

fn matches_block(grid: &Grid, (width, height): Size, entry: &BlockEntry<'_>) -> bool {
    let Some(rect) = grid.block_rect(entry.idx, width, height) else {
        return false;
    };
    match entry.codec {
        codec_tag::RAW => entry.data.len() as u64 == u64::from(rect.w) * u64::from(rect.h) * 4,
        // The lossless and JPEG headers both store width and height after the mode or quality.
        codec_tag::LOSSLESS | codec_tag::JPEG => match entry.data {
            [_, w0, w1, h0, h1, ..] => {
                u32::from(u16::from_le_bytes([*w0, *w1])) == rect.w
                    && u32::from(u16::from_le_bytes([*h0, *h1])) == rect.h
            }
            _ => false,
        },
        _ => true,
    }
}

pub(super) fn apply(change: GeometryChange, shared: &Shared) {
    let (width, height) = change.size;
    if change.continuation {
        let mut canvas = lock(&shared.canvas);
        let old_stride = canvas.width as usize * 4;
        let stride = width as usize * 4;
        let mut bgra = vec![0; stride * height as usize];
        let copy = stride.min(old_stride);
        if copy > 0 {
            for (to, from) in bgra
                .chunks_exact_mut(stride)
                .zip(canvas.bgra.chunks_exact(old_stride))
            {
                to[..copy].copy_from_slice(&from[..copy]);
            }
        }
        canvas.width = width;
        canvas.height = height;
        canvas.bgra = bgra;
        canvas.mark_full();
    }
    *lock(&shared.remote) = Some(change.size);
}

#[cfg(test)]
mod tests {
    use lrc_proto::frame_flags;

    use super::*;

    fn display(index: u8, (width, height): Size) -> DisplayInfo {
        DisplayInfo {
            index,
            width,
            height,
            origin_x: 0,
            origin_y: 0,
            primary: index == 0,
        }
    }

    fn frame(seq: u32, full: bool, cols: u16, rows: u16) -> VideoFrame<'static> {
        VideoFrame {
            seq,
            flags: if full { frame_flags::FULL } else { 0 },
            base_seq: 0,
            block_size: 64,
            blocks_x: cols,
            blocks_y: rows,
            entries: Vec::new(),
        }
    }

    #[test]
    fn uses_advertised_size_when_switching_to_larger_grid() {
        let current = Some((1920, 1080));
        let displays = [display(0, (1920, 1080)), display(1, (2560, 1440))];
        let change = FrameGeometry::default()
            .observe(&frame(1, true, 40, 23), current, &displays)
            .unwrap();
        assert_eq!(change.size, (2560, 1440));
        assert!(!change.continuation);
    }

    #[test]
    fn resolves_same_grid_from_later_edge_and_preserves_decoded_pixels() {
        let shared = Shared::new(String::new());
        let current = (100, 84);
        let target = (124, 84);
        *lock(&shared.remote) = Some(current);
        shared.ensure_canvas(current.0, current.1);
        lock(&shared.canvas).bgra[400..404].copy_from_slice(&[1, 2, 3, 4]);
        let displays = [display(0, current), display(1, target)];
        let mut geometry = FrameGeometry::default();
        assert!(geometry
            .observe(&frame(7, true, 2, 2), Some(current), &displays)
            .is_none());

        let mut next = frame(7, false, 2, 2);
        next.entries.push(BlockEntry {
            idx: 1,
            codec: codec_tag::LOSSLESS,
            data: &[0, 60, 0, 64, 0],
        });
        let change = geometry.observe(&next, Some(current), &displays).unwrap();
        assert_eq!(change.size, target);
        assert!(change.continuation);
        apply(change, &shared);
        assert_eq!(shared.remote_size(), Some(target));
        assert_eq!(&lock(&shared.canvas).bgra[496..500], &[1, 2, 3, 4]);
    }
}
