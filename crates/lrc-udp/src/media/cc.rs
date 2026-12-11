//! 延迟梯度拥塞控制（spec/REALTIME-MEDIA.md §8.2/§8.3）。
//!
//! 严格按规范的伪代码实现：状态 Hold/Decrease/Increase、200ms 决策节拍、
//! target_bps 阈值只作为"至少降到该档"的下限、step 0..4 固定阶梯、FEC 开销
//! 从 target 中扣除、QP 先于 step、恢复需连续 2 个无过载 feedback 且稳定 5s。
//!
//! 所有时间由调用方注入（毫秒），不读系统时钟，便于单测和重放。

use lrc_proto::media::{MediaFeedback, NegotiatedMedia};

/// 固定降级阶梯的档位数（0..=4）。
pub const STEP_COUNT: u8 = 5;
/// 补丁模式（step 4）的锚点帧率。
pub const ANCHOR_FPS: u16 = 2;
/// 决策节拍。
pub const TICK_MS: i64 = 200;
/// 目标码率变更最小间隔。
pub const TARGET_MIN_GAP_MS: i64 = 200;
/// 升 target 的最小间隔。
pub const TARGET_INCREASE_GAP_MS: i64 = 1000;
/// 升 step 的最小间隔。
pub const STEP_RECOVER_GAP_MS: i64 = 5_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CcState {
    Hold,
    Decrease,
    Increase,
}

impl CcState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Hold => "Hold",
            Self::Decrease => "Decrease",
            Self::Increase => "Increase",
        }
    }
}

/// 单个 step 的编码尺寸与帧率（§8.2 apply_step 唯一映射）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u16,
}

/// step -> 编码尺寸/帧率。120Hz 会话在 step 0-2 用 120fps，step 3 用 30fps。
pub fn step_config(step: u8, refresh_hz: u16) -> StepConfig {
    let high = refresh_hz >= 120;
    match step {
        0 => StepConfig {
            width: 1920,
            height: 1080,
            fps: if high { 120 } else { 60 },
        },
        1 => StepConfig {
            width: 1600,
            height: 900,
            fps: if high { 120 } else { 60 },
        },
        2 => StepConfig {
            width: 1280,
            height: 720,
            fps: if high { 120 } else { 60 },
        },
        3 => StepConfig {
            width: 1280,
            height: 720,
            fps: 30,
        },
        _ => StepConfig {
            width: 1280,
            height: 720,
            fps: ANCHOR_FPS,
        },
    }
}

/// CC 配置：码率上下限来自 MediaCaps，base/max QP 来自编码器。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CcConfig {
    pub min_bps: u32,
    pub max_bps: u32,
    pub fec_max_pct: u16,
    pub base_qp: u8,
    pub max_qp: u8,
    /// 协商帧率上限（0 归一 60）。
    pub target_fps: u16,
    /// 客户端显示刷新率（120 时 step 0-2 用 120fps）。
    pub refresh_hz: u16,
    /// 起始目标码率（默认 4Mbps，会被 clamp 到 min/max）。
    pub start_bps: u32,
}

impl CcConfig {
    /// 从协商后的 MediaCaps 构造：min/max 按规范归一（0 → 1M/100M）。
    pub fn from_media(media: &NegotiatedMedia, base_qp: u8, max_qp: u8) -> Self {
        let min_bps = if media.min_bitrate_kbps == 0 {
            1_000_000
        } else {
            media.min_bitrate_kbps.saturating_mul(1000)
        };
        let max_bps = if media.max_bitrate_kbps == 0 {
            100_000_000
        } else {
            media.max_bitrate_kbps.saturating_mul(1000)
        };
        Self {
            min_bps,
            max_bps: max_bps.max(min_bps),
            fec_max_pct: media.fec_max_pct.min(50),
            base_qp,
            max_qp: max_qp.max(base_qp),
            target_fps: if media.max_fps == 0 {
                60
            } else {
                media.max_fps
            },
            refresh_hz: if media.max_refresh_hz == 0 {
                60
            } else {
                u16::from(media.max_refresh_hz)
            },
            start_bps: 4_000_000,
        }
    }

    /// 最小可用配置（host 还没拿到 MediaCaps 时的保守默认）。
    pub fn defaults() -> Self {
        Self {
            min_bps: 1_000_000,
            max_bps: 100_000_000,
            fec_max_pct: 30,
            base_qp: 26,
            max_qp: 40,
            target_fps: 60,
            refresh_hz: 60,
            start_bps: 4_000_000,
        }
    }
}

