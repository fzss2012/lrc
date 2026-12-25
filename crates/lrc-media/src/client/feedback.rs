//! MediaFeedback 聚合（spec/REALTIME-MEDIA.md §5.6/§7.1/§9.2）。
//!
//! 每 50ms（可配）产出一条 `MediaFeedback`：最新已应用帧、highest_seen、累计接收字节、
//! 最近 1s 码率/丢片率/FEC 恢复数/deadline 丢帧数、延迟梯度 EWMA、解码/呈现耗时与
//! keyframe_missing/recovering/degraded 标志。
//!
//! 纯逻辑：时间由 `build(now_ms)` 注入；1s 窗口按 50ms 桶滚动，单测不读真实时钟。

use std::collections::VecDeque;

use lrc_proto::media::{feedback_flags, frag_count_for, frame_id_newer, MediaFeedback};

/// 默认 feedback 间隔（20Hz）。
pub const DEFAULT_INTERVAL_MS: i64 = 50;
/// 丢片率/码率统计窗口。
pub const STATS_WINDOW_MS: i64 = 1000;
/// 窗口桶宽（与默认 feedback 间隔一致）。
const BUCKET_MS: i64 = 50;
/// 窗口保留的桶数。
const WINDOW_BUCKETS: i64 = STATS_WINDOW_MS / BUCKET_MS;
/// 延迟梯度 EWMA 系数（§8.1）。
pub const DELAY_GRADIENT_ALPHA: f64 = 0.1;

/// 1s 窗口内的计数器快照。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct WindowStats {
    recv_bytes: u64,
    expected_frags: u64,
    recv_frags: u64,
    fec_recovered: u64,
    late_drop: u64,
}

