//! 顶层消息：编解码与类型标签。

use crate::grid::Grid;
use crate::input::InputEvent;
use crate::media::{ClockSync, ContentHint, KeyframeRequest, MediaCaps, MediaControl};
use crate::wire::{ProtoError, ProtoResult, Reader, Writer};

pub const MSG_CLIENT_HELLO: u8 = 0x01;
pub const MSG_SERVER_HELLO: u8 = 0x02;
pub const MSG_AUTH_REQUEST: u8 = 0x03;
pub const MSG_AUTH_RESULT: u8 = 0x04;
pub const MSG_SESSION_HELLO: u8 = 0x05;
pub const MSG_HOST_PROOF: u8 = 0x06;
pub const MSG_SESSION_ENDED: u8 = 0x07;
/// 客户端在鉴权成功后声明可选能力（窗口/视频/音频/多屏等）。
pub const MSG_CLIENT_CAPS: u8 = 0x08;
/// 被控端对 CLIENT_CAPS 的回应；只在收到客户端能力时发送。
pub const MSG_HOST_CAPS: u8 = 0x09;
/// v2 媒体能力（spec/REALTIME-MEDIA.md §5.2）；双向、必须交换。
pub const MSG_MEDIA_CAPS: u8 = 0x0A;
pub const MSG_VIDEO_FRAME: u8 = 0x10;
pub const MSG_CURSOR_SHAPE: u8 = 0x11;
pub const MSG_CURSOR_POS: u8 = 0x12;
pub const MSG_VIDEO_ACK: u8 = 0x13;
/// M2 视频通道：一个完整访问单元（一帧可解码码流）
pub const MSG_VIDEO_AU: u8 = 0x14;
/// M3 音频通道：一帧 Opus/PCM
pub const MSG_AUDIO_FRAME: u8 = 0x15;
pub const MSG_INPUT_EVENT: u8 = 0x20;
pub const MSG_TEXT_COMMIT: u8 = 0x21;
pub const MSG_TEXT_RESULT: u8 = 0x22;
pub const MSG_WINDOW_KEY: u8 = 0x23;
pub const MSG_REQUEST_FULL: u8 = 0x30;
/// 主控端 → 被控端：切换到第 N 个显示输出
pub const MSG_SELECT_DISPLAY: u8 = 0x31;
/// 被控端 → 主控端：可用显示输出列表
pub const MSG_DISPLAY_LIST: u8 = 0x32;
/// 被控端 → 主控端：可投送的窗口列表（窗口模式 v1）
pub const MSG_WINDOW_LIST: u8 = 0x33;
/// 主控端 → 被控端：选择窗口 / 回桌面 / 刷新列表
pub const MSG_SELECT_WINDOW: u8 = 0x34;
/// 被控端 → 主控端：帧空间（窗口外接矩形）变更
pub const MSG_CAPTURE_RECT: u8 = 0x35;
/// 主控端 → 被控端：目标帧率提示（可选）
pub const MSG_FRAME_RATE: u8 = 0x36;
/// 剪贴板文本（双向；能力位 CLIPBOARD 门控，见 CAPABILITIES.md）。
pub const MSG_CLIPBOARD: u8 = 0x37;
/// v2 会话时钟同步（NTP 式四时间戳）。
pub const MSG_CLOCK_SYNC: u8 = 0x38;
/// v2 客户端内容提示（显示刷新率/期望帧率/文本优先）。
pub const MSG_CONTENT_HINT: u8 = 0x39;
/// v2 客户端可选媒体控制（码率/帧率/分辨率/编码器）。
pub const MSG_MEDIA_CONTROL: u8 = 0x3A;
/// v2 客户端请求关键帧。
pub const MSG_KEYFRAME_REQUEST: u8 = 0x19;
pub const MSG_PING: u8 = 0x40;
pub const MSG_PONG: u8 = 0x41;