/// CC 一次决策的输出；host 按它更新编码器/发送器（changed=false 时其余字段仍是当前值）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CcDecision {
    pub changed: bool,
    pub state: CcState,
    pub target_bps: u32,
    pub fec_pct: u16,
    pub qp: u8,
    pub step: u8,
    pub width: u32,
    pub height: u32,
    pub fps: u16,
    pub request_idr: bool,
}

/// 延迟梯度拥塞控制器。
#[derive(Debug)]
pub struct Cc {
    cfg: CcConfig,
    state: CcState,
    target_bps: u32,
    fec_pct: u16,
    qp: u8,
    step: u8,
    fps: u16,
    width: u32,
    height: u32,
    good: u32,
    last_target_change_ms: i64,
    last_step_change_ms: i64,
    last_tick_ms: i64,
    last_frame_bits: u64,
    last_frame_is_key: bool,
    last_frame_id: u32,
    last_evaluated_frame_id: u32,
    rtt_ms: u32,
    last_loss: f64,
    keyframe_losses: u32,
    grad_ewma_us: f64,
    idr_pending: bool,
}

impl Cc {
    pub fn new_at(cfg: CcConfig, now_ms: i64) -> Self {
        let cfg = CcConfig {
            target_fps: if cfg.target_fps == 0 {
                60
            } else {
                cfg.target_fps
            },
            ..cfg
        };
        let target_bps = cfg.start_bps.clamp(cfg.min_bps, cfg.max_bps);
        let fec_pct = 10.min(cfg.fec_max_pct);
        let first = step_config(0, cfg.refresh_hz);
        let fps = first.fps.min(cfg.target_fps.max(1));
        Self {
            cfg,
            state: CcState::Hold,
            target_bps,
            fec_pct,
            qp: cfg.base_qp,
            step: 0,
            fps,
            width: first.width,
            height: first.height,
            good: 0,
            last_target_change_ms: now_ms - 1_000,
            last_step_change_ms: now_ms - 5_000,
            last_tick_ms: now_ms,
            last_frame_bits: 0,
            last_frame_is_key: false,
            last_frame_id: 0,
            last_evaluated_frame_id: 0,
            rtt_ms: 0,
            last_loss: 0.0,
            keyframe_losses: 0,
            grad_ewma_us: 0.0,
            idr_pending: false,
        }
    }

    pub fn new(cfg: CcConfig) -> Self {
        Self::new_at(cfg, 0)
    }

    pub fn cfg(&self) -> CcConfig {
        self.cfg
    }

    pub fn state(&self) -> CcState {
        self.state
    }

    pub fn target_bps(&self) -> u32 {
        self.target_bps
    }

    pub fn fec_pct(&self) -> u16 {
        self.fec_pct
    }

    pub fn qp(&self) -> u8 {
        self.qp
    }

    pub fn step(&self) -> u8 {
        self.step
    }

