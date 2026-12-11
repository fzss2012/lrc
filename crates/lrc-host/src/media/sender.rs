//! Host 侧发送准备：共享 frame_id 序列、1155B 分片、FEC parity、有界发送队列（§6.5）。
//!
//! 这里只生成待发送的字节（不发 socket、不做真实 pacing）。每个媒体包的 send_ts_us
//! 在 5ms 窗口内按分片平滑分布，供上层令牌桶/线路直接使用。

use std::collections::VecDeque;
use std::fmt;

use lrc_proto::media::{
    datagram, fec_block_count, fec_blocks_for, fec_build_parity, frag_count_for, frag_payload,
    packet_flags, FecPacket, MediaPacket, MAX_MEDIA_FRAME,
};
use lrc_proto::ProtoError;

/// pacing 窗口（§6.5：5ms 窗口）。
pub const PACING_WINDOW_US: u64 = 5_000;
/// 媒体队列上限（§6.5：≤2 帧）。
pub const QUEUE_CAPACITY: usize = 2;
/// keyframe 的 FEC 额外加成（§6.5：+5%，由 fec_max_pct 截断）。
pub const KEYFRAME_FEC_BONUS_PCT: u16 = 5;

/// 发送准备错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// 空载荷不构成有效媒体帧。
    Empty,
    /// AU/blob 超过 8MiB。
    TooLarge { bytes: usize, max: usize },
    /// 补丁必须携带非 0 base_frame_id。
    InvalidBaseFrameId,
    /// 线格式编码失败（内部错误）。
    Encode(ProtoError),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SendError::Empty => write!(f, "send: 空载荷"),
            SendError::TooLarge { bytes, max } => {
                write!(f, "send: AU {bytes}B 超过上限 {max}B")
            }
            SendError::InvalidBaseFrameId => write!(f, "send: 补丁 base_frame_id 不能为 0"),
            SendError::Encode(e) => write!(f, "send: 编码失败 {e}"),
        }
    }
}

impl std::error::Error for SendError {}

impl From<ProtoError> for SendError {
    fn from(e: ProtoError) -> Self {
        SendError::Encode(e)
    }
}

/// 一帧已准备好的线上数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingFrame {
    pub media_id: u32,
    /// 0x81 视频 / 0x82 补丁。
    pub kind: u8,
    pub frame_id: u32,
    pub keyframe: bool,
    pub anchor: bool,
    pub base_frame_id: u32,
    pub capture_ts_us: u64,
    pub send_ts_us: u64,
    /// 按发送顺序排列的完整数据报（MediaPacket 分片在前，FEC parity 在后）。
    pub packets: Vec<Vec<u8>>,
    /// 末尾 FEC parity 包数量。
    pub fec_parity: usize,
    /// 所有数据报的线上字节数。
    pub bytes: usize,
}

impl OutgoingFrame {
    pub fn media_packet_count(&self) -> usize {
        self.packets.len().saturating_sub(self.fec_parity)
    }

    pub fn is_video(&self) -> bool {
        self.kind == datagram::MEDIA_VIDEO
    }

    pub fn is_patch(&self) -> bool {
        self.kind == datagram::MEDIA_PATCH
    }
}

/// host 侧发送统计。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaSenderStats {
    pub frames_sent: u64,
    pub bytes_sent: u64,
    pub dropped_frames: u64,
    pub keyframes_sent: u64,
    pub fec_parity_sent: u64,
    pub submit_drop: u64,
}

impl MediaSenderStats {
    /// 一帧从队列取出并真正发出后记录。
    pub fn record_sent(&mut self, frame: &OutgoingFrame) {
        self.frames_sent = self.frames_sent.saturating_add(1);
        self.bytes_sent = self.bytes_sent.saturating_add(frame.bytes as u64);
        self.fec_parity_sent = self.fec_parity_sent.saturating_add(frame.fec_parity as u64);
        if frame.keyframe {
            self.keyframes_sent = self.keyframes_sent.saturating_add(1);
        }
    }

