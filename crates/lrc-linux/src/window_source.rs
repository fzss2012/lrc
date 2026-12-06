//! X11 窗口枚举：给 `lrc-window` 的纯逻辑层提供系统窗口。
//!
//! v1 只需要三件事：列出可投送的顶层窗口、查矩形、判存活/最小化。
//! 句柄直接用 X11 的 `Window`（u32）；根窗口与覆盖重定向窗口不会出现在列表里。

use lrc_window::{RectI, WindowRow, WindowSource, MIN_WINDOW_SIDE};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ConnectionExt as _, GetWindowAttributesReply, MapState, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

pub struct X11Source {
    conn: RustConnection,
    root: Window,
}

impl X11Source {
    pub fn connect() -> Result<Self, String> {
        let (conn, screen_num) =
            x11rb::connect(None).map_err(|e| format!("连接 X11 失败：{e}"))?;
        let root = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| format!("screen {screen_num} 不存在"))?
            .root;
        Ok(Self { conn, root })
    }

    fn atom(&self, name: &[u8]) -> Option<Atom> {
        self.conn
            .intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|r| r.atom)
    }

    fn atom_property(&self, win: Window, name: &[u8]) -> Vec<Atom> {
        let Some(atom) = self.atom(name) else {
            return Vec::new();
        };
        let Ok(cookie) = self
            .conn
            .get_property(false, win, atom, AtomEnum::ATOM, 0, 16)
        else {
            return Vec::new();
        };
        cookie
            .reply()
            .ok()
            .and_then(|r| r.value32().map(|it| it.collect()))
            .unwrap_or_default()
    }

    fn has_atom(&self, win: Window, prop: &[u8], wanted: &[u8]) -> bool {
        let Some(target) = self.atom(wanted) else {
            return false;
        };
        self.atom_property(win, prop).contains(&target)
    }

    fn title(&self, win: Window) -> String {
        for name in [&b"_NET_WM_NAME"[..], &b"WM_NAME"[..]] {
            let Some(atom) = self.atom(name) else {
                continue;
            };
            let Ok(cookie) = self
                .conn
                .get_property(false, win, atom, AtomEnum::ANY, 0, 256)
            else {
                continue;
            };
            let Ok(reply) = cookie.reply() else {
                continue;
            };
            if !reply.value.is_empty() {
                return String::from_utf8_lossy(&reply.value).trim().to_string();
            }
        }
        String::new()
    }

    fn geometry(&self, win: Window) -> Option<RectI> {
        let geom = self.conn.get_geometry(win).ok()?.reply().ok()?;
        if geom.width == 0 || geom.height == 0 {
            return None;
        }
        let translated = self
            .conn
            .translate_coordinates(win, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        Some(RectI::new(
            i32::from(translated.dst_x),
            i32::from(translated.dst_y),
            u32::from(geom.width),
            u32::from(geom.height),
        ))
    }

    fn attributes(&self, win: Window) -> Option<GetWindowAttributesReply> {
        self.conn.get_window_attributes(win).ok()?.reply().ok()
    }

    fn hidden(&self, win: Window) -> bool {
        self.has_atom(win, b"_NET_WM_STATE", b"_NET_WM_STATE_HIDDEN")
    }

    /// 系统外壳/菜单类窗口列出来也没法裁剪，直接跳过。
    fn skip(&self, win: Window, attrs: &GetWindowAttributesReply) -> bool {
        if attrs.override_redirect || attrs.class == WindowClass::INPUT_ONLY {
            return true;
        }
        const SKIP_TYPES: &[&[u8]] = &[
            b"_NET_WM_WINDOW_TYPE_DOCK",
            b"_NET_WM_WINDOW_TYPE_DESKTOP",
            b"_NET_WM_WINDOW_TYPE_TOOLTIP",
            b"_NET_WM_WINDOW_TYPE_SPLASH",
            b"_NET_WM_WINDOW_TYPE_MENU",
            b"_NET_WM_WINDOW_TYPE_POPUP_MENU",
            b"_NET_WM_WINDOW_TYPE_DROPDOWN_MENU",
            b"_NET_WM_WINDOW_TYPE_NOTIFICATION",
            b"_NET_WM_WINDOW_TYPE_DND",
        ];
        SKIP_TYPES
            .iter()
            .any(|name| self.has_atom(win, b"_NET_WM_WINDOW_TYPE", name))
    }

    fn row(&self, win: Window, display: RectI, active: Option<Window>) -> Option<WindowRow> {
        let attrs = self.attributes(win)?;
        if self.skip(win, &attrs) {
            return None;
        }
        let rect = self.geometry(win)?;
        if rect.w < MIN_WINDOW_SIDE || rect.h < MIN_WINDOW_SIDE {
            return None;
        }
        Some(WindowRow {
            handle: u64::from(win),
            rect,
            minimized: attrs.map_state != MapState::VIEWABLE || self.hidden(win),
            focused: active == Some(win),
            topmost: self.has_atom(win, b"_NET_WM_STATE", b"_NET_WM_STATE_ABOVE"),
            cross_display: !rect.inside(display),
            title: self.title(win),
        })
    }

    fn active_window(&self) -> Option<Window> {
        let atom = self.atom(b"_NET_ACTIVE_WINDOW")?;
        let reply = self
            .conn
            .get_property(false, self.root, atom, AtomEnum::WINDOW, 0, 1)
            .ok()?
            .reply()
            .ok()?;
        reply.value32().and_then(|mut it| it.next())
    }

    fn stacking(&self) -> Vec<Window> {
        for name in [&b"_NET_CLIENT_LIST_STACKING"[..], &b"_NET_CLIENT_LIST"[..]] {
            let Some(atom) = self.atom(name) else {
                continue;
            };
            let Ok(cookie) = self
                .conn
                .get_property(false, self.root, atom, AtomEnum::WINDOW, 0, 256)
            else {
                continue;
            };
            if let Ok(reply) = cookie.reply() {
                if let Some(list) = reply.value32().map(|it| it.collect::<Vec<u32>>()) {
                    if !list.is_empty() {
                        return list;
                    }
                }
            }
        }
        self.conn
            .query_tree(self.root)
            .ok()
            .and_then(|c| c.reply().ok())
            .map(|r| r.children)
            .unwrap_or_default()
    }

    fn minimized_now(&self, win: Window) -> bool {
        match self.attributes(win) {
            Some(attrs) => attrs.map_state != MapState::VIEWABLE || self.hidden(win),
            None => false,
        }
    }
}

impl WindowSource for X11Source {
    fn enumerate(&mut self, display: RectI) -> Vec<WindowRow> {
        let active = self.active_window();
        // EWMH 的 stacking 列表自下而上；列表按 z 序从上到下更好用。
        let mut windows = self.stacking();
        windows.reverse();
        windows
            .into_iter()
            .filter_map(|win| self.row(win, display, active))
            .collect()
    }

    fn alive(&mut self, handle: u64) -> bool {
        let Ok(win) = u32::try_from(handle) else {
            return false;
        };
        self.attributes(win).is_some()
    }

    fn minimized(&mut self, handle: u64) -> bool {
        let Ok(win) = u32::try_from(handle) else {
            return false;
        };
        self.minimized_now(win)
    }

    fn window_rect(&mut self, handle: u64) -> Option<RectI> {
        let win = u32::try_from(handle).ok()?;
        self.geometry(win)
    }

    fn window_row(&mut self, handle: u64, display: RectI) -> Option<WindowRow> {
        let win = u32::try_from(handle).ok()?;
        let active = self.active_window();
        self.row(win, display, active)
    }
}
