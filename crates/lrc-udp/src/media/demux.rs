//! UDP/TCP 首字节分流（spec/REALTIME-MEDIA.md §5.3）。
//!
//! 直连 UDP：第一个字节是 kind。0x80..0x8F 是 v2（CONTROL/MEDIA/FEC/FEEDBACK）；
//! 0x01..0x7F 是 v1 可靠 UDP（交给 UdpConn）；0x10/0x90 是 relay 信封，必须先剥 5B。
//! TCP 阶段 A：u32 len | message；阶段 B：u8 kind | u32 len | payload。

use lrc_proto::media::{
    classify_datagram, Datagram, FecPacket, MediaFeedback, MediaPacket, MEDIA_DATAGRAM_MAX,
};

/// 发往 relay 时的路径：直连不加信封，relay 加 5B 出站信封。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendPath {
    Direct,
    Relay { tag: u32 },
}

impl SendPath {
    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => "direct_udp",
            Self::Relay { .. } => "relay_udp",
        }
    }

    /// 按路径封装内层数据报；out 会被清空。
    pub fn wrap(self, inner: &[u8], out: &mut Vec<u8>) {
        match self {
            Self::Direct => {
                out.clear();
                out.extend_from_slice(inner);
            }
            Self::Relay { tag } => lrc_proto::media::wrap_relay_envelope(tag, inner, out),
        }
    }
}

/// 分流后的数据报。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Demux<'a> {
    /// v1 可靠 UDP 包（交给 UdpConn）；relay 信封已剥掉。
    Control(&'a [u8]),
    Media(MediaPacket<'a>),
    Fec(FecPacket<'a>),
    Feedback(MediaFeedback),
    /// 未知/非法：丢当前包、继续，不断连。
    Ignore {
        kind: u8,
    },
}

impl<'a> Demux<'a> {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Control(_) => "control",
            Self::Media(_) => "media",
            Self::Fec(_) => "fec",
            Self::Feedback(_) => "feedback",
            Self::Ignore { .. } => "ignore",
        }
    }
}

/// demux 计数（--stats 用）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DemuxStats {
    pub control: u64,
    pub media: u64,
    pub fec: u64,
    pub feedback: u64,
    pub ignored: u64,
    pub relay_stripped: u64,
}

/// 有状态的 demux：负责 relay 信封剥离与统计。
#[derive(Debug, Default)]
pub struct MediaDemux {
    stats: DemuxStats,
}

impl MediaDemux {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> DemuxStats {
        self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = DemuxStats::default();
    }

    /// 入站数据报分流。0x10/0x90 只代表 relay 入站，必须剥 5B 再按内层 kind 分。
    pub fn split<'a>(&mut self, buf: &'a [u8]) -> Demux<'a> {
        if lrc_proto::media::parse_relay_envelope(buf).is_some() {
            self.stats.relay_stripped = self.stats.relay_stripped.saturating_add(1);
        }
        match classify_datagram(buf) {
            Datagram::Control(inner) => {
                self.stats.control = self.stats.control.saturating_add(1);
                Demux::Control(inner)
            }
            Datagram::Media(packet) => {
                self.stats.media = self.stats.media.saturating_add(1);
                Demux::Media(packet)
            }
            Datagram::Fec(packet) => {
                self.stats.fec = self.stats.fec.saturating_add(1);
                Demux::Fec(packet)
            }
            Datagram::Feedback(feedback) => {
                self.stats.feedback = self.stats.feedback.saturating_add(1);
                Demux::Feedback(feedback)
            }
            Datagram::Ignore(kind) => {
                self.stats.ignored = self.stats.ignored.saturating_add(1);
                Demux::Ignore { kind }
            }
        }
    }
}

/// 数据报是否会进入 v2 媒体层（含 relay 信封内的媒体包）。
pub fn is_v2_datagram(buf: &[u8]) -> bool {
    let inner = match lrc_proto::media::parse_relay_envelope(buf) {
        Some(env) => env.inner,
        None => buf,
    };
    inner
        .first()
        .is_some_and(|kind| lrc_proto::media::datagram::is_v2(*kind))
}

