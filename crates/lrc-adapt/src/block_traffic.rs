/// Compares the cost of block deltas with the video bitrate. Full refreshes and
/// cursor traffic are one-off costs and must not contribute to these samples.
#[derive(Default)]
pub struct BlockTraffic {
    changed: u64,
    bytes: u64,
    high_samples: u8,
    bits_per_block: Option<f64>,
    keep_video: bool,
}

impl BlockTraffic {
    pub fn record_delta(&mut self, blocks: usize, bytes: usize) {
        self.changed += blocks as u64;
        self.bytes += bytes as u64;
    }

    /// Called once per reporting interval in block mode.
    pub fn should_enter_video(&mut self, seconds: f64, video_bps: u32) -> bool {
        let blocks = std::mem::take(&mut self.changed);
        let bits = std::mem::take(&mut self.bytes) as f64 * 8.0;
        let threshold = 6_000_000.0_f64.max(f64::from(video_bps) * 1.5);
        if blocks == 0 || bits <= threshold * seconds {
            self.high_samples = 0;
            return false;
        }
        self.high_samples += 1;
        if self.high_samples < 2 {
            return false;
        }
        self.high_samples = 0;
        self.bits_per_block = Some(bits / blocks as f64);
        self.keep_video = true;
        true
    }

    pub fn record_video_changes(&mut self, blocks: usize) {
        self.changed += blocks as u64;
    }

    /// While sending video, estimate what the same motion would cost as
    /// blocks using the last measured delta cost. A quiet second releases
    /// the bitrate hold so the normal area-based exit can restore sharp text.
    pub fn finish_video_interval(&mut self, seconds: f64, video_bps: u32) {
        let changed = std::mem::take(&mut self.changed);
        self.keep_video = self
            .bits_per_block
            .is_some_and(|cost| cost * changed as f64 >= f64::from(video_bps) * seconds);
    }

    pub fn keep_video(&self) -> bool {
        self.keep_video
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costly_partial_scroll_stays_in_video_until_motion_subsides() {
        let mut traffic = BlockTraffic::default();
        let target = 4_000_000;
        traffic.record_delta(600, 1_250_000);
        assert!(!traffic.should_enter_video(1.0, target));
        // Two consecutive expensive samples are required.
        assert!(!traffic.should_enter_video(1.0, target));
        traffic.record_delta(600, 1_250_000);
        assert!(!traffic.should_enter_video(1.0, target));
        traffic.record_delta(900, 1_875_000);
        assert!(traffic.should_enter_video(1.5, target));
        for _ in 0..3 {
            traffic.record_video_changes(600);
            traffic.finish_video_interval(1.0, target);
            assert!(traffic.keep_video());
        }
        traffic.record_video_changes(2);
        traffic.finish_video_interval(1.0, target);
        assert!(!traffic.keep_video());
    }

    #[test]
    fn entry_preserves_minimum_and_configured_rate_thresholds() {
        for (video_bps, block_bps, enter) in [
            (1_000_000, 5_000_000, false),
            (4_000_000, 6_000_000, false),
            (4_000_000, 6_100_000, true),
            (8_000_000, 8_000_000, false),
            (8_000_000, 12_100_000, true),
        ] {
            let mut traffic = BlockTraffic::default();
            for expected in [false, enter] {
                traffic.record_delta(300, block_bps / 8);
                assert_eq!(traffic.should_enter_video(1.0, video_bps), expected);
            }
        }
    }
}
