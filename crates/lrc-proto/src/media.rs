//! v2 实时媒体管线线格式（spec/REALTIME-MEDIA.md §5）。
//!
//! 本模块只做**线格式与纯函数**：能力协商、MediaPacket/FEC/Feedback/ClockSync 编解码、
//! FEC 块映射与 XOR 奇偶校验、补丁 blob、frame_id 回绕比较、UDP 首字节分流。
//! 传输/线程/编码器实现分别在 lrc-udp、lrc-host、lrc-client、lrc-video 里。
//!
//! 端序：消息层与媒体包全部**小端**（与 lrc-proto 其余消息一致）。

use crate::wire::{ProtoError, ProtoResult, Reader, Writer};

/// v2 媒体数据报首字节 kind（直连 UDP / TCP 外层）。
pub mod datagram {
    /// v1 可靠 UDP 包（完整内层，用于控制通道）。
    pub const CONTROL: u8 = 0x80;
    /// 视频 AU 分片。
    pub const MEDIA_VIDEO: u8 = 0x81;
    /// 补丁帧分片。
    pub const MEDIA_PATCH: u8 = 0x82;
    /// XOR FEC 包。
    pub const MEDIA_FEC: u8 = 0x83;
    /// MediaFeedback。
    pub const MEDIA_FEEDBACK: u8 = 0x84;

    pub const FIRST: u8 = 0x80;
    pub const LAST: u8 = 0x8f;

    /// 0x80..0x8F 是 v2 媒体命名空间；0x01..0x7F 是 v1 可靠 UDP 命名空间。
    pub const fn is_v2(kind: u8) -> bool {
        kind >= FIRST && kind <= LAST
    }

    pub const fn is_media(kind: u8) -> bool {
        matches!(kind, MEDIA_VIDEO | MEDIA_PATCH | MEDIA_FEC | MEDIA_FEEDBACK)
    }
}

/// relay 出站信封首字节（peer→relay）。
pub const RELAY_ENVELOPE_OUT: u8 = 0x10;
/// relay 入站信封首字节（relay→peer）。
pub const RELAY_ENVELOPE_IN: u8 = 0x90;
/// relay 信封长度：1B tag 类型 + 4B tag。
pub const RELAY_ENVELOPE_LEN: usize = 5;

/// 媒体分片载荷上限：< 1200B 数据报 - 44B MediaPacket 头。
pub const MEDIA_PAYLOAD_MAX: usize = 1155;
/// FEC parity 载荷上限：< 1200B 数据报 - 32B FEC 头。
pub const FEC_PAYLOAD_MAX: usize = 1167;
/// 媒体数据报总长上限（含外层 kind）。
pub const MEDIA_DATAGRAM_MAX: usize = 1200;
/// 单帧编码后上限 8MiB。
pub const MAX_MEDIA_FRAME: u32 = 8 * 1024 * 1024;
/// 单帧分片数上限。
pub const MAX_MEDIA_FRAGS: u16 = 8192;
/// XOR FEC 块数上限。
pub const MAX_FEC_BLOCKS: u16 = 256;
/// MediaFeedback 固定长度。
pub const FEEDBACK_LEN: usize = 50;
/// 默认 FEC 百分比。
pub const DEFAULT_FEC_PCT: u16 = 10;

/// frame_id 比较：把 u32 当模 2³² 的半区间环。a 比 b 新返回 Greater。
pub fn frame_id_cmp(a: u32, b: u32) -> core::cmp::Ordering {
    let diff = a.wrapping_sub(b);
    if diff == 0 {
        core::cmp::Ordering::Equal
    } else if diff < 0x8000_0000 {
        core::cmp::Ordering::Greater
    } else {
        core::cmp::Ordering::Less
    }
}

/// a 是否比 b 新（模 2³²）。
pub fn frame_id_newer(a: u32, b: u32) -> bool {
    frame_id_cmp(a, b) == core::cmp::Ordering::Greater
}

/// 从 ServerHello.nonce_s[0..4] 派生 v2 媒体上下文 ID；全 0 时用 1。
pub fn media_id_from_nonce(nonce_s: &[u8; 16]) -> u32 {
    let id = u32::from_le_bytes([nonce_s[0], nonce_s[1], nonce_s[2], nonce_s[3]]);
    if id == 0 {
        1
    } else {
        id
    }
}

// ---------------------------------------------------------------- MediaCaps

/// MediaCaps.features_ext 位（§5.2）。
pub mod media_feature {
    pub const MEDIA_DATAGRAM: u32 = 1 << 0;
    pub const LATEST_WINS: u32 = 1 << 1;
    pub const FRAME_FEEDBACK: u32 = 1 << 2;
    pub const CONGESTION_CONTROL: u32 = 1 << 3;
    pub const FEC_XOR: u32 = 1 << 4;
    pub const SESSION_CLOCK: u32 = 1 << 5;
    pub const PATCH_LAYER: u32 = 1 << 6;
    pub const CONTENT_HINT: u32 = 1 << 7;
    pub const HDR: u32 = 1 << 8;
    pub const HEVC_444: u32 = 1 << 9;
    pub const H264_444: u32 = 1 << 10;
    pub const AV1: u32 = 1 << 11;
    pub const AV1_444: u32 = 1 << 12;
    pub const HIGH_REFRESH: u32 = 1 << 13;
    pub const HW_DECODE: u32 = 1 << 14;
    pub const TEN_BIT: u32 = 1 << 15;
    /// v2.0 必须 0；v2.1 预留外层加密。
    pub const MEDIA_ENCRYPTION: u32 = 1 << 16;

    /// v2 媒体启动的必要位（§5.2 协商规则）。
    pub const REQUIRED: u32 = MEDIA_DATAGRAM | LATEST_WINS | FRAME_FEEDBACK | PATCH_LAYER;
}

/// MediaCaps.codec_mask_ext 位（§5.2）。
pub mod media_codec {
    pub const LOSSLESS: u16 = 1 << 0;
    pub const JPEG: u16 = 1 << 1;
    pub const RAW: u16 = 1 << 2;
    pub const H264: u16 = 1 << 3;
    pub const HEVC: u16 = 1 << 4;
    pub const AV1: u16 = 1 << 5;
    pub const HEVC_444: u16 = 1 << 6;
    pub const H264_444: u16 = 1 << 7;
    pub const AV1_444: u16 = 1 << 8;

    pub const BLOCKS: u16 = LOSSLESS | JPEG | RAW;
    pub const VIDEO: u16 = H264 | HEVC | AV1;
    pub const ALL_444: u16 = HEVC_444 | H264_444 | AV1_444;
}

/// MediaCaps.flags 位（§5.2）：表示本会话启用状态。
pub mod media_flags {
    pub const HDR: u8 = 1 << 0;
    pub const TEN_BIT: u8 = 1 << 1;
    pub const YUV444: u8 = 1 << 2;
    pub const FEC: u8 = 1 << 3;
    pub const CC: u8 = 1 << 4;
    pub const CLOCK_SYNC: u8 = 1 << 5;
    pub const PATCH: u8 = 1 << 6;
    pub const LOW_POWER: u8 = 1 << 7;
}

/// MediaCaps(0x0A) 固定 24 字节载荷。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaCaps {
    pub features_ext: u32,
    pub codec_mask_ext: u16,
    pub max_width: u16,
    pub max_height: u16,
    pub max_refresh_hz: u8,
    pub flags: u8,
    pub max_bitrate_kbps: u32,
    pub min_bitrate_kbps: u32,
    pub fec_max_pct: u16,
    pub max_fps: u16,
}

impl MediaCaps {
    pub const WIRE_LEN: usize = 24;

    pub fn encode_into(&self, w: &mut Writer) {
        w.u32(self.features_ext);
        w.u16(self.codec_mask_ext);
        w.u16(self.max_width);
        w.u16(self.max_height);
        w.u8(self.max_refresh_hz);
        w.u8(self.flags);
        w.u32(self.max_bitrate_kbps);
        w.u32(self.min_bitrate_kbps);
        w.u16(self.fec_max_pct);
        w.u16(self.max_fps);
    }

    pub fn decode_from(r: &mut Reader<'_>) -> ProtoResult<Self> {
        let caps = Self {
            features_ext: r.u32()?,
            codec_mask_ext: r.u16()?,
            max_width: r.u16()?,
            max_height: r.u16()?,
            max_refresh_hz: r.u8()?,
            flags: r.u8()?,
            max_bitrate_kbps: r.u32()?,
            min_bitrate_kbps: r.u32()?,
            fec_max_pct: r.u16()?,
            max_fps: r.u16()?,
        };
        caps.validate()?;
        Ok(caps)
    }

    /// 结构化边界检查：fec 0..=50、fps ≤240（0=按 60）、刷新率 0/60/120/144。
    pub fn validate(&self) -> ProtoResult<()> {
        if self.fec_max_pct > 50 {
            return Err(ProtoError::BadValue);
        }
        if self.max_fps > 240 {
            return Err(ProtoError::BadValue);
        }
        if !matches!(self.max_refresh_hz, 0 | 60 | 120 | 144) {
            return Err(ProtoError::BadValue);
        }
        Ok(())
    }

    pub fn wire_bytes(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(Self::WIRE_LEN);
        self.encode_into(&mut w);
        w.into_vec()
    }

    /// 解析不带消息类型的 24B 载荷（conformance / 消息层共用）。
    pub fn from_payload(payload: &[u8]) -> ProtoResult<Self> {
        if payload.len() != Self::WIRE_LEN {
            return Err(ProtoError::BadValue);
        }
        let mut r = Reader::new(payload);
        Self::decode_from(&mut r)
    }

    /// 归一后的刷新率（0 → 60）。
    pub fn refresh_hz(&self) -> u8 {
        if self.max_refresh_hz == 0 {
            60
        } else {
            self.max_refresh_hz
        }
    }

