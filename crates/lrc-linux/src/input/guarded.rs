//! 单窗口按键和整段粘贴共享的 X11 焦点校验与成对按键。
//! 校验、注入和解除 GrabServer 必须使用同一条连接。

use super::{global, scancode_to_keysym, Input};
use lrc_proto::{text_status, WindowKey};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, KeyButMask, MapState, Window, KEY_PRESS_EVENT,
    KEY_RELEASE_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::GrabServer;

type ResultX<T> = Result<T, Box<dyn std::error::Error>>;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        _NET_ACTIVE_WINDOW,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
    }
}

/// 返回错误也必须解除抓取并 flush，应用才能处理注入的事件。
pub(crate) fn with_server_grab<T>(
    conn: &RustConnection,
    op: impl FnOnce() -> ResultX<T>,
) -> ResultX<T> {
    let grab = GrabServer::grab(conn)?;
    let result = op();
    drop(grab);
    conn.flush()?;
    result
}

/// 输入焦点常在顶层窗口的子控件上。粘贴还要核对刚入队时的具体控件。
pub(crate) fn focused(
    conn: &RustConnection,
    root: Window,
    active_atom: Atom,
    window: Option<Window>,
    expected_focus: Option<Window>,
) -> ResultX<bool> {
    let mut focus = conn.get_input_focus()?.reply()?.focus;
    if focus <= 1 || focus == root || expected_focus.is_some_and(|id| id != focus) {
        return Ok(false);
    }
    let prop = conn
        .get_property(false, root, active_atom, AtomEnum::WINDOW, 0, 1)?
        .reply()?;
    let active = prop.value32().and_then(|mut ids| ids.next());
    if prop.type_ != AtomEnum::NONE.into() && (active.is_none() || prop.bytes_after != 0) {
        return Ok(false);
    }
    // 无 EWMH 窗口管理器时仍要求实际焦点属于目标窗口。
    if window.is_some() && active.is_some() && window != active {
        return Ok(false);
    }
    let Some(target) = window.or(active) else {
        return Ok(true);
    };
    for _ in 0..32 {
        if focus <= 1 || focus == root {
            break;
        }
        if focus == target {
            return Ok(true);
        }
        focus = conn.query_tree(focus)?.reply()?.parent;
    }
    Ok(false)
}

pub(crate) fn modifiers_clear(conn: &RustConnection, root: Window) -> ResultX<bool> {
    let mask = conn.query_pointer(root)?.reply()?.mask;
    let modifiers = KeyButMask::SHIFT
        | KeyButMask::CONTROL
        | KeyButMask::MOD1
        | KeyButMask::MOD3
        | KeyButMask::MOD4
        | KeyButMask::MOD5;
    Ok(u16::from(mask) & u16::from(modifiers) == 0)
}

/// 主键按下失败也要松开已按下的修饰键，某次抬起失败仍继续松开其他键。
pub(crate) fn chord(conn: &RustConnection, root: Window, codes: &[u8]) -> ResultX<()> {
    let fake = |event, key| -> ResultX<()> {
        conn.xtest_fake_input(event, key, 0, root, 0, 0, 0)?
            .check()?;
        Ok(())
    };
    let mut down = 0;
    let pressed = codes.iter().try_for_each(|&kc| {
        fake(KEY_PRESS_EVENT, kc)?;
        down += 1;
        Ok::<(), Box<dyn std::error::Error>>(())
    });
    let mut released = Ok(());
    for &kc in codes[..down].iter().rev() {
        if let Err(err) = fake(KEY_RELEASE_EVENT, kc) {
            released = Err(err);
        }
    }
    pressed.and(released)
}

impl Input {
    /// 优先 XKB 物理键位。回退仅使用已有的键盘表，避免临时改写键位或引入额外 Shift。
    fn window_keycode(&self, scancode: u16, extended: bool) -> Option<u8> {
        self.physical_keys.keycode(scancode, extended).or_else(|| {
            let sym = scancode_to_keysym(scancode, extended)?;
            self.map.get(&sym).filter(|b| !b.shift).map(|b| b.keycode)
        })
    }
}

/// 只执行一次完整按键，current 在注入前复核会话和采集目标，不能执行其他 X11 请求。
pub fn send_window_key(xid: Window, req: WindowKey, current: impl FnOnce() -> bool) -> u8 {
    if !req.is_valid() || xid <= 1 {
        return text_status::INVALID;
    }
    let mut g = global();
    let Some(inp) = g.as_mut() else {
        return text_status::UNAVAILABLE;
    };
    inp.poll_mapping();
    let Some(key) = inp.window_keycode(req.scancode, req.extended) else {
        return text_status::UNAVAILABLE;
    };
    let pair;
    let codes = if req.ctrl {
        let Some(ctrl) = inp.window_keycode(0x1d, false) else {
            return text_status::UNAVAILABLE;
        };
        if ctrl == key {
            return text_status::INVALID;
        }
        pair = [ctrl, key];
        pair.as_slice()
    } else {
        std::slice::from_ref(&key)
    };
    let conn = &inp.conn;
    let root = inp.root;
    let Some(atoms) = Atoms::new(conn).ok().and_then(|cookie| cookie.reply().ok()) else {
        return text_status::UNAVAILABLE;
    };
    let mut failure = text_status::UNAVAILABLE;
    with_server_grab(conn, || {
        if !focused(conn, root, atoms._NET_ACTIVE_WINDOW, Some(xid), None)?
            || conn.get_window_attributes(xid)?.reply()?.map_state != MapState::VIEWABLE
        {
            return Ok(text_status::FOCUS_CHANGED);
        }
        // 窗口管理器可能已经标记最小化，早于取消映射和采集线程的下一次轮询。
        let state = conn
            .get_property(false, xid, atoms._NET_WM_STATE, AtomEnum::ATOM, 0, 64)?
            .reply()?;
        if state.bytes_after != 0
            || state
                .value32()
                .is_some_and(|mut values| values.any(|a| a == atoms._NET_WM_STATE_HIDDEN))
        {
            return Ok(text_status::FOCUS_CHANGED);
        }
        // 不接管本机按住的键，也不让本机修饰键改变这次操作。
        let held = conn.query_keymap()?.reply()?.keys;
        if !modifiers_clear(conn, root)?
            || codes
                .iter()
                .any(|&kc| held[usize::from(kc / 8)] & (1 << (kc % 8)) != 0)
        {
            return Ok(text_status::UNAVAILABLE);
        }
        if !current() {
            return Ok(text_status::FOCUS_CHANGED);
        }
        failure = text_status::UNCERTAIN;
        chord(conn, root, codes)?;
        Ok(text_status::OK)
    })
    .unwrap_or(failure)
}