    /// 队列淘汰的旧帧。
    pub fn record_dropped(&mut self, count: u64) {
        self.dropped_frames = self.dropped_frames.saturating_add(count);
    }

    /// 新提交被队列拒收（队列里全是 keyframe）。
    pub fn record_submit_drop(&mut self, count: u64) {
        self.submit_drop = self.submit_drop.saturating_add(count);
    }
}

/// 生成媒体分片与 FEC 的发送准备器（不发送）。
pub struct FrameSender {
    media_id: u32,
    fec_pct: u16,
    fec_max_pct: u16,
    next: u32,
    stats: MediaSenderStats,
}

impl FrameSender {
    /// `media_id` 为 0 时按 1 处理；视频/补丁共享同一 frame_id 序列。
    pub fn new(media_id: u32, fec_pct: u16, fec_max_pct: u16) -> Self {
        Self {
            media_id: if media_id == 0 { 1 } else { media_id },
            fec_pct,
            fec_max_pct,
            next: 1,
            stats: MediaSenderStats::default(),
        }
    }

    pub fn media_id(&self) -> u32 {
        self.media_id
    }

    pub fn fec_pct(&self) -> u16 {
        self.fec_pct
    }

    pub fn fec_max_pct(&self) -> u16 {
        self.fec_max_pct
    }

    /// 更新当前 FEC 百分比（CC 决策用）；会被 `fec_max_pct` 截断。
    pub fn set_fec_pct(&mut self, pct: u16) {
        self.fec_pct = pct.min(self.fec_max_pct);
    }

    pub fn stats(&self) -> &MediaSenderStats {
        &self.stats
    }

    pub fn stats_mut(&mut self) -> &mut MediaSenderStats {
        &mut self.stats
    }

    /// 分配下一个 frame_id：从 1 开始，回绕时跳过 0。
    pub fn next_frame_id(&mut self) -> u32 {
        let id = self.next;
        self.next = self.next.wrapping_add(1);
        if self.next == 0 {
            self.next = 1;
        }
        id
    }

    /// 准备一个视频 AU。返回分片在前、FEC parity 在后的完整数据报列表。
    #[allow(clippy::too_many_arguments)]
    pub fn build_video(
        &mut self,
        payload: &[u8],
        key: bool,
        anchor: bool,
        capture_ts_us: u64,
        send_ts_us: u64,
        fec_pct: u16,
        fps: u16,
    ) -> Result<Vec<Vec<u8>>, SendError> {
        self.build_video_frame(
            payload,
            key,
            anchor,
            capture_ts_us,
            send_ts_us,
            fec_pct,
            fps,
        )
        .map(|frame| frame.packets)
    }

