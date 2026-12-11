//! Host 媒体状态机（§4.2、附录 B、§8.3）。
//!
//! 纯状态机：所有时间由调用方注入，不读系统时钟、不碰编码器/网络。
//! 每个事件返回需要执行的动作列表（可能为空），由会话层翻译成编码器 API / 发包。

use lrc_proto::media::MediaFeedback;

/// 进入 VIDEO 的 motion 阈值（§4.1）。
pub const ENTER_VIDEO_RATIO: f32 = 0.45;
/// 离开 VIDEO 的 motion 阈值（§4.1）。
pub const EXIT_VIDEO_RATIO: f32 = 0.10;
/// motion 连续高于 ENTER_VIDEO_RATIO 多少帧才进 VIDEO（§4.1）。
pub const ENTER_VIDEO_FRAMES: u32 = 3;
/// motion 连续低于 EXIT_VIDEO_RATIO 多少毫秒才离开 VIDEO（§4.1）。
pub const EXIT_VIDEO_MS: u64 = 250;
/// 任何模式切换的最短停留（§4.1）。
pub const MIN_MODE_DWELL_MS: u64 = 1_000;
/// CC step 达到该值进入 DEGRADED（§8.3）。
pub const DEGRADED_CC_STEP: u8 = 3;
/// DEGRADED 退出需要连续多少个无过载 feedback（§4.2）。
pub const DEGRADED_RECOVER_FEEDBACKS: u32 = 2;

/// 判定网络过载的延迟梯度阈值（§8.2）。
const OVERLOAD_DELAY_GRADIENT_US: i32 = 12_500;
/// 判定网络过载的丢包阈值（5%，§6.6/§8.2）。
const OVERLOAD_LOSS_PERMILLE: u16 = 50;

/// Host 媒体管线状态（§4.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostMediaState {
    Init,
    Video,
    Refine,
    Patch,
    VideoPending,
    Recover,
    Degraded,
    Stopped,
}

impl HostMediaState {
    pub fn label(self) -> &'static str {
        match self {
            HostMediaState::Init => "init",
            HostMediaState::Video => "video",
            HostMediaState::Refine => "refine",
            HostMediaState::Patch => "patch",
            HostMediaState::VideoPending => "video_pending",
            HostMediaState::Recover => "recover",
            HostMediaState::Degraded => "degraded",
            HostMediaState::Stopped => "stopped",
        }
    }

    /// 是否处于会持续发送视频/补丁的活动态。
    pub fn is_running(self) -> bool {
        matches!(
            self,
            HostMediaState::Video
                | HostMediaState::Refine
                | HostMediaState::Patch
                | HostMediaState::VideoPending
                | HostMediaState::Recover
                | HostMediaState::Degraded
        )
    }
}

/// 请求 IDR 的原因（日志/统计可区分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdrReason {
    ModeSwitch,
    Anchor,
    Recover,
    EncoderFailed,
    Cc,
    Manual,
}

impl IdrReason {
    pub fn label(self) -> &'static str {
        match self {
            IdrReason::ModeSwitch => "mode_switch",
            IdrReason::Anchor => "anchor",
            IdrReason::Recover => "recover",
            IdrReason::EncoderFailed => "encoder_failed",
            IdrReason::Cc => "cc",
            IdrReason::Manual => "manual",
        }
    }
}

/// 状态机要求上层执行的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineAction {
    RequestIdr { because: IdrReason },
    StartVideo,
    StopVideo,
    SendRefinePatches,
    EnterPatch,
    SendAnchor,
    ResetQp,
    EnterRecover,
    EnterDegraded,
    Stop,
}

pub type PipelineActions = Vec<PipelineAction>;

/// Host 媒体状态机。
///
/// 所有模式切换的时间基准取**最近一次** `observe_frame` 注入的 `now_ms`；
/// `on_feedback` / `on_cc_step` / `on_keyframe_ready` 本身不带时间参数，
/// 因此会话层应保持每帧先 observe_frame、再处理 feedback/CC 事件的顺序。
pub struct Pipeline {
    state: HostMediaState,
    fps: u16,
    exit_frames: u32,
    now_ms: u64,
    state_since_ms: u64,
    high_streak: u32,
    low_streak: u32,
    refine_done: bool,
    last_text_ratio: f32,
    cc_step: u8,
    degraded_return: HostMediaState,
    degraded_good_feedback: u32,
}

