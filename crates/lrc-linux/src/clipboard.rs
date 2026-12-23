//! X11 剪贴板（`CLIPBOARD` / `UTF8_STRING`）的读写与变化监听。
//!
//! 设计取舍：
//! - **轮询** selection owner（300ms）而不是 XFixes 事件：少一个扩展依赖，剪贴板本来也不是实时业务；
//! - 写方向：我们 `set_selection_owner` 后自己持有文本，别人来 `SelectionRequest` 时即时应答；
//! - 读方向：`convert_selection` + `SelectionNotify`，只取 `UTF8_STRING`，超过 [`MAX_CLIPBOARD`] 或 INCR
//!   （超大内容）直接放弃，避免把会话撑爆。
//!
//! 回环抑制：本地变化与“刚从对端收到的文本”比较，相同就不回发。

use std::error::Error;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
    SelectionRequestEvent, Window, WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

use lrc_proto::message::MAX_CLIPBOARD;
use lrc_proto::text_status;

mod paste;

enum Command {
    Set(String),
    Paste(paste::Request, Sender<u8>),
}

/// 向剪贴板线程下发“把它设为本机剪贴板”的命令。
pub struct Handle {
    tx: Sender<Command>,
    conn: Arc<RustConnection>,
}

impl Handle {
    /// 把对端发来的文本写进本机剪贴板（同时持有 selection owner）。
    pub fn set_text(&self, text: impl Into<String>) {
        let _ = self.tx.send(Command::Set(text.into()));
    }

    /// 只在 X11 仍聚焦于目标窗口时整段粘贴。桌面模式也要锁定入队时的焦点。
    pub fn paste(
        &self,
        text: &str,
        window: Option<Window>,
        submit: bool,
        current: impl Fn() -> bool + Send + 'static,
    ) -> u8 {
        if window.is_none() && submit {
            return text_status::INVALID;
        }
        let Some(focus) = self
            .conn
            .get_input_focus()
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return text_status::UNAVAILABLE;
        };
        let (tx, rx) = mpsc::channel();
        let req = paste::Request {
            text: text.to_owned(),
            window,
            focus: focus.focus,
            current: Box::new(current),
            submit,
            deadline: Instant::now() + Duration::from_millis(1500),
        };
        if self.tx.send(Command::Paste(req, tx)).is_err() {
            return text_status::UNAVAILABLE;
        }
        rx.recv_timeout(Duration::from_secs(2))
            .unwrap_or(text_status::UNCERTAIN)
    }
}

struct Atoms {
    clipboard: Atom,
    utf8: Atom,
    targets: Atom,
    property: Atom,
    incr: Atom,
    active: Atom,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self, Box<dyn Error>> {
        let clipboard = conn.intern_atom(false, b"CLIPBOARD")?.reply()?.atom;
        let utf8 = conn.intern_atom(false, b"UTF8_STRING")?.reply()?.atom;
        let targets = conn.intern_atom(false, b"TARGETS")?.reply()?.atom;
        let property = conn.intern_atom(false, b"LRC_CLIPBOARD")?.reply()?.atom;
        let incr = conn.intern_atom(false, b"INCR")?.reply()?.atom;
        let active = conn
            .intern_atom(false, b"_NET_ACTIVE_WINDOW")?
            .reply()?
            .atom;
        Ok(Self {
            clipboard,
            utf8,
            targets,
            property,
            incr,
            active,
        })
    }
}

struct Clipboard {
    conn: Arc<RustConnection>,
    root: Window,
    win: Window,
    atoms: Atoms,
    /// 当前由我们持有的文本
    owned: Option<String>,
    /// 上一次见到或发出过的文本（回环抑制）
    last: Option<String>,
}

/// 起一个剪贴板线程：本机剪贴板变化时调用 `sink`，返回的句柄用于写剪贴板。
///
/// 连不上 X（比如无图形会话）时返回 `None`，调用方按“没有剪贴板能力”处理。
pub fn spawn(sink: impl Fn(String) + Send + 'static) -> Option<Handle> {
    spawn_with_sync(true, sink)
}

/// 仅协商整段输入时，不读本地剪贴板，也不回送变更。
pub fn spawn_with_sync(sync: bool, sink: impl Fn(String) + Send + 'static) -> Option<Handle> {
    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots[screen_num].root;
    let win = conn.generate_id().ok()?;
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        win,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .ok()?;
    let atoms = Atoms::intern(&conn).ok()?;

    let conn = Arc::new(conn);
    let handle_conn = Arc::clone(&conn);
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("lrc-clipboard".to_string())
        .spawn(move || {
            let mut clip = Clipboard {
                conn,
                root,
                win,
                atoms,
                owned: None,
                last: None,
            };
            clip.run(rx, sync, sink);
        })
        .ok()?;
    Some(Handle {
        tx,
        conn: handle_conn,
    })
}

