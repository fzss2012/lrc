use lrc_proto::{Message, WindowKey, WINDOW_DESKTOP, WINDOW_REFRESH};

#[test]
fn window_keys_have_a_strict_wire_format() {
    let key = WindowKey {
        request_id: 2,
        window_id: 0x80000002,
        scancode: 0x4b,
        extended: true,
        ctrl: true,
    };
    let frame = Message::WindowKey(key);
    let mut bytes = frame.encode();
    assert_eq!(bytes, [0x23, 2, 0, 0, 0, 2, 0, 0, 128, 0x4b, 0, 3]);
    assert_eq!(Message::decode(&bytes), Ok(frame));
    for len in 0..bytes.len() {
        assert!(Message::decode(&bytes[..len]).is_err());
    }
    bytes.push(0);
    assert!(Message::decode(&bytes).is_err());
    bytes[11] = 4;
    assert!(Message::decode(&bytes[..12]).is_err());
    assert!(key.is_valid());
    assert!(!WindowKey {
        request_id: 0,
        ..key
    }
    .is_valid());
    for window_id in [WINDOW_DESKTOP, WINDOW_REFRESH] {
        assert!(!WindowKey { window_id, ..key }.is_valid());
    }
    for scancode in [0, 0x80, 0x100] {
        assert!(!WindowKey { scancode, ..key }.is_valid());
    }
}