    /// 同 build_video，但保留 frame_id / parity 数等元数据（入队/统计用）。
    #[allow(clippy::too_many_arguments)]
    pub fn build_video_frame(
        &mut self,
        payload: &[u8],
        key: bool,
        anchor: bool,
        capture_ts_us: u64,
        send_ts_us: u64,
        fec_pct: u16,
        fps: u16,
    ) -> Result<OutgoingFrame, SendError> {
        check_len(payload.len())?;
        let frame_bytes = payload.len() as u32;
        let frag_count = frag_count_for(frame_bytes).ok_or(SendError::TooLarge {
            bytes: payload.len(),
            max: MAX_MEDIA_FRAME as usize,
        })?;
        let frame_id = self.next_frame_id();
        let keyframe = key || anchor;
        let pct = if keyframe {
            fec_pct.saturating_add(KEYFRAME_FEC_BONUS_PCT)
        } else {
            fec_pct
        };
        let fec_m = fec_blocks_for(frag_count, pct, self.fec_max_pct, keyframe);
        let mut flags = 0u8;
        if keyframe {
            flags |= packet_flags::KEY;
        }
        if anchor {
            flags |= packet_flags::ANCHOR;
        }
        if fec_m > 0 {
            flags |= packet_flags::FEC_PROTECTED;
        }
        let window = pacing_window_us(fps);
        let mut packets = Vec::with_capacity(usize::from(frag_count) + usize::from(fec_m));
        for index in 0..frag_count {
            let frag = frag_payload(payload, frame_bytes, index, frag_count)
                .ok_or(SendError::Encode(ProtoError::BadValue))?;
            let packet = MediaPacket {
                kind: datagram::MEDIA_VIDEO,
                flags,
                media_id: self.media_id,
                frame_id,
                base_frame_id: 0,
                frag_index: index,
                frag_count,
                frame_bytes,
                capture_ts_us,
                send_ts_us: send_ts_us.saturating_add(paced_offset(index, frag_count, window)),
                fec_m,
                payload: frag,
            };
            packets.push(packet.encode()?);
        }
        let mut fec_parity = 0usize;
        for parity_index in 0..fec_m {
            let block_count = fec_block_count(frag_count, fec_m, parity_index)
                .ok_or(SendError::Encode(ProtoError::BadValue))?;
            let parity = fec_build_parity(payload, frame_bytes, frag_count, fec_m, parity_index)
                .ok_or(SendError::Encode(ProtoError::BadValue))?;
            let packet = FecPacket {
                kind: datagram::MEDIA_FEC,
                media_kind: datagram::MEDIA_VIDEO,
                media_id: self.media_id,
                frame_id,
                block_start: parity_index,
                block_count,
                parity_index,
                fec_m,
                send_ts_us: send_ts_us.saturating_add(window),
                payload: &parity,
            };
            packets.push(packet.encode()?);
            fec_parity += 1;
        }
        let bytes = packets.iter().map(Vec::len).sum();
        Ok(OutgoingFrame {
            media_id: self.media_id,
            kind: datagram::MEDIA_VIDEO,
            frame_id,
            keyframe,
            anchor,
            base_frame_id: 0,
            capture_ts_us,
            send_ts_us,
            packets,
            fec_parity,
            bytes,
        })
    }

    /// 准备一个补丁帧；blob 来自 lrc_proto::media::encode_patch_blob。
    pub fn build_patch(
        &mut self,
        blob: &[u8],
        base_frame_id: u32,
        capture_ts_us: u64,
        send_ts_us: u64,
    ) -> Result<Vec<Vec<u8>>, SendError> {
        self.build_patch_frame(blob, base_frame_id, capture_ts_us, send_ts_us)
            .map(|frame| frame.packets)
    }

    /// 同 build_patch，但保留元数据。
    pub fn build_patch_frame(
        &mut self,
        blob: &[u8],
        base_frame_id: u32,
        capture_ts_us: u64,
        send_ts_us: u64,
    ) -> Result<OutgoingFrame, SendError> {
        if base_frame_id == 0 {
            return Err(SendError::InvalidBaseFrameId);
        }
        check_len(blob.len())?;
        let frame_bytes = blob.len() as u32;
        let frag_count = frag_count_for(frame_bytes).ok_or(SendError::TooLarge {
            bytes: blob.len(),
            max: MAX_MEDIA_FRAME as usize,
        })?;
        let frame_id = self.next_frame_id();
        let fec_m = fec_blocks_for(frag_count, self.fec_pct, self.fec_max_pct, false);
        let flags = if fec_m > 0 {
            packet_flags::FEC_PROTECTED
        } else {
            0
        };
        let window = PACING_WINDOW_US;
        let mut packets = Vec::with_capacity(usize::from(frag_count) + usize::from(fec_m));
        for index in 0..frag_count {
            let frag = frag_payload(blob, frame_bytes, index, frag_count)
                .ok_or(SendError::Encode(ProtoError::BadValue))?;
            let packet = MediaPacket {
                kind: datagram::MEDIA_PATCH,
                flags,
                media_id: self.media_id,
                frame_id,
                base_frame_id,
                frag_index: index,
                frag_count,
                frame_bytes,
                capture_ts_us,
                send_ts_us: send_ts_us.saturating_add(paced_offset(index, frag_count, window)),
                fec_m,
                payload: frag,
            };
            packets.push(packet.encode()?);
        }
        let mut fec_parity = 0usize;
        for parity_index in 0..fec_m {
            let block_count = fec_block_count(frag_count, fec_m, parity_index)
                .ok_or(SendError::Encode(ProtoError::BadValue))?;
            let parity = fec_build_parity(blob, frame_bytes, frag_count, fec_m, parity_index)
                .ok_or(SendError::Encode(ProtoError::BadValue))?;
            let packet = FecPacket {
                kind: datagram::MEDIA_FEC,
                media_kind: datagram::MEDIA_PATCH,
                media_id: self.media_id,
                frame_id,
                block_start: parity_index,
                block_count,
                parity_index,
                fec_m,
                send_ts_us: send_ts_us.saturating_add(window),
                payload: &parity,
            };
            packets.push(packet.encode()?);
            fec_parity += 1;
        }
        let bytes = packets.iter().map(Vec::len).sum();
        Ok(OutgoingFrame {
            media_id: self.media_id,
            kind: datagram::MEDIA_PATCH,
            frame_id,
            keyframe: false,
            anchor: false,
            base_frame_id,
            capture_ts_us,
            send_ts_us,
            packets,
            fec_parity,
            bytes,
        })
    }

