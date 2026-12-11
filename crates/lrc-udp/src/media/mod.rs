//! v2 媒体传输层（spec/REALTIME-MEDIA.md §5.3、§6.5、§8）。
//!
//! 本模块只放**传输层的纯逻辑**，不碰 socket/线程：
//! - demux：UDP/TCP 首字节分流、relay 5B 信封、TCP v2 framing；
//! - pacing：令牌桶（5ms 窗口，关键帧 2× 突发）；
//! - cc：延迟梯度拥塞控制状态机（§8.2，帧率优先，step 0..4 固定阶梯）；
//! - feedback：host 侧 feedback 去重/取最新。
//!
//! 分片与 FEC 生成/恢复的纯函数在 lrc-proto::media；host/client 的管线逻辑各自在
//! lrc-host/src/media、lrc-client/src/media。这样 lrc-udp 不依赖 host/client，也不反向。

pub mod cc;
pub mod demux;
pub mod feedback;
pub mod pacing;

pub use cc::{step_config, Cc, CcConfig, CcDecision, CcState, StepConfig, STEP_COUNT};
pub use demux::{
    frame_tcp_v1, frame_tcp_v2, parse_tcp_v2, Demux, DemuxStats, MediaDemux, SendPath,
};
pub use feedback::FeedbackInbox;
pub use pacing::Pacer;

/// v2 媒体数据报总长上限（含外层 kind），低于 IP MTU 1500。
pub const MEDIA_DATAGRAM_MAX: usize = lrc_proto::media::MEDIA_DATAGRAM_MAX;
/// 媒体分片载荷上限。
pub const MEDIA_PAYLOAD_MAX: usize = lrc_proto::media::MEDIA_PAYLOAD_MAX;