    pub fn fps(&self) -> u16 {
        self.fps
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn grad_ewma_us(&self) -> f64 {
        self.grad_ewma_us
    }

    pub fn set_rtt_ms(&mut self, rtt_ms: u32) {
        self.rtt_ms = rtt_ms;
    }

    /// 编码器每出一帧 AU 后回报（供 200ms 预算判定）。
    pub fn note_frame(&mut self, frame_id: u32, bits: u64, is_key: bool) {
        self.last_frame_id = frame_id;
        self.last_frame_bits = bits;
        self.last_frame_is_key = is_key;
    }

    /// 手动锁定/恢复 step（host 诊断或切换显示时用），会同步 fps/QP 并请求 IDR。
    pub fn set_step(&mut self, step: u8, now_ms: i64) {
        self.step = step.min(STEP_COUNT - 1);
        self.apply_step(now_ms);
    }

    fn fingerprint(&self) -> (u32, u16, u8, u8, u16) {
        (self.target_bps, self.fec_pct, self.qp, self.step, self.fps)
    }

    fn decision(&mut self, before: (u32, u16, u8, u8, u16)) -> CcDecision {
        let request_idr = std::mem::take(&mut self.idr_pending);
        CcDecision {
            changed: before != self.fingerprint(),
            state: self.state,
            target_bps: self.target_bps,
            fec_pct: self.fec_pct,
            qp: self.qp,
            step: self.step,
            width: self.width,
            height: self.height,
            fps: self.fps,
            request_idr,
        }
    }

    /// §8.2 apply_step 唯一映射：更新尺寸/帧率、QP 重置 base、记录时间、请求 IDR。
    fn apply_step(&mut self, now_ms: i64) {
        let cfg = step_config(self.step, self.cfg.refresh_hz);
        self.width = cfg.width;
        self.height = cfg.height;
        self.fps = cfg.fps.min(self.cfg.target_fps.max(1)).max(1);
        self.qp = self.cfg.base_qp;
        self.last_step_change_ms = now_ms;
        self.idr_pending = true;
    }

    fn set_target(&mut self, target_bps: u32, now_ms: i64) {
        let target_bps = target_bps.clamp(self.cfg.min_bps, self.cfg.max_bps);
        if target_bps != self.target_bps {
            self.target_bps = target_bps;
            self.last_target_change_ms = now_ms;
        }
    }

    fn set_fec(&mut self, pct: u16) {
        let pct = pct.min(self.cfg.fec_max_pct);
        if pct != self.fec_pct {
            self.fec_pct = pct;
        }
    }

    /// 处理一条 MediaFeedback（不阻塞热路径；host 每收到一条调用一次）。
    pub fn on_feedback(&mut self, f: &MediaFeedback, now_ms: i64) -> CcDecision {
        let before = self.fingerprint();
        let grad = f64::from(f.delay_gradient_us);
        self.grad_ewma_us = self.grad_ewma_us * 0.9 + grad * 0.1;
        let loss = f64::from(f.loss_permille) / 1000.0;
        self.last_loss = loss;

        if loss > 0.10 {
            self.set_fec(30);
        } else if loss > 0.05 {
            self.set_fec(20);
        }

        if self.grad_ewma_us > 12_500.0 || loss > 0.05 || f.late_drop > 0 || self.rtt_ms > 300 {
            self.state = CcState::Decrease;
            self.good = 0;
        } else if self.grad_ewma_us < 0.0 && loss < 0.01 && f.late_drop == 0 {
            self.good = self.good.saturating_add(1);
            if self.good >= 2 {
                self.state = CcState::Increase;
            }
        } else {
            self.state = CcState::Hold;
            self.good = 0;
        }

        if f.keyframe_missing() {
            self.keyframe_losses = self.keyframe_losses.saturating_add(1);
        } else {
            self.keyframe_losses = 0;
        }
        if self.keyframe_losses >= 2 {
            if self.step < STEP_COUNT - 1 {
                self.step += 1;
                self.apply_step(now_ms);
            }
            self.keyframe_losses = 0;
        }
        self.decision(before)
    }

    /// 200ms 决策节拍；调用方每个事件循环调一次即可（内部按时间节流）。
    pub fn tick(&mut self, now_ms: i64) -> CcDecision {
        let before = self.fingerprint();
        if now_ms.saturating_sub(self.last_tick_ms) < TICK_MS {
            return self.decision(before);
        }
        self.last_tick_ms = now_ms;

        if self.state == CcState::Decrease
            && now_ms.saturating_sub(self.last_target_change_ms) >= TARGET_MIN_GAP_MS
        {
            let next = ((f64::from(self.target_bps) * 0.85) as u32).max(self.cfg.min_bps);
            self.set_target(next, now_ms);
            if self.last_loss > 0.05 {
                let pct = self.fec_pct.saturating_add(5);
                self.set_fec(pct);
            }
        } else if self.state == CcState::Increase
            && self.good >= 2
            && now_ms.saturating_sub(self.last_target_change_ms) >= TARGET_INCREASE_GAP_MS
        {
            let next = ((f64::from(self.target_bps) * 1.05) as u32).min(self.cfg.max_bps);
            self.set_target(next, now_ms);
            if self.last_loss < 0.01 && self.cfg.fec_max_pct > 0 {
                self.set_fec(self.fec_pct.saturating_sub(1).max(5));
            }
        }

        // 预算：FEC 从 target 中扣除；fps 至少 1 防止除零。
        let video_bps = f64::from(self.target_bps) * (1.0 - f64::from(self.fec_pct) / 100.0);
        let frame_budget_bits = video_bps / f64::from(self.fps.max(1));
        if self.last_frame_id != 0 && self.last_frame_id != self.last_evaluated_frame_id {
            let over = if self.last_frame_is_key {
                self.last_frame_bits as f64 > 3.0 * frame_budget_bits
            } else {
                self.last_frame_bits as f64 > 1.5 * frame_budget_bits
            };
            if over {
                if self.qp < self.cfg.max_qp {
                    self.qp = self.qp.saturating_add(2).min(self.cfg.max_qp);
                } else if self.step < STEP_COUNT - 1 {
                    self.step += 1;
                    self.apply_step(now_ms);
                }
            }
            self.last_evaluated_frame_id = self.last_frame_id;
        }

        // 目标码率阈值只作为"至少降到此档"的下限；顺序固定 step 0..4。
        if self.target_bps < 3_000_000 && self.step < 1 {
            self.step = 1;
            self.apply_step(now_ms);
        }
        if self.target_bps < 2_000_000 && self.step < 2 {
            self.step = 2;
            self.apply_step(now_ms);
        }
        if self.target_bps < 1_500_000 && self.step < 3 {
            self.step = 3;
            self.apply_step(now_ms);
        }
        if self.target_bps < 1_000_000 && self.step < 4 {
            self.step = 4;
            self.apply_step(now_ms);
        }

        // 恢复：连续 2 个无过载 feedback 且稳定 5s，才升一档。
        if self.state == CcState::Increase
            && self.step > 0
            && self.good >= 2
            && now_ms.saturating_sub(self.last_step_change_ms) >= STEP_RECOVER_GAP_MS
        {
            self.step -= 1;
            self.apply_step(now_ms);
        }

        self.decision(before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_proto::media::feedback_flags;

    fn feedback(grad_us: i32, loss_permille: u16, late_drop: u16) -> MediaFeedback {
        MediaFeedback {
            flags: 0,
            feedback_seq: 1,
            media_id: 7,
            frame_id: 10,
            highest_seen: 12,
            recv_bytes: 0,
            recv_bitrate_bps: 4_000_000,
            delay_gradient_us: grad_us,
            loss_permille,
            fec_recovered: 0,
            decode_ms: 3,
            present_ms: 2,
            display_hz: 60,
            target_fps: 60,
            fec_observed_pct: 10,
            late_drop,
        }
    }

    #[test]
    fn initial_state_matches_spec_defaults() {
        let cc = Cc::new(CcConfig::defaults());
        assert_eq!(cc.state(), CcState::Hold);
        assert_eq!(cc.target_bps(), 4_000_000);
        assert_eq!(cc.fec_pct(), 10);
        assert_eq!(cc.qp(), 26);
        assert_eq!(cc.step(), 0);
        assert_eq!(cc.width(), 1920);
        assert_eq!(cc.height(), 1080);
        assert_eq!(cc.fps(), 60);
    }

    #[test]
    fn overrun_decreases_target_after_200ms() {
        let mut cc = Cc::new_at(CcConfig::defaults(), 0);
        let d = cc.on_feedback(&feedback(200_000, 0, 0), 10);
        assert_eq!(d.state, CcState::Decrease);
        // 同一 tick 内不会连续降
        let d = cc.tick(100);
        assert_eq!(d.target_bps, 4_000_000);
        let d = cc.tick(200);
        assert_eq!(d.target_bps, 3_400_000);
        assert_eq!(d.step, 0, "3.4M 还不到 step 1 阈值");
        assert!(d.changed);
        // 200ms 内不重复降
        let d = cc.tick(300);
        assert_eq!(d.target_bps, 3_400_000);
        cc.on_feedback(&feedback(200_000, 0, 0), 400);
        let d = cc.tick(600);
        assert!(d.target_bps < 3_400_000);
    }

    #[test]
    fn loss_raises_fec_and_caps_at_media_max() {
        let mut cfg = CcConfig::defaults();
        cfg.fec_max_pct = 20;
        let mut cc = Cc::new_at(cfg, 0);
        cc.on_feedback(&feedback(0, 60, 0), 10);
        assert_eq!(cc.fec_pct(), 20, "6% 丢包 → 20%，但被 fec_max 限制");
        cc.on_feedback(&feedback(0, 110, 0), 20);
        assert_eq!(cc.fec_pct(), 20);
        let mut cfg = CcConfig::defaults();
        cfg.fec_max_pct = 50;
        let mut cc = Cc::new_at(cfg, 0);
        cc.on_feedback(&feedback(0, 110, 0), 10);
        assert_eq!(cc.fec_pct(), 30);
        // decrease + 丢包 >5% 时每次 tick +5
        cc.on_feedback(&feedback(0, 60, 0), 20);
        cc.tick(200);
        assert_eq!(
            cc.fec_pct(),
            25,
            "30% 被 50% cap 允许，但上一轮 6% 丢包已把 fec 设回 20，再 +5"
        );
    }

    #[test]
    fn increase_requires_two_good_feedback_and_1s() {
        let mut cc = Cc::new_at(CcConfig::defaults(), 0);
        cc.on_feedback(&feedback(-100, 0, 0), 10);
        assert_eq!(cc.state(), CcState::Hold);
        cc.on_feedback(&feedback(-100, 0, 0), 20);
        assert_eq!(cc.state(), CcState::Increase);
        let d = cc.tick(200);
        assert_eq!(
            d.target_bps, 4_200_000,
            "初始 last_target_change=-1000，200ms 时已满 1s，可升 5%"
        );
        let d = cc.tick(400);
        assert_eq!(d.target_bps, 4_200_000, "1s 内不得再次升 target");
    }

    #[test]
    fn keyframe_losses_advance_one_step_and_request_idr() {
        let mut cc = Cc::new_at(CcConfig::defaults(), 0);
        let mut fb = feedback(0, 0, 0);
        fb.flags = feedback_flags::KEYFRAME_MISSING;
        cc.on_feedback(&fb, 10);
        assert_eq!(cc.step(), 0);
        let d = cc.on_feedback(&fb, 20);
        assert_eq!(d.step, 1);
        assert_eq!(d.width, 1600);
        assert_eq!(d.height, 900);
        assert!(d.request_idr);
        assert_eq!(d.qp, 26, "apply_step 重置 base QP");
    }

    #[test]
    fn target_thresholds_walk_down_the_step_ladder() {
        let mut cfg = CcConfig::defaults();
        cfg.min_bps = 300_000;
        let mut cc = Cc::new_at(cfg, 0);
        let mut now = 0i64;
        let mut steps = Vec::new();
        for _ in 0..40 {
            cc.on_feedback(&feedback(200_000, 0, 0), now);
            now += 200;
            let d = cc.tick(now);
            if steps.last() != Some(&d.step) {
                steps.push(d.step);
            }
            if d.step == 4 {
                break;
            }
        }
        assert_eq!(steps, vec![0, 1, 2, 3, 4]);
        assert_eq!(cc.step(), 4);
        assert_eq!(cc.width(), 1280);
        assert_eq!(cc.height(), 720);
        assert_eq!(cc.fps(), ANCHOR_FPS);
        assert!(
            cc.target_bps() >= 300_000 && cc.target_bps() < 1_000_000,
            "target 在 step 4 时已 <1Mbps 且不得低于 min_bps"
        );
    }

    #[test]
    fn recovery_needs_stable_5s() {
        let mut cc = Cc::new_at(CcConfig::defaults(), 0);
        let mut fb = feedback(0, 0, 0);
        fb.flags = feedback_flags::KEYFRAME_MISSING;
        cc.on_feedback(&fb, 10);
        cc.on_feedback(&fb, 20);
        assert_eq!(cc.step(), 1);
        cc.on_feedback(&feedback(-100, 0, 0), 30);
        cc.on_feedback(&feedback(-100, 0, 0), 40);
        assert_eq!(cc.state(), CcState::Increase);
        cc.tick(4_000);
        assert_eq!(cc.step(), 1, "5s 未到不得升档");
        cc.tick(6_000);
        assert_eq!(cc.step(), 0);
        assert_eq!(cc.width(), 1920);
    }

    #[test]
    fn frame_budget_overrun_raises_qp_then_step() {
        let mut cc = Cc::new_at(CcConfig::defaults(), 0);
        cc.note_frame(1, 1_000_000, false);
        let d = cc.tick(200);
        assert_eq!(d.qp, 28);
        assert_eq!(d.step, 0);
        cc.note_frame(2, 1_000_000, false);
        cc.tick(400);
        assert_eq!(cc.qp(), 30);
        for frame_id in 3..20u32 {
            cc.note_frame(frame_id, 1_000_000, false);
            cc.tick(i64::from(frame_id) * 200);
        }
        assert!(cc.step() > 0, "QP 到顶后应推进 step");
    }

    #[test]
    fn high_refresh_uses_120fps_for_low_steps() {
        let mut cfg = CcConfig::defaults();
        cfg.refresh_hz = 120;
        cfg.target_fps = 120;
        let cc = Cc::new_at(cfg, 0);
        assert_eq!(cc.fps(), 120);
        let mut cc = cc;
        cc.set_step(3, 0);
        assert_eq!(cc.fps(), 30);
        cc.set_step(4, 0);
        assert_eq!(cc.fps(), ANCHOR_FPS);
    }

    #[test]
    fn zero_target_fps_is_normalized() {
        let mut cfg = CcConfig::defaults();
        cfg.target_fps = 0;
        let cc = Cc::new_at(cfg, 0);
        assert_eq!(cc.fps(), 60);
        assert_eq!(step_config(0, 60).fps, 60);
        assert_eq!(step_config(1, 120).fps, 120);
        assert_eq!(step_config(3, 120).fps, 30);
        assert_eq!(step_config(4, 60).fps, ANCHOR_FPS);
    }
}