    /// 归一后的帧率上限（0 → 60）。
    pub fn fps_cap(&self) -> u16 {
        if self.max_fps == 0 {
            60
        } else {
            self.max_fps
        }
    }

    pub fn supports(&self, feature: u32) -> bool {
        self.features_ext & feature != 0
    }

    pub fn supports_codec(&self, codec: u16) -> bool {
        self.codec_mask_ext & codec != 0
    }

    /// 是否声明了 PATCH_LAYER 且至少一种块编码（否则视为缺 PATCH_LAYER）。
    pub fn patch_layer_ok(&self) -> bool {
        self.supports(media_feature::PATCH_LAYER) && self.supports_codec(media_codec::BLOCKS)
    }

    /// v2 host 默认能力：必填位 + FEC/CC/会话时钟/ContentHint + 块编码 + H.264。
    ///
    /// 宽度/高度超过 u16 时写 0（表示按 ServerHello/编码器原生尺寸）。
    pub fn v2_host_default(width: u32, height: u32) -> Self {
        Self {
            features_ext: media_feature::REQUIRED
                | media_feature::CONGESTION_CONTROL
                | media_feature::FEC_XOR
                | media_feature::SESSION_CLOCK
                | media_feature::CONTENT_HINT,
            codec_mask_ext: media_codec::BLOCKS | media_codec::H264,
            max_width: u16::try_from(width).unwrap_or(0),
            max_height: u16::try_from(height).unwrap_or(0),
            max_refresh_hz: 60,
            flags: media_flags::FEC
                | media_flags::CC
                | media_flags::CLOCK_SYNC
                | media_flags::PATCH,
            max_bitrate_kbps: 0,
            min_bitrate_kbps: 1_000,
            fec_max_pct: 30,
            max_fps: 60,
        }
    }

    /// v2 client 默认能力：与 host 同集，但不声明硬件解码（由 lrc-video 实际能力决定）。
    pub fn v2_client_default() -> Self {
        Self {
            max_width: 0,
            max_height: 0,
            ..Self::v2_host_default(0, 0)
        }
    }
}

/// 双方协商后的 v2 媒体能力。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NegotiatedMedia {
    pub features: u32,
    pub codec_mask: u16,
    pub max_width: u16,
    pub max_height: u16,
    pub max_refresh_hz: u8,
    pub flags: u8,
    pub max_bitrate_kbps: u32,
    pub min_bitrate_kbps: u32,
    pub fec_max_pct: u16,
    pub max_fps: u16,
}

/// 视频编码选择（优先级 AV1 > HEVC > H.264）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
    Av1,
}

impl VideoCodec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Av1 => "av1",
        }
    }
}

fn min_nonzero(a: u16, b: u16) -> u16 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (x, y) => x.min(y),
    }
}

/// 取两者都声明的上限：0 表示不限，双方都 0 仍为 0。
fn min_cap(a: u32, b: u32) -> u32 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (x, y) => x.min(y),
    }
}

fn max_floor(a: u32, b: u32) -> u32 {
    match (a, b) {
        (0, x) | (x, 0) => x,
        (x, y) => x.max(y),
    }
}

impl NegotiatedMedia {
    /// 按 §5.2 协商规则求交集。返回 None 表示不能启动 v2 媒体（必须回退 v1）。
    ///
    /// - 必要位齐全 + 至少一种视频编码 + 至少一种块编码；
    /// - v1_max_fps 取 v1 Caps 的 max_fps（0 视为未声明）；
    /// - hint 的 max_decode_fps 参与帧率上限。
    pub fn negotiate(
        local: &MediaCaps,
        peer: &MediaCaps,
        v1_max_fps: u16,
        hint: Option<&ContentHint>,
    ) -> Option<Self> {
        let features = local.features_ext & peer.features_ext;
        if features & media_feature::REQUIRED != media_feature::REQUIRED {
            return None;
        }
        let codec_mask = local.codec_mask_ext & peer.codec_mask_ext;
        if codec_mask & media_codec::VIDEO == 0 || codec_mask & media_codec::BLOCKS == 0 {
            return None;
        }
        if features & media_feature::PATCH_LAYER == 0 {
            return None;
        }

        let hint_fps = hint
            .map(|h| h.max_decode_fps)
            .filter(|fps| *fps != 0)
            .unwrap_or(0);
        let mut fps = min_nonzero(local.fps_cap(), peer.fps_cap());
        if hint_fps != 0 {
            fps = min_nonzero(fps, hint_fps);
        }
        if v1_max_fps != 0 {
            fps = min_nonzero(fps, v1_max_fps);
        }
        if fps == 0 {
            fps = 60;
        }

        Some(Self {
            features,
            codec_mask,
            max_width: min_nonzero(local.max_width, peer.max_width),
            max_height: min_nonzero(local.max_height, peer.max_height),
            max_refresh_hz: local.refresh_hz().min(peer.refresh_hz()),
            flags: local.flags & peer.flags,
            max_bitrate_kbps: min_cap(local.max_bitrate_kbps, peer.max_bitrate_kbps),
            min_bitrate_kbps: max_floor(local.min_bitrate_kbps, peer.min_bitrate_kbps),
            fec_max_pct: local.fec_max_pct.min(peer.fec_max_pct).min(50),
            max_fps: fps,
        })
    }

    pub fn supports(&self, feature: u32) -> bool {
        self.features & feature != 0
    }

    pub fn supports_codec(&self, codec: u16) -> bool {
        self.codec_mask & codec != 0
    }

    /// 4:4:4 只在双方都声明对应位且 flags 的 4:4:4 位为 1 时启用。
    pub fn yuv444(&self) -> bool {
        self.flags & media_flags::YUV444 != 0 && self.codec_mask & media_codec::ALL_444 != 0
    }

    /// 视频编码优先级 AV1 > HEVC > H.264，且对应特征位必须双方都声明。
    pub fn preferred_video_codec(&self) -> Option<VideoCodec> {
        if self.supports_codec(media_codec::AV1) && self.supports(media_feature::AV1) {
            Some(VideoCodec::Av1)
        } else if self.supports_codec(media_codec::HEVC) {
            Some(VideoCodec::Hevc)
        } else if self.supports_codec(media_codec::H264) {
            Some(VideoCodec::H264)
        } else {
            None
        }
    }

    /// 双方都支持的块编码（补丁层用）。
    pub fn block_codecs(&self) -> u16 {
        self.codec_mask & media_codec::BLOCKS
    }

    /// 补丁层是否可用。
    pub fn patch_layer(&self) -> bool {
        self.features & media_feature::PATCH_LAYER != 0 && self.block_codecs() != 0
    }
}

// ---------------------------------------------------------------- MediaPacket

/// MediaPacket.flags 位（§5.4）。
pub mod packet_flags {
    pub const KEY: u8 = 1 << 0;
    pub const ANCHOR: u8 = 1 << 1;
    pub const YUV444: u8 = 1 << 2;
    pub const HDR: u8 = 1 << 3;
    pub const TEN_BIT: u8 = 1 << 4;
    pub const EOS: u8 = 1 << 5;
    pub const FEC_PROTECTED: u8 = 1 << 6;
    /// v2.0 必须 0（v2.1 外层加密）。
    pub const ENCRYPTED: u8 = 1 << 7;
}

/// MediaPacket(0x81/0x82) 的 44 字节头 + 载荷。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaPacket<'a> {
    /// 0x81 视频 / 0x82 补丁，必须与 UDP 外层/TCP kind 一致。
    pub kind: u8,
    pub flags: u8,
    pub media_id: u32,
    pub frame_id: u32,
    /// 补丁基底（视频为 0；补丁必须非 0）。
    pub base_frame_id: u32,
    pub frag_index: u16,
    pub frag_count: u16,
    pub frame_bytes: u32,
    pub capture_ts_us: u64,
    pub send_ts_us: u64,
    pub fec_m: u16,
    pub payload: &'a [u8],
}

impl<'a> MediaPacket<'a> {
    pub const HEADER_LEN: usize = 44;

    pub fn is_key(&self) -> bool {
        self.flags & packet_flags::KEY != 0
    }

    pub fn is_anchor(&self) -> bool {
        self.flags & packet_flags::ANCHOR != 0
    }

    pub fn is_eos(&self) -> bool {
        self.flags & packet_flags::EOS != 0
    }

    pub fn is_fec_protected(&self) -> bool {
        self.flags & packet_flags::FEC_PROTECTED != 0
    }

    /// 该分片是否最后一片（最后一片可短于 1155B）。
    pub fn is_last_frag(&self) -> bool {
        u32::from(self.frag_index) + 1 == u32::from(self.frag_count)
    }

    /// 本分片应有的载荷长度（按 §5.4 填充规则）。
    pub fn expected_payload_len(&self) -> Option<usize> {
        if self.frag_count == 0 || self.frag_index >= self.frag_count {
            return None;
        }
        if self.frame_bytes == 0 || self.frame_bytes > MAX_MEDIA_FRAME {
            return None;
        }
        let frames = u64::from(self.frag_count);
        let bytes = u64::from(self.frame_bytes);
        if (frames - 1) * (MEDIA_PAYLOAD_MAX as u64) >= bytes {
            return None;
        }
        let rest = bytes - (frames - 1) * (MEDIA_PAYLOAD_MAX as u64);
        if rest == 0 || rest > MEDIA_PAYLOAD_MAX as u64 {
            return None;
        }
        if self.is_last_frag() {
            Some(rest as usize)
        } else {
            Some(MEDIA_PAYLOAD_MAX)
        }
    }