/// 单个块的编码数据上限（256×256 BGRA 也才 256 KiB）。
pub const MAX_BLOCK_BLOB: usize = 1024 * 1024;
/// 光标位图上限 256×256 RGBA。
pub const MAX_CURSOR_BYTES: usize = 256 * 256 * 4;
/// 单个视频访问单元上限（4K 关键帧留余量）。
pub const MAX_VIDEO_AU: usize = 8 * 1024 * 1024;
/// 单个音频帧上限（Opus 20ms 通常 <200B；PCM 兜底 48k*2ch*2B*20ms≈3.8KB）。
pub const MAX_AUDIO_FRAME: usize = 64 * 1024;
/// 显示输出数量上限
pub const MAX_DISPLAYS: usize = 16;
/// 单帧最多块数。
pub const MAX_BLOCKS_PER_FRAME: usize = 65_535;
/// 窗口列表最多条数（窗口模式规范 v1）。
pub const MAX_WINDOWS: usize = 64;
/// 单个窗口标题的 UTF-8 字节上限。
pub const MAX_WINDOW_TITLE: usize = 120;
/// 合法视口尺寸上界；0 或超过此值由客户端忽略。
pub const MAX_VIEWPORT: u32 = 16_384;
/// 窗口 id 保留值：整桌面。
pub const WINDOW_DESKTOP: u32 = 0;
/// 窗口 id 保留值：刷新列表。
pub const WINDOW_REFRESH: u32 = u32::MAX;
/// 一次剪贴板同步的 UTF-8 文本上限（超出的内容不发送，避免撑爆帧长）。
pub const MAX_CLIPBOARD: usize = 256 * 1024;
pub const MAX_TEXT_COMMIT: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClientHello {
    pub version: u16,
    pub client_id: [u8; 16],
    pub nonce_c: [u8; 16],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SessionRoute {
    DirectUdp = 0,
    RelayUdp = 1,
    Tcp = 2,
    Tunnel = 3,
}

impl SessionRoute {
    pub fn label(self) -> &'static str {
        match self {
            Self::DirectUdp => "direct_udp",
            Self::RelayUdp => "relay_udp",
            Self::Tcp => "tcp",
            Self::Tunnel => "ssh_tunnel",
        }
    }
    pub fn from_label(label: &str) -> Option<Self> {
        [Self::DirectUdp, Self::RelayUdp, Self::Tcp, Self::Tunnel]
            .into_iter()
            .find(|r| r.label() == label)
    }
    /// A forwarded SSH connection reaches the host's TCP listener.
    pub fn matches_link(self, path: &str) -> bool {
        self.label() == path || (self == Self::Tunnel && path == "tcp")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerHello {
    pub version: u16,
    pub width: u32,
    pub height: u32,
    pub rotation: u16,
    pub nonce_s: [u8; 16],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthRequest {
    /// HMAC-SHA256(key = password, msg = nonce_c || nonce_s)
    pub mac: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuthResult {
    pub ok: bool,
    pub reason: u8,
}

/// 帧内单个变化块。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockEntry<'a> {
    /// `idx = y * blocks_x + x`
    pub idx: u32,
    /// 见 `crate::codec_tag`
    pub codec: u8,
    pub data: &'a [u8],
}

/// 一帧增量。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame<'a> {
    pub seq: u32,
    /// 见 `crate::frame_flags`
    pub flags: u8,
    /// 客户端最近一次 ack 的 seq（用于服务端丢弃过期块）
    pub base_seq: u32,
    pub block_size: u16,
    pub blocks_x: u16,
    pub blocks_y: u16,
    pub entries: Vec<BlockEntry<'a>>,
}

impl<'a> VideoFrame<'a> {
    pub fn grid(&self) -> Option<Grid> {
        if self.blocks_x == 0 || self.blocks_y == 0 || self.block_size == 0 {
            return None;
        }
        Some(Grid {
            block_size: self.block_size,
            blocks_x: self.blocks_x,
            blocks_y: self.blocks_y,
        })
    }

    pub fn is_full(&self) -> bool {
        self.flags & crate::frame_flags::FULL != 0
    }
}

/// M2 视频通道的一帧码流（H.264/HEVC 访问单元）。
///
/// 与 `VideoFrame`（块增量）互斥：同一时刻一路连接只有一种在跑。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoAu<'a> {
    /// host 采集完成时刻（毫秒，跨端只用差值）
    pub ts_ms: u32,
    /// 与 VideoFrame 同一 seq 语义，客户端 ack 用
    pub seq: u32,
    /// `crate::codec_tag::H264` 或 `HEVC`
    pub codec: u8,
    /// bit0 = keyframe（IDR）
    pub flags: u8,
    pub data: &'a [u8],
}

impl<'a> VideoAu<'a> {
    pub fn is_key(&self) -> bool {
        self.flags & 1 != 0
    }
}

/// M3 音频通道：一帧编码后的音频（默认 Opus 20ms）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFrame<'a> {
    /// 采集时刻（同机用 GetTickCount64，跨机只作参考）
    pub ts_ms: u32,
    pub seq: u32,
    /// bit0 = Opus；bit1 = 裸 PCM s16le（调试用）
    pub flags: u8,
    pub sample_rate: u16,
    pub channels: u8,
    pub data: &'a [u8],
}

impl<'a> AudioFrame<'a> {
    pub fn is_opus(&self) -> bool {
        self.flags & 1 != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorPos {
    pub x: i16,
    pub y: i16,
    pub visible: bool,
}

impl CursorPos {
    pub fn hidden() -> Self {
        Self {
            x: 0,
            y: 0,
            visible: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CursorShape<'a> {
    pub width: u16,
    pub height: u16,
    pub hotspot_x: i16,
    pub hotspot_y: i16,
    /// 长度 = 4 * width * height（BGRA），空表示"无光标位图"。
    pub rgba: &'a [u8],
}

/// 一路显示输出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayInfo {
    pub index: u8,
    pub width: u32,
    pub height: u32,
    /// 该输出在虚拟桌面中的原点（客户端不需要，被控端用它做输入换算）
    pub origin_x: i32,
    pub origin_y: i32,
    pub primary: bool,
}

/// 主控端请求切换显示输出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectDisplay {
    pub index: u8,
}

/// 客户端/被控端可选能力（CLIENT_CAPS / HOST_CAPS）。
///
/// 新字段只在协议版本内追加；老端不认识 0x08/0x09 会按未知消息丢弃。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Caps {
    /// 见 `crate::feature_bits`。
    pub features: u32,
    /// 本端能接受的最高帧率提示。
    pub max_fps: u16,
    /// 本端能处理的最大块边长（像素）。
    pub max_block_size: u16,
    /// bit0 LOSSLESS / bit1 JPEG / bit2 RAW / bit3 H264 / bit4 HEVC。
    pub codec_mask: u8,
    /// bit0 Opus。
    pub audio_mask: u8,
}

impl Caps {
    pub fn supports(self, feature: u32) -> bool {
        self.features & feature != 0
    }
}

/// 一个可投送窗口（窗口模式 v1）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    /// 窗口句柄派生值；会话内稳定。0 保留为整桌面。
    pub id: u32,
    /// 屏幕坐标左上角（物理像素，可为负）。
    pub x: i32,
    pub y: i32,
    /// 外接矩形宽高（物理像素）。
    pub width: u32,
    pub height: u32,
    /// 见 `crate::window_flags`。
    pub flags: u8,
    /// UTF-8 标题；编码时按字符边界截断到 `MAX_WINDOW_TITLE` 字节。
    pub title: String,
}

