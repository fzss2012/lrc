//! host 侧 MediaFeedback 去重与最新状态。
//!
//! feedback 不可靠、50ms 一条，乱序时按 feedback_seq 丢弃旧样本；host 的 CC 和
//! 补丁确认只用最新一条。

use lrc_proto::media::MediaFeedback;

/// 按 feedback_seq 去重的收件箱。
#[derive(Debug, Default)]
pub struct FeedbackInbox {
    last_seq: Option<u32>,
    latest: Option<MediaFeedback>,
    received: u64,
    stale: u64,
}

impl FeedbackInbox {
    pub fn new() -> Self {
        Self::default()
    }

    /// 收到一条 feedback；返回是否接受（比已见更新的才接受）。
    pub fn push(&mut self, feedback: MediaFeedback) -> bool {
        let newer = match self.last_seq {
            None => true,
            Some(last) => {
                let diff = feedback.feedback_seq.wrapping_sub(last);
                feedback.feedback_seq != last && diff < 0x8000_0000
            }
        };
        if !newer {
            self.stale = self.stale.saturating_add(1);
            return false;
        }
        self.last_seq = Some(feedback.feedback_seq);
        self.latest = Some(feedback);
        self.received = self.received.saturating_add(1);
        true
    }

    pub fn latest(&self) -> Option<MediaFeedback> {
        self.latest
    }

    pub fn last_seq(&self) -> Option<u32> {
        self.last_seq
    }

    /// 最新 feedback 确认的已应用媒体帧（补丁/脏集确认用）。
    pub fn applied_frame_id(&self) -> u32 {
        self.latest.map(|f| f.frame_id).unwrap_or(0)
    }

    pub fn highest_seen(&self) -> u32 {
        self.latest.map(|f| f.highest_seen).unwrap_or(0)
    }

    pub fn received(&self) -> u64 {
        self.received
    }

    pub fn stale(&self) -> u64 {
        self.stale
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb(seq: u32, frame_id: u32) -> MediaFeedback {
        MediaFeedback {
            flags: 0,
            feedback_seq: seq,
            media_id: 7,
            frame_id,
            highest_seen: frame_id,
            recv_bytes: 0,
            recv_bitrate_bps: 0,
            delay_gradient_us: 0,
            loss_permille: 0,
            fec_recovered: 0,
            decode_ms: 0,
            present_ms: 0,
            display_hz: 60,
            target_fps: 60,
            fec_observed_pct: 0,
            late_drop: 0,
        }
    }

    #[test]
    fn accepts_newer_and_drops_stale() {
        let mut inbox = FeedbackInbox::new();
        assert!(inbox.push(fb(1, 10)));
        assert!(inbox.push(fb(2, 12)));
        assert!(!inbox.push(fb(1, 10)), "旧 seq 必须丢弃");
        assert!(!inbox.push(fb(2, 12)), "重复 seq 必须丢弃");
        assert_eq!(inbox.latest().expect("latest").frame_id, 12);
        assert_eq!(inbox.applied_frame_id(), 12);
        assert_eq!(inbox.received(), 2);
        assert_eq!(inbox.stale(), 2);
    }

    #[test]
    fn seq_wraparound_keeps_newer() {
        let mut inbox = FeedbackInbox::new();
        assert!(inbox.push(fb(0xFFFF_FFFE, 5)));
        assert!(inbox.push(fb(0xFFFF_FFFF, 6)));
        assert!(!inbox.push(fb(0xFFFF_FFFE, 5)));
        assert!(inbox.push(fb(0, 7)));
        assert_eq!(inbox.applied_frame_id(), 7);
    }

    #[test]
    fn empty_inbox_reports_zero() {
        let inbox = FeedbackInbox::new();
        assert_eq!(inbox.applied_frame_id(), 0);
        assert_eq!(inbox.highest_seen(), 0);
        assert!(inbox.latest().is_none());
    }
}