    /// 一帧实际发出后更新统计。
    pub fn mark_sent(&mut self, frame: &OutgoingFrame) {
        self.stats.record_sent(frame);
    }

    /// 入队；返回被丢弃的帧（队列淘汰或新提交被拒）。
    pub fn submit(&mut self, queue: &mut SendQueue, frame: OutgoingFrame) -> Vec<OutgoingFrame> {
        let new_id = frame.frame_id;
        let dropped = queue.push(frame);
        for item in &dropped {
            if item.frame_id == new_id {
                self.stats.record_submit_drop(1);
            } else {
                self.stats.record_dropped(1);
            }
        }
        dropped
    }
}

fn check_len(len: usize) -> Result<(), SendError> {
    if len == 0 {
        return Err(SendError::Empty);
    }
    if len > MAX_MEDIA_FRAME as usize {
        return Err(SendError::TooLarge {
            bytes: len,
            max: MAX_MEDIA_FRAME as usize,
        });
    }
    Ok(())
}

/// 每帧的 pacing 平滑窗口：5ms，且不超过帧间隔。
fn pacing_window_us(fps: u16) -> u64 {
    let fps = if fps == 0 { 60 } else { fps };
    let frame_interval = 1_000_000 / u64::from(fps);
    frame_interval.min(PACING_WINDOW_US)
}

/// 第 index 个分片在窗口内的偏移；最后一个分片仍落在窗口内。
fn paced_offset(index: u16, count: u16, window_us: u64) -> u64 {
    if count <= 1 || window_us == 0 {
        return 0;
    }
    u64::from(index) * window_us / u64::from(count)
}

/// 有界媒体发送队列（≤2 帧）。满时淘汰最旧 P 帧，keyframe 不淘汰。
#[derive(Debug)]
pub struct SendQueue {
    cap: usize,
    frames: VecDeque<OutgoingFrame>,
    dropped: u64,
}

impl Default for SendQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl SendQueue {
    pub fn new() -> Self {
        Self::with_capacity(QUEUE_CAPACITY)
    }