/// 主控端请求选择窗口。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectWindow {
    /// 0 = 整桌面；u32::MAX = 刷新列表。
    pub id: u32,
}

/// 被控端通知帧空间变更；这是唯一会改变视口的消息。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureRect {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    /// 见 `crate::capture_reason`。
    pub reason: u8,
}

/// 目标帧率提示（可选消息，对端可忽略）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameRate {
    pub fps: u16,
}

/// Clipboard（0x37）的 kind 取值。
pub mod clipboard_kind {
    /// 携带文本：接收方把它写进自己的剪贴板。
    pub const SET: u8 = 0;
    /// 请求对端当前剪贴板（无文本负载）。
    pub const REQUEST: u8 = 1;
}

/// 剪贴板文本。`kind = SET` 时 `text` 有效；`REQUEST` 时为空串。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clipboard<'a> {
    pub kind: u8,
    pub text: &'a str,
}

/// 一次显式文本输入。窗口 ID 是会话内的协议 ID，不能当成原生句柄。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextCommit<'a> {
    pub request_id: u32,
    pub window_id: u32,
    pub submit: bool,
    pub text: &'a str,
}

impl TextCommit<'_> {
    /// 主机收到语义无效的请求也可以用 request_id 回复 INVALID，不应截断后执行。
    pub fn is_valid(&self) -> bool {
        self.request_id != 0
            && self.window_id != WINDOW_REFRESH
            && !self.text.is_empty()
            && self.text.len() <= MAX_TEXT_COMMIT
            && !self.text.bytes().any(|b| b.is_ascii_control() && !matches!(b, b'\n' | b'\t'))
            && (!self.submit
                || (self.window_id != WINDOW_DESKTOP && !self.text.contains(['\n', '\t'])))
    }
}

/// 单窗口的完整按键动作。按下和释放始终由主机成对执行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowKey {
    pub request_id: u32,
    pub window_id: u32,
    pub scancode: u16,
    pub extended: bool,
    pub ctrl: bool,
}

impl WindowKey {
    pub fn is_valid(&self) -> bool {
        self.request_id != 0
            && !matches!(self.window_id, WINDOW_DESKTOP | WINDOW_REFRESH)
            && (1..=0x7f).contains(&self.scancode)
    }
}

