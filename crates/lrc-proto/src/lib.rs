//! lrc 线格式：消息编码/解码、块网格几何、输入事件。
//!
//! 全部手写小端二进制，零第三方依赖，方便被控端与主控端共用同一份实现。
//! 设计见 `docs/DESIGN.md`。

pub mod caps;
pub mod grid;
pub mod input;
pub mod media;
pub mod message;
pub mod wire;

pub use caps::{legacy_peer_caps, NegotiatedCaps};
pub use grid::{Grid, Rect};
pub use input::InputEvent;
pub use media::{
    ClockSample, ClockSync, ContentHint, Datagram, FecPacket, KeyframeRequest, MediaCaps,
    MediaControl, MediaFeedback, MediaPacket, NegotiatedMedia, VideoCodec,
};
pub use message::SessionRoute;
pub use message::{
    text_status, TextCommit, TextResult, WindowKey, MAX_TEXT_COMMIT, MSG_TEXT_COMMIT, MSG_TEXT_RESULT,
    MSG_WINDOW_KEY,
};
pub use message::{
    clipboard_kind, AudioFrame, AuthRequest, AuthResult, BlockEntry, Caps, CaptureRect,
    ClientHello, Clipboard, CursorPos, CursorShape, DisplayInfo, FrameAck, FrameRate, Message,
    Ping, Pong, SelectDisplay, SelectWindow, ServerHello, VideoAu, VideoFrame, WindowInfo,
    MAX_CLIPBOARD, MAX_VIEWPORT, MAX_WINDOWS, MAX_WINDOW_TITLE, MSG_AUDIO_FRAME, MSG_AUTH_REQUEST,
    MSG_AUTH_RESULT, MSG_CAPTURE_RECT, MSG_CLIENT_CAPS, MSG_CLIENT_HELLO, MSG_CLIPBOARD,
    MSG_CURSOR_POS, MSG_CURSOR_SHAPE, MSG_DISPLAY_LIST, MSG_FRAME_RATE, MSG_HOST_CAPS,
    MSG_INPUT_EVENT, MSG_PING, MSG_PONG, MSG_REQUEST_FULL, MSG_SELECT_DISPLAY, MSG_SELECT_WINDOW,
    MSG_SERVER_HELLO, MSG_VIDEO_ACK, MSG_VIDEO_AU, MSG_VIDEO_FRAME, MSG_WINDOW_LIST,
    WINDOW_DESKTOP, WINDOW_REFRESH,
};
pub use wire::{ProtoError, Reader, Writer};

/// 本构建默认发起握手时使用的协议版本。
///
/// v2 媒体管线已接入 host/client 会话；客户端优先以 v2 发起，老 host 不认时
/// 由客户端降级到 v1 重试一次（spec/REALTIME-MEDIA.md §5.1）。
pub const PROTO_VERSION: u16 = PROTO_VERSION_V2;

/// v1 线格式版本（当前产品路径）。
pub const PROTO_VERSION_V1: u16 = 1;
/// v2 实时媒体管线版本（spec/REALTIME-MEDIA.md，破坏性变更）。
pub const PROTO_VERSION_V2: u16 = 2;
/// 本端可接受的最低/最高协议版本。
pub const SUPPORTED_MIN: u16 = 1;
pub const SUPPORTED_MAX: u16 = 2;

/// 服务端按 ClientHello.version 选择版本：ServerHello.version = min(client, SUPPORTED_MAX)。
///
/// 低于 SUPPORTED_MIN 返回 None（应回 AuthResult(reason=2) 并关闭）。
pub fn negotiate_version(client_version: u16) -> Option<u16> {
    if client_version < SUPPORTED_MIN {
        None
    } else {
        Some(client_version.min(SUPPORTED_MAX))
    }
}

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