impl Clipboard {
    fn run(&mut self, rx: Receiver<Command>, sync: bool, sink: impl Fn(String)) {
        let mut next_check = Instant::now();
        loop {
            loop {
                match self.conn.poll_for_event() {
                    Ok(Some(ev)) => {
                        if let Err(e) = self.handle_event(ev) {
                            log::warn!("剪贴板事件处理失败：{e}");
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("剪贴板连接断开：{e}");
                        return;
                    }
                }
            }
            if sync && Instant::now() >= next_check {
                next_check = Instant::now() + Duration::from_millis(300);
                match self.poll_selection() {
                    Ok(Some(text)) => {
                        if self.last.as_deref() != Some(text.as_str()) {
                            self.last = Some(text.clone());
                            sink(text);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => log::debug!("读剪贴板失败：{e}"),
                }
            }
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(Command::Set(text)) => {
                    if let Err(e) = self.own(&text) {
                        log::warn!("设置剪贴板失败：{e}");
                    }
                }
                Ok(Command::Paste(req, reply)) => {
                    let status = self.paste(&req);
                    let _ = reply.send(status);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// 自己成为 selection owner（别人粘贴时由 [`Self::serve`] 应答）。
    fn own(&mut self, text: &str) -> Result<(), Box<dyn Error>> {
        self.conn
            .set_selection_owner(self.win, self.atoms.clipboard, CURRENT_TIME)?
            .check()?;
        self.owned = Some(text.to_string());
        // 这次改动是我们自己造成的，别当成“本地变化”再发一遍。
        self.last = Some(text.to_string());
        Ok(())
    }

    /// 读一次本机剪贴板（owner 不是我们时才需要）。
    fn poll_selection(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        let owner = self
            .conn
            .get_selection_owner(self.atoms.clipboard)?
            .reply()?
            .owner;
        if owner == self.win {
            return Ok(None);
        }
        self.read_selection()
    }

    fn read_selection(&mut self) -> Result<Option<String>, Box<dyn Error>> {
        self.conn
            .convert_selection(
                self.win,
                self.atoms.clipboard,
                self.atoms.utf8,
                self.atoms.property,
                CURRENT_TIME,
            )?
            .check()?;
        let deadline = Instant::now() + Duration::from_millis(400);
        while Instant::now() < deadline {
            match self.conn.poll_for_event()? {
                Some(Event::SelectionNotify(ev)) => {
                    if ev.property == AtomEnum::NONE.into() {
                        return Ok(None);
                    }
                    let reply = self
                        .conn
                        .get_property(
                            true,
                            self.win,
                            ev.property,
                            AtomEnum::ANY,
                            0,
                            (MAX_CLIPBOARD / 4) as u32,
                        )?
                        .reply()?;
                    if reply.type_ == self.atoms.incr {
                        log::debug!("剪贴板内容走 INCR，本次跳过");
                        return Ok(None);
                    }
                    let text = match String::from_utf8(reply.value) {
                        Ok(t) => t,
                        Err(_) => return Ok(None),
                    };
                    if text.is_empty() || text.len() > MAX_CLIPBOARD {
                        return Ok(None);
                    }
                    return Ok(Some(text));
                }
                Some(other) => self.handle_event(other)?,
                None => thread::sleep(Duration::from_millis(5)),
            }
        }
        Ok(None)
    }

    fn handle_event(&mut self, ev: Event) -> Result<(), Box<dyn Error>> {
        match ev {
            Event::SelectionClear(_) => {
                // 旧的 Clear 可能在重新持有之后才从队列取出。
                if self
                    .conn
                    .get_selection_owner(self.atoms.clipboard)?
                    .reply()?
                    .owner
                    != self.win
                {
                    self.owned = None;
                }
            }
            Event::SelectionRequest(req) => {
                self.serve(req, true)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// 应答别人的粘贴请求。
    fn serve(&self, ev: SelectionRequestEvent, allow: bool) -> Result<bool, Box<dyn Error>> {
        let prop = if ev.property == AtomEnum::NONE.into() {
            ev.target
        } else {
            ev.property
        };
        let mut ok = false;
        if let Some(text) = self
            .owned
            .as_ref()
            .filter(|_| allow && ev.selection == self.atoms.clipboard)
        {
            if ev.target == self.atoms.targets {
                let list = [self.atoms.utf8, AtomEnum::STRING.into(), self.atoms.targets];
                let mut data = Vec::with_capacity(list.len() * 4);
                for atom in list {
                    data.extend_from_slice(&atom.to_ne_bytes());
                }
                ok = self
                    .conn
                    .change_property(
                        PropMode::REPLACE,
                        ev.requestor,
                        prop,
                        AtomEnum::ATOM,
                        32,
                        list.len() as u32,
                        &data,
                    )?
                    .check()
                    .is_ok();
            } else if ev.target == self.atoms.utf8 || ev.target == AtomEnum::STRING.into() {
                ok = self
                    .conn
                    .change_property(
                        PropMode::REPLACE,
                        ev.requestor,
                        prop,
                        ev.target,
                        8,
                        text.len() as u32,
                        text.as_bytes(),
                    )?
                    .check()
                    .is_ok();
            }
        }
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: ev.time,
            requestor: ev.requestor,
            selection: ev.selection,
            target: ev.target,
            property: if ok { prop } else { AtomEnum::NONE.into() },
        };
        self.conn
            .send_event(false, ev.requestor, EventMask::NO_EVENT, notify)?
            .check()?;
        Ok(ok && ev.target != self.atoms.targets)
    }
}