    /// 结构化校验（编码前与解码后共用）。
    pub fn validate(&self) -> ProtoResult<()> {
        if !matches!(self.kind, datagram::MEDIA_VIDEO | datagram::MEDIA_PATCH) {
            return Err(ProtoError::BadValue);
        }
        if self.media_id == 0 || self.frame_id == 0 {
            return Err(ProtoError::BadValue);
        }
        if self.flags & packet_flags::ENCRYPTED != 0 {
            return Err(ProtoError::BadValue);
        }
        if self.fec_m > MAX_FEC_BLOCKS {
            return Err(ProtoError::BadValue);
        }
        if self.frag_count == 0 || self.frag_count > MAX_MEDIA_FRAGS {
            return Err(ProtoError::BadValue);
        }
        if self.frag_index >= self.frag_count {
            return Err(ProtoError::BadValue);
        }
        let Some(expect) = self.expected_payload_len() else {
            return Err(ProtoError::BadValue);
        };
        // frag_count 必须等于 ceil(frame_bytes / 1155)。
        let want_frags = (u64::from(self.frame_bytes) + (MEDIA_PAYLOAD_MAX as u64) - 1)
            / (MEDIA_PAYLOAD_MAX as u64);
        if want_frags != u64::from(self.frag_count) {
            return Err(ProtoError::BadValue);
        }
        if self.payload.len() != expect {
            return Err(ProtoError::BadValue);
        }
        match self.kind {
            datagram::MEDIA_VIDEO => {
                if self.base_frame_id != 0 {
                    return Err(ProtoError::BadValue);
                }
                if self.is_anchor() && !self.is_key() {
                    return Err(ProtoError::BadValue);
                }
            }
            datagram::MEDIA_PATCH => {
                if self.base_frame_id == 0 {
                    return Err(ProtoError::BadValue);
                }
                if self.is_anchor() {
                    return Err(ProtoError::BadValue);
                }
            }
            _ => return Err(ProtoError::BadValue),
        }
        Ok(())
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> ProtoResult<()> {
        self.validate()?;
        out.clear();
        out.reserve(Self::HEADER_LEN + self.payload.len());
        out.push(self.kind);
        out.push(self.flags);
        out.extend_from_slice(&self.media_id.to_le_bytes());
        out.extend_from_slice(&self.frame_id.to_le_bytes());
        out.extend_from_slice(&self.base_frame_id.to_le_bytes());
        out.extend_from_slice(&self.frag_index.to_le_bytes());
        out.extend_from_slice(&self.frag_count.to_le_bytes());
        out.extend_from_slice(&self.frame_bytes.to_le_bytes());
        out.extend_from_slice(&self.capture_ts_us.to_le_bytes());
        out.extend_from_slice(&self.send_ts_us.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.fec_m.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(self.payload);
        Ok(())
    }

    pub fn encode(&self) -> ProtoResult<Vec<u8>> {
        let mut out = Vec::with_capacity(Self::HEADER_LEN + self.payload.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    /// 解析完整数据报（首字节即 kind）。
    pub fn decode(buf: &'a [u8]) -> ProtoResult<Self> {
        if buf.len() < Self::HEADER_LEN {
            return Err(ProtoError::Truncated);
        }
        if buf.len() > MEDIA_DATAGRAM_MAX {
            return Err(ProtoError::BadValue);
        }
        let mut r = Reader::new(buf);
        let kind = r.u8()?;
        let flags = r.u8()?;
        let media_id = r.u32()?;
        let frame_id = r.u32()?;
        let base_frame_id = r.u32()?;
        let frag_index = r.u16()?;
        let frag_count = r.u16()?;
        let frame_bytes = r.u32()?;
        let capture_ts_us = r.u64()?;
        let send_ts_us = r.u64()?;
        let payload_len = r.u16()?;
        let fec_m = r.u16()?;
        let reserved = r.u16()?;
        if reserved != 0 {
            return Err(ProtoError::BadValue);
        }
        if usize::from(payload_len) > MEDIA_PAYLOAD_MAX {
            return Err(ProtoError::BadValue);
        }
        if usize::from(payload_len) != r.remaining() {
            return Err(ProtoError::BadValue);
        }
        let payload = r.take(usize::from(payload_len))?;
        let packet = Self {
            kind,
            flags,
            media_id,
            frame_id,
            base_frame_id,
            frag_index,
            frag_count,
            frame_bytes,
            capture_ts_us,
            send_ts_us,
            fec_m,
            payload,
        };
        packet.validate()?;
        Ok(packet)
    }
}

// ---------------------------------------------------------------- FEC

/// FEC(0x83) 的 32 字节头 + parity 载荷。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FecPacket<'a> {
    pub kind: u8,
    /// 0x81/0x82，必须与对应 MediaPacket 的 kind 一致。
    pub media_kind: u8,
    pub media_id: u32,
    pub frame_id: u32,
    /// 首片索引（= parity_index）。
    pub block_start: u16,
    /// 该块数据片数。
    pub block_count: u16,
    pub parity_index: u16,
    pub fec_m: u16,
    pub send_ts_us: u64,
    pub payload: &'a [u8],
}

impl<'a> FecPacket<'a> {
    pub const HEADER_LEN: usize = 32;

    pub fn validate(&self) -> ProtoResult<()> {
        if self.kind != datagram::MEDIA_FEC {
            return Err(ProtoError::BadValue);
        }
        if !matches!(
            self.media_kind,
            datagram::MEDIA_VIDEO | datagram::MEDIA_PATCH
        ) {
            return Err(ProtoError::BadValue);
        }
        if self.media_id == 0 || self.frame_id == 0 {
            return Err(ProtoError::BadValue);
        }
        if self.fec_m == 0 || self.fec_m > MAX_FEC_BLOCKS {
            return Err(ProtoError::BadValue);
        }
        if self.parity_index >= self.fec_m {
            return Err(ProtoError::BadValue);
        }
        if self.block_start != self.parity_index {
            return Err(ProtoError::BadValue);
        }
        if self.block_count == 0 {
            return Err(ProtoError::BadValue);
        }
        if self.payload.len() > FEC_PAYLOAD_MAX {
            return Err(ProtoError::BadValue);
        }
        Ok(())
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> ProtoResult<()> {
        self.validate()?;
        out.clear();
        out.reserve(Self::HEADER_LEN + self.payload.len());
        out.push(datagram::MEDIA_FEC);
        out.push(self.media_kind);
        out.push(0);
        out.push(0);
        out.extend_from_slice(&self.media_id.to_le_bytes());
        out.extend_from_slice(&self.frame_id.to_le_bytes());
        out.extend_from_slice(&self.block_start.to_le_bytes());
        out.extend_from_slice(&self.block_count.to_le_bytes());
        out.extend_from_slice(&self.parity_index.to_le_bytes());
        out.extend_from_slice(&self.fec_m.to_le_bytes());
        out.extend_from_slice(&self.send_ts_us.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(self.payload);
        Ok(())
    }

    pub fn encode(&self) -> ProtoResult<Vec<u8>> {
        let mut out = Vec::with_capacity(Self::HEADER_LEN + self.payload.len());
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn decode(buf: &'a [u8]) -> ProtoResult<Self> {
        if buf.len() < Self::HEADER_LEN {
            return Err(ProtoError::Truncated);
        }
        let mut r = Reader::new(buf);
        let kind = r.u8()?;
        let media_kind = r.u8()?;
        let flags = r.u8()?;
        let reserved0 = r.u8()?;
        let media_id = r.u32()?;
        let frame_id = r.u32()?;
        let block_start = r.u16()?;
        let block_count = r.u16()?;
        let parity_index = r.u16()?;
        let fec_m = r.u16()?;
        let send_ts_us = r.u64()?;
        let payload_len = r.u16()?;
        let reserved1 = r.u16()?;
        if flags != 0 || reserved0 != 0 || reserved1 != 0 {
            return Err(ProtoError::BadValue);
        }
        if usize::from(payload_len) != r.remaining() {
            return Err(ProtoError::BadValue);
        }
        let payload = r.take(usize::from(payload_len))?;
        let packet = Self {
            kind,
            media_kind,
            media_id,
            frame_id,
            block_start,
            block_count,
            parity_index,
            fec_m,
            send_ts_us,
            payload,
        };
        packet.validate()?;
        Ok(packet)
    }
}

/// 单帧分片数（ceil(frame_bytes / 1155)）。
pub fn frag_count_for(frame_bytes: u32) -> Option<u16> {
    if frame_bytes == 0 || frame_bytes > MAX_MEDIA_FRAME {
        return None;
    }
    let count =
        (u64::from(frame_bytes) + (MEDIA_PAYLOAD_MAX as u64) - 1) / (MEDIA_PAYLOAD_MAX as u64);
    if count == 0 || count > u64::from(MAX_MEDIA_FRAGS) {
        return None;
    }
    Some(count as u16)
}

/// 第 index 片在整帧载荷里的切片。
pub fn frag_payload<'a>(
    payload: &'a [u8],
    frame_bytes: u32,
    index: u16,
    count: u16,
) -> Option<&'a [u8]> {
    if index >= count || payload.len() != frame_bytes as usize || count == 0 {
        return None;
    }
    let start = usize::from(index) * MEDIA_PAYLOAD_MAX;
    let end = if index + 1 == count {
        payload.len()
    } else {
        start + MEDIA_PAYLOAD_MAX
    };
    payload.get(start..end)
}

/// 按 §5.5 计算 FEC 块数 m。
///
/// m = min(clamp(ceil(n * fec_pct / 100), 0, n/2), 256)；n < 4 时默认 0，
/// 只有关键帧且 fec_max_pct 允许时才可能为小帧启用。
pub fn fec_blocks_for(frag_count: u16, fec_pct: u16, fec_max_pct: u16, key: bool) -> u16 {
    if frag_count == 0 || fec_pct == 0 || fec_max_pct == 0 {
        return 0;
    }
    if frag_count < 4 && !key {
        return 0;
    }
    let pct = u32::from(fec_pct.min(fec_max_pct).min(50));
    let n = u32::from(frag_count);
    let raw = n.saturating_mul(pct);
    let mut m = (raw + 99) / 100; // ceil(n * pct / 100)
    m = m.min(n / 2).min(u32::from(MAX_FEC_BLOCKS));
    m as u16
}

/// 块 j 覆盖的数据片数：ceil((n-j)/m)。
pub fn fec_block_count(frag_count: u16, fec_m: u16, parity_index: u16) -> Option<u16> {
    if fec_m == 0 || parity_index >= fec_m || frag_count == 0 {
        return None;
    }
    let n = u32::from(frag_count);
    let m = u32::from(fec_m);
    let j = u32::from(parity_index);
    if j >= n {
        return None;
    }
    let count = (n - 1 - j) / m + 1;
    u16::try_from(count).ok()
}

/// parity j 覆盖的数据片下标（j, j+m, j+2m, ...）。
pub fn fec_block_members(frag_count: u16, fec_m: u16, parity_index: u16) -> Vec<u16> {
    let mut out = Vec::new();
    if fec_m == 0 {
        return out;
    }
    let mut i = parity_index;
    while i < frag_count {
        out.push(i);
        i = i.saturating_add(fec_m);
    }
    out
}

/// 第 index 片应有长度（最后一片可短）。
pub fn frag_len(frame_bytes: u32, frag_count: u16, index: u16) -> Option<usize> {
    let count = frag_count_for(frame_bytes)?;
    if count != frag_count || index >= frag_count {
        return None;
    }
    if index + 1 == frag_count {
        Some(frame_bytes as usize - usize::from(index) * MEDIA_PAYLOAD_MAX)
    } else {
        Some(MEDIA_PAYLOAD_MAX)
    }
}

/// parity 载荷长度 = 该块数据片最大长度。
pub fn fec_parity_len(
    frame_bytes: u32,
    frag_count: u16,
    fec_m: u16,
    parity_index: u16,
) -> Option<usize> {
    fec_block_members(frag_count, fec_m, parity_index)
        .into_iter()
        .filter_map(|i| frag_len(frame_bytes, frag_count, i))
        .max()
}

/// 生成块 j 的 XOR parity（短片按 0 填充）。payload 是整帧载荷。
pub fn fec_build_parity(
    payload: &[u8],
    frame_bytes: u32,
    frag_count: u16,
    fec_m: u16,
    parity_index: u16,
) -> Option<Vec<u8>> {
    let len = fec_parity_len(frame_bytes, frag_count, fec_m, parity_index)?;
    let mut parity = vec![0u8; len];
    for i in fec_block_members(frag_count, fec_m, parity_index) {
        let frag = frag_payload(payload, frame_bytes, i, frag_count)?;
        fec_xor(&mut parity, frag);
    }
    Some(parity)
}

/// 把 frag 异或进 parity（frag 短于 parity 时按 0 填充）。
pub fn fec_xor(parity: &mut [u8], frag: &[u8]) {
    for (slot, byte) in parity.iter_mut().zip(frag.iter()) {
        *slot ^= byte;
    }
}

/// 从 parity + 块内其余数据片恢复缺失片。
///
/// present 是块内已收到的数据片（下标 + 载荷）；missing_index 是缺失片下标。
/// 返回恢复后的载荷（按该片应有长度截断）。
pub fn fec_recover(
    parity: &[u8],
    frame_bytes: u32,
    frag_count: u16,
    fec_m: u16,
    parity_index: u16,
    present: &[(u16, &[u8])],
    missing_index: u16,
) -> Option<Vec<u8>> {
    let members = fec_block_members(frag_count, fec_m, parity_index);
    if !members.contains(&missing_index) {
        return None;
    }
    let mut recovered = parity.to_vec();
    for (idx, data) in present {
        if *idx == missing_index || !members.contains(idx) {
            continue;
        }
        fec_xor(&mut recovered, data);
    }
    let len = frag_len(frame_bytes, frag_count, missing_index)?;
    if recovered.len() < len {
        return None;
    }
    recovered.truncate(len);
    Some(recovered)
}

// ---------------------------------------------------------------- Feedback

/// MediaFeedback(0x84) 的 flags 位。
pub mod feedback_flags {
    pub const KEYFRAME_MISSING: u8 = 1 << 0;
    pub const RECOVERING: u8 = 1 << 1;
    pub const DEGRADED: u8 = 1 << 2;
}

/// MediaFeedback(0x84) 固定 50 字节。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaFeedback {
    pub flags: u8,
    pub feedback_seq: u32,
    pub media_id: u32,
    /// 最新已应用媒体帧（视频或补丁）。
    pub frame_id: u32,
    /// 已见最高 frame_id。
    pub highest_seen: u32,
    pub recv_bytes: u64,
    pub recv_bitrate_bps: u32,
    /// 有符号延迟梯度（微秒）。
    pub delay_gradient_us: i32,
    pub loss_permille: u16,
    pub fec_recovered: u16,
    pub decode_ms: u16,
    pub present_ms: u16,
    pub display_hz: u16,
    pub target_fps: u16,
    pub fec_observed_pct: u16,
    pub late_drop: u16,
}

impl MediaFeedback {
    pub const WIRE_LEN: usize = FEEDBACK_LEN;

    pub fn keyframe_missing(&self) -> bool {
        self.flags & feedback_flags::KEYFRAME_MISSING != 0
    }

    pub fn recovering(&self) -> bool {
        self.flags & feedback_flags::RECOVERING != 0
    }

    pub fn degraded(&self) -> bool {
        self.flags & feedback_flags::DEGRADED != 0
    }

    pub fn validate(&self) -> ProtoResult<()> {
        if self.media_id == 0 {
            return Err(ProtoError::BadValue);
        }
        if self.loss_permille > 1000 {
            return Err(ProtoError::BadValue);
        }
        if self.fec_observed_pct > 50 {
            return Err(ProtoError::BadValue);
        }
        Ok(())
    }

    pub fn encode_into(&self, out: &mut Vec<u8>) -> ProtoResult<()> {
        self.validate()?;
        out.clear();
        out.reserve(Self::WIRE_LEN);
        out.push(datagram::MEDIA_FEEDBACK);
        out.push(self.flags);
        out.extend_from_slice(&self.feedback_seq.to_le_bytes());
        out.extend_from_slice(&self.media_id.to_le_bytes());
        out.extend_from_slice(&self.frame_id.to_le_bytes());
        out.extend_from_slice(&self.highest_seen.to_le_bytes());
        out.extend_from_slice(&self.recv_bytes.to_le_bytes());
        out.extend_from_slice(&self.recv_bitrate_bps.to_le_bytes());
        out.extend_from_slice(&self.delay_gradient_us.to_le_bytes());
        out.extend_from_slice(&self.loss_permille.to_le_bytes());
        out.extend_from_slice(&self.fec_recovered.to_le_bytes());
        out.extend_from_slice(&self.decode_ms.to_le_bytes());
        out.extend_from_slice(&self.present_ms.to_le_bytes());
        out.extend_from_slice(&self.display_hz.to_le_bytes());
        out.extend_from_slice(&self.target_fps.to_le_bytes());
        out.extend_from_slice(&self.fec_observed_pct.to_le_bytes());
        out.extend_from_slice(&self.late_drop.to_le_bytes());
        Ok(())
    }

    pub fn encode(&self) -> ProtoResult<Vec<u8>> {
        let mut out = Vec::with_capacity(Self::WIRE_LEN);
        self.encode_into(&mut out)?;
        Ok(out)
    }

    pub fn decode(buf: &[u8]) -> ProtoResult<Self> {
        if buf.len() != Self::WIRE_LEN {
            return Err(ProtoError::BadValue);
        }
        let mut r = Reader::new(buf);
        let kind = r.u8()?;
        if kind != datagram::MEDIA_FEEDBACK {
            return Err(ProtoError::BadValue);
        }
        let flags = r.u8()?;
        let feedback_seq = r.u32()?;
        let media_id = r.u32()?;
        let frame_id = r.u32()?;
        let highest_seen = r.u32()?;
        let recv_bytes = r.u64()?;
        let recv_bitrate_bps = r.u32()?;
        let delay_gradient_us = r.u32()? as i32;
        let loss_permille = r.u16()?;
        let fec_recovered = r.u16()?;
        let decode_ms = r.u16()?;
        let present_ms = r.u16()?;
        let display_hz = r.u16()?;
        let target_fps = r.u16()?;
        let fec_observed_pct = r.u16()?;
        let late_drop = r.u16()?;
        let feedback = Self {
            flags,
            feedback_seq,
            media_id,
            frame_id,
            highest_seen,
            recv_bytes,
            recv_bitrate_bps,
            delay_gradient_us,
            loss_permille,
            fec_recovered,
            decode_ms,
            present_ms,
            display_hz,
            target_fps,
            fec_observed_pct,
            late_drop,
        };
        feedback.validate()?;
        Ok(feedback)
    }
}

// ---------------------------------------------------------------- ClockSync

/// ClockSync(0x38) 的载荷（38B，线上 39B）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClockSync {
    pub kind: u8,
    pub seq: u32,
    pub t0_us: u64,
    pub t1_us: u64,
    pub t2_us: u64,
    pub t3_us: u64,
}

pub mod clock_sync_kind {
    pub const REQUEST: u8 = 0;
    pub const RESPONSE: u8 = 1;
}

impl ClockSync {
    pub const WIRE_LEN: usize = 38;

    pub fn request(seq: u32, t0_us: u64) -> Self {
        Self {
            kind: clock_sync_kind::REQUEST,
            seq,
            t0_us,
            t1_us: 0,
            t2_us: 0,
            t3_us: 0,
        }
    }

    pub fn response(&self, t1_us: u64, t2_us: u64) -> Self {
        Self {
            kind: clock_sync_kind::RESPONSE,
            seq: self.seq,
            t0_us: self.t0_us,
            t1_us,
            t2_us,
            t3_us: 0,
        }
    }

    /// 客户端收到 response 时填 t3。
    pub fn with_t3(mut self, t3_us: u64) -> Self {
        self.t3_us = t3_us;
        self
    }

    pub fn encode_into(&self, w: &mut Writer) {
        w.u8(self.kind);
        w.u8(0);
        w.u32(self.seq);
        w.u64(self.t0_us);
        w.u64(self.t1_us);
        w.u64(self.t2_us);
        w.u64(self.t3_us);
    }

    pub fn decode_from(r: &mut Reader<'_>) -> ProtoResult<Self> {
        let kind = r.u8()?;
        let reserved = r.u8()?;
        if reserved != 0 {
            return Err(ProtoError::BadValue);
        }
        if kind > clock_sync_kind::RESPONSE {
            return Err(ProtoError::BadValue);
        }
        Ok(Self {
            kind,
            seq: r.u32()?,
            t0_us: r.u64()?,
            t1_us: r.u64()?,
            t2_us: r.u64()?,
            t3_us: r.u64()?,
        })
    }

    pub fn wire_bytes(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(Self::WIRE_LEN);
        self.encode_into(&mut w);
        w.into_vec()
    }

    pub fn from_payload(payload: &[u8]) -> ProtoResult<Self> {
        if payload.len() != Self::WIRE_LEN {
            return Err(ProtoError::BadValue);
        }
        let mut r = Reader::new(payload);
        Self::decode_from(&mut r)
    }

    /// response 的 RTT/offset 计算；offset = host_clock - client_clock。
    pub fn sample(&self) -> Option<ClockSample> {
        if self.kind != clock_sync_kind::RESPONSE {
            return None;
        }
        if self.t3_us < self.t0_us || self.t2_us < self.t1_us {
            return None;
        }
        let rtt = (self.t3_us - self.t0_us).checked_sub(self.t2_us - self.t1_us)?;
        let offset = (i128::from(self.t1_us) - i128::from(self.t0_us) + i128::from(self.t2_us)
            - i128::from(self.t3_us))
            / 2;
        let offset = i64::try_from(offset).ok()?;
        Some(ClockSample {
            rtt_us: rtt,
            offset_us: offset,
        })
    }
}

/// 一次 ClockSync 探针的样本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSample {
    pub rtt_us: u64,
    /// host_clock - client_clock
    pub offset_us: i64,
}

/// 从最近样本估计 offset：取 RTT 最小者作基准，其余按 EWMA 混合。
///
/// 样本为空返回 None；最小 RTT 样本权重最高，避免把排队延迟算进偏移。
pub fn clock_offset_from_samples(samples: &[ClockSample]) -> Option<i64> {
    if samples.is_empty() {
        return None;
    }
    let mut best = samples[0];
    for s in &samples[1..] {
        if s.rtt_us < best.rtt_us {
            best = *s;
        }
    }
    let mut offset = best.offset_us as f64;
    for s in samples {
        if s.rtt_us == best.rtt_us {
            continue;
        }
        offset = offset * 0.9 + s.offset_us as f64 * 0.1;
    }
    Some(offset.round() as i64)
}

/// 每帧 e2e（毫秒）：(t_present_client - (capture_ts_us - offset)) / 1000。
pub fn e2e_ms(capture_ts_us: u64, offset_us: i64, present_ts_client_us: u64) -> Option<f64> {
    let capture_client = i128::from(capture_ts_us) - i128::from(offset_us);
    let diff = i128::from(present_ts_client_us) - capture_client;
    if diff < 0 {
        return None;
    }
    Some(diff as f64 / 1000.0)
}

// ---------------------------------------------------------------- 控制消息

/// KeyframeRequest(0x19) 的 reason。
pub mod keyframe_reason {
    pub const MODE_SWITCH: u8 = 0;
    pub const LOSS: u8 = 1;
    pub const DISPLAY: u8 = 2;
    pub const MANUAL: u8 = 3;
}

/// KeyframeRequest(0x19) 载荷 5B。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyframeRequest {
    pub reason: u8,
    pub base_frame_id: u32,
}