/// CAPS.codec_mask 的位定义（与 `codec_tag` 的编号是两套东西：这里是能力位，不是编码标签）。
pub mod codec_bits {
    pub const LOSSLESS: u8 = 1 << 0;
    pub const JPEG: u8 = 1 << 1;
    pub const RAW: u8 = 1 << 2;
    pub const H264: u8 = 1 << 3;
    pub const HEVC: u8 = 1 << 4;
    /// 块模式三项全开（永远可用的兜底）。
    pub const BLOCKS: u8 = LOSSLESS | JPEG | RAW;
}

/// CAPS.audio_mask 的位定义。
pub mod audio_bits {
    pub const OPUS: u8 = 1 << 0;
}

/// CLIENT_CAPS / HOST_CAPS 的 feature bits。
pub mod feature_bits {
    /// 支持 0x33–0x36 与窗口模式对端契约 C1–C7。
    pub const WINDOW_MODE: u32 = 1 << 0;
    /// 支持 DisplayList / SelectDisplay。
    pub const MULTI_DISPLAY: u32 = 1 << 1;
    /// 支持 Opus 音频帧。
    pub const AUDIO_OPUS: u32 = 1 << 2;
    /// 支持 H.264 VideoAu。
    pub const VIDEO_H264: u32 = 1 << 3;
    /// 支持 HEVC VideoAu。
    pub const VIDEO_HEVC: u32 = 1 << 4;
    /// 支持键盘事件。
    pub const KEYBOARD: u32 = 1 << 5;
    /// 支持输入法 / Unicode 文本。
    pub const IME: u32 = 1 << 6;
    /// 支持剪贴板（预留）。
    pub const CLIPBOARD: u32 = 1 << 7;
    /// 支持 FRAME_RATE(0x36) 提示。
    pub const FRAME_RATE_HINT: u32 = 1 << 8;
    /// 被控端只投屏/协助，不接收远程控制（HOST_CAPS 用）。
    pub const VIEW_ONLY: u32 = 1 << 9;
    /// 整段文本输入及处理回执。与双向剪贴板同步互相独立。
    pub const TEXT_COMMIT: u32 = 1 << 10;
    /// v1 窗口按键需要主机检查前台焦点，使用与整段输入相同的回执和编号空间。
    pub const WINDOW_KEY: u32 = 1 << 11;
    /// 被控端响应 RequestFull 时支持重新采集静止桌面，而非只重发旧缓存。
    pub const FRESH_FULL: u32 = 1 << 12;
}

/// WINDOW_LIST 条目的 flags。
pub mod window_flags {
    pub const FOCUSED: u8 = 1 << 0;
    pub const MINIMIZED: u8 = 1 << 1;
    pub const TOPMOST: u8 = 1 << 2;
    /// 跨显示器窗口：客户端应禁用选择（单矩形无法裁剪）。
    pub const CROSS_DISPLAY: u8 = 1 << 3;
}

/// CAPTURE_RECT.reason。
pub mod capture_reason {
    pub const SWITCH: u8 = 0;
    pub const MOVE: u8 = 1;
    pub const RESIZE: u8 = 2;
    pub const DESKTOP: u8 = 3;
    pub const OTHER: u8 = 4;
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

#[cfg(test)]
mod version_tests {
    use super::*;

    #[test]
    fn supported_version_window_matches_spec() {
        assert_eq!(SUPPORTED_MIN, 1);
        assert_eq!(SUPPORTED_MAX, 2);
        assert_eq!(PROTO_VERSION_V1, 1);
        assert_eq!(PROTO_VERSION_V2, 2);
        assert_eq!(PROTO_VERSION, PROTO_VERSION_V2, "v2 会话已默认启用");
        assert_eq!(negotiate_version(1), Some(1));
        assert_eq!(negotiate_version(2), Some(2));
        assert_eq!(
            negotiate_version(3),
            Some(2),
            "ServerHello.version = min(client, host_max)"
        );
        assert_eq!(negotiate_version(0), None);
    }
}