impl Pipeline {
    /// `fps` 用于把 250ms 的退出窗口换算成帧数；0 视为 60。
    pub fn new(fps: u16) -> Self {
        let fps = if fps == 0 { 60 } else { fps };
        let frames = (EXIT_VIDEO_MS * u64::from(fps) + 999) / 1000;
        let exit_frames = u32::try_from(frames).unwrap_or(u32::MAX).max(1);
        Self {
            state: HostMediaState::Init,
            fps,
            exit_frames,
            now_ms: 0,
            state_since_ms: 0,
            high_streak: 0,
            low_streak: 0,
            refine_done: false,
            last_text_ratio: 0.0,
            cc_step: 0,
            degraded_return: HostMediaState::Patch,
            degraded_good_feedback: 0,
        }
    }

    pub fn state(&self) -> HostMediaState {
        self.state
    }

    pub fn fps(&self) -> u16 {
        self.fps
    }

    pub fn exit_frames(&self) -> u32 {
        self.exit_frames
    }

    pub fn now_ms(&self) -> u64 {
        self.now_ms
    }

    pub fn state_since_ms(&self) -> u64 {
        self.state_since_ms
    }

    pub fn cc_step(&self) -> u8 {
        self.cc_step
    }

    pub fn last_text_ratio(&self) -> f32 {
        self.last_text_ratio
    }

    fn enter(&mut self, state: HostMediaState) {
        self.state = state;
        self.state_since_ms = self.now_ms;
        self.high_streak = 0;
        self.low_streak = 0;
        self.refine_done = false;
    }

    fn dwell_ok(&self) -> bool {
        self.now_ms.saturating_sub(self.state_since_ms) >= MIN_MODE_DWELL_MS
    }

    /// 观察一帧分类结果，驱动 VIDEO/REFINE/PATCH/VIDEO_PENDING 的滞回切换。
    pub fn observe_frame(
        &mut self,
        motion_ratio: f32,
        text_ratio: f32,
        now_ms: u64,
    ) -> PipelineActions {
        self.now_ms = now_ms;
        self.last_text_ratio = text_ratio;
        if self.state == HostMediaState::Stopped {
            return Vec::new();
        }

        if motion_ratio >= ENTER_VIDEO_RATIO {
            self.high_streak = self.high_streak.saturating_add(1);
            self.low_streak = 0;
        } else if motion_ratio <= EXIT_VIDEO_RATIO {
            self.low_streak = self.low_streak.saturating_add(1);
            self.high_streak = 0;
        } else {
            // 滞回中间地带：两边的“连续”都断掉。
            self.high_streak = 0;
            self.low_streak = 0;
        }

        match self.state {
            HostMediaState::Init | HostMediaState::Recover => Vec::new(),
            HostMediaState::Video => {
                if self.low_streak >= self.exit_frames && self.dwell_ok() {
                    self.enter(HostMediaState::Refine);
                    vec![PipelineAction::StopVideo, PipelineAction::SendRefinePatches]
                } else {
                    Vec::new()
                }
            }
            HostMediaState::Refine => {
                if self.refine_done {
                    if self.dwell_ok() {
                        self.enter(HostMediaState::Patch);
                        vec![PipelineAction::EnterPatch]
                    } else {
                        Vec::new()
                    }
                } else if self.high_streak >= ENTER_VIDEO_FRAMES && self.dwell_ok() {
                    self.enter(HostMediaState::VideoPending);
                    vec![PipelineAction::RequestIdr {
                        because: IdrReason::ModeSwitch,
                    }]
                } else {
                    Vec::new()
                }
            }
            HostMediaState::Patch => {
                if self.high_streak >= ENTER_VIDEO_FRAMES && self.dwell_ok() {
                    self.enter(HostMediaState::VideoPending);
                    vec![PipelineAction::RequestIdr {
                        because: IdrReason::ModeSwitch,
                    }]
                } else {
                    Vec::new()
                }
            }
            HostMediaState::VideoPending | HostMediaState::Degraded | HostMediaState::Stopped => {
                Vec::new()
            }
        }
    }

    /// REFINE 阶段补丁已追平（dirty_pending 为空）；满足最短停留后进入 PATCH。
    pub fn on_refine_caught_up(&mut self) -> PipelineActions {
        if self.state != HostMediaState::Refine {
            return Vec::new();
        }
        self.refine_done = true;
        if self.dwell_ok() {
            self.enter(HostMediaState::Patch);
            vec![PipelineAction::EnterPatch]
        } else {
            Vec::new()
        }
    }

