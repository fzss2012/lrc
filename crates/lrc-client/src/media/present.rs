//! 呈现队列与统计（spec/REALTIME-MEDIA.md §7.3）：latest-wins、jank、合成顺序。
//!
//! 纯逻辑：队列只保存“已解码待呈现”的帧引用，不持有 GPU 纹理；像素合成本身在
//! lrc-render 完成。队列容量固定 1：新完整帧覆盖尚未取走的旧帧，绝不为追帧排队。

use std::collections::VecDeque;

/// 已解码、等待呈现的一帧（只带呈现元数据，不含 GPU 资源）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFrameRef {
    pub frame_id: u32,
    pub capture_ts_us: u64,
    /// 解码完成时的本地单调微秒，用于 present_ms。
    pub decode_done_us: u64,
    pub key: bool,
}

/// 补丁合成顺序中的一层。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    VideoBase,
    Patch,
    Cursor,
}

/// 固定合成顺序：视频基底 → 补丁 → 本地光标（光标最后，保证不被补丁盖住）。
pub const COMPOSITE_ORDER: [Layer; 3] = [Layer::VideoBase, Layer::Patch, Layer::Cursor];

/// 合成顺序（供渲染层直接照抄，避免各处硬编码）。
pub fn composite_order() -> [Layer; 3] {
    COMPOSITE_ORDER
}

/// 呈现统计的 1s 滑动窗口。
const PRESENT_WINDOW_US: u64 = 1_000_000;

/// 最新帧队列 + 呈现统计。
#[derive(Debug)]
pub struct Presenter {
    display_hz: u16,
    slot: Option<VideoFrameRef>,
    taken: Option<VideoFrameRef>,
    present_times: VecDeque<u64>,
    last_present_us: Option<u64>,
    present_ms_ewma: f64,
    last_present_ms: f64,
    jank: u64,
    intervals: u64,
    presented: u64,
    dropped: u64,
}

impl Presenter {
    pub fn new(display_hz: u16) -> Self {
        Self {
            display_hz: display_hz.max(1),
            slot: None,
            taken: None,
            present_times: VecDeque::new(),
            last_present_us: None,
            present_ms_ewma: 0.0,
            last_present_ms: 0.0,
            jank: 0,
            intervals: 0,
            presented: 0,
            dropped: 0,
        }
    }

    pub fn display_hz(&self) -> u16 {
        self.display_hz
    }

    pub fn set_display_hz(&mut self, display_hz: u16) {
        self.display_hz = display_hz.max(1);
    }

    /// 合成顺序；与 [`composite_order`] 一致。
    pub fn composite_order(&self) -> [Layer; 3] {
        COMPOSITE_ORDER
    }

    fn refresh_period_us(&self) -> f64 {
        1_000_000.0 / f64::from(self.display_hz)
    }

    /// 放入最新完整帧；返回被覆盖（丢弃）的旧帧。
    pub fn push(&mut self, frame: VideoFrameRef) -> Option<VideoFrameRef> {
        let old = self.slot.replace(frame);
        debug_assert!(self.waiting() <= 1, "present 队列最多 1 帧");
        if old.is_some() {
            self.dropped = self.dropped.saturating_add(1);
        }
        old
    }

    /// 取走最新帧；没有则 None。
    pub fn take_latest(&mut self) -> Option<VideoFrameRef> {
        let frame = self.slot.take();
        if frame.is_some() {
            self.taken = frame;
        }
        frame
    }

    /// 当前等待呈现的帧数（容量 1，永远 0/1）。
    pub fn waiting(&self) -> usize {
        usize::from(self.slot.is_some())
    }

    /// 记录一次 Present。返回可测量的 present_ms（毫秒）：仅当 `frame_id` 与刚取走的
    /// 帧一致时 = `now_us - decode_done_us`；拿不到对应帧时返回 None 但照常计数。
    pub fn note_present(&mut self, frame_id: u32, now_us: u64) -> Option<f64> {
        let present_ms = match self.taken {
            Some(frame) if frame.frame_id == frame_id => {
                self.taken = None;
                let ms = now_us.saturating_sub(frame.decode_done_us) as f64 / 1000.0;
                self.last_present_ms = ms;
                self.present_ms_ewma = if self.presented == 0 {
                    ms
                } else {
                    self.present_ms_ewma * 0.8 + ms * 0.2
                };
                Some(ms)
            }
            _ => None,
        };

        if let Some(last) = self.last_present_us {
            if now_us > last {
                let interval = now_us - last;
                // jank：帧间隔 > 1.5×刷新周期（§7.3/§13.3）。
                if interval as f64 > 1.5 * self.refresh_period_us() {
                    self.jank = self.jank.saturating_add(1);
                }
                self.intervals = self.intervals.saturating_add(1);
            }
        }
        self.last_present_us = Some(now_us);
        self.presented = self.presented.saturating_add(1);

        self.present_times.push_back(now_us);
        while let Some(&front) = self.present_times.front() {
            if now_us.saturating_sub(front) > PRESENT_WINDOW_US {
                self.present_times.pop_front();
            } else {
                break;
            }
        }
        present_ms
    }