pub mod text_status {
    /// 主机已交给系统输入接口，不能保证应用已处理。
    pub const OK: u8 = 0;
    pub const FOCUS_CHANGED: u8 = 1;
    pub const UNAVAILABLE: u8 = 2;
    pub const INVALID: u8 = 3;
    /// 可能已经部分输入。主控端不得自动重试。
    pub const UNCERTAIN: u8 = 4;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextResult {
    pub request_id: u32,
    pub status: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameAck {
    pub seq: u32,
    pub recv_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ping {
    pub ts_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pong {
    pub ts_ms: u64,
}

/// 所有可能的上层消息。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message<'a> {
    ClientHello(ClientHello),
    /// In account mode client_id carries the directory's 128-bit session identifier.
    SessionHello(ClientHello, SessionRoute),
    HostProof([u8; 32]),
    SessionEnded,
    ServerHello(ServerHello),
    AuthRequest(AuthRequest),
    AuthResult(AuthResult),
    ClientCaps(Caps),
    HostCaps(Caps),
    MediaCaps(MediaCaps),
    KeyframeRequest(KeyframeRequest),
    ClockSync(ClockSync),
    ContentHint(ContentHint),
    MediaControl(MediaControl),
    VideoFrame(VideoFrame<'a>),
    VideoAu(VideoAu<'a>),
    AudioFrame(AudioFrame<'a>),
    CursorShape(CursorShape<'a>),
    CursorPos(CursorPos),
    VideoAck(FrameAck),
    Input(InputEvent),
    TextCommit(TextCommit<'a>),
    TextResult(TextResult),
    WindowKey(WindowKey),
    RequestFull,
    DisplayList(Vec<DisplayInfo>),
    SelectDisplay(SelectDisplay),
    WindowList(Vec<WindowInfo>),
    SelectWindow(SelectWindow),
    CaptureRect(CaptureRect),
    FrameRate(FrameRate),
    Clipboard(Clipboard<'a>),
    Ping(Ping),
    Pong(Pong),
}

impl<'a> Message<'a> {
    pub fn msg_type(&self) -> u8 {
        match self {
            Message::ClientHello(_) => MSG_CLIENT_HELLO,
            Message::SessionHello(..) => MSG_SESSION_HELLO,
            Message::HostProof(_) => MSG_HOST_PROOF,
            Message::SessionEnded => MSG_SESSION_ENDED,
            Message::ServerHello(_) => MSG_SERVER_HELLO,
            Message::AuthRequest(_) => MSG_AUTH_REQUEST,
            Message::AuthResult(_) => MSG_AUTH_RESULT,
            Message::ClientCaps(_) => MSG_CLIENT_CAPS,
            Message::HostCaps(_) => MSG_HOST_CAPS,
            Message::MediaCaps(_) => MSG_MEDIA_CAPS,
            Message::KeyframeRequest(_) => MSG_KEYFRAME_REQUEST,
            Message::ClockSync(_) => MSG_CLOCK_SYNC,
            Message::ContentHint(_) => MSG_CONTENT_HINT,
            Message::MediaControl(_) => MSG_MEDIA_CONTROL,
            Message::VideoFrame(_) => MSG_VIDEO_FRAME,
            Message::VideoAu(_) => MSG_VIDEO_AU,
            Message::AudioFrame(_) => MSG_AUDIO_FRAME,
            Message::CursorShape(_) => MSG_CURSOR_SHAPE,
            Message::CursorPos(_) => MSG_CURSOR_POS,
            Message::VideoAck(_) => MSG_VIDEO_ACK,
            Message::Input(_) => MSG_INPUT_EVENT,
            Message::TextCommit(_) => MSG_TEXT_COMMIT,
            Message::TextResult(_) => MSG_TEXT_RESULT,
            Message::WindowKey(_) => MSG_WINDOW_KEY,
            Message::RequestFull => MSG_REQUEST_FULL,
            Message::DisplayList(_) => MSG_DISPLAY_LIST,
            Message::SelectDisplay(_) => MSG_SELECT_DISPLAY,
            Message::WindowList(_) => MSG_WINDOW_LIST,
            Message::SelectWindow(_) => MSG_SELECT_WINDOW,
            Message::CaptureRect(_) => MSG_CAPTURE_RECT,
            Message::FrameRate(_) => MSG_FRAME_RATE,
            Message::Clipboard(_) => MSG_CLIPBOARD,
            Message::Ping(_) => MSG_PING,
            Message::Pong(_) => MSG_PONG,
        }
    }

    /// 编码成 payload（首字节为 type）。
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(256);
        w.u8(self.msg_type());
        match self {
            Message::ClientHello(hello) | Message::SessionHello(hello, _) => {
                w.u16(hello.version);
                w.fixed(&hello.client_id);
                w.fixed(&hello.nonce_c);
                if let Message::SessionHello(_, route) = self {
                    w.u8(*route as u8);
                }
            }
            Message::ServerHello(hello) => {
                w.u16(hello.version);
                w.u32(hello.width);
                w.u32(hello.height);
                w.u16(hello.rotation);
                w.fixed(&hello.nonce_s);
            }
            Message::HostProof(proof) => w.fixed(proof),
            Message::SessionEnded => {}
            Message::AuthRequest(auth) => {
                w.fixed(&auth.mac);
            }
            Message::AuthResult(res) => {
                w.bool(res.ok);
                w.u8(res.reason);
            }
            Message::ClientCaps(caps) | Message::HostCaps(caps) => {
                w.u32(caps.features);
                w.u16(caps.max_fps);
                w.u16(caps.max_block_size);
                w.u8(caps.codec_mask);
                w.u8(caps.audio_mask);
            }
            Message::MediaCaps(caps) => caps.encode_into(&mut w),
            Message::KeyframeRequest(req) => req.encode_into(&mut w),
            Message::ClockSync(clock) => clock.encode_into(&mut w),
            Message::ContentHint(hint) => hint.encode_into(&mut w),
            Message::MediaControl(control) => control.encode_into(&mut w),
            Message::VideoFrame(frame) => {
                let count = frame.entries.len().min(MAX_BLOCKS_PER_FRAME);
                w.u32(frame.seq);
                w.u8(frame.flags);
                w.u32(frame.base_seq);
                w.u16(frame.block_size);
                w.u16(frame.blocks_x);
                w.u16(frame.blocks_y);
                w.u16(count as u16);
                for entry in frame.entries.iter().take(count) {
                    w.u32(entry.idx);
                    w.u8(entry.codec);
                    w.blob(entry.data);
                }
            }
            Message::VideoAu(au) => {
                w.u32(au.ts_ms);
                w.u32(au.seq);
                w.u8(au.codec);
                w.u8(au.flags);
                w.blob(au.data);
            }
            Message::AudioFrame(af) => {
                w.u32(af.ts_ms);
                w.u32(af.seq);
                w.u8(af.flags);
                w.u16(af.sample_rate);
                w.u8(af.channels);
                w.blob(af.data);
            }
            Message::CursorShape(shape) => {
                w.u16(shape.width);
                w.u16(shape.height);
                w.i16(shape.hotspot_x);
                w.i16(shape.hotspot_y);
                w.blob(shape.rgba);
            }
            Message::CursorPos(pos) => {
                w.i16(pos.x);
                w.i16(pos.y);
                w.bool(pos.visible);
            }
            Message::VideoAck(ack) => {
                w.u32(ack.seq);
                w.u64(ack.recv_bytes);
            }
            Message::Input(ev) => ev.encode(&mut w),
            Message::DisplayList(list) => {
                w.u8(list.len().min(MAX_DISPLAYS) as u8);
                for d in list.iter().take(MAX_DISPLAYS) {
                    w.u8(d.index);
                    w.u32(d.width);
                    w.u32(d.height);
                    w.i32(d.origin_x);
                    w.i32(d.origin_y);
                    w.bool(d.primary);
                }
            }
            Message::SelectDisplay(sel) => {
                w.u8(sel.index);
            }
            Message::WindowList(list) => {
                let count = list.len().min(MAX_WINDOWS);
                w.u8(count as u8);
                for info in list.iter().take(count) {
                    w.u32(info.id);
                    w.i32(info.x);
                    w.i32(info.y);
                    w.u32(info.width);
                    w.u32(info.height);
                    w.u8(info.flags);
                    let title = truncate_utf8(&info.title, MAX_WINDOW_TITLE);
                    w.u16(title.len() as u16);
                    w.bytes(title.as_bytes());
                }
            }
            Message::SelectWindow(sel) => {
                w.u32(sel.id);
            }
            Message::CaptureRect(rect) => {
                w.i32(rect.origin_x);
                w.i32(rect.origin_y);
                w.u32(rect.width);
                w.u32(rect.height);
                w.u8(rect.reason);
            }
            Message::FrameRate(fps) => {
                w.u16(fps.fps);
            }
            Message::Clipboard(c) => {
                w.u8(c.kind);
                let text = truncate_utf8(c.text, MAX_CLIPBOARD);
                w.u32(text.len() as u32);
                w.bytes(text.as_bytes());
            }
            Message::TextCommit(req) => {
                w.u32(req.request_id);
                w.u32(req.window_id);
                w.bool(req.submit);
                w.blob(req.text.as_bytes());
            }
            Message::TextResult(result) => {
                w.u32(result.request_id);
                w.u8(result.status);
            }
            Message::WindowKey(key) => {
                w.u32(key.request_id);
                w.u32(key.window_id);
                w.u16(key.scancode);
                w.u8(u8::from(key.extended) | (u8::from(key.ctrl) << 1));
            }
            Message::RequestFull => {}
            Message::Ping(p) => w.u64(p.ts_ms),
            Message::Pong(p) => w.u64(p.ts_ms),
        }
        w.into_vec()
    }

    /// 解码 payload（首字节为 type）。
    pub fn decode(payload: &'a [u8]) -> ProtoResult<Message<'a>> {
        let mut r = Reader::new(payload);
        let ty = r.u8()?;
        let msg = match ty {
            MSG_CLIENT_HELLO => Message::ClientHello(ClientHello {
                version: r.u16()?,
                client_id: r.fixed()?,
                nonce_c: r.fixed()?,
            }),
            MSG_SERVER_HELLO => Message::ServerHello(ServerHello {
                version: r.u16()?,
                width: r.u32()?,
                height: r.u32()?,
                rotation: r.u16()?,
                nonce_s: r.fixed()?,
            }),
            MSG_AUTH_REQUEST => Message::AuthRequest(AuthRequest { mac: r.fixed()? }),
            MSG_SESSION_HELLO => Message::SessionHello(
                ClientHello {
                    version: r.u16()?,
                    client_id: r.fixed()?,
                    nonce_c: r.fixed()?,
                },
                match r.u8()? {
                    0 => SessionRoute::DirectUdp,
                    1 => SessionRoute::RelayUdp,
                    2 => SessionRoute::Tcp,
                    3 => SessionRoute::Tunnel,
                    _ => return Err(ProtoError::BadValue),
                },
            ),
            MSG_HOST_PROOF => Message::HostProof(r.fixed()?),
            MSG_SESSION_ENDED => Message::SessionEnded,
            MSG_AUTH_RESULT => Message::AuthResult(AuthResult {
                ok: r.bool()?,
                reason: r.u8()?,
            }),
            MSG_CLIENT_CAPS => Message::ClientCaps(read_caps(&mut r)?),
            MSG_HOST_CAPS => Message::HostCaps(read_caps(&mut r)?),
            MSG_MEDIA_CAPS => Message::MediaCaps(MediaCaps::decode_from(&mut r)?),
            MSG_KEYFRAME_REQUEST => Message::KeyframeRequest(KeyframeRequest::decode_from(&mut r)?),
            MSG_CLOCK_SYNC => Message::ClockSync(ClockSync::decode_from(&mut r)?),
            MSG_CONTENT_HINT => Message::ContentHint(ContentHint::decode_from(&mut r)?),
            MSG_MEDIA_CONTROL => Message::MediaControl(MediaControl::decode_from(&mut r)?),
            MSG_VIDEO_FRAME => {
                let seq = r.u32()?;
                let flags = r.u8()?;
                let base_seq = r.u32()?;
                let block_size = r.u16()?;
                let blocks_x = r.u16()?;
                let blocks_y = r.u16()?;
                let count = usize::from(r.u16()?);
                if count > MAX_BLOCKS_PER_FRAME {
                    return Err(ProtoError::BadValue);
                }
                let mut entries = Vec::with_capacity(count);
                for _ in 0..count {
                    let idx = r.u32()?;
                    let codec = r.u8()?;
                    let data = r.blob(MAX_BLOCK_BLOB)?;
                    entries.push(BlockEntry { idx, codec, data });
                }
                Message::VideoFrame(VideoFrame {
                    seq,
                    flags,
                    base_seq,
                    block_size,
                    blocks_x,
                    blocks_y,
                    entries,
                })
            }
            MSG_VIDEO_AU => Message::VideoAu(VideoAu {
                ts_ms: r.u32()?,
                seq: r.u32()?,
                codec: r.u8()?,
                flags: r.u8()?,
                data: r.blob(MAX_VIDEO_AU)?,
            }),
            MSG_AUDIO_FRAME => Message::AudioFrame(AudioFrame {
                ts_ms: r.u32()?,
                seq: r.u32()?,
                flags: r.u8()?,
                sample_rate: r.u16()?,
                channels: r.u8()?,
                data: r.blob(MAX_AUDIO_FRAME)?,
            }),
            MSG_CURSOR_SHAPE => {
                let width = r.u16()?;
                let height = r.u16()?;
                let hotspot_x = r.i16()?;
                let hotspot_y = r.i16()?;
                let rgba = r.blob(MAX_CURSOR_BYTES)?;
                let expect = 4usize
                    .checked_mul(usize::from(width))
                    .and_then(|v| v.checked_mul(usize::from(height)))
                    .ok_or(ProtoError::BadValue)?;
                if expect != rgba.len() {
                    return Err(ProtoError::BadValue);
                }
                Message::CursorShape(CursorShape {
                    width,
                    height,
                    hotspot_x,
                    hotspot_y,
                    rgba,
                })
            }
            MSG_CURSOR_POS => Message::CursorPos(CursorPos {
                x: r.i16()?,
                y: r.i16()?,
                visible: r.bool()?,
            }),
            MSG_VIDEO_ACK => Message::VideoAck(FrameAck {
                seq: r.u32()?,
                recv_bytes: r.u64()?,
            }),
            MSG_INPUT_EVENT => Message::Input(InputEvent::decode(&mut r)?),
            MSG_REQUEST_FULL => Message::RequestFull,
            MSG_DISPLAY_LIST => {
                let n = usize::from(r.u8()?);
                if n > MAX_DISPLAYS {
                    return Err(ProtoError::BadValue);
                }
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    list.push(DisplayInfo {
                        index: r.u8()?,
                        width: r.u32()?,
                        height: r.u32()?,
                        origin_x: r.i32()?,
                        origin_y: r.i32()?,
                        primary: r.bool()?,
                    });
                }
                Message::DisplayList(list)
            }
            MSG_SELECT_DISPLAY => Message::SelectDisplay(SelectDisplay { index: r.u8()? }),
            MSG_WINDOW_LIST => {
                let n = usize::from(r.u8()?);
                if n > MAX_WINDOWS {
                    return Err(ProtoError::BadValue);
                }
                let mut list = Vec::with_capacity(n);
                for _ in 0..n {
                    let id = r.u32()?;
                    let x = r.i32()?;
                    let y = r.i32()?;
                    let width = r.u32()?;
                    let height = r.u32()?;
                    let flags = r.u8()?;
                    let title_len = usize::from(r.u16()?);
                    if title_len > MAX_WINDOW_TITLE {
                        return Err(ProtoError::BadValue);
                    }
                    let title_bytes = r.take(title_len)?;
                    let title = std::str::from_utf8(title_bytes)
                        .map_err(|_| ProtoError::BadValue)?
                        .to_string();
                    list.push(WindowInfo {
                        id,
                        x,
                        y,
                        width,
                        height,
                        flags,
                        title,
                    });
                }
                Message::WindowList(list)
            }
            MSG_SELECT_WINDOW => Message::SelectWindow(SelectWindow { id: r.u32()? }),
            MSG_CAPTURE_RECT => Message::CaptureRect(CaptureRect {
                origin_x: r.i32()?,
                origin_y: r.i32()?,
                width: r.u32()?,
                height: r.u32()?,
                reason: r.u8()?,
            }),
            MSG_FRAME_RATE => Message::FrameRate(FrameRate { fps: r.u16()? }),
            MSG_CLIPBOARD => {
                let kind = r.u8()?;
                let len = r.u32()? as usize;
                if len > MAX_CLIPBOARD {
                    return Err(ProtoError::BadValue);
                }
                let text = std::str::from_utf8(r.take(len)?).map_err(|_| ProtoError::BadValue)?;
                Message::Clipboard(Clipboard { kind, text })
            }
            MSG_TEXT_COMMIT => {
                let request_id = r.u32()?;
                let window_id = r.u32()?;
                let submit = match r.u8()? {
                    0 => false,
                    1 => true,
                    _ => return Err(ProtoError::BadValue),
                };
                let len = r.u32()? as usize;
                if len > MAX_TEXT_COMMIT || len != r.remaining() {
                    return Err(ProtoError::BadValue);
                }
                let text = std::str::from_utf8(r.take(len)?).map_err(|_| ProtoError::BadValue)?;
                Message::TextCommit(TextCommit { request_id, window_id, submit, text })
            }
            MSG_WINDOW_KEY => {
                let request_id = r.u32()?;
                let window_id = r.u32()?;
                let scancode = r.u16()?;
                let flags = r.u8()?;
                if !r.is_empty() || flags & !3 != 0 {
                    return Err(ProtoError::BadValue);
                }
                Message::WindowKey(WindowKey {
                    request_id,
                    window_id,
                    scancode,
                    extended: flags & 1 != 0,
                    ctrl: flags & 2 != 0,
                })
            }
            MSG_TEXT_RESULT => {
                let request_id = r.u32()?;
                let status = r.u8()?;
                if !r.is_empty() || status > text_status::UNCERTAIN {
                    return Err(ProtoError::BadValue);
                }
                Message::TextResult(TextResult { request_id, status })
            }
            MSG_PING => Message::Ping(Ping { ts_ms: r.u64()? }),
            MSG_PONG => Message::Pong(Pong { ts_ms: r.u64()? }),
            other => return Err(ProtoError::UnknownMessage(other)),
        };
        Ok(msg)
    }
}

fn read_caps(r: &mut Reader<'_>) -> ProtoResult<Caps> {
    Ok(Caps {
        features: r.u32()?,
        max_fps: r.u16()?,
        max_block_size: r.u16()?,
        codec_mask: r.u8()?,
        audio_mask: r.u8()?,
    })
}

/// 按 UTF-8 字符边界截断标题，避免把中文/emoji 截成半个字符。
fn truncate_utf8(s: &str, max: usize) -> &str {
    let mut end = s.len().min(max);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec_tag;
    use crate::feature_bits;
    use crate::frame_flags;
    use crate::input::mouse_button;
    use crate::window_flags;

    #[test]
    fn roundtrip_hello_and_auth() {
        let hello = Message::ClientHello(ClientHello {
            version: 1,
            client_id: [7u8; 16],
            nonce_c: [9u8; 16],
        });
        let buf = hello.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), hello);

        let srv = Message::ServerHello(ServerHello {
            version: 1,
            width: 1920,
            height: 1080,
            rotation: 0,
            nonce_s: [3u8; 16],
        });
        let buf = srv.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), srv);

        let auth = Message::AuthRequest(AuthRequest { mac: [1u8; 32] });
        let buf = auth.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), auth);

        let res = Message::AuthResult(AuthResult {
            ok: false,
            reason: crate::auth_reason::BAD_PASSWORD,
        });
        let buf = res.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), res);
    }

