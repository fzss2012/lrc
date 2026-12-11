//! pacing：令牌桶限速（§6.5）。
//!
//! - 5ms 窗口；目标码率 = CC 的 target_bps（调用方传 *1.05 或按需）；
//! - 普通帧按 1× 窗口突发，关键帧允许 2× 突发，但仍在 5ms 窗口内平滑；
//! - 不做实际 sleep/发包：调用方按 can_send 的结果决定何时发，避免线程阻塞。

/// 令牌桶窗口（微秒）。
pub const PACING_WINDOW_US: u64 = 5_000;

#[derive(Clone, Debug)]
pub struct Pacer {
    rate_bps: u64,
    tokens_bits: f64,
    last_us: u64,
    window_us: u64,
}

impl Pacer {
    /// 初始桶是满的（允许起手一窗突发）。
    pub fn new(rate_bps: u64) -> Self {
        Self::with_window(rate_bps, PACING_WINDOW_US)
    }

    pub fn with_window(rate_bps: u64, window_us: u64) -> Self {
        let window_us = window_us.max(1);
        let cap = Self::capacity_bits_for(rate_bps, window_us) as f64;
        Self {
            rate_bps,
            tokens_bits: cap,
            last_us: 0,
            window_us,
        }
    }

    fn capacity_bits_for(rate_bps: u64, window_us: u64) -> u64 {
        // rate_bps（bit/s）* window_us / 1e6；至少 1 bit 防止 0 码率死锁。
        (rate_bps.saturating_mul(window_us) / 1_000_000).max(1)
    }

    pub fn rate_bps(&self) -> u64 {
        self.rate_bps
    }

    /// 单窗容量（bit）。
    pub fn capacity_bits(&self) -> u64 {
        Self::capacity_bits_for(self.rate_bps, self.window_us)
    }

    pub fn set_rate(&mut self, rate_bps: u64) {
        self.rate_bps = rate_bps;
        let cap = self.capacity_bits() as f64;
        if self.tokens_bits > cap {
            self.tokens_bits = cap;
        }
    }

    fn refill(&mut self, now_us: u64) {
        if now_us > self.last_us {
            let elapsed = now_us - self.last_us;
            let add = (self.rate_bps as f64) * (elapsed as f64) / 1_000_000.0;
            // 最多存 2 窗：普通包在 can_send 里按 1 窗截断，关键帧允许借到 2 窗。
            self.tokens_bits += add;
            let cap = (self.capacity_bits() as f64) * 2.0;
            if self.tokens_bits > cap {
                self.tokens_bits = cap;
            }
            self.last_us = now_us;
        }
    }

    /// 当前可用令牌（bit，按普通 1× 窗口截断）。
    pub fn available_bits(&mut self, now_us: u64) -> u64 {
        self.refill(now_us);
        let cap = self.capacity_bits() as f64;
        self.tokens_bits.min(cap).max(0.0) as u64
    }

    /// 尝试为 bytes 字节取令牌。key 为真时允许用满 2× 窗口突发。
    pub fn can_send(&mut self, now_us: u64, bytes: usize, key: bool) -> bool {
        self.refill(now_us);
        let cap = (self.capacity_bits() as f64) * if key { 2.0 } else { 1.0 };
        if self.tokens_bits > cap {
            self.tokens_bits = cap;
        }
        let need = (bytes as f64) * 8.0;
        // 普通包不得透支；关键帧允许透支一窗（2× 突发），后续 refill 先补债。
        let floor = if key {
            -(self.capacity_bits() as f64)
        } else {
            0.0
        };
        if self.tokens_bits - need + f64::EPSILON >= floor {
            self.tokens_bits -= need;
            true
        } else {
            false
        }
    }

    /// 发完一个包后无条件记账（用于关键帧允许超发、后续靠 refill 补回）。
    pub fn charge(&mut self, now_us: u64, bytes: usize) {
        self.refill(now_us);
        self.tokens_bits -= (bytes as f64) * 8.0;
    }

    /// 按当前速率，发 bytes 还要等多久（微秒；0 = 现在就能发）。
    pub fn delay_us(&mut self, now_us: u64, bytes: usize, key: bool) -> u64 {
        self.refill(now_us);
        let cap = (self.capacity_bits() as f64) * if key { 2.0 } else { 1.0 };
        let tokens = self.tokens_bits.min(cap).max(0.0);
        let need = (bytes as f64) * 8.0;
        if tokens + f64::EPSILON >= need {
            return 0;
        }
        let missing = need - tokens;
        if self.rate_bps == 0 {
            return u64::MAX;
        }
        (missing * 1_000_000.0 / self.rate_bps as f64).ceil() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_burst_is_one_window() {
        let mut p = Pacer::new(8_000_000); // 8Mbps, 5ms 窗口 = 40_000 bit = 5000B
        assert_eq!(p.capacity_bits(), 40_000);
        assert!(p.can_send(0, 5_000, false));
        assert!(!p.can_send(0, 1, false));
        assert!(p.can_send(5_000, 5_000, false));
    }

    #[test]
    fn keyframe_allows_two_window_burst() {
        let mut p = Pacer::new(8_000_000);
        assert!(p.can_send(0, 5_000, false));
        assert!(p.can_send(0, 5_000, true));
        assert!(!p.can_send(0, 1, true));
    }

    #[test]
    fn delay_grows_with_deficit() {
        let mut p = Pacer::new(8_000_000);
        assert!(p.can_send(0, 5_000, false));
        assert_eq!(p.delay_us(0, 500, false), 500);
        assert_eq!(p.delay_us(0, 1, false), 1, "补 8bit 需要 1us");
    }

    #[test]
    fn rate_change_clamps_tokens() {
        let mut p = Pacer::new(100_000_000);
        p.set_rate(1_000_000);
        assert_eq!(p.capacity_bits(), 5_000);
        assert_eq!(p.available_bits(0), 5_000);
    }

    #[test]
    fn zero_rate_never_panics() {
        let mut p = Pacer::new(0);
        assert_eq!(p.capacity_bits(), 1);
        assert!(!p.can_send(0, 10, false));
        assert_eq!(p.delay_us(0, 10, false), u64::MAX);
    }
}
