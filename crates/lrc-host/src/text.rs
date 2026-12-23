//! 整段文本和窗口按键共用会话目标与序号。测试不触碰系统焦点。

use lrc_proto::{feature_bits, text_status, NegotiatedCaps, TextCommit, WindowKey, WINDOW_DESKTOP};

/// 由采集线程发布的真实视口。协议中的窗口 ID 是会话内编号，不能当 HWND。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTarget {
    Desktop,
    Window { id: u32, handle: u64 },
}

impl TextTarget {
    fn id(self) -> u32 {
        match self {
            Self::Desktop => WINDOW_DESKTOP,
            Self::Window { id, .. } => id,
        }
    }

    pub fn matches(self, id: u32, foreground: u64) -> bool {
        foreground != 0
            && self.id() == id
            && match self {
                Self::Desktop => true,
                Self::Window { handle, .. } => foreground == handle,
            }
    }
}

pub struct TextSession {
    pub target: Option<TextTarget>,
    window_key: bool,
    last_request_id: u32,
}

impl TextSession {
    pub fn negotiate(caps: NegotiatedCaps) -> Option<Self> {
        (caps.supports(feature_bits::TEXT_COMMIT) && !caps.view_only()).then_some(Self {
            target: Some(TextTarget::Desktop),
            window_key: caps.supports(feature_bits::WINDOW_KEY)
                && caps.supports(feature_bits::KEYBOARD)
                && caps.window_mode(),
            last_request_id: 0,
        })
    }

    /// 协商后，未指明目标的旧键盘消息只允许用于已确认的桌面。
    pub fn bare_key_allowed(&self) -> bool {
        !self.window_key || self.target == Some(TextTarget::Desktop)
    }

    pub fn commit(&mut self, req: &TextCommit<'_>, inject: impl FnOnce(TextTarget) -> u8) -> u8 {
        if !req.is_valid() {
            return text_status::INVALID;
        }
        self.dispatch(req.request_id, req.window_id, inject)
    }

    pub fn key(&mut self, req: &WindowKey, inject: impl FnOnce(TextTarget) -> u8) -> u8 {
        if !self.window_key {
            return text_status::UNAVAILABLE;
        }
        if !req.is_valid() {
            return text_status::INVALID;
        }
        self.dispatch(req.request_id, req.window_id, inject)
    }

