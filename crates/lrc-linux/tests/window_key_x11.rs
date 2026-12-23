//! 仅在隔离的 Xvfb 下运行，会切换键盘焦点并注入按键。
//! xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test -p lrc-linux --test window_key_x11 -- --ignored'

use lrc_linux::input::send_window_key;
use lrc_proto::{text_status, WindowKey};
use std::error::Error;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, KeyButMask, PropMode,
    WindowClass, KEY_PRESS_EVENT, KEY_RELEASE_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::Event;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

#[test]
#[ignore = "需要隔离的 Xvfb，会切换焦点并发送按键"]
fn window_key_targets_focused_child_and_releases_shortcuts() -> Result<(), Box<dyn Error>> {
    assert_eq!(
        std::env::var("LRC_TEST_X11_DISPLAY")?,
        std::env::var("DISPLAY")?
    );
    let (conn, screen) = x11rb::connect(None)?;
    let root = conn.setup().roots[screen].root;
    let create = |parent| -> Result<u32, Box<dyn Error>> {
        let win = conn.generate_id()?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            win,
            parent,
            0,
            0,
            100,
            100,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new().event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )?
        .check()?;
        conn.map_window(win)?.check()?;
        Ok(win)
    };
    let target = create(root)?;
    let field = create(target)?;
    let other = create(root)?;
    let active = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
        .reply()?
        .atom;
    let focus = |win, top| -> Result<(), Box<dyn Error>> {
        conn.change_property32(PropMode::REPLACE, root, active, AtomEnum::WINDOW, &[top])?
            .check()?;
        conn.set_input_focus(InputFocus::PARENT, win, CURRENT_TIME)?
            .check()?;
        Ok(())
    };
    let enter = WindowKey {
        request_id: 1,
        window_id: 42,
        scancode: 0x1c,
        extended: false,
        ctrl: false,
    };
    let press = |req| send_window_key(target, req, || true);
    focus(other, target)?;
    assert_eq!(press(enter), text_status::FOCUS_CHANGED);
    focus(field, other)?;
    assert_eq!(press(enter), text_status::FOCUS_CHANGED);
    focus(field, target)?;
    assert_eq!(
        send_window_key(target, enter, || false),
        text_status::FOCUS_CHANGED
    );
    assert_eq!(
        press(WindowKey {
            scancode: 0x7f,
            ..enter
        }),
        text_status::UNAVAILABLE
    );

    let state = conn.intern_atom(false, b"_NET_WM_STATE")?.reply()?.atom;
    let hidden = conn
        .intern_atom(false, b"_NET_WM_STATE_HIDDEN")?
        .reply()?
        .atom;
    conn.change_property32(PropMode::REPLACE, target, state, AtomEnum::ATOM, &[hidden])?
        .check()?;
    assert_eq!(press(enter), text_status::FOCUS_CHANGED);
    conn.delete_property(target, state)?.check()?;

    type KeyEvent = (u32, bool, bool); // keysym、按下、Ctrl 状态。
    let events = || -> Result<Vec<KeyEvent>, Box<dyn Error>> {
        let mut result = vec![];
        // 同步本测试连接，确保已收齐 XTEST 事件。
        conn.get_input_focus()?.reply()?;
        while let Some(ev) = conn.poll_for_event()? {
            let (key, down) = match ev {
                Event::KeyPress(ev) => (ev, true),
                Event::KeyRelease(ev) => (ev, false),
                _ => continue,
            };
            assert_eq!(key.event, field);
            let sym = conn.get_keyboard_mapping(key.detail, 1)?.reply()?.keysyms[0];
            result.push((sym, down, key.state.contains(KeyButMask::CONTROL)));
        }
        Ok(result)
    };
    assert!(events()?.is_empty());
    assert_eq!(press(enter), text_status::OK);
    assert_eq!(events()?, [(0xff0d, true, false), (0xff0d, false, false)]);
    assert_eq!(
        press(WindowKey {
            scancode: 0x4b,
            extended: true,
            ..enter
        }),
        text_status::OK
    );
    assert_eq!(events()?, [(0xff51, true, false), (0xff51, false, false)]);
    let ctrl_a = WindowKey {
        scancode: 0x1e,
        ctrl: true,
        ..enter
    };
    assert_eq!(press(ctrl_a), text_status::OK);
    assert_eq!(
        events()?,
        [
            (0xffe3, true, false),
            (0x61, true, true),
            (0x61, false, true),
            (0xffe3, false, true),
        ]
    );
    assert!(!conn
        .query_pointer(root)?
        .reply()?
        .mask
        .contains(KeyButMask::CONTROL));

    // 真实用户若已经按住 Ctrl 或主键，既不能发送，也不能替用户松键。
    let min = conn.setup().min_keycode;
    let count = conn.setup().max_keycode - min + 1;
    let mapping = conn.get_keyboard_mapping(min, count)?.reply()?;
    for sym in [0xffe3, 0x61] {
        let pos = mapping
            .keysyms
            .chunks(mapping.keysyms_per_keycode as usize)
            .position(|row| row[0] == sym)
            .unwrap();
        let key = min + pos as u8;
        conn.xtest_fake_input(KEY_PRESS_EVENT, key, 0, root, 0, 0, 0)?
            .check()?;
        assert_eq!(press(ctrl_a), text_status::UNAVAILABLE);
        conn.xtest_fake_input(KEY_RELEASE_EVENT, key, 0, root, 0, 0, 0)?
            .check()?;
        assert_eq!(events()?, [(sym, true, false), (sym, false, sym == 0xffe3)]);
    }
    conn.unmap_window(target)?.check()?;
    assert_eq!(press(enter), text_status::FOCUS_CHANGED);
    assert!(events()?.is_empty());
    Ok(())
}