    /// 编码器产出完整 AU。RECOVER 按 ANCHOR/普通 keyframe 分流；VIDEO_PENDING 到 VIDEO。
    pub fn on_keyframe_ready(&mut self, is_anchor: bool) -> PipelineActions {
        match self.state {
            HostMediaState::Init => {
                if is_anchor {
                    // INIT 只接受普通 keyframe 作为视频起点（§4.2）。
                    Vec::new()
                } else {
                    self.enter(HostMediaState::Video);
                    vec![PipelineAction::StartVideo]
                }
            }
            HostMediaState::VideoPending => {
                self.enter(HostMediaState::Video);
                vec![PipelineAction::StartVideo]
            }
            HostMediaState::Recover => {
                if is_anchor {
                    // 锚点替换基底后客户端仍留在 PATCH（§4.3）。
                    self.enter(HostMediaState::Patch);
                    vec![PipelineAction::EnterPatch]
                } else {
                    self.enter(HostMediaState::Video);
                    vec![PipelineAction::StartVideo]
                }
            }
            // PATCH 里锚点 keyframe 发出后仍留在 PATCH；VIDEO/REFINE 无需处理。
            HostMediaState::Patch
            | HostMediaState::Video
            | HostMediaState::Refine
            | HostMediaState::Degraded
            | HostMediaState::Stopped => Vec::new(),
        }
    }

    /// 编码器失败：INIT 阶段关闭并按 v1 重连；其余活动态转入 RECOVER 请求 IDR。
    pub fn on_encoder_failed(&mut self) -> PipelineActions {
        match self.state {
            HostMediaState::Stopped => Vec::new(),
            HostMediaState::Init => {
                self.enter(HostMediaState::Stopped);
                vec![PipelineAction::Stop]
            }
            HostMediaState::Degraded => Vec::new(),
            _ => {
                self.enter(HostMediaState::Recover);
                vec![
                    PipelineAction::EnterRecover,
                    PipelineAction::RequestIdr {
                        because: IdrReason::EncoderFailed,
                    },
                ]
            }
        }
    }

    /// 处理 client feedback：keyframe_missing -> RECOVER；DEGRADED 用无过载 feedback 计数恢复。
    pub fn on_feedback(&mut self, feedback: &MediaFeedback) -> PipelineActions {
        let overloaded = feedback.delay_gradient_us > OVERLOAD_DELAY_GRADIENT_US
            || feedback.loss_permille > OVERLOAD_LOSS_PERMILLE
            || feedback.late_drop > 0
            || feedback.keyframe_missing();

        match self.state {
            HostMediaState::Degraded => {
                if overloaded {
                    self.degraded_good_feedback = 0;
                    return Vec::new();
                }
                self.degraded_good_feedback = self.degraded_good_feedback.saturating_add(1);
                if self.degraded_good_feedback >= DEGRADED_RECOVER_FEEDBACKS
                    && self.cc_step < DEGRADED_CC_STEP
                {
                    return self.leave_degraded();
                }
                Vec::new()
            }
            HostMediaState::Init | HostMediaState::Stopped => Vec::new(),
            HostMediaState::Recover => {
                if feedback.keyframe_missing() {
                    vec![PipelineAction::RequestIdr {
                        because: IdrReason::Recover,
                    }]
                } else {
                    Vec::new()
                }
            }
            HostMediaState::Video
            | HostMediaState::Refine
            | HostMediaState::Patch
            | HostMediaState::VideoPending => {
                if feedback.keyframe_missing() {
                    self.enter(HostMediaState::Recover);
                    vec![
                        PipelineAction::EnterRecover,
                        PipelineAction::RequestIdr {
                            because: IdrReason::Recover,
                        },
                    ]
                } else {
                    Vec::new()
                }
            }
        }
    }

    fn leave_degraded(&mut self) -> PipelineActions {
        self.degraded_good_feedback = 0;
        match self.degraded_return {
            HostMediaState::Video => {
                self.enter(HostMediaState::Video);
                vec![PipelineAction::StartVideo]
            }
            _ => {
                self.enter(HostMediaState::Patch);
                vec![PipelineAction::EnterPatch]
            }
        }
    }

