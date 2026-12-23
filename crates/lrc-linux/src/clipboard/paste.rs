//! 在同一条 X11 连接上持有剪贴板、注入快捷键、等待目标应用取走正文。
//! 不把固定延时、其他剪贴板管理器的请求或单纯的 TARGETS 查询当作粘贴成功。

use super::*;
use crate::input::guarded;

pub(super) struct Request {
    pub text: String,
    pub window: Option<Window>,
    pub focus: Window,
    pub current: Box<dyn Fn() -> bool + Send>,
    pub submit: bool,
    pub deadline: Instant,
}

type ResultX<T> = Result<T, Box<dyn Error>>;

impl Clipboard {
    fn focused(&self, req: &Request) -> ResultX<bool> {
        Ok((req.current)()
            && guarded::focused(
                &self.conn,
                self.root,
                self.atoms.active,
                req.window,
                Some(req.focus),
            )?)
    }

    fn ready(&self, req: &Request) -> ResultX<bool> {
        Ok(Instant::now() < req.deadline
            && self.focused(req)?
            && guarded::modifiers_clear(&self.conn, self.root)?)
    }

    fn owns_selection(&self) -> ResultX<bool> {
        Ok(self
            .conn
            .get_selection_owner(self.atoms.clipboard)?
            .reply()?
            .owner
            == self.win)
    }

    // 只在校验及注入时抓取服务器，不在等待 SelectionRequest 时持有。
    fn guarded(&mut self, op: impl FnOnce(&mut Self) -> ResultX<u8>) -> ResultX<u8> {
        let conn = Arc::clone(&self.conn);
        guarded::with_server_grab(&conn, || op(self))
    }

    pub(super) fn paste(&mut self, req: &Request) -> u8 {
        // 优先按当前键盘映射找 v，避免把键码写死为某一套 XKB 布局。
        let conn = &self.conn;
        let min = conn.setup().min_keycode;
        let count = conn
            .setup()
            .max_keycode
            .saturating_sub(min)
            .saturating_add(1);
        let Some(mapping) = conn
            .get_keyboard_mapping(min, count)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return text_status::UNAVAILABLE;
        };
        let key = |sym| {
            mapping
                .keysyms
                .chunks(mapping.keysyms_per_keycode.max(1) as usize)
                .position(|row| row[0] == sym)
                .map(|i| min + i as u8)
        };
        let (Some(ctrl), Some(v), Some(enter)) = (key(0xffe3), key(u32::from(b'v')), key(0xff0d))
        else {
            return text_status::UNAVAILABLE;
        };
        let mut failure = text_status::UNAVAILABLE;
        let result = self
            .guarded(|clip| {
                if !clip.ready(req)? {
                    return Ok(text_status::FOCUS_CHANGED);
                }
                clip.own(&req.text)?;
                if !clip.owns_selection()? {
                    return Ok(text_status::UNAVAILABLE);
                }
                failure = text_status::UNCERTAIN;
                guarded::chord(&clip.conn, clip.root, &[ctrl, v])?;
                Ok(text_status::OK)
            })
            .unwrap_or(failure);
        if result != text_status::OK {
            return result;
        }
        self.await_paste(req, enter)
            .unwrap_or(text_status::UNCERTAIN)
    }

    fn await_paste(&mut self, req: &Request, enter: u8) -> ResultX<u8> {
        let mut pending_read = None;
        while Instant::now() < req.deadline {
            match self.conn.poll_for_event()? {
                Some(Event::SelectionRequest(ev)) => {
                    // GTK 等会用同一 X 客户端下的隐藏窗口请求剪贴板。
                    let mask = !self.conn.setup().resource_id_mask;
                    let same_client = ev.requestor & mask == req.focus & mask;
                    let valid = self.focused(req)? && self.owns_selection()?;
                    let sent = self.serve(ev, valid && same_client)?;
                    if !valid {
                        break;
                    }
                    if sent {
                        if !req.submit {
                            return Ok(text_status::OK);
                        }
                        let prop = if ev.property == 0 {
                            ev.target
                        } else {
                            ev.property
                        };
                        pending_read = Some((ev.requestor, prop));
                    }
                }
                Some(Event::SelectionClear(_)) if !self.owns_selection()? => {
                    self.owned = None;
                    break;
                }
                Some(ev) => self.handle_event(ev)?,
                None => {
                    if let Some((win, prop)) = pending_read {
                        // 客户端读完并删除 property 才能回车；不能确认时宁可只粘贴。
                        let reply = self
                            .conn
                            .get_property(false, win, prop, AtomEnum::ANY, 0, 0)?
                            .reply()?;
                        if reply.type_ == AtomEnum::NONE.into() {
                            return self.guarded(|clip| {
                                if !clip.ready(req)? || !clip.owns_selection()? {
                                    return Ok(text_status::UNCERTAIN);
                                }
                                guarded::chord(&clip.conn, clip.root, &[enter])?;
                                Ok(text_status::OK)
                            });
                        }
                    }
                    thread::sleep(Duration::from_millis(4));
                }
            }
        }
        Ok(text_status::UNCERTAIN)
    }
}