impl KeyframeRequest {
    pub const WIRE_LEN: usize = 5;

    pub fn encode_into(&self, w: &mut Writer) {
        w.u8(self.reason);
        w.u32(self.base_frame_id);
    }

    pub fn decode_from(r: &mut Reader<'_>) -> ProtoResult<Self> {
        let reason = r.u8()?;
        if reason > keyframe_reason::MANUAL {
            return Err(ProtoError::BadValue);
        }
        Ok(Self {
            reason,
            base_frame_id: r.u32()?,
        })
    }

    pub fn wire_bytes(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(Self::WIRE_LEN);
        self.encode_into(&mut w);
        w.into_vec()
    }

    pub fn from_payload(payload: &[u8]) -> ProtoResult<Self> {
        if payload.len() != Self::WIRE_LEN {
            return Err(ProtoError::BadValue);
        }
        let mut r = Reader::new(payload);
        Self::decode_from(&mut r)
    }
}

/// ContentHint(0x39) 的 flags 位。
pub mod content_flags {
    pub const TEXT_FIRST: u8 = 1 << 0;
    pub const HDR: u8 = 1 << 1;
    pub const YUV444_FIRST: u8 = 1 << 2;
    pub const LOW_POWER: u8 = 1 << 3;
}

/// ContentHint(0x39) 载荷 8B。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContentHint {
    pub display_hz: u16,
    pub preferred_fps: u16,
    pub max_decode_fps: u16,
    pub flags: u8,
}