    #[test]
    fn roundtrip_video_frame() {
        let data0 = [0xAAu8; 12];
        let data1 = [0xBBu8; 3];
        let frame = Message::VideoFrame(VideoFrame {
            seq: 42,
            flags: frame_flags::FULL | frame_flags::KEY,
            base_seq: 41,
            block_size: 64,
            blocks_x: 30,
            blocks_y: 17,
            entries: vec![
                BlockEntry {
                    idx: 0,
                    codec: codec_tag::LOSSLESS,
                    data: &data0,
                },
                BlockEntry {
                    idx: 509,
                    codec: codec_tag::JPEG,
                    data: &data1,
                },
            ],
        });
        let buf = frame.encode();
        let decoded = Message::decode(&buf).expect("decode");
        assert_eq!(decoded, frame);
        match decoded {
            Message::VideoFrame(f) => {
                assert!(f.is_full());
                let grid = f.grid().expect("grid");
                assert_eq!(grid.count(), 510);
                assert_eq!(f.entries.len(), 2);
                assert_eq!(f.entries[1].data, &data1);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn roundtrip_input_and_control() {
        let ev = Message::Input(InputEvent::MouseButton {
            button: mouse_button::LEFT,
            down: true,
            x: 1920,
            y: 1080,
        });
        let buf = ev.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), ev);

        let ack = Message::VideoAck(FrameAck {
            seq: 5,
            recv_bytes: 1 << 33,
        });
        let buf = ack.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), ack);