    /// 最近一次可测量的 present_ms。
    pub fn present_ms(&self) -> f64 {
        self.last_present_ms
    }

    /// present_ms 的 EWMA（日志 p95 的轻量替代）。
    pub fn present_ms_ewma(&self) -> f64 {
        self.present_ms_ewma
    }

    /// 最近 1s 的呈现帧率；样本不足 2 个时返回 0。
    pub fn present_fps(&self) -> f64 {
        match (self.present_times.front(), self.present_times.back()) {
            (Some(first), Some(last)) if self.present_times.len() >= 2 && last > first => {
                (self.present_times.len() - 1) as f64 * 1_000_000.0 / (last - first) as f64
            }
            _ => 0.0,
        }
    }

    pub fn jank_count(&self) -> u64 {
        self.jank
    }

    pub fn jank_pct(&self) -> f64 {
        if self.intervals == 0 {
            0.0
        } else {
            self.jank as f64 * 100.0 / self.intervals as f64
        }
    }

    pub fn presented(&self) -> u64 {
        self.presented
    }

    /// 被更新帧覆盖掉的旧帧数（latest-wins 丢帧）。
    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    /// 会话结束/重建纹理：清空队列与统计，保留 display_hz。
    pub fn reset(&mut self) {
        self.slot = None;
        self.taken = None;
        self.present_times.clear();
        self.last_present_us = None;
        self.present_ms_ewma = 0.0;
        self.last_present_ms = 0.0;
        self.jank = 0;
        self.intervals = 0;
        self.presented = 0;
        self.dropped = 0;
    }
}

impl Default for Presenter {
    fn default() -> Self {
        Self::new(60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(frame_id: u32) -> VideoFrameRef {
        VideoFrameRef {
            frame_id,
            capture_ts_us: 0,
            decode_done_us: 0,
            key: false,
        }
    }

    #[test]
    fn latest_wins_queue_keeps_one() {
        let mut presenter = Presenter::new(60);
        assert_eq!(presenter.waiting(), 0);
        assert_eq!(presenter.push(frame(1)), None);
        assert_eq!(presenter.waiting(), 1);
        let dropped = presenter.push(frame(2)).expect("旧帧应被丢");
        assert_eq!(dropped.frame_id, 1);
        assert_eq!(presenter.waiting(), 1, "队列容量必须为 1");
        assert_eq!(presenter.dropped(), 1);
        let latest = presenter.take_latest().expect("latest");
        assert_eq!(latest.frame_id, 2);
        assert_eq!(presenter.waiting(), 0);
        assert_eq!(presenter.take_latest(), None);
    }

    #[test]
    fn present_ms_jank_and_fps() {
        let mut presenter = Presenter::new(60);
        let mut now_us = 1_000_000u64;
        for index in 0..61u32 {
            let frame_id = index + 1;
            let mut queued = frame(frame_id);
            queued.decode_done_us = now_us - 2_000;
            presenter.push(queued);
            let taken = presenter.take_latest().expect("taken");
            let present_ms = presenter
                .note_present(taken.frame_id, now_us)
                .expect("measurable");
            assert!((present_ms - 2.0).abs() < 1e-9, "present_ms={present_ms}");
            now_us += 16_667;
        }
        let fps = presenter.present_fps();
        assert!((fps - 60.0).abs() < 0.5, "fps={fps}");
        assert_eq!(presenter.jank_count(), 0, "60Hz 正常间隔不应算 jank");
        assert_eq!(presenter.jank_pct(), 0.0);
        assert!((presenter.present_ms_ewma() - 2.0).abs() < 1e-6);

        // 40ms 卡顿 > 1.5×16.67ms → 1 次 jank
        now_us += 40_000;
        let mut late = frame(100);
        late.decode_done_us = now_us - 2_000;
        presenter.push(late);
        let taken = presenter.take_latest().expect("taken");
        presenter.note_present(taken.frame_id, now_us);
        assert_eq!(presenter.jank_count(), 1);
        assert!(presenter.jank_pct() > 0.0);
    }

    #[test]
    fn composite_order_is_video_patch_cursor() {
        assert_eq!(
            composite_order(),
            [Layer::VideoBase, Layer::Patch, Layer::Cursor]
        );
        let presenter = Presenter::new(60);
        assert_eq!(presenter.composite_order(), composite_order());
    }

    #[test]
    fn reset_clears_stats_but_keeps_hz() {
        let mut presenter = Presenter::new(120);
        presenter.push(frame(1));
        presenter.take_latest();
        presenter.note_present(1, 10_000);
        presenter.reset();
        assert_eq!(presenter.display_hz(), 120);
        assert_eq!(presenter.waiting(), 0);
        assert_eq!(presenter.presented(), 0);
        assert_eq!(presenter.present_fps(), 0.0);
    }
}