impl ContentHint {
    pub const WIRE_LEN: usize = 8;

    /// v2 默认 ContentHint：显示刷新率 + 期望/最大解码帧率，文本优先。
    pub fn v2_default(display_hz: u16, max_decode_fps: u16) -> Self {
        Self {
            display_hz,
            preferred_fps: max_decode_fps,
            max_decode_fps,
            flags: content_flags::TEXT_FIRST,
        }
    }

    pub fn encode_into(&self, w: &mut Writer) {
        w.u16(self.display_hz);
        w.u16(self.preferred_fps);
        w.u16(self.max_decode_fps);
        w.u8(self.flags);
        w.u8(0);
    }

    pub fn decode_from(r: &mut Reader<'_>) -> ProtoResult<Self> {
        let display_hz = r.u16()?;
        let preferred_fps = r.u16()?;
        let max_decode_fps = r.u16()?;
        let flags = r.u8()?;
        let reserved = r.u8()?;
        if reserved != 0 {
            return Err(ProtoError::BadValue);
        }
        Ok(Self {
            display_hz,
            preferred_fps,
            max_decode_fps,
            flags,
        })
    }

    pub fn wire_bytes(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(Self::WIRE_LEN);
        self.encode_into(&mut w);
        w.into_vec()
    }

    pub fn from_payload(payload: &[u8]) -> ProtoResult<Self> {
        if payload.len() != Self::WIRE_LEN {
            return Err(ProtoError::BadValue);
        }
        let mut r = Reader::new(payload);
        Self::decode_from(&mut r)
    }
}

/// MediaControl(0x3A) 的 kind。
pub mod media_control_kind {
    pub const BITRATE: u8 = 0;
    pub const FPS: u8 = 1;
    pub const RESOLUTION: u8 = 2;
    pub const ENCODER_TAG: u8 = 3;
}

/// MediaControl(0x3A) 载荷 5B。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MediaControl {
    pub kind: u8,
    pub value: u32,
}

impl MediaControl {
    pub const WIRE_LEN: usize = 5;

    pub fn encode_into(&self, w: &mut Writer) {
        w.u8(self.kind);
        w.u32(self.value);
    }

    pub fn decode_from(r: &mut Reader<'_>) -> ProtoResult<Self> {
        let kind = r.u8()?;
        if kind > media_control_kind::ENCODER_TAG {
            return Err(ProtoError::BadValue);
        }
        Ok(Self {
            kind,
            value: r.u32()?,
        })
    }

    pub fn wire_bytes(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(Self::WIRE_LEN);
        self.encode_into(&mut w);
        w.into_vec()
    }

    pub fn from_payload(payload: &[u8]) -> ProtoResult<Self> {
        if payload.len() != Self::WIRE_LEN {
            return Err(ProtoError::BadValue);
        }
        let mut r = Reader::new(payload);
        Self::decode_from(&mut r)
    }
}

// ---------------------------------------------------------------- 补丁 blob

/// 单个补丁 tile。data 是 lrc_codec::encode_block 的完整输出（含内部头）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PatchTile<'a> {
    /// idx = y * tiles_x + x。
    pub idx: u32,
    /// 0 LOSSLESS / 1 JPEG / 2 RAW。
    pub codec: u8,
    pub w: u16,
    pub h: u16,
    pub data: &'a [u8],
}

/// 单块编码数据上限（与 lrc-proto::MAX_BLOCK_BLOB 一致）。
pub const MAX_PATCH_TILE_BYTES: usize = 1024 * 1024;

/// 补丁 blob：u16 tile_count + 每 tile u32 idx, u8 codec, u16 w, u16 h, u32 len, data。
pub fn encode_patch_blob(tiles: &[PatchTile<'_>]) -> ProtoResult<Vec<u8>> {
    let count = u16::try_from(tiles.len()).map_err(|_| ProtoError::BadValue)?;
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&count.to_le_bytes());
    for tile in tiles {
        if tile.codec > crate::codec_tag::RAW {
            return Err(ProtoError::BadValue);
        }
        if tile.w == 0 || tile.h == 0 {
            return Err(ProtoError::BadValue);
        }
        if tile.data.len() > MAX_PATCH_TILE_BYTES {
            return Err(ProtoError::BadValue);
        }
        if !patch_tile_inner_matches(tile.codec, tile.w, tile.h, tile.data) {
            return Err(ProtoError::BadValue);
        }
        out.extend_from_slice(&tile.idx.to_le_bytes());
        out.push(tile.codec);
        out.extend_from_slice(&tile.w.to_le_bytes());
        out.extend_from_slice(&tile.h.to_le_bytes());
        out.extend_from_slice(&(tile.data.len() as u32).to_le_bytes());
        out.extend_from_slice(tile.data);
    }
    Ok(out)
}

