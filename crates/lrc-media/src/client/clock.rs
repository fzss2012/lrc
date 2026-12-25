//! 会话时钟（spec/REALTIME-MEDIA.md §5.7/§9.3）：NTP 式 ClockSync 探针。
//!
//! `offset = host_clock - client_clock`；每帧 e2e 用 capture_ts 换算，不能用单次探针
//! 的单程时延代替。未校准时 `e2e_ms` 返回 None（日志/UI 显示 unknown）。
//!
//! 纯逻辑：本地时间全部由调用方注入（单调微秒），单测不使用真实时钟。

use std::collections::VecDeque;

use lrc_proto::media::{
    clock_offset_from_samples, clock_sync_kind, e2e_ms as proto_e2e_ms, ClockSample, ClockSync,
};

/// 探针间隔：每 30s 重做一次；重连后 [`SessionClock::reset`] 立即要求重做。
pub const PROBE_INTERVAL_US: u64 = 30_000_000;
/// offset 只用最近 8 个样本。
pub const MAX_SAMPLES: usize = 8;
/// 未回应的探针最多保留 8 个 seq，避免迟到响应无限堆积。
const MAX_PENDING: usize = 8;

/// 客户端会话时钟。
#[derive(Debug, Default)]
pub struct SessionClock {
    samples: VecDeque<ClockSample>,
    pending: VecDeque<(u32, u64)>,
    last_probe_us: Option<u64>,
    probes_sent: u64,
    responses: u64,
}