    /// CC 档位变化：step>=3 进 DEGRADED；回到 step 0 时要求编码器重置 QP。
    pub fn on_cc_step(&mut self, step: u8) -> PipelineActions {
        let step = step.min(4);
        let prev = self.cc_step;
        self.cc_step = step;
        let mut actions = Vec::new();
        if self.state == HostMediaState::Degraded {
            // 档位变化后重新累计“连续 2 个 feedback 周期”。
            if step != prev {
                self.degraded_good_feedback = 0;
            }
            // 回到 step 0 时按 §8.2 apply_step(0) 把 QP 重置到 base。
            if step == 0 && prev > 0 {
                actions.push(PipelineAction::ResetQp);
            }
            return actions;
        }
        if self.state == HostMediaState::Stopped {
            return actions;
        }
        if step >= DEGRADED_CC_STEP
            && matches!(
                self.state,
                HostMediaState::Video
                    | HostMediaState::Refine
                    | HostMediaState::Patch
                    | HostMediaState::VideoPending
                    | HostMediaState::Recover
            )
        {
            self.degraded_return = if self.state == HostMediaState::Video {
                HostMediaState::Video
            } else {
                HostMediaState::Patch
            };
            self.enter(HostMediaState::Degraded);
            self.degraded_good_feedback = 0;
            actions.push(PipelineAction::EnterDegraded);
        } else if step == 0 && prev > 0 {
            actions.push(PipelineAction::ResetQp);
        }
        actions
    }

    /// client 的 KeyframeRequest：PATCH/REFINE 发 ANCHOR；视频态请求普通 IDR。
    pub fn on_keyframe_request(&mut self) -> PipelineActions {
        match self.state {
            HostMediaState::Patch | HostMediaState::Refine => {
                vec![PipelineAction::SendAnchor]
            }
            HostMediaState::Video | HostMediaState::VideoPending | HostMediaState::Degraded => {
                vec![PipelineAction::RequestIdr {
                    because: IdrReason::Manual,
                }]
            }
            HostMediaState::Recover => vec![PipelineAction::RequestIdr {
                because: IdrReason::Recover,
            }],
            HostMediaState::Init | HostMediaState::Stopped => Vec::new(),
        }
    }