        let req = Message::RequestFull;
        let buf = req.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), req);

        let ping = Message::Ping(Ping { ts_ms: 1_234 });
        let buf = ping.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), ping);
    }

    #[test]
    fn roundtrip_video_au() {
        let data = [0x42u8; 64];
        let au = Message::VideoAu(VideoAu {
            ts_ms: 1_234_567,
            seq: 9,
            codec: crate::codec_tag::HEVC,
            flags: 1,
            data: &data,
        });
        let buf = au.encode();
        let decoded = Message::decode(&buf).expect("decode");
        assert_eq!(decoded, au);
        match decoded {
            Message::VideoAu(a) => {
                assert!(a.is_key());
                assert_eq!(a.codec, crate::codec_tag::HEVC);
                assert_eq!(a.data.len(), 64);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn roundtrip_display_messages() {
        let list = Message::DisplayList(vec![
            DisplayInfo {
                index: 0,
                width: 1920,
                height: 1080,
                origin_x: 0,
                origin_y: 0,
                primary: true,
            },
            DisplayInfo {
                index: 1,
                width: 2560,
                height: 1440,
                origin_x: 1920,
                origin_y: 0,
                primary: false,
            },
        ]);
        let buf = list.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), list);

        let sel = Message::SelectDisplay(SelectDisplay { index: 1 });
        let buf = sel.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), sel);
    }

    #[test]
    fn roundtrip_audio_frame() {
        let data = [0x11u8; 40];
        let af = Message::AudioFrame(AudioFrame {
            ts_ms: 999,
            seq: 3,
            flags: 1,
            sample_rate: 48_000,
            channels: 2,
            data: &data,
        });
        let buf = af.encode();
        let decoded = Message::decode(&buf).expect("decode");
        assert_eq!(decoded, af);
        match decoded {
            Message::AudioFrame(a) => {
                assert!(a.is_opus());
                assert_eq!(a.sample_rate, 48_000);
                assert_eq!(a.channels, 2);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cursor_shape_length_checked() {
        let rgba = [0u8; 4 * 2 * 2];
        let shape = Message::CursorShape(CursorShape {
            width: 2,
            height: 2,
            hotspot_x: 1,
            hotspot_y: 0,
            rgba: &rgba,
        });
        let buf = shape.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), shape);

        // 手工造一个长度不匹配的
        let mut w = Writer::new();
        w.u8(MSG_CURSOR_SHAPE);
        w.u16(4);
        w.u16(4);
        w.i16(0);
        w.i16(0);
        w.blob(&[0u8; 8]);
        let bad = w.into_vec();
        assert!(Message::decode(&bad).is_err());
    }

    #[test]
    fn roundtrip_caps() {
        let caps = Caps {
            features: feature_bits::WINDOW_MODE
                | feature_bits::VIDEO_H264
                | feature_bits::AUDIO_OPUS
                | feature_bits::VIEW_ONLY,
            max_fps: 120,
            max_block_size: 128,
            codec_mask: (1 << 0) | (1 << 1) | (1 << 3),
            audio_mask: 1,
        };
        for msg in [Message::ClientCaps(caps), Message::HostCaps(caps)] {
            let buf = msg.encode();
            assert_eq!(Message::decode(&buf).expect("decode"), msg);
            assert_eq!(buf[0], msg.msg_type());
        }
        assert!(caps.supports(feature_bits::WINDOW_MODE));
        assert!(!caps.supports(feature_bits::VIDEO_HEVC));
    }

    #[test]
    fn caps_wire_vector_matches_spec() {
        let caps = Caps {
            features: feature_bits::WINDOW_MODE
                | feature_bits::AUDIO_OPUS
                | feature_bits::VIDEO_H264
                | feature_bits::FRAME_RATE_HINT,
            max_fps: 120,
            max_block_size: 128,
            codec_mask: (1 << 0) | (1 << 1) | (1 << 3),
            audio_mask: 1,
        };
        let buf = Message::ClientCaps(caps).encode();
        let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "080d010000780080000b01");
    }

    #[test]
    fn roundtrip_window_messages() {
        let list = Message::WindowList(vec![
            WindowInfo {
                id: 11,
                x: -1920,
                y: 0,
                width: 800,
                height: 600,
                flags: window_flags::FOCUSED,
                title: "记事本 — 无标题".to_string(),
            },
            WindowInfo {
                id: u32::MAX,
                x: 100,
                y: 50,
                width: 640,
                height: 480,
                flags: window_flags::MINIMIZED | window_flags::CROSS_DISPLAY,
                title: "emoji 🚀 窗口".to_string(),
            },
        ]);
        let buf = list.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), list);

        let select = Message::SelectWindow(SelectWindow { id: WINDOW_REFRESH });
        let buf = select.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), select);

        let rect = Message::CaptureRect(CaptureRect {
            origin_x: -1920,
            origin_y: -200,
            width: 800,
            height: 600,
            reason: crate::capture_reason::SWITCH,
        });
        let buf = rect.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), rect);

        let fps = Message::FrameRate(FrameRate { fps: 60 });
        let buf = fps.encode();
        assert_eq!(Message::decode(&buf).expect("decode"), fps);
    }

    #[test]
    fn window_list_truncates_title_and_count() {
        let windows: Vec<WindowInfo> = (0..(MAX_WINDOWS + 1))
            .map(|i| WindowInfo {
                id: i as u32,
                x: 0,
                y: 0,
                width: 64,
                height: 64,
                flags: 0,
                title: if i == 0 {
                    "中".repeat(60)
                } else {
                    format!("w{i}")
                },
            })
            .collect();
        let msg = Message::WindowList(windows);
        let buf = msg.encode();
        let decoded = Message::decode(&buf).expect("decode");
        match decoded {
            Message::WindowList(list) => {
                assert_eq!(list.len(), MAX_WINDOWS);
                assert!(list[0].title.len() <= MAX_WINDOW_TITLE);
                assert!(list[0].title.chars().all(|c| c == '中'));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn window_list_rejects_bad_title_utf8() {
        let mut w = Writer::new();
        w.u8(MSG_WINDOW_LIST);
        w.u8(1);
        w.u32(1);
        w.i32(0);
        w.i32(0);
        w.u32(64);
        w.u32(64);
        w.u8(0);
        w.u16(2);
        w.bytes(&[0xff, 0xfe]);
        let bad = w.into_vec();
        assert!(Message::decode(&bad).is_err());
    }

    #[test]
    fn unknown_type_rejected() {
        assert!(Message::decode(&[0x7f]).is_err());
        // 空 payload
        assert!(Message::decode(&[]).is_err());
    }

    #[test]
    fn roundtrip_clipboard_text() {
        let text = "复制中文 🚀 done";
        let msg = Message::Clipboard(Clipboard {
            kind: clipboard_kind::SET,
            text,
        });
        let buf = msg.encode();
        assert_eq!(buf[0], MSG_CLIPBOARD);
        match Message::decode(&buf).expect("decode") {
            Message::Clipboard(c) => {
                assert_eq!(c.kind, clipboard_kind::SET);
                assert_eq!(c.text, text);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn clipboard_rejects_bad_utf8_and_oversize() {
        let mut w = Writer::new();
        w.u8(MSG_CLIPBOARD);
        w.u8(clipboard_kind::SET);
        w.u32(2);
        w.bytes(&[0xff, 0xfe]);
        assert!(Message::decode(&w.into_vec()).is_err());

        let mut w = Writer::new();
        w.u8(MSG_CLIPBOARD);
        w.u8(clipboard_kind::SET);
        w.u32((MAX_CLIPBOARD + 1) as u32);
        assert!(Message::decode(&w.into_vec()).is_err());
    }
}