    /// 容量被限制在 1..=2。
    pub fn with_capacity(cap: usize) -> Self {
        Self {
            cap: cap.clamp(1, QUEUE_CAPACITY),
            frames: VecDeque::new(),
            dropped: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn dropped_frames(&self) -> u64 {
        self.dropped
    }

    /// 推入一帧；返回被丢弃的帧（被淘汰的旧帧，或队列全 keyframe 时被拒收的新帧）。
    pub fn push(&mut self, frame: OutgoingFrame) -> Vec<OutgoingFrame> {
        let mut dropped = Vec::new();
        if self.frames.len() < self.cap {
            self.frames.push_back(frame);
            return dropped;
        }

        if frame.keyframe {
            // 为新 keyframe 腾位：淘汰最旧 P 帧。
            while self.frames.len() >= self.cap {
                let Some(pos) = self.frames.iter().position(|f| !f.keyframe) else {
                    break;
                };
                if let Some(evicted) = self.frames.remove(pos) {
                    dropped.push(evicted);
                }
            }
            if self.frames.len() < self.cap {
                self.frames.push_back(frame);
            } else {
                // 队列里全是 keyframe：不能丢 keyframe，只能拒收本帧。
                dropped.push(frame);
            }
        } else {
            // 新 P 帧：淘汰队列里最旧的 P；没有 P 就拒收新帧。
            if let Some(pos) = self.frames.iter().position(|f| !f.keyframe) {
                if let Some(evicted) = self.frames.remove(pos) {
                    dropped.push(evicted);
                }
                self.frames.push_back(frame);
            } else {
                dropped.push(frame);
            }
        }
        self.dropped = self.dropped.saturating_add(dropped.len() as u64);
        dropped
    }

    pub fn pop_front(&mut self) -> Option<OutgoingFrame> {
        self.frames.pop_front()
    }

    pub fn front(&self) -> Option<&OutgoingFrame> {
        self.frames.front()
    }

    pub fn iter(&self) -> std::collections::vec_deque::Iter<'_, OutgoingFrame> {
        self.frames.iter()
    }

    pub fn clear(&mut self) {
        self.frames.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_proto::codec_tag;
    use lrc_proto::media::{
        encode_patch_blob, fec_recover, frag_count_for, PatchTile, MEDIA_PAYLOAD_MAX,
    };

    fn payload(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 37 + 11) as u8).collect()
    }

    fn queue_frame(id: u32, key: bool) -> OutgoingFrame {
        OutgoingFrame {
            media_id: 1,
            kind: datagram::MEDIA_VIDEO,
            frame_id: id,
            keyframe: key,
            anchor: false,
            base_frame_id: 0,
            capture_ts_us: 0,
            send_ts_us: 0,
            packets: vec![vec![1]],
            fec_parity: 0,
            bytes: 1,
        }
    }

    #[test]
    fn frame_id_sequence_shared_and_wraps_without_zero() {
        let mut s = FrameSender::new(7, 10, 30);
        assert_eq!(s.next_frame_id(), 1);
        assert_eq!(s.next_frame_id(), 2);
        s.next = u32::MAX;
        assert_eq!(s.next_frame_id(), u32::MAX);
        assert_eq!(s.next_frame_id(), 1);
    }

