//! v2 实时媒体的纯逻辑层（spec/REALTIME-MEDIA.md §4.2、§6.2–§6.5、§8.3）。
//!
//! 这一层不碰网络 / GPU / 平台 API / 线程：时间全部由调用方注入（`now_ms`），
//! 采集数据以 BGRA 视图传入，便于在单测里复现状态机、补丁层与发送准备行为。
//!
//! 被 Windows host（`lrc-host`）与 Linux host（`lrc-linux`）共用：
//! - [`classify`]：内容分类（motion/text/video）
//! - [`patch`]：脏 tile 跟踪与补丁编码
//! - [`pipeline`]：§4.2 模式状态机
//! - [`sender`]：帧→MediaPacket/FEC 数据报
//!
//! 客户端侧的收流逻辑同样放在这里（[`client`]），Windows 与 Linux 控制端共用：
//! [`client::recv`] 分片重组、[`client::present`] 最新帧队列、
//! [`client::clock`] 四时间戳探针、[`client::feedback`] 聚合。
#![allow(dead_code)] // 纯逻辑层尚未接入 session，保留完整接口供后续集成。

pub mod classify;
pub mod client;
pub mod patch;
pub mod pipeline;
pub mod sender;

use lrc_proto::{Grid, Rect};

/// 分类/补丁层的 tile 边长（与现有块网格一致，§4.1）。
pub const TILE_SIZE: u16 = 64;

/// 按 64×64 tile 建屏网格；尺寸为 0 时返回 None。
pub fn grid_for(width: u32, height: u32) -> Option<Grid> {
    Grid::new(TILE_SIZE, width, height)
}

/// 采集帧的 BGRA 视图（不拥有像素，不做整帧拷贝）。
#[derive(Clone, Copy, Debug)]
pub struct FrameView<'a> {
    pub bgra: &'a [u8],
    pub stride: usize,
    pub width: u32,
    pub height: u32,
}

impl<'a> FrameView<'a> {
    pub const fn new(bgra: &'a [u8], stride: usize, width: u32, height: u32) -> Self {
        Self {
            bgra,
            stride,
            width,
            height,
        }
    }

    /// 步长/长度是否至少覆盖 width×height 的 BGRA 像素。
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let Some(row) = usize::try_from(self.width)
            .ok()
            .and_then(|w| w.checked_mul(4))
        else {
            return false;
        };
        if self.stride < row {
            return false;
        }
        let Some(span) = self
            .stride
            .checked_mul(self.height as usize - 1)
            .and_then(|v| v.checked_add(row))
        else {
            return false;
        };
        self.bgra.len() >= span
    }

    pub fn grid(&self) -> Option<Grid> {
        grid_for(self.width, self.height)
    }

    /// tile 在屏幕上的像素矩形（已按帧边界裁剪）。
    pub fn tile_rect(&self, grid: &Grid, idx: u32) -> Option<Rect> {
        grid.block_rect(idx, self.width, self.height)
    }

    /// 像素 (x,y) 在 bgra 里的字节偏移；越界返回 None。
    pub fn pixel_offset(&self, x: u32, y: u32) -> Option<usize> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let row = usize::try_from(self.width).ok()?.checked_mul(4)?;
        if self.stride < row {
            return None;
        }
        (y as usize)
            .checked_mul(self.stride)
            .and_then(|base| base.checked_add(x as usize * 4))
            .filter(|off| off + 4 <= self.bgra.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_view_validates_geometry() {
        let buf = vec![0u8; 8 * 4 * 3];
        assert!(FrameView::new(&buf, 8 * 4, 8, 3).is_valid());
        assert!(!FrameView::new(&buf, 4, 8, 3).is_valid());
        assert!(!FrameView::new(&buf, 8 * 4, 0, 3).is_valid());
        assert!(!FrameView::new(&buf[..10], 8 * 4, 8, 3).is_valid());
    }

    #[test]
    fn grid_is_64px_tiles() {
        let g = grid_for(1920, 1080).expect("grid");
        assert_eq!(g.block_size, 64);
        assert_eq!(g.blocks_x, 30);
        assert_eq!(g.blocks_y, 17);
        let view = FrameView::new(&[], 0, 100, 100);
        let g2 = view.grid().expect("grid2");
        assert_eq!(g2.blocks_x, 2);
        assert_eq!(view.tile_rect(&g2, 3), Some(Rect::new(64, 64, 36, 36)));
    }
}
