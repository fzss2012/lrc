//! 会话状态机（规范 §3.1）。
//!
//! Idle → Discovering → Preparing → Streaming → { Degraded | Reconnecting } → Closing → Idle
//!
//! 纯逻辑，不碰 IO；超时策略由上层按本模块常量执行。

use std::fmt;

/// 规范 §3.1 的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionState {
    Idle,
    Discovering,
    Preparing,
    Streaming,
    /// 短时无帧但保持会话（显示「静止/等待」）
    Degraded,
    Reconnecting,
    Closing,
}

impl SessionState {
    /// 给 UI 的状态文案。
    pub fn label_cn(self) -> &'static str {
        match self {
            SessionState::Idle => "未连接",
            SessionState::Discovering => "正在发现设备",
            SessionState::Preparing => "正在准备投屏组件",
            SessionState::Streaming => "投屏中",
            SessionState::Degraded => "画面静止",
            SessionState::Reconnecting => "重连中",
            SessionState::Closing => "正在断开",
        }
    }
}

impl fmt::Display for SessionState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label_cn())
    }
}

/// 规范 §3.1/§4.2/§4.1 的超时策略。
pub mod timeouts {
    use std::time::Duration;

    /// Discovering 5s。
    pub const DISCOVERING: Duration = Duration::from_secs(5);
    /// Discovering 最多重试次数（规范：重试 3 次，仍失败报 E_NO_DEVICE）。
    pub const DISCOVERING_ATTEMPTS: u32 = 3;
    /// Preparing 15s。
    pub const PREPARING: Duration = Duration::from_secs(15);
    /// 无帧 30s → Degraded。
    pub const DEGRADED_AFTER: Duration = Duration::from_secs(30);
    /// 无帧 60s → 触发重连。
    pub const RECONNECT_AFTER: Duration = Duration::from_secs(60);
    /// 单次重连退避上限 30s。
    pub const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(30);
    /// 首帧超时 10s → E_NO_VIDEO（规范 §4.2）。
    pub const FIRST_FRAME: Duration = Duration::from_secs(10);
    /// 重连 3 次失败后回 Idle 并报错（规范 §3.1）。
    pub const RECONNECT_ATTEMPTS: u32 = 3;
    /// IDR 请求最小间隔（规范 §4.1：≤1 次/2s）。
    pub const IDR_MIN_INTERVAL: Duration = Duration::from_secs(2);
}

/// 无帧看门狗决策（纯函数，便于单测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SilenceAction {
    /// 一切正常（<30s 无帧或已有新帧）
    Keep,
    /// 30s 无帧：进入 Degraded，显示「静止/等待」，不判死
    Degraded,
    /// 60s 无帧：触发重连
    Reconnect,
}

/// 按无帧时长判定动作（规范 §3.1 Streaming 行）。
pub fn silence_action(silent_ms: u64) -> SilenceAction {
    if silent_ms >= timeouts::RECONNECT_AFTER.as_millis() as u64 {
        SilenceAction::Reconnect
    } else if silent_ms >= timeouts::DEGRADED_AFTER.as_millis() as u64 {
        SilenceAction::Degraded
    } else {
        SilenceAction::Keep
    }
}

/// 指数退避（1/2/4/8/16/30s 封顶），与规范「最长 30s」一致。
pub fn reconnect_backoff(attempt: u32) -> std::time::Duration {
    let secs = 1u64 << attempt.min(5);
    let capped = secs.min(timeouts::RECONNECT_BACKOFF_MAX.as_secs());
    std::time::Duration::from_secs(capped.max(1))
}

/// 合法状态迁移（规范 §3.1 的图）。
pub fn is_valid_transition(from: SessionState, to: SessionState) -> bool {
    use SessionState::*;
    matches!(
        (from, to),
        (Idle, Discovering)
            | (Discovering, Preparing)
            | (Discovering, Closing)
            | (Discovering, Idle)
            | (Preparing, Streaming)
            | (Preparing, Closing)
            | (Preparing, Idle)
            | (Streaming, Degraded)
            | (Streaming, Reconnecting)
            | (Streaming, Closing)
            | (Degraded, Streaming)
            | (Degraded, Reconnecting)
            | (Degraded, Closing)
            | (Reconnecting, Streaming)
            | (Reconnecting, Reconnecting)
            | (Reconnecting, Idle)
            | (Reconnecting, Closing)
            | (Closing, Idle)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_state_graph_is_enforced() {
        use SessionState::*;
        assert!(is_valid_transition(Idle, Discovering));
        assert!(is_valid_transition(Discovering, Preparing));
        assert!(is_valid_transition(Preparing, Streaming));
        assert!(is_valid_transition(Streaming, Degraded));
        assert!(is_valid_transition(Streaming, Reconnecting));
        assert!(is_valid_transition(Reconnecting, Streaming));
        assert!(is_valid_transition(Closing, Idle));
        assert!(!is_valid_transition(Idle, Streaming));
        assert!(!is_valid_transition(Discovering, Streaming));
        assert!(!is_valid_transition(Streaming, Preparing));
        assert!(!is_valid_transition(Closing, Streaming));
    }

    #[test]
    fn silence_thresholds_match_spec() {
        assert_eq!(silence_action(0), SilenceAction::Keep);
        assert_eq!(silence_action(29_999), SilenceAction::Keep);
        assert_eq!(silence_action(30_000), SilenceAction::Degraded);
        assert_eq!(silence_action(59_999), SilenceAction::Degraded);
        assert_eq!(silence_action(60_000), SilenceAction::Reconnect);
        assert_eq!(silence_action(120_000), SilenceAction::Reconnect);
    }

    #[test]
    fn backoff_is_capped_at_30s() {
        assert_eq!(reconnect_backoff(0).as_secs(), 1);
        assert_eq!(reconnect_backoff(1).as_secs(), 2);
        assert_eq!(reconnect_backoff(2).as_secs(), 4);
        assert_eq!(reconnect_backoff(3).as_secs(), 8);
        assert_eq!(reconnect_backoff(4).as_secs(), 16);
        assert_eq!(reconnect_backoff(5).as_secs(), 30);
        assert_eq!(reconnect_backoff(6).as_secs(), 30);
        assert_eq!(reconnect_backoff(100).as_secs(), 30);
    }
}