    fn dispatch(&mut self, id: u32, window: u32, inject: impl FnOnce(TextTarget) -> u8) -> u8 {
        if id <= self.last_request_id {
            return text_status::UNCERTAIN;
        }
        // 先占用序号，再注入。即使部分成功或回包失败也不重放。
        self.last_request_id = id;
        match self.target {
            Some(target) if target.id() == window => inject(target),
            _ => text_status::FOCUS_CHANGED,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(features: u32) -> NegotiatedCaps {
        let mut peer = lrc_proto::legacy_peer_caps();
        peer.features = features;
        NegotiatedCaps::local_only(peer)
    }

    const KEY_CAPS: u32 = feature_bits::WINDOW_KEY
        | feature_bits::WINDOW_MODE
        | feature_bits::KEYBOARD
        | feature_bits::TEXT_COMMIT;
    const SELECTED: TextTarget = TextTarget::Window { id: 4, handle: 21 };

    fn key(request_id: u32) -> WindowKey {
        WindowKey {
            request_id,
            window_id: 4,
            scancode: 0x1c,
            extended: false,
            ctrl: false,
        }
    }

    fn request(request_id: u32) -> TextCommit<'static> {
        TextCommit {
            request_id,
            window_id: 0,
            submit: false,
            text: "你好🙂",
        }
    }

    #[test]
    fn requires_negotiated_write_access() {
        assert!(TextSession::negotiate(caps(0)).is_none());
        assert!(
            TextSession::negotiate(caps(feature_bits::TEXT_COMMIT | feature_bits::VIEW_ONLY))
                .is_none()
        );
    }

    #[test]
    fn window_key_requires_all_features_and_preserves_legacy_clients() {
        assert!(TextSession::negotiate(caps(KEY_CAPS | feature_bits::VIEW_ONLY)).is_none());
        assert!(TextSession::negotiate(caps(KEY_CAPS & !feature_bits::TEXT_COMMIT)).is_none());
        for missing in [
            feature_bits::WINDOW_KEY,
            feature_bits::WINDOW_MODE,
            feature_bits::KEYBOARD,
        ] {
            let mut s = TextSession::negotiate(caps(KEY_CAPS & !missing)).unwrap();
            s.target = Some(SELECTED);
            assert_eq!(s.key(&key(1), |_| unreachable!()), text_status::UNAVAILABLE);
            assert!(s.bare_key_allowed());
        }
    }

    #[test]
    fn window_key_enforces_target_and_shares_sequence_with_text() {
        let mut s = TextSession::negotiate(caps(KEY_CAPS)).unwrap();
        assert!(s.bare_key_allowed());
        assert_eq!(
            s.key(&key(1), |_| unreachable!()),
            text_status::FOCUS_CHANGED
        );
        s.target = None;
        assert!(!s.bare_key_allowed());
        assert_eq!(
            s.key(&key(2), |_| unreachable!()),
            text_status::FOCUS_CHANGED
        );
        s.target = Some(SELECTED);
        assert!(!s.bare_key_allowed());
        assert_eq!(s.key(&key(2), |_| unreachable!()), text_status::UNCERTAIN);
        let desktop = WindowKey {
            window_id: 0,
            ..key(3)
        };
        assert_eq!(s.key(&desktop, |_| unreachable!()), text_status::INVALID);
        let other = WindowKey {
            window_id: 5,
            ..key(3)
        };
        assert_eq!(
            s.key(&other, |_| unreachable!()),
            text_status::FOCUS_CHANGED
        );
        assert_eq!(
            s.key(&key(4), |target| {
                assert!(target.matches(4, 21));
                text_status::OK
            }),
            text_status::OK
        );
        let mut text = TextCommit {
            window_id: 4,
            ..request(4)
        };
        assert_eq!(s.commit(&text, |_| unreachable!()), text_status::UNCERTAIN);
        text.request_id = 5;
        assert_eq!(s.commit(&text, |_| text_status::OK), text_status::OK);
        assert_eq!(s.key(&key(5), |_| unreachable!()), text_status::UNCERTAIN);
    }

    #[test]
    fn protocol_id_and_foreground_handle_must_both_match() {
        let selected = TextTarget::Window {
            id: 4,
            handle: 0x10004,
        };
        assert!(selected.matches(4, 0x10004));
        assert!(!selected.matches(4, 4));
        assert!(!selected.matches(3, 0x10004));
        assert!(!selected.matches(WINDOW_DESKTOP, 0x10004));
        assert!(!TextTarget::Desktop.matches(4, 0x10004));
        assert!(!TextTarget::Desktop.matches(WINDOW_DESKTOP, 0));
        assert!(TextTarget::Desktop.matches(WINDOW_DESKTOP, 0x10004));
    }

    #[test]
    fn never_replays_after_partial_input_or_a_target_switch() {
        let mut session = TextSession::negotiate(caps(feature_bits::TEXT_COMMIT)).unwrap();
        let invalid = TextCommit {
            submit: true,
            ..request(1)
        };
        assert_eq!(
            session.commit(&invalid, |_| unreachable!()),
            text_status::INVALID
        );
        assert_eq!(
            session.commit(&request(2), |_| text_status::UNCERTAIN),
            text_status::UNCERTAIN
        );
        for id in [1, 2] {
            assert_eq!(
                session.commit(&request(id), |_| unreachable!()),
                text_status::UNCERTAIN
            );
        }
        session.target = None;
        assert_eq!(
            session.commit(&request(3), |_| unreachable!()),
            text_status::FOCUS_CHANGED
        );
        session.target = Some(TextTarget::Desktop);
        assert_eq!(
            session.commit(&request(3), |_| unreachable!()),
            text_status::UNCERTAIN
        );
        assert_eq!(
            session.commit(&request(4), |_| text_status::OK),
            text_status::OK
        );
    }
}
