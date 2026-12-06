//! Shared block encoding for the Windows and Linux capture loops.

use lrc_proto::{Grid, Rect};

use crate::{encode_block, Options};

// Avoid spawning threads for small paint updates such as typing into a text field.
const BLOCKS_PER_WORKER: usize = 16;

/// Offset of a block's top-left pixel in a BGRA frame.
pub fn pixel_offset(rect: &Rect, stride: usize) -> Option<usize> {
    let x = usize::try_from(rect.x).ok()?;
    let y = usize::try_from(rect.y).ok()?;
    y.checked_mul(stride)?.checked_add(x.checked_mul(4)?)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct EncodedBlock {
    pub idx: u32,
    pub codec: u8,
    pub hash: u64,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy)]
pub struct BlockFrame<'a> {
    pub grid: Grid,
    pub width: u32,
    pub height: u32,
    pub bgra: &'a [u8],
    pub stride: usize,
}

/// Keeps the block output buffers across frames.
pub struct BlockEncoder {
    workers: usize,
    slots: Vec<EncodedBlock>,
}

impl BlockEncoder {
    pub fn new() -> Self {
        let workers = std::env::var("LRC_ENCODE_THREADS")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .map(|count| count.clamp(1, 64))
            .unwrap_or_else(|| {
                std::thread::available_parallelism()
                    .map_or(4, usize::from)
                    .min(16)
            });
        log::info!("块编码并行度：最多 {workers} 线程（LRC_ENCODE_THREADS 可覆盖）");
        Self {
            workers,
            slots: Vec::new(),
        }
    }

    /// Encodes independent blocks concurrently and returns successful blocks in input order.
    pub fn encode(
        &mut self,
        frame: BlockFrame<'_>,
        changes: &[(u32, u64)],
        opts: &Options,
    ) -> &[EncodedBlock] {
        if changes.is_empty() {
            return &[];
        }
        if self.slots.len() < changes.len() {
            self.slots.resize_with(changes.len(), EncodedBlock::default);
        }
        let slots = &mut self.slots[..changes.len()];
        let workers = self.workers.min(changes.len().div_ceil(BLOCKS_PER_WORKER));
        if workers <= 1 {
            frame.encode_batch(changes, slots, opts);
        } else {
            let batch = changes.len().div_ceil(workers);
            let (first_changes, other_changes) = changes.split_at(batch);
            let (first_slots, other_slots) = slots.split_at_mut(batch);
            std::thread::scope(|scope| {
                for (input, output) in other_changes
                    .chunks(batch)
                    .zip(other_slots.chunks_mut(batch))
                {
                    scope.spawn(move || frame.encode_batch(input, output, opts));
                }
                frame.encode_batch(first_changes, first_slots, opts);
            });
        }

        // A valid screen block has nonzero area and an encoded payload. Keep its original
        // order and retain the unused buffers for the next frame.
        let mut used = 0;
        for index in 0..slots.len() {
            if !slots[index].data.is_empty() {
                if used != index {
                    slots.swap(used, index);
                }
                used += 1;
            }
        }
        &slots[..used]
    }
}

impl Default for BlockEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockFrame<'_> {
    fn encode_batch(self, changes: &[(u32, u64)], output: &mut [EncodedBlock], opts: &Options) {
        for (&(idx, hash), slot) in changes.iter().zip(output) {
            slot.data.clear();
            let Some(rect) = self.grid.block_rect(idx, self.width, self.height) else {
                continue;
            };
            let Some(source) = pixel_offset(&rect, self.stride).and_then(|i| self.bgra.get(i..))
            else {
                continue;
            };
            match encode_block(source, self.stride, rect.w, rect.h, opts, &mut slot.data) {
                Ok(codec) => {
                    slot.idx = idx;
                    slot.codec = codec;
                    slot.hash = hash;
                }
                Err(e) => {
                    slot.data.clear();
                    log::warn!("块 {idx} 编码失败：{e}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_output_matches_serial_with_a_failed_block_and_partial_edges() {
        let (width, height) = (65, 39);
        let grid = Grid::new(8, width, height).unwrap();
        let stride = width as usize * 4 + 16;
        let bgra: Vec<_> = (0..stride * height as usize)
            .map(|offset| (offset * 239) as u8)
            .collect();
        let frame = BlockFrame {
            grid,
            width,
            height,
            bgra: &bgra,
            stride,
        };
        let opts = Options::default();
        let mut changes: Vec<_> = (0..grid.count())
            .map(|idx| (idx, u64::from(idx) + 1))
            .collect();
        let mut serial = BlockEncoder {
            workers: 1,
            slots: Vec::new(),
        };
        let mut parallel = BlockEncoder {
            workers: 4,
            slots: Vec::new(),
        };

        let expected = serial.encode(frame, &changes, &opts);
        assert_eq!(parallel.encode(frame, &changes, &opts), expected);

        // Prime the slots first to ensure failures cannot return the previous frame's payload.
        changes[19].0 = grid.count();
        let output = parallel.encode(frame, &changes, &opts);
        assert_eq!(output.len(), expected.len() - 1);
        assert_eq!(&output[..19], &expected[..19]);
        assert_eq!(&output[19..], &expected[20..]);
    }
}
