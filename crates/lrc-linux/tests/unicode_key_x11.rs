//! Unicode 文本注入（PICO「文本输入」→ KeyUnicode → XTEST）。
//!
//! 运行（需要能访问一个 X server；推荐一次性 Xvfb）：
//! `xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test -p lrc-linux --test unicode_key_x11 -- --ignored'`
//!
//! 断言方式：按下时立刻回查该 keycode 的 keysym 映射——临时映射只存在于按下期间，
//! 这正是被控端把「中/文」这类非 ASCII 字符送进应用的方式。
//! 测试会临时把输入焦点切到自建窗口，结束时还原，避免把字符打进用户窗口。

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
        match conn.poll_for_event()? {
            Some(Event::KeyPress(event)) => {
                let shifted = u16::from(event.state) & u16::from(KeyButMask::SHIFT) != 0;
                return Ok((true, event.detail, shifted));
            }
            Some(Event::KeyRelease(event)) => {
                let shifted = u16::from(event.state) & u16::from(KeyButMask::SHIFT) != 0;
                return Ok((false, event.detail, shifted));
            }
            Some(_) => continue,
            None => std::thread::sleep(Duration::from_millis(2)),
        }
    }
    Err("等待聚焦窗口的键盘事件超时".into())
}

/// 与 lrc-host-linux 的 `unicode_keysym` 同口径：ASCII 用码点，其余 0x01000000|cp。
fn unicode_keysym(codepoint: u32) -> u32 {
    if (0x20..=0x7e).contains(&codepoint) {
        codepoint
    } else {
        0x0100_0000 | (codepoint & 0x001f_ffff)
    }
}

#[test]
#[ignore = "需要 X server；测试会短暂切换输入焦点"]
fn unicode_text_reaches_focused_window_as_expected_keysym() -> Result<(), Box<dyn Error>> {
    let display = std::env::var("LRC_TEST_X11_DISPLAY")?;
    assert_eq!(display, std::env::var("DISPLAY")?);
    let (conn, screen) = x11rb::connect(Some(&display))?;
    let root = conn.setup().roots[screen].root;
    let focus_before = conn.get_input_focus()?.reply()?.focus;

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
        // override_redirect：绕开窗口管理器，保证 map 之后立刻 viewable，
        // 否则桌面上有 WM 时 SetInputFocus 会以 BadMatch 拒绝。
        &CreateWindowAux::new()
            .event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE)
            .override_redirect(1),
    )?
    .check()?;
    conn.map_window(window)?.check()?;
    conn.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME)?
        .check()?;
    assert_eq!(conn.get_input_focus()?.reply()?.focus, window);

    let result = (|| -> Result<(), Box<dyn Error>> {
        // 中文（临时 keycode 映射）与 ASCII（现成键位）都要落到正确的 keysym。
        //
        // 断言只取**按下**那一刻：非 ASCII 字符借用空闲 keycode，松开时映射立刻归还
        // （X11 文本输入本来就发生在 KeyPress）。抬起只校验同一 keycode 上收到释放事件。
        for ch in ['中', '文', 'l'] {
            let sym = unicode_keysym(ch as u32);
            lrc_linux::send_key(sym, true);
            let (down_press, keycode, _) = next_key(&conn)?;
            assert!(down_press, "字符 {ch} 应该先收到 KeyPress");
            let row = conn.get_keyboard_mapping(keycode, 1)?.reply()?;
            assert_eq!(
                row.keysyms[0], sym,
                "字符 {ch} 按下时 keycode {keycode} 的 keysym 应为 0x{sym:04X}，实际 0x{:04X}",
                row.keysyms[0]
            );
            lrc_linux::send_key(sym, false);
            let (down_release, keycode_up, _) = next_key(&conn)?;
            assert!(!down_release, "字符 {ch} 随后应收到 KeyRelease");
            assert_eq!(keycode_up, keycode, "字符 {ch} 的按下/抬起必须用同一 keycode");
        }

        // 大写/修饰键的合成与释放由 keyboard_x11.rs 覆盖，这里只保证文本字符本身正确。
        lrc_linux::input::release_session_keys();
        Ok(())
    })();

    // 还原焦点并销毁测试窗口（无论断言是否失败）。
    conn.set_input_focus(InputFocus::PARENT, focus_before, CURRENT_TIME)?
        .check()?;
    conn.destroy_window(window)?.check()?;
    result
}
