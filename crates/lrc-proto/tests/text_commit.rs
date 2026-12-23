use lrc_proto::{text_status, Message, TextCommit, TextResult, MAX_TEXT_COMMIT, WINDOW_REFRESH};

#[test]
fn text_is_strict_length_delimited_utf8() {
    let req = TextCommit {
        request_id: 1,
        window_id: 0x80000002,
        submit: true,
        text: "中🙂",
    };
    let frame = Message::TextCommit(req);
    let encoded = frame.encode();
    assert_eq!(
        encoded,
        [
            0x21, 1, 0, 0, 0, 2, 0, 0, 128, 1, 7, 0, 0, 0, 0xe4, 0xb8, 0xad, 0xf0, 0x9f, 0x99,
            0x82,
        ]
    );
    assert_eq!(Message::decode(&encoded), Ok(frame));
    for n in 0..encoded.len() {
        assert!(Message::decode(&encoded[..n]).is_err());
    }
    for (i, v) in [(9, 2), (10, 6), (14, 0xff)] {
        let mut broken = encoded.clone();
        broken[i] = v;
        assert!(Message::decode(&broken).is_err());
    }
    let oversized = "x".repeat(MAX_TEXT_COMMIT + 1);
    let long = TextCommit {
        text: &oversized,
        ..req
    };
    assert!(!long.is_valid());
    assert!(Message::decode(&Message::TextCommit(long).encode()).is_err());
    assert!(TextCommit {
        text: &oversized[..MAX_TEXT_COMMIT],
        ..req
    }
    .is_valid());
}

#[test]
fn submit_requires_a_window_and_one_line() {
    let req = TextCommit {
        request_id: 1,
        window_id: 2,
        submit: true,
        text: "ok",
    };
    assert!(req.is_valid());
    assert!(!TextCommit {
        request_id: 0,
        ..req
    }
    .is_valid());
    assert!(!TextCommit {
        window_id: WINDOW_REFRESH,
        ..req
    }
    .is_valid());
    assert!(!TextCommit {
        window_id: 0,
        ..req
    }
    .is_valid());
    for text in ["", "a\r", "b\0", "c\u{1b}", "d\u{7f}"] {
        assert!(!TextCommit {
            text,
            submit: false,
            ..req
        }
        .is_valid());
    }
    for text in ["a\nb", "a\tb"] {
        assert!(!TextCommit { text, ..req }.is_valid());
        assert!(TextCommit {
            text,
            submit: false,
            window_id: 0,
            ..req
        }
        .is_valid());
    }
}

#[test]
fn results_are_correlated_and_strict() {
    let msg = Message::TextResult(TextResult {
        request_id: 27,
        status: text_status::UNCERTAIN,
    });
    assert_eq!(msg.encode(), [0x22, 27, 0, 0, 0, 4]);
    assert_eq!(Message::decode(&msg.encode()).unwrap(), msg);
    assert!(Message::decode(&[0x22, 27, 0, 0, 0, 5]).is_err());
    assert!(Message::decode(&[0x22, 27, 0, 0, 0, 0, 0]).is_err());
}