    /// 会话结束。
    pub fn on_eos(&mut self) -> PipelineActions {
        if self.state == HostMediaState::Stopped {
            return Vec::new();
        }
        self.enter(HostMediaState::Stopped);
        vec![PipelineAction::Stop]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_proto::media::feedback_flags;

    fn feedback_missing() -> MediaFeedback {
        MediaFeedback {
            flags: feedback_flags::KEYFRAME_MISSING,
            ..MediaFeedback::default()
        }
    }

    fn drive_to_refine(p: &mut Pipeline, _now: u64) -> u64 {
        assert_eq!(p.on_keyframe_ready(false), vec![PipelineAction::StartVideo]);
        // 从 1s 开始喂低 motion：15 帧满足 250ms 窗口，且 dwell 已过 1s。
        let mut now = 1_000u64;
        for _ in 0..20 {
            p.observe_frame(0.0, 0.0, now);
            now += 16;
        }
        assert_eq!(p.state(), HostMediaState::Refine);
        now
    }

    fn drive_to_patch(p: &mut Pipeline, mut now: u64) -> u64 {
        now = drive_to_refine(p, now);
        let _ = p.on_refine_caught_up();
        now += MIN_MODE_DWELL_MS;
        let actions = p.observe_frame(0.0, 0.0, now);
        assert_eq!(actions, vec![PipelineAction::EnterPatch]);
        assert_eq!(p.state(), HostMediaState::Patch);
        now
    }

    #[test]
    fn exit_frames_follow_fps() {
        assert_eq!(Pipeline::new(60).exit_frames(), 15);
        assert_eq!(Pipeline::new(30).exit_frames(), 8);
        assert_eq!(Pipeline::new(120).exit_frames(), 30);
        assert_eq!(Pipeline::new(0).exit_frames(), 15);
    }

    #[test]
    fn full_video_refine_patch_pending_video_cycle() {
        let mut p = Pipeline::new(60);
        assert_eq!(p.state(), HostMediaState::Init);
        assert_eq!(p.on_keyframe_ready(false), vec![PipelineAction::StartVideo]);
        assert_eq!(p.state(), HostMediaState::Video);
        assert!(p.on_keyframe_ready(false).is_empty());

        // 15 帧低 motion 只满足帧数，不满足最短停留。
        for i in 0..15u64 {
            let actions = p.observe_frame(0.0, 0.0, 240 + i * 16);
            assert!(actions.is_empty(), "dwell 未满足不应切模式");
        }
        assert_eq!(p.state(), HostMediaState::Video);

        let mut now = 240 + 15 * 16;
        let mut actions = Vec::new();
        while p.state() == HostMediaState::Video {
            now += 16;
            actions = p.observe_frame(0.0, 0.0, now);
            assert!(now < 5_000, "VIDEO 应不晚于 1s 后退出");
        }
        assert!(actions.contains(&PipelineAction::StopVideo));
        assert!(actions.contains(&PipelineAction::SendRefinePatches));
        assert_eq!(p.state(), HostMediaState::Refine);

        // 刚进 REFINE 未满 1s：追平信号先记住，不切模式。
        assert!(p.on_refine_caught_up().is_empty());
        assert_eq!(p.state(), HostMediaState::Refine);
        now += MIN_MODE_DWELL_MS;
        assert_eq!(
            p.observe_frame(0.0, 0.0, now),
            vec![PipelineAction::EnterPatch]
        );
        assert_eq!(p.state(), HostMediaState::Patch);

        // PATCH 的高 motion 连续 3 帧 + dwell 才进 VIDEO_PENDING。
        let patch_entered = now;
        for i in 1..=3u64 {
            assert!(p.observe_frame(1.0, 0.0, patch_entered + i * 16).is_empty());
        }
        assert_eq!(p.state(), HostMediaState::Patch);
        let trigger = patch_entered + MIN_MODE_DWELL_MS;
        assert_eq!(
            p.observe_frame(1.0, 0.0, trigger),
            vec![PipelineAction::RequestIdr {
                because: IdrReason::ModeSwitch
            }]
        );
        assert_eq!(p.state(), HostMediaState::VideoPending);
        assert_eq!(p.on_keyframe_ready(false), vec![PipelineAction::StartVideo]);
        assert_eq!(p.state(), HostMediaState::Video);
    }

    #[test]
    fn low_motion_streak_resets_on_middle_ratio() {
        let mut p = Pipeline::new(60);
        assert_eq!(p.on_keyframe_ready(false), vec![PipelineAction::StartVideo]);
        let mut now = 1_000u64;
        for _ in 0..14 {
            p.observe_frame(0.0, 0.0, now);
            now += 16;
        }
        assert_eq!(p.state(), HostMediaState::Video);
        p.observe_frame(0.25, 0.0, now);
        now += 16;
        for _ in 0..14 {
            p.observe_frame(0.0, 0.0, now);
            now += 16;
        }
        assert_eq!(
            p.state(),
            HostMediaState::Video,
            "中间值应打断低 motion 连续"
        );
        p.observe_frame(0.0, 0.0, now);
        assert_eq!(p.state(), HostMediaState::Refine);
    }

    #[test]
    fn refine_can_switch_to_pending_on_motion() {
        let mut p = Pipeline::new(60);
        let mut now = drive_to_refine(&mut p, 0);
        for _ in 0..3 {
            p.observe_frame(1.0, 0.0, now);
            now += 16;
        }
        assert_eq!(p.state(), HostMediaState::Refine);
        now += MIN_MODE_DWELL_MS;
        assert_eq!(
            p.observe_frame(1.0, 0.0, now),
            vec![PipelineAction::RequestIdr {
                because: IdrReason::ModeSwitch
            }]
        );
        assert_eq!(p.state(), HostMediaState::VideoPending);
    }

    #[test]
    fn recover_routes_anchor_to_patch_and_normal_to_video() {
        let mut p = Pipeline::new(60);
        assert_eq!(p.on_keyframe_ready(false), vec![PipelineAction::StartVideo]);
        assert_eq!(
            p.on_feedback(&feedback_missing()),
            vec![
                PipelineAction::EnterRecover,
                PipelineAction::RequestIdr {
                    because: IdrReason::Recover
                },
            ]
        );
        assert_eq!(p.state(), HostMediaState::Recover);
        assert_eq!(p.on_keyframe_ready(true), vec![PipelineAction::EnterPatch]);
        assert_eq!(p.state(), HostMediaState::Patch);

        let mut q = Pipeline::new(60);
        q.on_keyframe_ready(false);
        q.on_feedback(&feedback_missing());
        assert_eq!(q.on_keyframe_ready(false), vec![PipelineAction::StartVideo]);
        assert_eq!(q.state(), HostMediaState::Video);
    }

    #[test]
    fn degraded_needs_two_clean_feedbacks_and_cc_recovery() {
        let mut p = Pipeline::new(60);
        p.on_keyframe_ready(false);
        assert_eq!(p.on_cc_step(3), vec![PipelineAction::EnterDegraded]);
        assert_eq!(p.state(), HostMediaState::Degraded);

        let overloaded = MediaFeedback {
            delay_gradient_us: 20_000,
            ..MediaFeedback::default()
        };
        assert!(p.on_feedback(&overloaded).is_empty());
        // step 仍是 3：即使 feedback 干净也不能恢复。
        assert!(p.on_feedback(&MediaFeedback::default()).is_empty());
        assert!(p.on_feedback(&MediaFeedback::default()).is_empty());
        assert_eq!(p.state(), HostMediaState::Degraded);

        p.on_cc_step(2);
        assert!(p.on_feedback(&MediaFeedback::default()).is_empty());
        assert_eq!(
            p.on_feedback(&MediaFeedback::default()),
            vec![PipelineAction::StartVideo]
        );
        assert_eq!(p.state(), HostMediaState::Video);
    }

    #[test]
    fn degraded_from_patch_returns_to_patch() {
        let mut p = Pipeline::new(60);
        let _ = drive_to_patch(&mut p, 0);
        assert_eq!(p.on_cc_step(3), vec![PipelineAction::EnterDegraded]);
        p.on_cc_step(2);
        p.on_feedback(&MediaFeedback::default());
        assert_eq!(
            p.on_feedback(&MediaFeedback::default()),
            vec![PipelineAction::EnterPatch]
        );
        assert_eq!(p.state(), HostMediaState::Patch);
    }

    #[test]
    fn degraded_cc_zero_also_requests_qp_reset() {
        let mut p = Pipeline::new(60);
        p.on_keyframe_ready(false);
        assert_eq!(p.on_cc_step(3), vec![PipelineAction::EnterDegraded]);
        assert_eq!(p.on_cc_step(0), vec![PipelineAction::ResetQp]);
        assert_eq!(p.state(), HostMediaState::Degraded);
    }

    #[test]
    fn cc_step_zero_requests_qp_reset() {
        let mut p = Pipeline::new(60);
        p.on_keyframe_ready(false);
        assert!(p.on_cc_step(2).is_empty());
        assert_eq!(p.on_cc_step(0), vec![PipelineAction::ResetQp]);
    }

    #[test]
    fn keyframe_request_anchor_in_patch_and_idr_in_video() {
        let mut p = Pipeline::new(60);
        p.on_keyframe_ready(false);
        assert_eq!(
            p.on_keyframe_request(),
            vec![PipelineAction::RequestIdr {
                because: IdrReason::Manual
            }]
        );

        let mut q = Pipeline::new(60);
        let _ = drive_to_patch(&mut q, 0);
        assert_eq!(q.on_keyframe_request(), vec![PipelineAction::SendAnchor]);
    }

    #[test]
    fn encoder_failure_in_init_stops_for_v1_fallback() {
        let mut p = Pipeline::new(60);
        assert_eq!(p.on_encoder_failed(), vec![PipelineAction::Stop]);
        assert_eq!(p.state(), HostMediaState::Stopped);
        assert!(p.on_eos().is_empty());
    }

    #[test]
    fn eos_stops_once() {
        let mut p = Pipeline::new(60);
        p.on_keyframe_ready(false);
        assert_eq!(p.on_eos(), vec![PipelineAction::Stop]);
        assert_eq!(p.state(), HostMediaState::Stopped);
        assert!(p.on_eos().is_empty());
    }

    #[test]
    fn init_ignores_anchor_until_normal_keyframe() {
        let mut p = Pipeline::new(60);
        assert!(p.on_keyframe_ready(true).is_empty());
        assert_eq!(p.state(), HostMediaState::Init);
        assert_eq!(p.on_keyframe_ready(false), vec![PipelineAction::StartVideo]);
    }
}