/// 解析补丁 blob；尺寸与内部头不一致的整块丢弃（返回错误）。
pub fn decode_patch_blob(blob: &[u8]) -> ProtoResult<Vec<PatchTile<'_>>> {
    let mut r = Reader::new(blob);
    let count = usize::from(r.u16()?);
    let mut tiles = Vec::with_capacity(count);
    for _ in 0..count {
        let idx = r.u32()?;
        let codec = r.u8()?;
        if codec > crate::codec_tag::RAW {
            return Err(ProtoError::BadValue);
        }
        let w = r.u16()?;
        let h = r.u16()?;
        if w == 0 || h == 0 {
            return Err(ProtoError::BadValue);
        }
        let len = r.u32()? as usize;
        if len > MAX_PATCH_TILE_BYTES {
            return Err(ProtoError::BadValue);
        }
        let data = r.take(len)?;
        if !patch_tile_inner_matches(codec, w, h, data) {
            return Err(ProtoError::BadValue);
        }
        tiles.push(PatchTile {
            idx,
            codec,
            w,
            h,
            data,
        });
    }
    if !r.is_empty() {
        return Err(ProtoError::BadValue);
    }
    Ok(tiles)
}

/// 校验 blob 里的 w/h 与 lrc_codec 内部头一致。
pub fn patch_tile_inner_matches(codec: u8, w: u16, h: u16, data: &[u8]) -> bool {
    match codec {
        crate::codec_tag::LOSSLESS => {
            // mode:u8 + w:u16 + h:u16 + zstd
            data.len() >= 5
                && u16::from_le_bytes([data[1], data[2]]) == w
                && u16::from_le_bytes([data[3], data[4]]) == h
        }
        crate::codec_tag::JPEG => {
            // quality:u8 + w:u16 + h:u16 + 基线 JPEG（与 lrc-codec 的 JPEG_HEADER 一致）
            data.len() >= 9
                && (1..=100).contains(&data[0])
                && u16::from_le_bytes([data[1], data[2]]) == w
                && u16::from_le_bytes([data[3], data[4]]) == h
                && jpeg_dims(&data[5..]) == Some((w, h))
        }
        crate::codec_tag::RAW => data.len() == usize::from(w) * usize::from(h) * 4,
        _ => false,
    }
}

/// 从 JPEG 码流里读 SOF 尺寸。
fn jpeg_dims(data: &[u8]) -> Option<(u16, u16)> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        if marker == 0xDA {
            return None; // SOS 之后没有尺寸头
        }
        let len_at = i + 2;
        let len = u16::from_be_bytes([*data.get(len_at)?, *data.get(len_at + 1)?]) as usize;
        if len < 2 {
            return None;
        }
        let seg_start = len_at + 2;
        let seg_end = seg_start.checked_add(len - 2)?;
        let seg = data.get(seg_start..seg_end)?;
        if matches!(
            marker,
            0xC0 | 0xC1
                | 0xC2
                | 0xC3
                | 0xC5
                | 0xC6
                | 0xC7
                | 0xC9
                | 0xCA
                | 0xCB
                | 0xCD
                | 0xCE
                | 0xCF
        ) {
            if seg.len() < 6 {
                return None;
            }
            let h = u16::from_be_bytes([seg[1], seg[2]]);
            let w = u16::from_be_bytes([seg[3], seg[4]]);
            return Some((w, h));
        }
        i = seg_end;
    }
    None
}

// ---------------------------------------------------------------- 数据报分流

/// relay 信封解析结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RelayEnvelope<'a> {
    /// true = 0x90 入站（relay→peer）；false = 0x10 出站。
    pub inbound: bool,
    pub tag: u32,
    pub inner: &'a [u8],
}

/// 若首字节是 relay 信封（0x10/0x90），剥掉 5B 包头。
pub fn parse_relay_envelope(buf: &[u8]) -> Option<RelayEnvelope<'_>> {
    if buf.len() < RELAY_ENVELOPE_LEN {
        return None;
    }
    let inbound = match buf[0] {
        RELAY_ENVELOPE_OUT => false,
        RELAY_ENVELOPE_IN => true,
        _ => return None,
    };
    let tag = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]);
    Some(RelayEnvelope {
        inbound,
        tag,
        inner: &buf[RELAY_ENVELOPE_LEN..],
    })
}

/// 写 relay 出站信封：0x10 | tag(4) | inner。
pub fn wrap_relay_envelope(tag: u32, inner: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(RELAY_ENVELOPE_LEN + inner.len());
    out.push(RELAY_ENVELOPE_OUT);
    out.extend_from_slice(&tag.to_le_bytes());
    out.extend_from_slice(inner);
}