    #[test]
    fn build_video_fragments_and_fec_recovers_one_loss() {
        let payload = payload(3 * MEDIA_PAYLOAD_MAX + 10);
        let frame_bytes = payload.len() as u32;
        let mut s = FrameSender::new(7, 10, 30);
        let packets = s
            .build_video(&payload, false, false, 111, 222, 10, 60)
            .expect("build video");
        let frag_count = frag_count_for(frame_bytes).expect("frag count");
        assert_eq!(frag_count, 4);
        assert_eq!(packets.len(), 5, "4 媒体分片 + 1 FEC");

        let mut media = Vec::new();
        let mut fec = Vec::new();
        for bytes in &packets {
            match bytes[0] {
                datagram::MEDIA_VIDEO => media.push(bytes.clone()),
                datagram::MEDIA_FEC => fec.push(bytes.clone()),
                other => panic!("未知 kind 0x{other:02x}"),
            }
        }
        assert_eq!(media.len(), 4);
        assert_eq!(fec.len(), 1);

        let mut frame_id = 0u32;
        let mut frags: Vec<Vec<u8>> = vec![Vec::new(); 4];
        for (i, bytes) in media.iter().enumerate() {
            let packet = MediaPacket::decode(bytes).expect("decode media");
            assert_eq!(packet.kind, datagram::MEDIA_VIDEO);
            assert_eq!(packet.media_id, 7);
            assert_eq!(packet.frag_count, 4);
            assert_eq!(usize::from(packet.frag_index), i);
            assert_eq!(packet.frame_bytes, frame_bytes);
            assert!(packet.is_fec_protected());
            assert!(!packet.is_key());
            assert_eq!(packet.fec_m, 1);
            if i == 0 {
                frame_id = packet.frame_id;
                assert_eq!(packet.send_ts_us, 222);
            } else {
                assert_eq!(packet.frame_id, frame_id);
            }
            assert!(packet.send_ts_us >= 222 && packet.send_ts_us <= 222 + PACING_WINDOW_US);
            let start = i * MEDIA_PAYLOAD_MAX;
            let end = (start + MEDIA_PAYLOAD_MAX).min(payload.len());
            assert_eq!(packet.payload, &payload[start..end]);
            frags[i] = packet.payload.to_vec();
        }
        assert_eq!(frame_id, 1);

        let parity = FecPacket::decode(&fec[0]).expect("decode fec");
        assert_eq!(parity.media_kind, datagram::MEDIA_VIDEO);
        assert_eq!(parity.frame_id, frame_id);
        assert_eq!(parity.block_start, parity.parity_index);
        assert_eq!(parity.block_count, 4);
        assert_eq!(parity.fec_m, 1);

        // 丢第 2 片，用 parity + 其余三片恢复。
        let present: Vec<(u16, &[u8])> = vec![
            (0, frags[0].as_slice()),
            (1, frags[1].as_slice()),
            (3, frags[3].as_slice()),
        ];
        let recovered = fec_recover(
            parity.payload,
            frame_bytes,
            4,
            parity.fec_m,
            parity.parity_index,
            &present,
            2,
        )
        .expect("recover");
        assert_eq!(recovered, frags[2]);
    }

    #[test]
    fn keyframe_gets_fec_bonus_and_anchor_flags() {
        let payload = payload(40 * MEDIA_PAYLOAD_MAX);
        let mut s = FrameSender::new(3, 10, 30);
        let normal = s
            .build_video(&payload, false, false, 0, 0, 10, 60)
            .expect("normal");
        let key = s
            .build_video(&payload, true, false, 0, 0, 10, 60)
            .expect("key");
        let anchor = s
            .build_video(&payload, false, true, 0, 0, 10, 60)
            .expect("anchor");
        // 40 片：10% = 4 parity，keyframe +5% = 6 parity。
        assert_eq!(normal.len() - 40, 4);
        assert_eq!(key.len() - 40, 6);
        assert_eq!(anchor.len() - 40, 6);

        let key_packet = MediaPacket::decode(&key[0]).expect("decode key");
        assert!(key_packet.is_key());
        assert!(!key_packet.is_anchor());
        assert_eq!(key_packet.frame_id, 2);

        let anchor_packet = MediaPacket::decode(&anchor[0]).expect("decode anchor");
        assert!(anchor_packet.is_key());
        assert!(anchor_packet.is_anchor());
        assert_eq!(anchor_packet.frame_id, 3);
        assert_eq!(anchor_packet.base_frame_id, 0);
    }

    #[test]
    fn build_patch_shares_frame_id_sequence() {
        let blob = encode_patch_blob(&[PatchTile {
            idx: 3,
            codec: codec_tag::RAW,
            w: 1,
            h: 1,
            data: &[1, 2, 3, 4],
        }])
        .expect("blob");
        let mut s = FrameSender::new(9, 10, 10);
        let video = s
            .build_video(&[7u8; 4], false, false, 0, 0, 10, 60)
            .expect("video");
        let video_packet = MediaPacket::decode(&video[0]).expect("decode video");
        assert_eq!(video_packet.frame_id, 1);

        let patch = s.build_patch(&blob, 1, 5, 6).expect("patch");
        assert_eq!(patch.len(), 1);
        let patch_packet = MediaPacket::decode(&patch[0]).expect("decode patch");
        assert_eq!(patch_packet.kind, datagram::MEDIA_PATCH);
        assert_eq!(patch_packet.frame_id, 2);
        assert_eq!(patch_packet.base_frame_id, 1);
        assert!(!patch_packet.is_anchor());
        assert_eq!(patch_packet.capture_ts_us, 5);
    }