impl SessionClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一条已发出的 request；`t0_us` 是本地单调微秒（同时作为下次探针计时起点）。
    pub fn note_request_sent(&mut self, seq: u32, t0_us: u64) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.pop_front();
        }
        self.pending.push_back((seq, t0_us));
        self.last_probe_us = Some(t0_us);
        self.probes_sent = self.probes_sent.saturating_add(1);
    }

    /// 处理 host 返回的 response：校验 kind/seq（并要求 t0 原样回显），
    /// 用 `now_client_us` 填 t3 后计算样本。非法/过期响应返回 None 且不污染样本。
    pub fn note_response(
        &mut self,
        response: &ClockSync,
        now_client_us: u64,
    ) -> Option<ClockSample> {
        if response.kind != clock_sync_kind::RESPONSE {
            return None;
        }
        let (index, t0) = self
            .pending
            .iter()
            .enumerate()
            .find(|(_, (seq, _))| *seq == response.seq)
            .map(|(index, (_, t0))| (index, *t0))?;
        if response.t0_us != t0 {
            return None;
        }
        self.pending.remove(index);
        let sample = response.with_t3(now_client_us).sample()?;
        if self.samples.len() >= MAX_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
        self.responses = self.responses.saturating_add(1);
        Some(sample)
    }

    /// 最近样本里的最小 RTT（毫秒，排除排队样本）；无样本 None。
    pub fn sample_rtt_ms(&self) -> Option<f64> {
        self.samples
            .iter()
            .map(|sample| sample.rtt_us)
            .min()
            .map(|rtt_us| rtt_us as f64 / 1000.0)
    }

    /// 最近一个样本的 RTT（毫秒）。
    pub fn latest_rtt_ms(&self) -> Option<f64> {
        self.samples
            .back()
            .map(|sample| sample.rtt_us as f64 / 1000.0)
    }

    /// host_clock - client_clock 的估计（最近 8 个样本，RTT 最小者作基准）。
    pub fn offset_us(&self) -> Option<i64> {
        let samples: Vec<ClockSample> = self.samples.iter().copied().collect();
        clock_offset_from_samples(&samples)
    }

    /// 每帧 e2e（毫秒）：未校准或时间戳倒挂返回 None。
    pub fn e2e_ms(&self, capture_ts_us: u64, present_ts_us: u64) -> Option<f64> {
        let offset = self.offset_us()?;
        proto_e2e_ms(capture_ts_us, offset, present_ts_us)
    }

    /// 是否需要发起新探针：从没发过、距上次探针 ≥30s、或本地时间回退（重连）。
    pub fn needs_probe(&self, now_us: u64) -> bool {
        match self.last_probe_us {
            None => true,
            Some(last) => now_us < last || now_us.saturating_sub(last) >= PROBE_INTERVAL_US,
        }
    }

    /// 重连/新会话：清空样本与未完成探针（e2e 回到 unknown，下一 tick 重新探针）。
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    pub fn probes_sent(&self) -> u64 {
        self.probes_sent
    }

    pub fn responses(&self) -> u64 {
        self.responses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(seq: u32, t0: u64, t1: u64, t2: u64) -> ClockSync {
        ClockSync {
            kind: clock_sync_kind::RESPONSE,
            seq,
            t0_us: t0,
            t1_us: t1,
            t2_us: t2,
            t3_us: 0,
        }
    }

    #[test]
    fn offset_rtt_and_e2e_after_one_probe() {
        let mut clock = SessionClock::new();
        assert_eq!(clock.offset_us(), None);
        assert_eq!(clock.sample_rtt_ms(), None);
        assert_eq!(clock.e2e_ms(1_000, 2_000), None, "未校准必须 unknown");
        assert!(clock.needs_probe(0));

        clock.note_request_sent(7, 1_000_000);
        assert!(!clock.needs_probe(1_000_001));
        let sample = clock
            .note_response(&response(7, 1_000_000, 1_100_000, 1_150_000), 1_200_000)
            .expect("sample");
        assert_eq!(sample.rtt_us, 150_000);
        assert_eq!(sample.offset_us, 25_000);
        assert_eq!(clock.sample_rtt_ms(), Some(150.0));
        assert_eq!(clock.latest_rtt_ms(), Some(150.0));
        assert_eq!(clock.offset_us(), Some(25_000));

        // capture 在 client 域是 10_000_000 - 25_000；present 10_500_000 → 525ms
        let e2e = clock.e2e_ms(10_000_000, 10_500_000).expect("e2e");
        assert!((e2e - 525.0).abs() < 1e-9, "e2e={e2e}");
        assert_eq!(
            clock.e2e_ms(10_000_000, 9_000_000),
            None,
            "倒挂必须 unknown"
        );
    }

    #[test]
    fn rejects_wrong_seq_kind_or_echoed_t0() {
        let mut clock = SessionClock::new();
        clock.note_request_sent(1, 100);
        // 没发过的 seq
        assert_eq!(clock.note_response(&response(2, 100, 200, 300), 400), None);
        // request 不是 response
        let request = ClockSync::request(1, 100);
        assert_eq!(clock.note_response(&request, 400), None);
        // t0 没原样回显：拒绝且不消费 pending
        assert_eq!(clock.note_response(&response(1, 999, 200, 300), 400), None);
        assert_eq!(clock.sample_count(), 0);
        // 正确响应仍能配对
        assert!(clock
            .note_response(&response(1, 100, 200, 300), 400)
            .is_some());
        assert_eq!(clock.sample_count(), 1);
        // 重复响应（pending 已消费）被丢弃
        assert_eq!(clock.note_response(&response(1, 100, 200, 300), 500), None);
    }

    #[test]
    fn probe_interval_and_reset() {
        let mut clock = SessionClock::new();
        assert!(clock.needs_probe(0));
        clock.note_request_sent(1, 1_000_000);
        assert!(!clock.needs_probe(1_000_000 + PROBE_INTERVAL_US - 1));
        assert!(clock.needs_probe(1_000_000 + PROBE_INTERVAL_US));
        // 本地时间回退（重连）也要重新探针
        assert!(clock.needs_probe(500_000));
        clock.note_response(&response(1, 1_000_000, 1_000_100, 1_000_200), 1_000_300);
        assert!(clock.offset_us().is_some());
        clock.reset();
        assert!(clock.needs_probe(2_000_000));
        assert_eq!(clock.offset_us(), None);
        assert_eq!(clock.sample_count(), 0);
    }

    #[test]
    fn keeps_at_most_eight_samples() {
        let mut clock = SessionClock::new();
        for seq in 0..12u32 {
            let t0 = 1_000_000 + u64::from(seq) * 1_000;
            clock.note_request_sent(seq, t0);
            let resp = response(seq, t0, t0 + 100, t0 + 200);
            clock.note_response(&resp, t0 + 300).expect("sample");
        }
        assert_eq!(clock.sample_count(), MAX_SAMPLES);
        assert_eq!(clock.probes_sent(), 12);
        assert_eq!(clock.responses(), 12);
    }
}
