//! 仅在隔离的 Xvfb 下运行，会占用剪贴板并切换输入焦点。
//! xvfb-run -a sh -c 'LRC_TEST_X11_DISPLAY="$DISPLAY" cargo test -p lrc-linux --test paste_x11 -- --ignored'

use std::error::Error;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lrc_proto::text_status;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, InputFocus, KeyButMask, PropMode,
    WindowClass,
};
use x11rb::protocol::Event;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

#[test]
#[ignore = "需要隔离的 Xvfb，会切换焦点和剪贴板"]
fn paste_checks_focus_and_only_submits_after_target_reads_the_text() -> Result<(), Box<dyn Error>> {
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
            &CreateWindowAux::new().event_mask(EventMask::KEY_PRESS),
        )?
        .check()?;
        conn.map_window(win)?.check()?;
        Ok(win)
    };
    let target = create(root)?;
    let field = create(target)?;
    let other = create(root)?;
    let clipboard = conn.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
    let utf8 = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
    let property = conn.intern_atom(false, b"LRC_TEST_PASTE")?.reply()?.atom;
    let active = conn
        .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
        .reply()?
        .atom;
    let focus = |win, top: u32| -> Result<(), Box<dyn Error>> {
        conn.change_property(
            PropMode::REPLACE,
            root,
            active,
            AtomEnum::WINDOW,
            32,
            1,
            &top.to_ne_bytes(),
        )?
        .check()?;
        conn.set_input_focus(InputFocus::PARENT, win, CURRENT_TIME)?
            .check()?;
        Ok(())
    };
    let (sink, rx) = mpsc::channel();
    let handle = lrc_linux::clipboard::spawn(move |text| {
        let _ = sink.send(text);
    })
    .unwrap();
    focus(other, target)?;
    assert_eq!(
        handle.paste("拒绝", Some(target), false, || true),
        text_status::FOCUS_CHANGED
    );
    focus(field, other)?;
    assert_eq!(
        handle.paste("拒绝", Some(target), true, || true),
        text_status::FOCUS_CHANGED
    );
    assert_eq!(conn.get_selection_owner(clipboard)?.reply()?.owner, 0);
    assert_eq!(
        handle.paste("拒绝", None, true, || true),
        text_status::INVALID
    );

    // 正常桌面/单窗，粘贴成功后再次失焦，以及没有应用接收粘贴的场景。
    for (window, submit, change_focus, consume, expected) in [
        (None, false, false, true, text_status::OK),
        (Some(target), true, false, true, text_status::OK),
        (Some(target), true, true, true, text_status::UNCERTAIN),
        (Some(target), true, false, false, text_status::UNCERTAIN),
    ] {
        focus(field, target)?;
        let text = "远程听写，PICO 🐧";
        std::thread::scope(|scope| -> Result<(), Box<dyn Error>> {
            let job = scope.spawn(|| handle.paste(text, window, submit, || true));
            let mut pasted = false;
            let mut entered = false;
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until {
                match conn.poll_for_event()? {
                    Some(Event::KeyPress(ev)) => {
                        let mapping = conn.get_keyboard_mapping(ev.detail, 1)?.reply()?;
                        match mapping.keysyms[0] {
                            0x76 => {
                                assert!(ev.state.contains(KeyButMask::CONTROL));
                                assert_eq!(ev.event, field);
                                if consume {
                                    conn.convert_selection(
                                        field,
                                        clipboard,
                                        utf8,
                                        property,
                                        CURRENT_TIME,
                                    )?
                                    .check()?;
                                }
                            }
                            0xff0d => {
                                assert!(pasted, "不可先回车再粘贴");
                                assert_eq!(ev.event, field);
                                assert!(!entered);
                                entered = true;
                            }
                            _ => {}
                        }
                    }
                    Some(Event::SelectionNotify(ev)) => {
                        assert_eq!(ev.property, property);
                        if change_focus {
                            focus(other, other)?;
                        }
                        let data = conn
                            .get_property(true, field, property, utf8, 0, 1024)?
                            .reply()?;
                        assert_eq!(data.value, text.as_bytes());
                        assert!(!pasted);
                        pasted = true;
                    }
                    Some(_) => {}
                    None if job.is_finished() && (!consume || pasted) => break,
                    None => std::thread::sleep(Duration::from_millis(2)),
                }
            }
            assert_eq!(job.join().unwrap(), expected);
            assert_eq!(pasted, consume);
            assert_eq!(entered, submit && expected == text_status::OK);
            Ok(())
        })?;
    }
    assert!(rx.try_recv().is_err(), "不应把整段输入通过剪贴板回传");
    Ok(())
}