    #[test]
    fn build_rejects_bad_inputs() {
        let mut s = FrameSender::new(1, 10, 30);
        assert_eq!(
            s.build_video(&[], false, false, 0, 0, 10, 60),
            Err(SendError::Empty)
        );
        let big = vec![0u8; MAX_MEDIA_FRAME as usize + 1];
        assert!(matches!(
            s.build_video(&big, false, false, 0, 0, 10, 60),
            Err(SendError::TooLarge { .. })
        ));
        let blob = [0u8; 8];
        assert_eq!(
            s.build_patch(&blob, 0, 0, 0),
            Err(SendError::InvalidBaseFrameId)
        );
        assert_eq!(s.build_patch(&[], 1, 0, 0), Err(SendError::Empty));
    }

    #[test]
    fn queue_drops_oldest_p_and_keeps_keyframes() {
        let mut q = SendQueue::new();
        assert_eq!(q.capacity(), 2);
        assert!(q.push(queue_frame(1, false)).is_empty());
        assert!(q.push(queue_frame(2, false)).is_empty());
        let dropped = q.push(queue_frame(3, false));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].frame_id, 1);
        assert_eq!(q.len(), 2);

        let dropped = q.push(queue_frame(4, true));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].frame_id, 2);
        assert_eq!(q.len(), 2);

        // 再放一个 keyframe：淘汰剩下的 P，keyframe 都保留。
        let dropped = q.push(queue_frame(5, true));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].frame_id, 3);
        let ids: Vec<u32> = q.iter().map(|f| f.frame_id).collect();
        assert_eq!(ids, vec![4, 5]);

        // 队列里全是 keyframe：新 P 帧被拒收，keyframe 不动。
        let dropped = q.push(queue_frame(6, false));
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].frame_id, 6);
        let ids: Vec<u32> = q.iter().map(|f| f.frame_id).collect();
        assert_eq!(ids, vec![4, 5]);
        assert_eq!(q.dropped_frames(), 4);
    }

    #[test]
    fn submit_updates_stats_and_pop_returns_frames() {
        let mut s = FrameSender::new(1, 10, 30);
        let mut q = SendQueue::new();
        let f1 = s
            .build_video_frame(&payload(10), false, false, 0, 0, 10, 60)
            .expect("f1");
        let f1_id = f1.frame_id;
        assert!(s.submit(&mut q, f1).is_empty());
        let f2 = s
            .build_video_frame(&payload(10), false, false, 0, 0, 10, 60)
            .expect("f2");
        let f2_bytes = f2.bytes;
        assert!(s.submit(&mut q, f2).is_empty());
        let f3 = s
            .build_video_frame(&payload(10), false, false, 0, 0, 10, 60)
            .expect("f3");
        let dropped = s.submit(&mut q, f3);
        assert_eq!(dropped.len(), 1);
        assert_eq!(dropped[0].frame_id, f1_id);
        assert_eq!(s.stats().dropped_frames, 1);

        let sent = q.pop_front().expect("queued frame");
        s.mark_sent(&sent);
        assert_eq!(s.stats().frames_sent, 1);
        assert_eq!(s.stats().keyframes_sent, 0);
        assert_eq!(s.stats().bytes_sent, f2_bytes as u64);
        assert_eq!(sent.bytes, f2_bytes);
    }

    #[test]
    fn cc_fec_pct_setter_is_clamped_by_media_caps() {
        let mut s = FrameSender::new(1, 10, 20);
        assert_eq!(s.fec_pct(), 10);
        s.set_fec_pct(30);
        assert_eq!(s.fec_pct(), 20, "CC 加码不得超过 fec_max_pct");
        s.set_fec_pct(5);
        assert_eq!(s.fec_pct(), 5);
        s.set_fec_pct(0);
        assert_eq!(s.fec_pct(), 0, "fec_max=0/显式 0 时禁用 FEC");
    }
}
