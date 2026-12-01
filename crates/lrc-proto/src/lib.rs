//! lrc 线格式：消息编码/解码、块网格几何、输入事件。
//!
//! 全部手写小端二进制，零第三方依赖，方便被控端与主控端共用同一份实现。
//! 设计见 `docs/DESIGN.md`。

pub mod grid;
pub mod input;
pub mod message;
pub mod wire;

pub use grid::{Grid, Rect};
pub use input::InputEvent;
pub use message::{
    AudioFrame, AuthRequest, AuthResult, BlockEntry, ClientHello, CursorPos, CursorShape,
    DisplayInfo, FrameAck, Message, Ping, Pong, SelectDisplay, ServerHello, VideoAu, VideoFrame,
    MSG_AUDIO_FRAME, MSG_AUTH_REQUEST, MSG_AUTH_RESULT, MSG_CLIENT_HELLO, MSG_CURSOR_POS,
    MSG_CURSOR_SHAPE, MSG_DISPLAY_LIST, MSG_INPUT_EVENT, MSG_PING, MSG_PONG, MSG_REQUEST_FULL,
    MSG_SELECT_DISPLAY, MSG_SERVER_HELLO, MSG_VIDEO_ACK, MSG_VIDEO_AU, MSG_VIDEO_FRAME,
};
pub use wire::{ProtoError, Reader, Writer};
pub use message::SessionRoute;

/// 协议版本。握手双方都必须一致。
pub const PROTO_VERSION: u16 = 1;

/// 单条消息 payload 的硬上限（防对端乱发导致内存爆炸）。
pub const MAX_PAYLOAD: usize = 32 * 1024 * 1024;

/// 块编码标签。
pub mod codec_tag {
    /// 无损：zstd + 左预测
    pub const LOSSLESS: u8 = 0;
    /// 有损：JPEG
    pub const JPEG: u8 = 1;
    /// 原样 BGRA
    pub const RAW: u8 = 2;
    /// 视频码流：H.264（整帧，独立 VideoAu 消息）
    pub const H264: u8 = 3;
    /// 视频码流：HEVC / H.265
    pub const HEVC: u8 = 4;
}

/// VideoFrame 的 flags 位。
pub mod frame_flags {
    /// 整帧（解码端可丢弃旧画面直接重建）
    pub const FULL: u8 = 1 << 0;
    /// 关键帧
    pub const KEY: u8 = 1 << 1;
}

/// AuthResult.reason
///
/// 这些值是**信息性**的：客户端用它决定「提示什么、要不要重连」。
/// 0–3 是握手期的原因，4 是「握手通过了，但服务端现在没法工作」
/// （采集器打不开、桌面格式不支持等）——这种既不是密码问题也不是限流，
/// 不能复用 3（客户端会显示「尝试过于频繁」并放弃重连，误导性极强）。
pub mod auth_reason {
    pub const OK: u8 = 0;
    pub const BAD_PASSWORD: u8 = 1;
    pub const VERSION_MISMATCH: u8 = 2;
    pub const RATE_LIMITED: u8 = 3;
    /// 服务端环境暂不可用（采集失败 / 桌面不支持），换台机器或调整后再试。
    pub const SERVER_UNAVAILABLE: u8 = 4;
}
