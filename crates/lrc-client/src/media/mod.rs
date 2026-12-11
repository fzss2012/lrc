#![allow(dead_code)] // 尚未接入热路径的查询/诊断 API 保留给后续 v2 呈现与统计。

//! v2 实时媒体客户端纯逻辑（spec/REALTIME-MEDIA.md §7）。
//!
//! 四个子模块只处理已解码的线格式字节与调用方注入的单调时间戳，不碰网络、解码器、
//! D3D11/GPU，因此可以在普通单测里用假时间驱动：
//!
//! - [`recv`]：MediaPacket/FEC 分片重组、latest-wins、deadline、补丁基底校验；
//! - [`present`]：容量 1 的最新帧队列、present/jank 统计、合成顺序；
//! - [`clock`]：ClockSync 四时间戳探针、offset/RTT、每帧 e2e；
//! - [`feedback`]：50ms MediaFeedback 聚合（1s 窗口丢片率/码率/延迟梯度）。

pub mod clock;
pub mod feedback;
pub mod present;
pub mod recv;

#[cfg(test)]
mod loopback;