/// 分流结果：媒体层只处理 Media/Fec/Feedback，v1 控制包交回可靠层。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Datagram<'a> {
    /// v1 可靠 UDP 包（0x01..0x7F），交给 UdpConn。
    Control(&'a [u8]),
    Media(MediaPacket<'a>),
    Fec(FecPacket<'a>),
    Feedback(MediaFeedback),
    /// 未知/非法：丢当前包、继续，不断连。
    Ignore(u8),
}

/// 直连/relay 数据报分流（先剥 relay 信封，再按内层 kind）。
///
/// 0x80..0x8F 是 v2；0x01..0x7F 是 v1 可靠 UDP；其余丢弃。
/// 注意 CONTROL 返回的是 **kind 之后的内层 v1 可靠包**。
pub fn classify_datagram(buf: &[u8]) -> Datagram<'_> {
    let inner = match parse_relay_envelope(buf) {
        Some(env) => env.inner,
        None => buf,
    };
    let Some(&kind) = inner.first() else {
        return Datagram::Ignore(0);
    };
    match kind {
        datagram::MEDIA_VIDEO | datagram::MEDIA_PATCH => match MediaPacket::decode(inner) {
            Ok(packet) => Datagram::Media(packet),
            Err(_) => Datagram::Ignore(kind),
        },
        datagram::MEDIA_FEC => match FecPacket::decode(inner) {
            Ok(packet) => Datagram::Fec(packet),
            Err(_) => Datagram::Ignore(kind),
        },
        datagram::MEDIA_FEEDBACK => match MediaFeedback::decode(inner) {
            Ok(feedback) => Datagram::Feedback(feedback),
            Err(_) => Datagram::Ignore(kind),
        },
        datagram::CONTROL => Datagram::Control(&inner[1..]),
        k if (0x01..=0x7f).contains(&k) => Datagram::Control(inner),
        other => Datagram::Ignore(other),
    }
}

/// 帧 deadline（毫秒）：max(2*frame_interval, 40 + rtt/2 + jitter)，jitter 上限 50ms。
pub fn frame_deadline_ms(fps: u16, rtt_ms: u32, jitter_ms: u32) -> u32 {
    let fps = fps.max(1);
    let interval = 1000 / u32::from(fps);
    let jitter = jitter_ms.min(50);
    (2 * interval).max(40 + rtt_ms / 2 + jitter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Message;

    fn caps_v2() -> MediaCaps {
        MediaCaps {
            features_ext: media_feature::REQUIRED
                | media_feature::FEC_XOR
                | media_feature::SESSION_CLOCK
                | media_feature::CONTENT_HINT,
            codec_mask_ext: media_codec::BLOCKS | media_codec::H264 | media_codec::HEVC,
            max_width: 1920,
            max_height: 1080,
            max_refresh_hz: 120,
            flags: media_flags::FEC | media_flags::CC | media_flags::PATCH,
            max_bitrate_kbps: 20_000,
            min_bitrate_kbps: 1_000,
            fec_max_pct: 30,
            max_fps: 120,
        }
    }

    fn packet<'a>(
        payload: &'a [u8],
        frame_bytes: u32,
        frag_index: u16,
        frag_count: u16,
    ) -> MediaPacket<'a> {
        let start = usize::from(frag_index) * MEDIA_PAYLOAD_MAX;
        let end = start + payload.len();
        let _ = end;
        MediaPacket {
            kind: datagram::MEDIA_VIDEO,
            flags: 0,
            media_id: 7,
            frame_id: 33,
            base_frame_id: 0,
            frag_index,
            frag_count,
            frame_bytes,
            capture_ts_us: 1_000_000,
            send_ts_us: 1_100_000,
            fec_m: 0,
            payload,
        }
    }

    #[test]
    fn media_caps_wire_layout_is_24_bytes_le() {
        let caps = caps_v2();
        let wire = caps.wire_bytes();
        assert_eq!(wire.len(), MediaCaps::WIRE_LEN);
        let hex: String = wire.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, "f70000001f00800738047858204e0000e80300001e007800");
        assert_eq!(MediaCaps::from_payload(&wire).expect("decode"), caps);
        assert_eq!(caps.refresh_hz(), 120);
        assert_eq!(caps.fps_cap(), 120);
        assert!(caps.patch_layer_ok());
        assert_eq!(
            MediaCaps {
                max_fps: 0,
                max_refresh_hz: 0,
                ..caps
            }
            .fps_cap(),
            60
        );
    }

    #[test]
    fn media_caps_rejects_bad_limits() {
        let mut caps = caps_v2();
        caps.fec_max_pct = 51;
        assert!(caps.validate().is_err());
        caps.fec_max_pct = 10;
        caps.max_fps = 241;
        assert!(caps.validate().is_err());
        caps.max_fps = 60;
        caps.max_refresh_hz = 90;
        assert!(caps.validate().is_err());
    }

    #[test]
    fn media_message_roundtrip() {
        let caps = caps_v2();
        let media_caps = Message::MediaCaps(caps);
        let bytes = media_caps.encode();
        assert_eq!(bytes[0], crate::message::MSG_MEDIA_CAPS);
        assert_eq!(bytes.len(), 1 + MediaCaps::WIRE_LEN);
        assert_eq!(Message::decode(&bytes).expect("decode"), media_caps);

        let req = Message::KeyframeRequest(KeyframeRequest {
            reason: keyframe_reason::LOSS,
            base_frame_id: 42,
        });
        let bytes = req.encode();
        assert_eq!(Message::decode(&bytes).expect("decode"), req);

        let clock = Message::ClockSync(ClockSync::request(9, 1234));
        let bytes = clock.encode();
        assert_eq!(Message::decode(&bytes).expect("decode"), clock);

        let hint = Message::ContentHint(ContentHint {
            display_hz: 120,
            preferred_fps: 60,
            max_decode_fps: 120,
            flags: content_flags::TEXT_FIRST | content_flags::YUV444_FIRST,
        });
        let bytes = hint.encode();
        assert_eq!(bytes.len(), 1 + ContentHint::WIRE_LEN);
        assert_eq!(Message::decode(&bytes).expect("decode"), hint);

        let control = Message::MediaControl(MediaControl {
            kind: media_control_kind::BITRATE,
            value: 8_000_000,
        });
        let bytes = control.encode();
        assert_eq!(Message::decode(&bytes).expect("decode"), control);
    }

    #[test]
    fn negotiate_requires_all_four_bits_and_codecs() {
        let local = caps_v2();
        let mut peer = caps_v2();
        assert!(NegotiatedMedia::negotiate(&local, &peer, 0, None).is_some());

        peer.features_ext &= !media_feature::LATEST_WINS;
        assert!(NegotiatedMedia::negotiate(&local, &peer, 0, None).is_none());

        let mut peer = caps_v2();
        peer.codec_mask_ext = media_codec::LOSSLESS | media_codec::JPEG;
        assert!(
            NegotiatedMedia::negotiate(&local, &peer, 0, None).is_none(),
            "没有视频编码不能启动 v2 媒体"
        );

        let mut peer = caps_v2();
        peer.codec_mask_ext = media_codec::H264;
        assert!(
            NegotiatedMedia::negotiate(&local, &peer, 0, None).is_none(),
            "没有块编码不能启动 v2 媒体"
        );

        let mut peer = caps_v2();
        peer.features_ext &= !media_feature::PATCH_LAYER;
        assert!(NegotiatedMedia::negotiate(&local, &peer, 0, None).is_none());
    }

    #[test]
    fn negotiate_takes_conservative_limits() {
        let local = MediaCaps {
            max_width: 0,
            max_height: 2160,
            max_refresh_hz: 144,
            max_bitrate_kbps: 0,
            min_bitrate_kbps: 500,
            fec_max_pct: 20,
            max_fps: 0,
            flags: media_flags::YUV444,
            codec_mask_ext: media_codec::BLOCKS | media_codec::H264 | media_codec::H264_444,
            ..caps_v2()
        };
        let peer = MediaCaps {
            max_width: 1280,
            max_height: 720,
            max_refresh_hz: 60,
            max_bitrate_kbps: 50_000,
            min_bitrate_kbps: 0,
            fec_max_pct: 10,
            max_fps: 30,
            flags: media_flags::YUV444,
            codec_mask_ext: media_codec::LOSSLESS | media_codec::RAW | media_codec::H264,
            ..caps_v2()
        };
        let hint = ContentHint {
            display_hz: 120,
            preferred_fps: 120,
            max_decode_fps: 90,
            flags: 0,
        };
        let n = NegotiatedMedia::negotiate(&local, &peer, 60, Some(&hint)).expect("negotiate");
        assert_eq!(n.max_width, 1280);
        assert_eq!(n.max_height, 720);
        assert_eq!(n.max_refresh_hz, 60);
        assert_eq!(n.max_bitrate_kbps, 50_000);
        assert_eq!(n.min_bitrate_kbps, 500);
        assert_eq!(n.fec_max_pct, 10);
        assert_eq!(n.max_fps, 30, "max_fps 取 min(60 归一, 30, 90, v1 60)");
        assert_eq!(
            n.codec_mask,
            media_codec::LOSSLESS | media_codec::RAW | media_codec::H264
        );
        assert!(!n.yuv444(), "对端未声明 4:4:4 codec 时不得启用");
        assert_eq!(n.preferred_video_codec(), Some(VideoCodec::H264));
        assert_eq!(n.block_codecs(), media_codec::LOSSLESS | media_codec::RAW);
    }

    #[test]
    fn negotiate_444_requires_flag_and_codec() {
        let mut local = caps_v2();
        local.codec_mask_ext |= media_codec::HEVC_444;
        local.flags |= media_flags::YUV444;
        let mut peer = local;
        peer.codec_mask_ext &= !media_codec::HEVC_444;
        let n = NegotiatedMedia::negotiate(&local, &peer, 0, None).expect("negotiate");
        assert!(!n.yuv444(), "缺少 4:4:4 codec 位时不得启用");
        let both = NegotiatedMedia::negotiate(&local, &local, 0, None).expect("negotiate");
        assert!(both.yuv444(), "双方都声明 codec+flag 时启用 4:4:4");
        let mut peer2 = local;
        peer2.flags = 0;
        let n = NegotiatedMedia::negotiate(&local, &peer2, 0, None).expect("negotiate");
        assert!(!n.yuv444(), "flags 未声明时不得启用");
    }

    #[test]
    fn media_packet_roundtrip_and_frag_rules() {
        let frame_bytes = (MEDIA_PAYLOAD_MAX as u32) * 2 + 10;
        assert_eq!(frag_count_for(frame_bytes), Some(3));
        let mut first = vec![0x11u8; MEDIA_PAYLOAD_MAX];
        first[0] = 0xAA;
        let p0 = packet(&first, frame_bytes, 0, 3);
        let wire = p0.encode().expect("encode");
        assert_eq!(wire.len(), MediaPacket::HEADER_LEN + MEDIA_PAYLOAD_MAX);
        let decoded = MediaPacket::decode(&wire).expect("decode");
        assert_eq!(decoded, p0);

        let last = vec![0x22u8; 10];
        let p2 = packet(&last, frame_bytes, 2, 3);
        let wire = p2.encode().expect("encode");
        assert_eq!(wire.len(), MediaPacket::HEADER_LEN + 10);
        assert_eq!(MediaPacket::decode(&wire).expect("decode"), p2);
        assert_eq!(frag_len(frame_bytes, 3, 2), Some(10));
        assert_eq!(frag_len(frame_bytes, 3, 0), Some(MEDIA_PAYLOAD_MAX));
        assert!(matches!(frag_len(frame_bytes, 2, 0), None));
    }

    #[test]
    fn media_packet_rejects_bad_fragments() {
        let frame_bytes = (MEDIA_PAYLOAD_MAX as u32) * 2 + 10;
        let mut short = vec![0u8; 100];
        let mut bad = packet(&short, frame_bytes, 0, 3);
        assert!(bad.validate().is_err(), "非最后一片必须填满 1155B");
        short.resize(MEDIA_PAYLOAD_MAX, 0);
        bad = packet(&short, frame_bytes, 0, 3);

        // frag_count 与 ceil(frame_bytes/1155) 不一致
        let mut mismatched = bad;
        mismatched.frag_count = 4;
        assert!(mismatched.validate().is_err());

        // 视频 base_frame_id 必须 0
        let mut video_base = bad;
        video_base.base_frame_id = 5;
        assert!(video_base.validate().is_err());

        // 补丁 base_frame_id 必须非 0
        let mut patch_zero = bad;
        patch_zero.kind = datagram::MEDIA_PATCH;
        assert!(patch_zero.validate().is_err());

        // ANCHOR 必须同时 KEY
        let mut anchor = bad;
        anchor.flags = packet_flags::ANCHOR;
        assert!(anchor.validate().is_err());
        anchor.flags = packet_flags::ANCHOR | packet_flags::KEY;
        assert!(anchor.validate().is_ok());

        // v2.0 不允许 ENCRYPTED
        let mut encrypted = bad;
        encrypted.flags = packet_flags::ENCRYPTED;
        assert!(encrypted.validate().is_err());

        // media_id / frame_id 非 0
        let mut zero_media = bad;
        zero_media.media_id = 0;
        assert!(zero_media.validate().is_err());
        let mut zero_frame = bad;
        zero_frame.frame_id = 0;
        assert!(zero_frame.validate().is_err());
    }

    #[test]
    fn media_packet_decode_rejects_reserved_and_trailing() {
        let payload = vec![1u8; 20];
        let pkt = packet(&payload, 20, 0, 1);
        let mut wire = pkt.encode().expect("encode");
        // reserved u16 位于 42..44
        wire[42] = 1;
        assert!(MediaPacket::decode(&wire).is_err());

        let mut wire = pkt.encode().expect("encode");
        wire.push(0xFF);
        assert!(MediaPacket::decode(&wire).is_err());

        let mut truncated = pkt.encode().expect("encode");
        truncated.truncate(MediaPacket::HEADER_LEN - 1);
        assert!(MediaPacket::decode(&truncated).is_err());
    }

    #[test]
    fn fec_block_count_matches_spec() {
        assert_eq!(fec_blocks_for(100, 10, 30, false), 10);
        assert_eq!(fec_blocks_for(10, 10, 30, false), 1);
        assert_eq!(fec_blocks_for(3, 10, 30, false), 0, "n<4 非关键帧不发 FEC");
        assert_eq!(fec_blocks_for(3, 10, 30, true), 1, "关键帧可为小帧启 FEC");
        assert_eq!(fec_blocks_for(1, 10, 30, true), 0);
        assert_eq!(fec_blocks_for(100, 30, 0, false), 0, "fec_max=0 禁用 FEC");
        assert_eq!(fec_blocks_for(1000, 50, 50, false), 256, "块数上限 256");
        assert_eq!(fec_blocks_for(100, 5, 10, false), 5);
    }

    #[test]
    fn fec_parity_recovers_one_lost_fragment() {
        let frame_bytes = (MEDIA_PAYLOAD_MAX as u32) * 5 + 77;
        let count = frag_count_for(frame_bytes).expect("frags");
        assert_eq!(count, 6);
        let payload: Vec<u8> = (0..frame_bytes).map(|i| (i % 251) as u8).collect();
        let fec_m = 2;
        assert_eq!(fec_block_count(count, fec_m, 0), Some(3));
        assert_eq!(fec_block_count(count, fec_m, 1), Some(3));
        assert_eq!(fec_block_members(count, fec_m, 0), vec![0, 2, 4]);
        assert_eq!(fec_block_members(count, fec_m, 1), vec![1, 3, 5]);

        let parity0 = fec_build_parity(&payload, frame_bytes, count, fec_m, 0).expect("parity");
        assert_eq!(
            parity0.len(),
            fec_parity_len(frame_bytes, count, fec_m, 0).expect("len"),
            "块内最大片长"
        );
        let missing: u16 = 2;
        let present: Vec<(u16, &[u8])> = fec_block_members(count, fec_m, 0)
            .into_iter()
            .filter(|i| *i != missing)
            .map(|i| {
                (
                    i,
                    frag_payload(&payload, frame_bytes, i, count).expect("frag"),
                )
            })
            .collect();
        let recovered = fec_recover(&parity0, frame_bytes, count, fec_m, 0, &present, missing)
            .expect("recover");
        assert_eq!(
            recovered.as_slice(),
            frag_payload(&payload, frame_bytes, missing, count).expect("orig")
        );

        // 丢失片不在该块 → 不恢复
        assert!(fec_recover(&parity0, frame_bytes, count, fec_m, 0, &present, 1).is_none());
    }

    #[test]
    fn feedback_roundtrip_and_negative_gradient() {
        let feedback = MediaFeedback {
            flags: feedback_flags::RECOVERING | feedback_flags::DEGRADED,
            feedback_seq: 12,
            media_id: 7,
            frame_id: 90,
            highest_seen: 95,
            recv_bytes: 1 << 40,
            recv_bitrate_bps: 7_800_000,
            delay_gradient_us: -12_500,
            loss_permille: 250,
            fec_recovered: 3,
            decode_ms: 4,
            present_ms: 2,
            display_hz: 120,
            target_fps: 60,
            fec_observed_pct: 10,
            late_drop: 1,
        };
        let wire = feedback.encode().expect("encode");
        assert_eq!(wire.len(), FEEDBACK_LEN);
        let decoded = MediaFeedback::decode(&wire).expect("decode");
        assert_eq!(decoded, feedback);
        assert!(decoded.recovering());
        assert!(decoded.degraded());
        assert!(!decoded.keyframe_missing());

        let mut bad = feedback;
        bad.loss_permille = 1001;
        assert!(bad.validate().is_err());
        assert!(MediaFeedback::decode(&wire[..FEEDBACK_LEN - 1]).is_err());
        let mut zero_media = feedback;
        zero_media.media_id = 0;
        assert!(zero_media.validate().is_err());
    }

    #[test]
    fn clock_sync_sample_and_offset() {
        let request = ClockSync::request(3, 1_000);
        let wire = request.wire_bytes();
        assert_eq!(wire.len(), ClockSync::WIRE_LEN);
        assert_eq!(ClockSync::from_payload(&wire).expect("decode"), request);

        let response = request.response(1_100, 1_150).with_t3(1_200);
        let sample = response.sample().expect("sample");
        assert_eq!(sample.rtt_us, 150);
        assert_eq!(sample.offset_us, 25);
        assert!(ClockSync::request(3, 1_000).sample().is_none());
        assert_eq!(e2e_ms(10_000, 25, 10_500), Some(0.525));
        assert_eq!(e2e_ms(10_000, 25, 9_000), None);

        let samples = [
            ClockSample {
                rtt_us: 5_000,
                offset_us: 900,
            },
            ClockSample {
                rtt_us: 100,
                offset_us: 1_000,
            },
            ClockSample {
                rtt_us: 800,
                offset_us: 1_100,
            },
        ];
        let offset = clock_offset_from_samples(&samples).expect("offset");
        assert!((offset - 1_010).abs() <= 20, "offset={offset}");
        assert_eq!(clock_offset_from_samples(&[]), None);
    }

    #[test]
    fn patch_blob_roundtrip_and_inner_dim_check() {
        let lossless = [0u8, 64, 0, 32, 0, 0xAB];
        // lrc-codec JPEG 块：quality(1)+w(2)+h(2)+基线 JPEG
        let jpeg = [
            0x55u8, 0x40, 0x00, 0x20, 0x00, 0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x20,
            0x00, 0x40, 0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9,
        ];
        let raw = vec![0x55u8; 2 * 2 * 4];
        let tiles = [
            PatchTile {
                idx: 0,
                codec: crate::codec_tag::LOSSLESS,
                w: 64,
                h: 32,
                data: &lossless,
            },
            PatchTile {
                idx: 17,
                codec: crate::codec_tag::JPEG,
                w: 64,
                h: 32,
                data: &jpeg,
            },
            PatchTile {
                idx: 999,
                codec: crate::codec_tag::RAW,
                w: 2,
                h: 2,
                data: &raw,
            },
        ];
        let blob = encode_patch_blob(&tiles).expect("encode");
        let decoded = decode_patch_blob(&blob).expect("decode");
        assert_eq!(decoded.len(), 3);
        assert_eq!(decoded[0].idx, 0);
        assert_eq!(decoded[1].idx, 17);
        assert_eq!(decoded[2].data, raw.as_slice());

        // w/h 与内部头不一致 → 整块丢弃
        let bad = [PatchTile {
            idx: 0,
            codec: crate::codec_tag::LOSSLESS,
            w: 32,
            h: 64,
            data: &lossless,
        }];
        assert!(encode_patch_blob(&bad).is_err());
        assert!(
            decode_patch_blob(&encode_patch_blob(&tiles).expect("encode")[..blob.len() - 1])
                .is_err()
        );
    }

    #[test]
    fn frame_id_wraparound_compare() {
        assert!(frame_id_newer(5, 0xFFFF_FFFF));
        assert!(!frame_id_newer(0xFFFF_FFFF, 5));
        assert!(!frame_id_newer(7, 7));
        assert_eq!(frame_id_cmp(0, 0x8000_0000), core::cmp::Ordering::Less);
    }

    #[test]
    fn media_id_from_nonce_is_nonzero() {
        let mut nonce = [0u8; 16];
        assert_eq!(media_id_from_nonce(&nonce), 1);
        nonce[0] = 0x04;
        nonce[1] = 0x03;
        nonce[2] = 0x02;
        nonce[3] = 0x01;
        assert_eq!(media_id_from_nonce(&nonce), 0x0102_0304);
    }

    #[test]
    fn datagram_classify_direct_and_relay() {
        let payload = vec![9u8; 32];
        let pkt = packet(&payload, 32, 0, 1);
        let wire = pkt.encode().expect("encode");
        match classify_datagram(&wire) {
            Datagram::Media(p) => assert_eq!(p.frame_id, 33),
            other => panic!("unexpected {other:?}"),
        }

        // v1 可靠包原样交给控制层
        let control = [0x01u8, 2, 3, 4];
        match classify_datagram(&control) {
            Datagram::Control(inner) => assert_eq!(inner, &control[..]),
            other => panic!("unexpected {other:?}"),
        }
        // 0x80 CONTROL 剥掉外层 kind
        let mut wrapped_control = vec![datagram::CONTROL];
        wrapped_control.extend_from_slice(&control);
        match classify_datagram(&wrapped_control) {
            Datagram::Control(inner) => assert_eq!(inner, &control[..]),
            other => panic!("unexpected {other:?}"),
        }

        // relay 信封必须先剥 5B
        let mut envelope = Vec::new();
        wrap_relay_envelope(0xABCD, &wire, &mut envelope);
        assert_eq!(envelope[0], RELAY_ENVELOPE_OUT);
        let parsed = parse_relay_envelope(&envelope).expect("envelope");
        assert!(!parsed.inbound);
        assert_eq!(parsed.tag, 0xABCD);
        assert_eq!(parsed.inner, wire.as_slice());
        match classify_datagram(&envelope) {
            Datagram::Media(p) => assert_eq!(p.frame_id, 33),
            other => panic!("unexpected {other:?}"),
        }

        // 入站信封
        let mut inbound = Vec::new();
        inbound.push(RELAY_ENVELOPE_IN);
        inbound.extend_from_slice(&0x11u32.to_le_bytes());
        inbound.extend_from_slice(&wire);
        let parsed = parse_relay_envelope(&inbound).expect("envelope");
        assert!(parsed.inbound);

        // 未知 kind 丢弃
        assert!(matches!(classify_datagram(&[0xF0]), Datagram::Ignore(0xF0)));
        assert!(matches!(classify_datagram(&[]), Datagram::Ignore(0)));
        // 非法媒体包丢弃
        let mut bad = wire.clone();
        bad[0] = datagram::MEDIA_VIDEO;
        bad.truncate(10);
        assert!(matches!(classify_datagram(&bad), Datagram::Ignore(_)));
    }

    #[test]
    fn deadline_formula() {
        assert_eq!(frame_deadline_ms(60, 0, 0), 40);
        assert_eq!(frame_deadline_ms(1, 100, 0), 2000);
        assert_eq!(frame_deadline_ms(120, 40, 200), 110);
    }
}
