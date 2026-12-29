// Verify an apparently idle desktop once after a user action. If a second
// capture source actually found missed changes, keep following those changes
// briefly. An idle desktop with no interaction never starts a polling loop.
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct IdleCheck {
    input: Option<Instant>,
    changed: Option<Instant>,
    last_check: Option<Instant>,
}

impl IdleCheck {
    pub(super) fn due(&mut self, now: Instant, input: bool, refresh: bool) -> bool {
        if input {
            self.input.get_or_insert(now);
        }
        let following = self
            .changed
            .is_some_and(|t| now.duration_since(t) < Duration::from_secs(3));
        let waiting = self
            .input
            .is_some_and(|t| now.duration_since(t) >= Duration::from_millis(180));
        if !refresh && !following && !waiting {
            return false;
        }
        let interval = Duration::from_millis(if following { 66 } else { 500 });
        if !refresh
            && self
                .last_check
                .is_some_and(|t| now.duration_since(t) < interval)
        {
            return false;
        }
        self.input = None;
        self.last_check = Some(now);
        true
    }

    pub(super) fn missed_change(&mut self, now: Instant) {
        self.changed = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_input_and_stops_when_pixels_are_unchanged() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut probe = IdleCheck::default();
        assert!(!probe.due(at(0), false, false));
        assert!(!probe.due(at(1000), true, false));
        assert!(!probe.due(at(1100), true, false));
        assert!(probe.due(at(1180), true, false));
        assert!(!probe.due(at(1500), false, false));
        assert!(!probe.due(at(5000), false, false));
        assert!(probe.due(at(5001), false, true));
    }

    #[test]
    fn follows_only_confirmed_changes_with_a_bounded_rate_and_duration() {
        let mut probe = IdleCheck::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(probe.due(at(0), false, true));
        probe.missed_change(at(0));
        assert!(!probe.due(at(65), false, false));
        assert!(probe.due(at(66), false, false));
        probe.missed_change(at(66));
        assert!(probe.due(at(3050), false, false));
        assert!(!probe.due(at(3200), false, false));
    }
}