impl WindowStats {
    fn add(&mut self, other: &Self) {
        self.recv_bytes = self.recv_bytes.saturating_add(other.recv_bytes);
        self.expected_frags = self.expected_frags.saturating_add(other.expected_frags);
        self.recv_frags = self.recv_frags.saturating_add(other.recv_frags);
        self.fec_recovered = self.fec_recovered.saturating_add(other.fec_recovered);
        self.late_drop = self.late_drop.saturating_add(other.late_drop);
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// 50ms MediaFeedback 聚合器。
#[derive(Debug)]
pub struct FeedbackBuilder {
    media_id: u32,
    interval_ms: i64,
    seq: u32,
    last_build_ms: Option<i64>,
    buckets: VecDeque<(i64, WindowStats)>,
    pending: WindowStats,
    recv_bytes_total: u64,
    applied: u32,
    highest_seen: u32,
    new_frame: bool,
    delay_grad_ewma: f64,
    last_send_ts_us: Option<u64>,
    last_arrival_us: Option<u64>,
    decode_ms: u16,
    present_ms: u16,
    display_hz: u16,
    target_fps: u16,
    fec_observed_pct: u16,
    keyframe_missing: bool,
    recovering: bool,
    degraded: bool,
}

impl FeedbackBuilder {
    pub fn new(media_id: u32) -> Self {
        Self {
            media_id: media_id.max(1),
            interval_ms: DEFAULT_INTERVAL_MS,
            seq: 0,
            last_build_ms: None,
            buckets: VecDeque::new(),
            pending: WindowStats::default(),
            recv_bytes_total: 0,
            applied: 0,
            highest_seen: 0,
            new_frame: false,
            delay_grad_ewma: 0.0,
            last_send_ts_us: None,
            last_arrival_us: None,
            decode_ms: 0,
            present_ms: 0,
            display_hz: 60,
            target_fps: 60,
            fec_observed_pct: 0,
            keyframe_missing: false,
            recovering: false,
            degraded: false,
        }
    }

    /// 自定义 feedback 间隔（毫秒，最小 1）。
    pub fn with_interval_ms(mut self, interval_ms: i64) -> Self {
        self.interval_ms = interval_ms.max(1);
        self
    }

    pub fn interval_ms(&self) -> i64 {
        self.interval_ms
    }

    pub fn media_id(&self) -> u32 {
        self.media_id
    }

    pub fn feedback_seq(&self) -> u32 {
        self.seq
    }

    /// 最新**已应用**媒体帧（视频或补丁）；host 用它确认补丁。
    pub fn note_applied(&mut self, frame_id: u32) {
        if frame_id == 0 {
            return;
        }
        if self.applied == 0 || frame_id_newer(frame_id, self.applied) {
            self.applied = frame_id;
        }
        self.note_seen(frame_id);
    }

    /// 已见最高 frame_id；每个收到的媒体数据包调用一次（同帧重复调用无副作用）。
    /// 发现新帧时把“下一帧待计应到分片数”置位，供 `note_recv_packet` 使用。
    pub fn note_seen(&mut self, frame_id: u32) {
        if frame_id == 0 {
            return;
        }
        if self.highest_seen == 0 || frame_id_newer(frame_id, self.highest_seen) {
            self.highest_seen = frame_id;
            self.new_frame = true;
        }
    }

    /// 记录一个收到的媒体数据分片。
    ///
    /// - `frame_bytes`：该分片所属帧的 `MediaPacket.frame_bytes`，用于按
    ///   [`frag_count_for`] 推算应到分片数；同一帧只应生效一次（由前一次
    ///   `note_seen` 发现新 frame_id 触发）。
    /// - `wire_len`：数据报线上字节数，累计进 `recv_bytes` 与 1s 码率。
    ///
    /// 上层应每个分片先 `note_seen(frame_id)` 再 `note_recv_packet(...)`；需要精确
    /// 控制时也可以用 [`Self::note_expected_frags`] 显式登记应到片数。
    pub fn note_recv_packet(&mut self, frame_bytes: u32, wire_len: usize) {
        self.pending.recv_bytes = self.pending.recv_bytes.saturating_add(wire_len as u64);
        self.recv_bytes_total = self.recv_bytes_total.saturating_add(wire_len as u64);
        self.pending.recv_frags = self.pending.recv_frags.saturating_add(1);
        if self.new_frame {
            if let Some(count) = frag_count_for(frame_bytes) {
                self.pending.expected_frags =
                    self.pending.expected_frags.saturating_add(u64::from(count));
            }
            self.new_frame = false;
        }
    }

    /// 直接登记一帧的应到分片数（MediaReceiver 已知 frag_count 时优先用它）。
    pub fn note_expected_frags(&mut self, frag_count: u32) {
        self.pending.expected_frags = self
            .pending
            .expected_frags
            .saturating_add(u64::from(frag_count));
        self.new_frame = false;
    }

    /// 记录一个 FEC parity 数据报的线上字节数。
    ///
    /// FEC 不占应到数据分片数（否则会把 parity 算成丢包），但它的字节数计入
    /// recv_bytes / recv_bitrate，host 的 CC 才能把 FEC 开销算进接收码率。
    pub fn note_fec_packet(&mut self, wire_len: usize) {
        self.pending.recv_bytes = self.pending.recv_bytes.saturating_add(wire_len as u64);
        self.recv_bytes_total = self.recv_bytes_total.saturating_add(wire_len as u64);
    }

    pub fn note_decode_ms(&mut self, decode_ms: u32) {
        self.decode_ms = u16::try_from(decode_ms).unwrap_or(u16::MAX);
    }

    pub fn note_present_ms(&mut self, present_ms: u32) {
        self.present_ms = u16::try_from(present_ms).unwrap_or(u16::MAX);
    }

    pub fn note_display_hz(&mut self, display_hz: u16) {
        self.display_hz = display_hz;
    }

    pub fn note_target_fps(&mut self, target_fps: u16) {
        self.target_fps = target_fps;
    }

    /// 当前接收到的 FEC 百分比（0..50）。
    pub fn note_fec_observed_pct(&mut self, pct: u16) {
        self.fec_observed_pct = pct.min(50);
    }

    /// 本窗口 FEC 恢复的分片数（不算丢片）。
    pub fn note_fec_recovered(&mut self, recovered: u32) {
        self.pending.fec_recovered = self
            .pending
            .fec_recovered
            .saturating_add(u64::from(recovered));
    }

    /// 本窗口因 deadline 丢弃的帧数。
    pub fn note_late_drop(&mut self) {
        self.pending.late_drop = self.pending.late_drop.saturating_add(1);
    }

    /// 用 send_ts 与本地到达时间计算延迟梯度 EWMA（α=0.1，有符号；时钟偏移会抵消）。
    pub fn note_send_ts_us(&mut self, send_ts_us: u64, arrival_us: u64) {
        if let (Some(last_send), Some(last_arrival)) = (self.last_send_ts_us, self.last_arrival_us)
        {
            if send_ts_us >= last_send && arrival_us >= last_arrival {
                let send_delta = (send_ts_us - last_send) as f64;
                let arrival_delta = (arrival_us - last_arrival) as f64;
                let gradient = arrival_delta - send_delta;
                self.delay_grad_ewma = self.delay_grad_ewma * (1.0 - DELAY_GRADIENT_ALPHA)
                    + gradient * DELAY_GRADIENT_ALPHA;
            }
        }
        self.last_send_ts_us = Some(send_ts_us);
        self.last_arrival_us = Some(arrival_us);
    }

    pub fn note_keyframe_missing(&mut self, missing: bool) {
        self.keyframe_missing = missing;
    }

    pub fn note_recovering(&mut self, recovering: bool) {
        self.recovering = recovering;
    }

    pub fn note_degraded(&mut self, degraded: bool) {
        self.degraded = degraded;
    }

    /// `note_keyframe_missing` 的短名别名（feedback flag 直呼）。
    pub fn keyframe_missing(&mut self, missing: bool) {
        self.note_keyframe_missing(missing);
    }

    /// `note_recovering` 的短名别名。
    pub fn recovering(&mut self, recovering: bool) {
        self.note_recovering(recovering);
    }

    /// `note_degraded` 的短名别名。
    pub fn degraded(&mut self, degraded: bool) {
        self.note_degraded(degraded);
    }

    fn flags(&self) -> u8 {
        let mut flags = 0u8;
        if self.keyframe_missing {
            flags |= feedback_flags::KEYFRAME_MISSING;
        }
        if self.recovering {
            flags |= feedback_flags::RECOVERING;
        }
        if self.degraded {
            flags |= feedback_flags::DEGRADED;
        }
        flags
    }

    /// 到点则产出一条 feedback；不足 `interval_ms` 返回 None。
    pub fn build(&mut self, now_ms: i64) -> Option<MediaFeedback> {
        if let Some(last) = self.last_build_ms {
            if now_ms >= last && now_ms - last < self.interval_ms {
                return None;
            }
            if now_ms < last {
                // 本地时间回退（重连）：丢弃旧窗口，重新计时。
                self.buckets.clear();
            }
        }

        if !self.pending.is_empty() {
            let index = now_ms.div_euclid(BUCKET_MS);
            match self.buckets.back_mut() {
                Some((back, stats)) if *back == index => stats.add(&self.pending),
                _ => self.buckets.push_back((index, self.pending)),
            }
            self.pending = WindowStats::default();
        }

        let current = now_ms.div_euclid(BUCKET_MS);
        while let Some((index, _)) = self.buckets.front() {
            if *index <= current - WINDOW_BUCKETS {
                self.buckets.pop_front();
            } else {
                break;
            }
        }

        let mut window = WindowStats::default();
        for (_, stats) in &self.buckets {
            window.add(stats);
        }
        let span_ms = match self.buckets.front() {
            Some((index, _)) => ((current - *index + 1) * BUCKET_MS).clamp(1, STATS_WINDOW_MS),
            None => STATS_WINDOW_MS,
        };
        let recv_bitrate_bps = u32::try_from(
            window.recv_bytes.saturating_mul(8).saturating_mul(1000) / span_ms as u64,
        )
        .unwrap_or(u32::MAX);
        let loss_permille = if window.expected_frags == 0 {
            0
        } else {
            let delivered = window.recv_frags.saturating_add(window.fec_recovered);
            let lost = window.expected_frags.saturating_sub(delivered);
            u16::try_from(lost.saturating_mul(1000) / window.expected_frags)
                .unwrap_or(1000)
                .min(1000)
        };

        self.seq = self.seq.wrapping_add(1);
        self.last_build_ms = Some(now_ms);
        Some(MediaFeedback {
            flags: self.flags(),
            feedback_seq: self.seq,
            media_id: self.media_id,
            frame_id: self.applied,
            highest_seen: self.highest_seen,
            recv_bytes: self.recv_bytes_total,
            recv_bitrate_bps,
            delay_gradient_us: self.delay_grad_ewma.round() as i32,
            loss_permille,
            fec_recovered: u16::try_from(window.fec_recovered).unwrap_or(u16::MAX),
            decode_ms: self.decode_ms,
            present_ms: self.present_ms,
            display_hz: self.display_hz,
            target_fps: self.target_fps,
            fec_observed_pct: self.fec_observed_pct.min(50),
            late_drop: u16::try_from(window.late_drop).unwrap_or(u16::MAX),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_gates_on_interval_and_seq_is_monotonic() {
        let mut builder = FeedbackBuilder::new(7);
        let first = builder.build(0).expect("首次 build 立即可发");
        assert_eq!(first.feedback_seq, 1);
        assert_eq!(first.media_id, 7);
        assert!(builder.build(49).is_none(), "不足 50ms 必须返回 None");
        let second = builder.build(50).expect("到点");
        assert_eq!(second.feedback_seq, 2);
        assert_eq!(builder.feedback_seq(), 2);

        let mut slow = FeedbackBuilder::new(7).with_interval_ms(100);
        assert!(slow.build(0).is_some());
        assert!(slow.build(50).is_none());
        assert!(slow.build(100).is_some());
    }

    #[test]
    fn loss_window_counts_fragments_and_ignores_fec_recovered() {
        let mut builder = FeedbackBuilder::new(7);
        builder.build(0).expect("anchor");
        // frame 1：3465B → 3 片，只收到 1 片；另 1 片 FEC 恢复；剩 1 片真丢。
        builder.note_seen(1);
        builder.note_recv_packet(3465, 1200);
        builder.note_fec_recovered(1);
        builder.note_late_drop();
        let feedback = builder.build(50).expect("feedback");
        assert_eq!(feedback.loss_permille, 333, "(3-1-1)/3");
        assert_eq!(feedback.fec_recovered, 1);
        assert_eq!(feedback.late_drop, 1);
        assert_eq!(feedback.recv_bytes, 1200);
        assert_eq!(feedback.recv_bitrate_bps, 192_000);

        // 1s 窗口滚动后旧数据不再计入码率/丢片率，但 recv_bytes 是累计值。
        let later = builder.build(1050).expect("rolled");
        assert_eq!(later.loss_permille, 0);
        assert_eq!(later.fec_recovered, 0);
        assert_eq!(later.late_drop, 0);
        assert_eq!(later.recv_bitrate_bps, 0);
        assert_eq!(later.recv_bytes, 1200);
    }

    #[test]
    fn same_frame_fragments_only_add_expected_once() {
        let mut builder = FeedbackBuilder::new(7);
        builder.build(0).expect("anchor");
        // 2310B → 2 片；两个分片都收到 = 0 丢。
        builder.note_seen(2);
        builder.note_recv_packet(2310, 1199);
        builder.note_seen(2);
        builder.note_recv_packet(2310, 1199);
        let feedback = builder.build(50).expect("feedback");
        assert_eq!(feedback.loss_permille, 0);
        assert_eq!(feedback.recv_bytes, 2398);
    }

    #[test]
    fn negative_delay_gradient_ewma() {
        let mut builder = FeedbackBuilder::new(7);
        builder.build(0).expect("anchor");
        builder.note_send_ts_us(1_000_000, 1_000_000);
        // 到达间隔比发送间隔短 5ms → 负梯度 -5000us；EWMA = -500us。
        builder.note_send_ts_us(1_010_000, 1_005_000);
        let feedback = builder.build(50).expect("feedback");
        assert_eq!(feedback.delay_gradient_us, -500);
        // 下一个梯度为 0：EWMA = -500*0.9 + 0 = -450。
        builder.note_send_ts_us(1_020_000, 1_015_000);
        let feedback = builder.build(100).expect("feedback");
        assert_eq!(feedback.delay_gradient_us, -450);
    }

    #[test]
    fn feedback_fields_and_flags() {
        let mut builder = FeedbackBuilder::new(9);
        builder.build(0).expect("anchor");
        builder.note_applied(10);
        builder.note_seen(12);
        builder.note_decode_ms(4);
        builder.note_present_ms(2);
        builder.note_display_hz(144);
        builder.note_target_fps(120);
        builder.note_fec_observed_pct(80);
        builder.note_keyframe_missing(true);
        builder.note_recovering(true);
        builder.note_degraded(true);
        let feedback = builder.build(50).expect("feedback");
        assert_eq!(feedback.media_id, 9);
        assert_eq!(feedback.frame_id, 10);
        assert_eq!(feedback.highest_seen, 12);
        assert_eq!(feedback.decode_ms, 4);
        assert_eq!(feedback.present_ms, 2);
        assert_eq!(feedback.display_hz, 144);
        assert_eq!(feedback.target_fps, 120);
        assert_eq!(
            feedback.fec_observed_pct, 50,
            "超过 50 必须夹紧（线格式上限）"
        );
        assert!(feedback.keyframe_missing());
        assert!(feedback.recovering());
        assert!(feedback.degraded());
        assert_eq!(builder.media_id(), 9);

        let clean = FeedbackBuilder::new(0);
        assert_eq!(clean.media_id(), 1, "media_id=0 归一为 1");
    }

    #[test]
    fn fec_packets_count_bytes_but_not_expected_fragments() {
        let mut builder = FeedbackBuilder::new(7);
        builder.build(0).expect("anchor");
        builder.note_fec_packet(1200);
        let feedback = builder.build(50).expect("feedback");
        assert_eq!(feedback.recv_bytes, 1200, "FEC 字节计入接收码率");
        assert_eq!(feedback.loss_permille, 0, "parity 不算应到数据片");
        assert_eq!(feedback.fec_recovered, 0);
    }

    #[test]
    fn explicit_expected_frags_and_saturation() {
        let mut builder = FeedbackBuilder::new(7);
        builder.build(0).expect("anchor");
        builder.note_expected_frags(4);
        builder.note_recv_packet(0, 100);
        builder.note_recv_packet(0, 100);
        let feedback = builder.build(50).expect("feedback");
        assert_eq!(feedback.loss_permille, 500, "4 应到 - 2 实收 = 2 丢");
    }
}
