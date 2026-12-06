//! 在一次性的 US 布局 Xvfb 中运行：
//! `xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test -p lrc-linux --test keyboard_x11 -- --ignored'`

use std::error::Error;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, KeyButMask, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

fn next_key(conn: &RustConnection) -> Result<(bool, u8, bool), Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let (down, event) = match conn.poll_for_event()? {
            Some(Event::KeyPress(event)) => (true, event),
            Some(Event::KeyRelease(event)) => (false, event),
            Some(_) => continue,
            None => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
        };
        let shifted = u16::from(event.state) & u16::from(KeyButMask::SHIFT) != 0;
        return Ok((down, event.detail, shifted));
    }
    Err("等待聚焦的 X11 窗口收到键盘事件超时".into())
}

#[test]
#[ignore = "需要专用 US 布局 Xvfb，测试会交换 A/Q 的键位映射"]
fn physical_keys_follow_layout_and_modifiers_are_released() -> Result<(), Box<dyn Error>> {
    let display = std::env::var("LRC_TEST_X11_DISPLAY")?;
    assert_eq!(display, std::env::var("DISPLAY")?);
    let (conn, screen) = x11rb::connect(Some(&display))?;
    let root = conn.setup().roots[screen].root;
    let window = conn.generate_id()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        root,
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
    conn.map_window(window)?.check()?;
    conn.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)?
        .check()?;
    assert_eq!(conn.get_input_focus()?.reply()?.focus, window);

    // 默认 Xvfb evdev/pc105 键盘。交换完整的 keysym 行而保留 XKB 物理键名。
    let (a, q, shift, enter, left) = (38, 24, 50, 36, 113);
    let a_row = conn.get_keyboard_mapping(a, 1)?.reply()?;
    let q_row = conn.get_keyboard_mapping(q, 1)?.reply()?;
    assert_eq!(a_row.keysyms[0], u32::from(b'a'));
    assert_eq!(q_row.keysyms[0], u32::from(b'q'));
    conn.change_keyboard_mapping(1, a, q_row.keysyms_per_keycode, &q_row.keysyms)?
        .check()?;
    conn.change_keyboard_mapping(1, q, a_row.keysyms_per_keycode, &a_row.keysyms)?
        .check()?;

    // 相同的字母分别走物理键与显式字符路径，在此布局中应落到两个不同的键位。
    for (scan, extended, expected) in [(0x1e, false, a), (0x1c, false, enter), (0x4b, true, left)] {
        for down in [true, false] {
            assert!(lrc_linux::send_scancode(scan, extended, down));
            assert_eq!(next_key(&conn)?, (down, expected, false));
        }
    }
    for down in [true, false] {
        lrc_linux::send_key(u32::from(b'a'), down);
        assert_eq!(next_key(&conn)?, (down, q, false));
    }

    // 大写字符需要合成 Shift；释放后输入普通键时修饰位应清零。
    lrc_linux::send_key(u32::from(b'A'), true);
    lrc_linux::send_key(u32::from(b'A'), false);
    for expected in [
        (true, shift, false),
        (true, q, true),
        (false, q, true),
        (false, shift, true),
    ] {
        assert_eq!(next_key(&conn)?, expected);
    }
    assert!(lrc_linux::send_scancode(0x2a, false, true));
    assert_eq!(next_key(&conn)?, (true, shift, false));
    lrc_linux::input::release_session_keys();
    assert_eq!(next_key(&conn)?, (false, shift, true));
    for down in [true, false] {
        assert!(lrc_linux::send_scancode(0x1e, false, down));
        assert_eq!(next_key(&conn)?, (down, a, false));
    }
    conn.change_keyboard_mapping(1, a, a_row.keysyms_per_keycode, &a_row.keysyms)?
        .check()?;
    conn.change_keyboard_mapping(1, q, q_row.keysyms_per_keycode, &q_row.keysyms)?
        .check()?;
    Ok(())
}