// ---------------------------------------------------------------- TCP framing

/// TCP 阶段 B 单条消息上限（与 v1 一致）。
pub const MAX_TCP_MESSAGE: usize = 8 * 1024 * 1024;

/// TCP v2：u8 kind | u32 len | payload。kind 必须是 0x80..=0x8F。
pub fn frame_tcp_v2(kind: u8, payload: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
    if !lrc_proto::media::datagram::is_v2(kind) {
        return Err("TCP v2 framing: kind 必须是 0x80..=0x8F");
    }
    if payload.len() > MAX_TCP_MESSAGE {
        return Err("TCP v2 framing: payload 超过上限");
    }
    if lrc_proto::media::datagram::is_media(kind) && payload.len() > MEDIA_DATAGRAM_MAX {
        return Err("TCP v2 framing: 媒体包超过 1200B（按 1155B 分片）");
    }
    out.clear();
    out.reserve(5 + payload.len());
    out.push(kind);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

/// 解析 TCP v2 帧；返回 (kind, payload, 消耗字节数)。长度非法/不完整返回 None。
pub fn parse_tcp_v2(buf: &[u8]) -> Option<(u8, &[u8], usize)> {
    if buf.len() < 5 {
        return None;
    }
    let kind = buf[0];
    if !lrc_proto::media::datagram::is_v2(kind) {
        return None;
    }
    let len = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    if len > MAX_TCP_MESSAGE {
        return None;
    }
    let end = 5usize.checked_add(len)?;
    if buf.len() < end {
        return None;
    }
    Some((kind, &buf[5..end], end))
}

/// TCP 阶段 A（v1）：u32 len | message。
pub fn frame_tcp_v1(payload: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
    if payload.len() > MAX_TCP_MESSAGE {
        return Err("TCP v1 framing: payload 超过上限");
    }
    out.clear();
    out.reserve(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_proto::media::{
        datagram, packet_flags, FecPacket, MediaCaps, MediaFeedback, MediaPacket, NegotiatedMedia,
    };

    fn video_packet() -> Vec<u8> {
        let payload = vec![0xABu8; 32];
        MediaPacket {
            kind: datagram::MEDIA_VIDEO,
            flags: packet_flags::KEY,
            media_id: 7,
            frame_id: 3,
            base_frame_id: 0,
            frag_index: 0,
            frag_count: 1,
            frame_bytes: 32,
            capture_ts_us: 10,
            send_ts_us: 20,
            fec_m: 0,
            payload: &payload,
        }
        .encode()
        .expect("encode")
    }

    fn feedback() -> MediaFeedback {
        MediaFeedback {
            flags: 0,
            feedback_seq: 1,
            media_id: 7,
            frame_id: 3,
            highest_seen: 3,
            recv_bytes: 32,
            recv_bitrate_bps: 1000,
            delay_gradient_us: 0,
            loss_permille: 0,
            fec_recovered: 0,
            decode_ms: 1,
            present_ms: 1,
            display_hz: 60,
            target_fps: 60,
            fec_observed_pct: 0,
            late_drop: 0,
        }
    }

    #[test]
    fn direct_split_media_fec_feedback_control() {
        let mut demux = MediaDemux::new();
        // v1 可靠包原样
        let v1 = [0x01u8, 9, 9, 9];
        assert!(matches!(demux.split(&v1), Demux::Control(inner) if inner == &v1[..]));

        // 0x80 CONTROL 外层剥掉
        let mut control = vec![datagram::CONTROL];
        control.extend_from_slice(&v1);
        assert!(matches!(demux.split(&control), Demux::Control(inner) if inner == &v1[..]));

        let video = video_packet();
        assert!(matches!(demux.split(&video), Demux::Media(p) if p.frame_id == 3));

        // FEC 头
        let parity = [1u8; 64];
        let fec = FecPacket {
            kind: datagram::MEDIA_FEC,
            media_kind: datagram::MEDIA_VIDEO,
            media_id: 7,
            frame_id: 3,
            block_start: 0,
            block_count: 1,
            parity_index: 0,
            fec_m: 1,
            send_ts_us: 20,
            payload: &parity,
        }
        .encode()
        .expect("fec encode");
        assert!(matches!(demux.split(&fec), Demux::Fec(p) if p.fec_m == 1));

        let fb = feedback().encode().expect("feedback");
        assert!(matches!(demux.split(&fb), Demux::Feedback(f) if f.media_id == 7));

        // 未知 kind 丢弃
        assert!(matches!(demux.split(&[0xF0]), Demux::Ignore { kind: 0xF0 }));
        assert!(matches!(demux.split(&[]), Demux::Ignore { kind: 0 }));
        // 非法媒体包丢弃，不断连
        assert!(matches!(
            demux.split(&[0x81, 0x00]),
            Demux::Ignore { kind: 0x81 }
        ));

        let stats = demux.stats();
        assert_eq!(stats.control, 2);
        assert_eq!(stats.media, 1);
        assert_eq!(stats.fec, 1);
        assert_eq!(stats.feedback, 1);
        assert_eq!(stats.ignored, 3);
    }

    #[test]
    fn relay_envelope_is_stripped_before_kind() {
        let mut demux = MediaDemux::new();
        let video = video_packet();
        let mut out = Vec::new();
        SendPath::Relay { tag: 0x1234 }.wrap(&video, &mut out);
        assert_eq!(out[0], lrc_proto::media::RELAY_ENVELOPE_OUT);
        assert!(is_v2_datagram(&out));
        match demux.split(&out) {
            Demux::Media(p) => assert_eq!(p.frame_id, 3),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(demux.stats().relay_stripped, 1);
        SendPath::Direct.wrap(&video, &mut out);
        assert_eq!(out, video);
        assert_eq!(SendPath::Direct.label(), "direct_udp");
        assert_eq!(SendPath::Relay { tag: 0 }.label(), "relay_udp");
    }

    #[test]
    fn tcp_v2_framing_roundtrip_and_limits() {
        let video = video_packet();
        let mut out = Vec::new();
        frame_tcp_v2(datagram::MEDIA_VIDEO, &video, &mut out).expect("frame");
        assert_eq!(&out[..1], &[datagram::MEDIA_VIDEO]);
        let (kind, payload, used) = parse_tcp_v2(&out).expect("parse");
        assert_eq!(kind, datagram::MEDIA_VIDEO);
        assert_eq!(payload, video.as_slice());
        assert_eq!(used, out.len());
        assert!(parse_tcp_v2(&out[..4]).is_none());
        assert!(parse_tcp_v2(&out[..out.len() - 1]).is_none());

        // kind 必须是 v2 命名空间
        let mut bad = Vec::new();
        assert!(frame_tcp_v2(0x01, &video, &mut bad).is_err());
        // 媒体包超过 1200B 拒绝（按 1155B 分片）
        let oversized = vec![0u8; MEDIA_DATAGRAM_MAX + 1];
        assert!(frame_tcp_v2(datagram::MEDIA_VIDEO, &oversized, &mut bad).is_err());
        // CONTROL 允许较大 payload
        let control = vec![0u8; 4096];
        frame_tcp_v2(datagram::CONTROL, &control, &mut bad).expect("control frame");
    }

    #[test]
    fn tcp_v1_framing_unchanged() {
        let mut out = Vec::new();
        frame_tcp_v1(&[1, 2, 3], &mut out).expect("frame");
        assert_eq!(out, vec![3, 0, 0, 0, 1, 2, 3]);
    }

    #[test]
    fn negotiation_and_media_caps_available_to_udp_layer() {
        // 防止 lrc-udp 与 lrc-proto::media 的接口漂移：这里用到协商结果做一次 sanity check。
        let caps = MediaCaps {
            features_ext: lrc_proto::media::media_feature::REQUIRED,
            codec_mask_ext: lrc_proto::media::media_codec::H264
                | lrc_proto::media::media_codec::LOSSLESS,
            ..MediaCaps::default()
        };
        let n = NegotiatedMedia::negotiate(&caps, &caps, 60, None).expect("negotiate");
        assert_eq!(n.max_fps, 60);
    }
}
