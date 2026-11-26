//! X11 窗口 + 事件泵。
//!
//! 不引 GUI 框架：窗口、事件、光标都用 x11rb 直接做，和仓库其它部分
//! （手写 Win32 窗口、x11rb 客户端）保持同一套取舍。
//!
//! 约定：
//! - 尺寸对上层全是**逻辑像素**（DPI 缩放内部处理，见 [`Window::scale`]）
//! - 每次重绘：`window.canvas()` 拿到画布画完 → `window.present()`
//! - 事件通过 [`Window::poll_events`] 批量返回，超时就是没事件（不阻塞死）

use std::collections::HashMap;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
    CreateWindowAux,
    Cursor as XCursor, EventMask, Gcontext, ImageFormat, KeyButMask, PropMode, StackMode,
    Window as XWindow, WindowClass,
};
use x11rb::protocol::Event as X11Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::CURRENT_TIME;

use crate::draw::Canvas;

/// 鼠标键（中键/右键先留着，方便以后加菜单）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

/// 光标形状。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    Arrow,
    Hand,
    IBeam,
}

impl Cursor {
    /// 在 [`Window::cursors`] 里的下标。
    fn slot(self) -> usize {
        match self {
            Cursor::Arrow => 0,
            Cursor::Hand => 1,
            Cursor::IBeam => 2,
        }
    }
}

/// 面板关心的按键（不含纯修饰键——修饰状态放在 [`KeyEvent`] 里）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// 可打印字符（已经过 Shift 映射）
    Char(char),
    Backspace,
    Delete,
    Enter,
    Tab,
    Escape,
    Left,
    Right,
    Home,
    End,
}

/// 一次按键事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// 窗口事件。坐标均为逻辑像素。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Event {
    /// 窗口需要重画（Expose/首次映射/从隐藏恢复）
    Expose,
    /// 窗口尺寸变了（固定尺寸窗口通常收不到，兜底）
    Resize,
    MouseMove {
        x: f32,
        y: f32,
    },
    MouseDown {
        x: f32,
        y: f32,
        button: MouseButton,
    },
    MouseUp {
        x: f32,
        y: f32,
        button: MouseButton,
    },
    /// 滚轮：dy > 0 向上（内容下移），单位按“行”语义由上层决定
    Wheel {
        x: f32,
        y: f32,
        dy: f32,
    },
    KeyDown(KeyEvent),
    KeyUp(KeyEvent),
    /// 焦点进入/离开（失焦时输入框收光标）
    Focus(bool),
    /// 用户点了窗口关闭按钮（WM_DELETE_WINDOW）
    Close,
}

/// 建窗参数（逻辑像素）。
#[derive(Clone, Debug)]
pub struct WindowConfig {
    pub title: String,
    pub width: u32,
    pub height: u32,
    /// 建窗后先不 map（--hidden 启动用）。
    ///
    /// 不能用"先 map 再 unmap"来隐藏：map_request 到 WM、unmap 到 server 之间有竞态，
    /// WM 有可能在 unmap 之后才把窗口 map 上（实测 --hidden 启动仍然是可见的）。
    /// 从源头不 map 就没有这个窗口期。
    pub hidden: bool,
}

impl WindowConfig {
    pub fn new(title: impl Into<String>, width: u32, height: u32) -> Self {
        Self {
            title: title.into(),
            width,
            height,
            hidden: false,
        }
    }

    /// 启动时不显示窗口（之后可以用 [`Window::show`] 叫出来）。
    pub fn hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }
}

/// 一个 keycode 的键符号（keyboard mapping 的前三列）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct KeySyms {
    base: u32,
    shift: u32,
    /// XKB 里常被 Ctrl/AltGr 用到的一列；有些布局在这里放控制字符（Ctrl+V → 0x16）。
    ctrl: u32,
}

/// X11 窗口。字段由 window-ui 实现时确定。
pub struct Window {
    conn: RustConnection,
    window: XWindow,
    gc: Gcontext,
    logical_w: u32,
    logical_h: u32,
    dev_w: u16,
    dev_h: u16,
    depth: u8,
    scale: f32,
    /// BGRA 像素缓冲，长度 = dev_w * dev_h * 4
    pixels: Vec<u8>,
    visible: bool,
    /// keycode → keysym；建窗时一次拉好，MappingNotify 时重建。
    keysyms: HashMap<u8, KeySyms>,
    wm_protocols: u32,
    wm_delete: u32,
    net_wm_name: u32,
    utf8_string: u32,
    clipboard: u32,
    incr: u32,
    clip_property: u32,
    cursors: [Option<XCursor>; 3],
    /// 等 SelectionNotify 期间攒下的其它事件（别把键鼠/重绘事件丢了）。
    pending: Vec<Event>,
}

impl Window {
    /// 连接 X11（DISPLAY）、建固定尺寸窗口、注册 WM_DELETE_WINDOW、预建 GC。
    pub fn open(cfg: WindowConfig) -> Result<Self, String> {
        let logical_w = cfg.width.max(1);
        let logical_h = cfg.height.max(1);

        let (conn, screen_num) =
            RustConnection::connect(None).map_err(|e| format!("X11 连接失败（DISPLAY 设了吗？）: {e}"))?;
        let (root, depth, visual, black_pixel) = {
            let screen = &conn.setup().roots[screen_num];
            (
                screen.root,
                screen.root_depth,
                screen.root_visual,
                screen.black_pixel,
            )
        };

        // DPI：环境变量优先，其次 Xft.dpi，clamp 到 1.0..=3.0，默认 1.0
        let scale = detect_scale(&conn, root);
        let (dev_w_u32, dev_h_u32) = device_size(logical_w, logical_h, scale);
        let dev_w = u16::try_from(dev_w_u32)
            .map_err(|_| format!("窗口宽度 {dev_w_u32} 超过 X11 的 u16 上限"))?;
        let dev_h = u16::try_from(dev_h_u32)
            .map_err(|_| format!("窗口高度 {dev_h_u32} 超过 X11 的 u16 上限"))?;

        let window = conn.generate_id().map_err(|e| format!("generate_id: {e}"))?;
        let gc = conn.generate_id().map_err(|e| format!("generate_id: {e}"))?;

        // 深色底：映射/Expose 之前不会闪一块白
        let event_mask = EventMask::EXPOSURE
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::FOCUS_CHANGE;
        let aux = CreateWindowAux::new()
            .background_pixel(black_pixel)
            .event_mask(event_mask);
        conn.create_window(
            depth,
            window,
            root,
            0,
            0,
            dev_w,
            dev_h,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )
        .map_err(|e| format!("create_window: {e}"))?;

        let wm_protocols = intern(&conn, b"WM_PROTOCOLS")?;
        let wm_delete = intern(&conn, b"WM_DELETE_WINDOW")?;
        let net_wm_name = intern(&conn, b"_NET_WM_NAME")?;
        let net_wm_pid = intern(&conn, b"_NET_WM_PID")?;
        let utf8_string = intern(&conn, b"UTF8_STRING")?;
        let clipboard = intern(&conn, b"CLIPBOARD")?;
        let incr = intern(&conn, b"INCR")?;
        let clip_property = intern(&conn, b"LRC_PANEL_CLIPBOARD")?;

        // WM_CLASS 是“instance 类”两个 NUL 结尾字符串
        conn.change_property8(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            b"lrc-panel\0LrcPanel\0",
        )
        .map_err(|e| format!("WM_CLASS: {e}"))?;
        conn.change_property32(
            PropMode::REPLACE,
            window,
            wm_protocols,
            AtomEnum::ATOM,
            &[wm_delete],
        )
        .map_err(|e| format!("WM_PROTOCOLS: {e}"))?;
        write_title(&conn, window, net_wm_name, utf8_string, &cfg.title)?;
        // 验收脚本按 pid 找窗口（xdotool search --pid）；WM/任务管理器也用它归属进程
        conn.change_property32(
            PropMode::REPLACE,
            window,
            net_wm_pid,
            AtomEnum::CARDINAL,
            &[std::process::id()],
        )
        .map_err(|e| format!("_NET_WM_PID: {e}"))?;
        if let Some(hostname) = hostname() {
            conn.change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLIENT_MACHINE,
                AtomEnum::STRING,
                hostname.as_bytes(),
            )
            .map_err(|e| format!("WM_CLIENT_MACHINE: {e}"))?;
        }

        // PMinSize|PMaxSize 都等于设备尺寸：WM 拉伸/最大化会被直接拒绝
        let hints: [u32; 9] = [
            (1u32 << 4) | (1u32 << 5),
            0,
            0,
            u32::from(dev_w),
            u32::from(dev_h),
            u32::from(dev_w),
            u32::from(dev_h),
            u32::from(dev_w),
            u32::from(dev_h),
        ];
        conn.change_property32(
            PropMode::REPLACE,
            window,
            AtomEnum::WM_NORMAL_HINTS,
            AtomEnum::WM_SIZE_HINTS,
            &hints,
        )
        .map_err(|e| format!("WM_NORMAL_HINTS: {e}"))?;

        conn.create_gc(gc, window, &CreateGCAux::new())
            .map_err(|e| format!("create_gc: {e}"))?;

        let keysyms = build_keymap(&conn)?;
        let cursors = make_cursors(&conn);
        if let Some(cursor) = cursors[0] {
            let _ = conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().cursor(cursor),
            );
        }

        let visible = !cfg.hidden;
        if visible {
            conn.map_window(window)
                .map_err(|e| format!("map_window: {e}"))?;
        }
        conn.flush().map_err(|e| format!("flush: {e}"))?;

        let need = usize::from(dev_w) * usize::from(dev_h) * 4;
        Ok(Self {
            conn,
            window,
            gc,
            logical_w,
            logical_h,
            dev_w,
            dev_h,
            depth,
            scale,
            pixels: vec![0u8; need],
            visible,
            keysyms,
            wm_protocols,
            wm_delete,
            net_wm_name,
            utf8_string,
            clipboard,
            incr,
            clip_property,
            cursors,
            pending: Vec::new(),
        })
    }

    /// 逻辑尺寸（不含 DPI 缩放）。
    pub fn logical_size(&self) -> (u32, u32) {
        (self.logical_w, self.logical_h)
    }

    /// DPI 缩放（Xft.dpi / 96，1.0 = 标准；尊重 LRC_PANEL_SCALE 环境变量）。
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// 泵事件：最多等 `timeout`，返回这一批事件（可能为空）。
    pub fn poll_events(&mut self, timeout: Duration) -> Result<Vec<Event>, String> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        if !self.pending.is_empty() {
            events.append(&mut self.pending);
        }
        loop {
            loop {
                let event = match self.conn.poll_for_event() {
                    Ok(Some(event)) => event,
                    Ok(None) => break,
                    Err(e) => return Err(format!("poll_for_event: {e}")),
                };
                if let Some(event) = self.translate_event(event) {
                    events.push(event);
                }
            }
            if !events.is_empty() {
                return Ok(events);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(events);
            }
            // 不 busy loop：5ms 一次足够面板跟手，也不烧 CPU
            std::thread::sleep((deadline - now).min(Duration::from_millis(5)));
        }
    }

    /// 取画布（借用像素缓冲）。画完必须调用 [`Window::present`]。
    pub fn canvas(&mut self) -> Canvas<'_> {
        Canvas::new(
            &mut self.pixels,
            u32::from(self.dev_w),
            u32::from(self.dev_h),
            self.scale,
        )
    }

    /// 把画布推到窗口（整窗 PutImage）。
    pub fn present(&mut self) -> Result<(), String> {
        let need = usize::from(self.dev_w) * usize::from(self.dev_h) * 4;
        if self.pixels.len() != need {
            self.pixels.resize(need, 0);
        }
        // ZPIXMAP + 24bpp：缓冲就是 X11 的 BGRX 原生格式，整窗一次推过去
        self.conn
            .put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                self.dev_w,
                self.dev_h,
                0,
                0,
                0,
                self.depth,
                &self.pixels,
            )
            .map_err(|e| format!("put_image: {e}"))?;
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(())
    }

    /// 改窗口标题（_NET_WM_NAME，UTF-8）。
    pub fn set_title(&mut self, title: &str) -> Result<(), String> {
        write_title(&self.conn, self.window, self.net_wm_name, self.utf8_string, title)?;
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(())
    }

    /// 隐藏窗口（关闭缩后台用）。
    pub fn hide(&mut self) -> Result<(), String> {
        self.conn
            .unmap_window(self.window)
            .map_err(|e| format!("unmap_window: {e}"))?;
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        self.visible = false;
        Ok(())
    }

    /// 显示并抬到前台（单实例二次启动时用）。
    pub fn show(&mut self) -> Result<(), String> {
        self.conn
            .map_window(self.window)
            .map_err(|e| format!("map_window: {e}"))?;
        let aux = ConfigureWindowAux::new().stack_mode(StackMode::ABOVE);
        self.conn
            .configure_window(self.window, &aux)
            .map_err(|e| format!("升窗: {e}"))?;
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        self.visible = true;
        Ok(())
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    /// 换光标形状（按钮悬停 = Hand，输入框 = IBeam）。
    pub fn set_cursor(&mut self, cursor: Cursor) -> Result<(), String> {
        let slot = cursor.slot();
        let Some(cursor) = self.cursors[slot] else {
            // 系统没有 cursor 字体：保持默认箭头，不算致命错误
            return Ok(());
        };
        let aux = ChangeWindowAttributesAux::new().cursor(cursor);
        self.conn
            .change_window_attributes(self.window, &aux)
            .map_err(|e| format!("换光标: {e}"))?;
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(())
    }

    /// 读系统剪贴板文本（Ctrl+V 用）。读不到/超时返回 None。
    ///
    /// 实现提示：X11 selection 转换（UTF8_STRING），嵌套事件循环等 SelectionNotify，
    /// 注意总超时预算。做不动可以先返回 None，面板会退化成只能手打。
    pub fn request_selection_text(&mut self, timeout: Duration) -> Option<String> {
        // 总预算最多 300ms：粘贴拿不到就退化成手打，不能把 UI 卡住
        let timeout = timeout.min(Duration::from_millis(300));
        let deadline = Instant::now() + timeout;
        let _ = self
            .conn
            .delete_property(self.window, self.clip_property);
        let _ = self.conn.convert_selection(
            self.window,
            self.clipboard,
            self.utf8_string,
            self.clip_property,
            CURRENT_TIME,
        );
        if self.conn.flush().is_err() {
            return None;
        }
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(X11Event::SelectionNotify(ev))) => {
                    if ev.requestor != self.window || ev.selection != self.clipboard {
                        continue;
                    }
                    if ev.property == 0 {
                        // 剪贴板为空/没有 owner
                        return None;
                    }
                    return self.read_selection_property(ev.property);
                }
                Ok(Some(event)) => {
                    if let Some(event) = self.translate_event(event) {
                        self.pending.push(event);
                    }
                }
                Ok(None) => {}
                Err(_) => return None,
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            std::thread::sleep((deadline - now).min(Duration::from_millis(5)));
        }
    }

    /// 读 selection 转换结果（UTF8_STRING）。INCR 增量传输直接放弃。
    fn read_selection_property(&mut self, property: u32) -> Option<String> {
        let reply = self
            .conn
            .get_property(
                false,
                self.window,
                property,
                AtomEnum::ANY,
                0,
                // 4 MiB / 4，够普通剪贴板文本了
                1024 * 1024,
            )
            .ok()?
            .reply()
            .ok()?;
        let _ = self.conn.delete_property(self.window, property);
        if reply.type_ == self.incr {
            return None;
        }
        if reply.format != 8 {
            return None;
        }
        let end = reply
            .value
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(reply.value.len());
        let text = std::str::from_utf8(&reply.value[..end]).ok()?;
        let trimmed = text.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    /// X11 事件 → 面板事件。None 表示这个事件面板不关心。
    fn translate_event(&mut self, event: X11Event) -> Option<Event> {
        match event {
            X11Event::Expose(_) => Some(Event::Expose),
            X11Event::ConfigureNotify(ev) => {
                // 固定尺寸窗口原则上收不到“尺寸变化”事件；万一 WM 硬改（或别的
                // 客户端直接 ConfigureWindow），只做兜底通知，不跟 WM 抢控制权
                // （反复 ConfigureWindow 回去会和 WM 的 maximize 打成事件风暴）。
                if ev.window == self.window && (ev.width != self.dev_w || ev.height != self.dev_h) {
                    Some(Event::Resize)
                } else {
                    None
                }
            }
            X11Event::MotionNotify(ev) => Some(Event::MouseMove {
                x: self.logical_x(ev.event_x),
                y: self.logical_y(ev.event_y),
            }),
            X11Event::ButtonPress(ev) => self.mouse_event(ev.detail, ev.event_x, ev.event_y, true),
            X11Event::ButtonRelease(ev) => {
                self.mouse_event(ev.detail, ev.event_x, ev.event_y, false)
            }
            X11Event::KeyPress(ev) => self.key_event(ev.detail, ev.state).map(Event::KeyDown),
            X11Event::KeyRelease(ev) => self.key_event(ev.detail, ev.state).map(Event::KeyUp),
            X11Event::FocusIn(_) => Some(Event::Focus(true)),
            X11Event::FocusOut(_) => Some(Event::Focus(false)),
            X11Event::MapNotify(_) => {
                self.visible = true;
                None
            }
            X11Event::UnmapNotify(_) => {
                self.visible = false;
                None
            }
            X11Event::MappingNotify(_) => {
                // 键盘布局变了（切布局/改映射）：重建 keycode→keysym 表
                if let Ok(keysyms) = build_keymap(&self.conn) {
                    self.keysyms = keysyms;
                }
                None
            }
            X11Event::ClientMessage(ev) => {
                if ev.type_ == self.wm_protocols && ev.data.as_data32()[0] == self.wm_delete {
                    Some(Event::Close)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn logical_x(&self, dev: i16) -> f32 {
        logical_coord(f32::from(dev), self.scale)
    }

    fn logical_y(&self, dev: i16) -> f32 {
        logical_coord(f32::from(dev), self.scale)
    }

    fn mouse_event(&self, button: u8, x: i16, y: i16, down: bool) -> Option<Event> {
        let x = self.logical_x(x);
        let y = self.logical_y(y);
        match button {
            1 | 2 | 3 => {
                let button = match button {
                    1 => MouseButton::Left,
                    2 => MouseButton::Middle,
                    _ => MouseButton::Right,
                };
                Some(if down {
                    Event::MouseDown { x, y, button }
                } else {
                    Event::MouseUp { x, y, button }
                })
            }
            4 if down => Some(Event::Wheel { x, y, dy: 1.0 }),
            5 if down => Some(Event::Wheel { x, y, dy: -1.0 }),
            _ => None,
        }
    }

    fn key_event(&self, keycode: u8, state: KeyButMask) -> Option<KeyEvent> {
        let shift = state.contains(KeyButMask::SHIFT);
        let ctrl = state.contains(KeyButMask::CONTROL);
        let alt = state.contains(KeyButMask::MOD1);
        let keysyms = *self.keysyms.get(&keycode)?;
        let key = resolve_key(keysyms, shift, ctrl)?;
        Some(KeyEvent {
            key,
            shift,
            ctrl,
            alt,
        })
    }
}

// ---------------------------------------------------------------- 纯函数（可单测）

/// keysym → 面板按键；纯修饰键/功能键返回 None。
fn keysym_to_key(keysym: u32) -> Option<Key> {
    match keysym {
        0xff08 => Some(Key::Backspace),
        0xffff => Some(Key::Delete),
        0xff0d => Some(Key::Enter),
        0xff09 => Some(Key::Tab),
        0xff1b => Some(Key::Escape),
        0xff51 => Some(Key::Left),
        0xff53 => Some(Key::Right),
        0xff50 => Some(Key::Home),
        0xff57 => Some(Key::End),
        // ASCII 可打印
        0x20..=0x7e => char::from_u32(keysym).map(Key::Char),
        // Latin-1（é、ü、° 等）
        0xa0..=0xff => char::from_u32(keysym).map(Key::Char),
        // Ctrl 组合：有些映射/输入法把 Ctrl+V 报成控制字符 0x16，归一化成小写字母
        0x01..=0x1a => char::from_u32(0x60 + keysym).map(Key::Char),
        _ => None,
    }
}

/// 结合修饰键选 keysym，再翻译成面板按键。
fn resolve_key(keysyms: KeySyms, shift: bool, ctrl: bool) -> Option<Key> {
    if ctrl && !shift {
        // Ctrl 组合：优先用 ctrl 列的控制字符（Ctrl+V/Ctrl+A 面板要用）
        if (1..=26).contains(&keysyms.ctrl) {
            return keysym_to_key(keysyms.ctrl);
        }
        if let Some(key) = keysym_to_key(keysyms.base) {
            return Some(key);
        }
    }
    let sym = if shift && keysyms.shift != 0 {
        keysyms.shift
    } else {
        keysyms.base
    };
    keysym_to_key(sym).or_else(|| keysym_to_key(keysyms.base))
}

/// 解析 LRC_PANEL_SCALE 的取值（非法/非正/非有限都算没配）。
fn parse_scale(value: &str) -> Option<f32> {
    let v: f32 = value.trim().parse().ok()?;
    if v.is_finite() && v > 0.0 {
        Some(v)
    } else {
        None
    }
}

/// 从 RESOURCE_MANAGER 文本里找 `Xft.dpi:`（xrdb 写出来是 `Xft.dpi:\t96`）。
fn parse_xft_dpi(text: &str) -> Option<f32> {
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.trim() != "Xft.dpi" {
            continue;
        }
        let dpi: f32 = value.trim().parse().ok()?;
        if dpi.is_finite() && dpi > 0.0 {
            return Some(dpi);
        }
        return None;
    }
    None
}

/// 综合 DPI 来源：LRC_PANEL_SCALE > Xft.dpi/96 > 1.0，统一 clamp 到 1.0..=3.0。
fn resolve_scale(env_scale: Option<&str>, xft_dpi: Option<f32>) -> f32 {
    const MIN: f32 = 1.0;
    const MAX: f32 = 3.0;
    let raw = env_scale
        .and_then(parse_scale)
        .or_else(|| xft_dpi.filter(|dpi| dpi.is_finite() && *dpi > 0.0).map(|dpi| dpi / 96.0));
    raw.map(|v| v.clamp(MIN, MAX)).unwrap_or(MIN)
}

/// 逻辑尺寸 → 设备尺寸（四舍五入，至少 1 像素，最多 u16 上限）。
fn device_size(logical_w: u32, logical_h: u32, scale: f32) -> (u32, u32) {
    let s = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let map = |logical: u32| -> u32 {
        let device = (logical.max(1) as f32 * s).round();
        let device = if device.is_finite() { device } else { 1.0 };
        (device as u32).max(1).min(u32::from(u16::MAX))
    };
    (map(logical_w), map(logical_h))
}

/// 设备像素坐标 → 逻辑像素坐标。
fn logical_coord(device: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        device / scale
    } else {
        device
    }
}

// ---------------------------------------------------------------- X11 辅助

/// 读环境变量/DISPLAY 的 DPI。
fn detect_scale(conn: &RustConnection, root: XWindow) -> f32 {
    let env_scale = std::env::var("LRC_PANEL_SCALE").ok();
    resolve_scale(env_scale.as_deref(), read_xft_dpi(conn, root))
}

/// 读 root 窗口的 RESOURCE_MANAGER 属性，解析 Xft.dpi。
fn read_xft_dpi(conn: &RustConnection, root: XWindow) -> Option<f32> {
    let reply = conn
        .get_property(
            false,
            root,
            AtomEnum::RESOURCE_MANAGER,
            AtomEnum::STRING,
            0,
            1024,
        )
        .ok()?
        .reply()
        .ok()?;
    let end = reply
        .value
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(reply.value.len());
    let text = std::str::from_utf8(&reply.value[..end]).ok()?;
    parse_xft_dpi(text)
}

/// 本机主机名（WM_CLIENT_MACHINE 用；拿不到就不设）。
fn hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.is_empty()))
}

/// 写窗口标题：_NET_WM_NAME（UTF-8）+ WM_NAME（STRING，老 WM 兜底）。
fn write_title(
    conn: &RustConnection,
    window: XWindow,
    net_wm_name: u32,
    utf8_string: u32,
    title: &str,
) -> Result<(), String> {
    let bytes = title.as_bytes();
    conn.change_property8(PropMode::REPLACE, window, net_wm_name, utf8_string, bytes)
        .map_err(|e| format!("_NET_WM_NAME: {e}"))?;
    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        bytes,
    )
    .map_err(|e| format!("WM_NAME: {e}"))?;
    Ok(())
}

fn intern(conn: &RustConnection, name: &[u8]) -> Result<u32, String> {
    let label = String::from_utf8_lossy(name);
    let cookie = conn
        .intern_atom(false, name)
        .map_err(|e| format!("intern_atom {label}: {e}"))?;
    let reply = cookie
        .reply()
        .map_err(|e| format!("intern_atom {label} reply: {e}"))?;
    Ok(reply.atom)
}

/// keycode → keysyms 表（前三列够翻译可打印字符 + Ctrl 组合）。
fn build_keymap(conn: &RustConnection) -> Result<HashMap<u8, KeySyms>, String> {
    let setup = conn.setup();
    let first = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(first).saturating_add(1);
    if count == 0 {
        return Ok(HashMap::new());
    }
    let reply = conn
        .get_keyboard_mapping(first, count)
        .map_err(|e| format!("get_keyboard_mapping: {e}"))?
        .reply()
        .map_err(|e| format!("get_keyboard_mapping reply: {e}"))?;
    let per = usize::from(reply.keysyms_per_keycode.max(1));
    let mut map = HashMap::with_capacity(reply.keysyms.len() / per);
    for (index, chunk) in reply.keysyms.chunks(per).enumerate() {
        let keycode = first.wrapping_add(index as u8);
        let sym = |column: usize| chunk.get(column).copied().unwrap_or(0);
        let keysyms = KeySyms {
            base: sym(0),
            shift: sym(1),
            ctrl: sym(2),
        };
        if keysyms.base == 0 && keysyms.shift == 0 && keysyms.ctrl == 0 {
            continue;
        }
        map.insert(keycode, keysyms);
    }
    Ok(map)
}

/// 建三种光标（X11 cursor 字体 glyph：left_ptr/hand2/xterm）。
/// 系统没有 cursor 字体时返回全 None，面板退化成默认箭头。
fn make_cursors(conn: &RustConnection) -> [Option<XCursor>; 3] {
    // 68=left_ptr，60=hand2，152=xterm
    const SHAPES: [u16; 3] = [68, 60, 152];
    let mut cursors: [Option<XCursor>; 3] = [None; 3];
    let Ok(font) = conn.generate_id() else {
        return cursors;
    };
    if conn.open_font(font, b"cursor").is_err() {
        return cursors;
    }
    for (slot, shape) in SHAPES.into_iter().enumerate() {
        let Ok(cursor) = conn.generate_id() else {
            continue;
        };
        let created = conn
            .create_glyph_cursor(
                cursor,
                font,
                font,
                shape,
                shape,
                0,
                0,
                0,
                0xffff,
                0xffff,
                0xffff,
            )
            .map(|cookie| cookie.check().is_ok())
            .unwrap_or(false);
        if created {
            cursors[slot] = Some(cursor);
        }
    }
    if let Ok(cookie) = conn.close_font(font) {
        cookie.ignore_error();
    }
    cursors
}

#[cfg(test)]
mod tests {
    use super::*;

    fn syms(base: u32, shift: u32, ctrl: u32) -> KeySyms {
        KeySyms { base, shift, ctrl }
    }

    #[test]
    fn keysym_maps_characters_and_special_keys() {
        assert_eq!(keysym_to_key(0x61), Some(Key::Char('a')));
        assert_eq!(keysym_to_key(0x41), Some(Key::Char('A')));
        assert_eq!(keysym_to_key(0x20), Some(Key::Char(' ')));
        assert_eq!(keysym_to_key(0x31), Some(Key::Char('1')));
        assert_eq!(keysym_to_key(0x7e), Some(Key::Char('~')));
        // Latin-1：é
        assert_eq!(keysym_to_key(0xe9), Some(Key::Char('é')));
        // 特殊键
        assert_eq!(keysym_to_key(0xff08), Some(Key::Backspace));
        assert_eq!(keysym_to_key(0xffff), Some(Key::Delete));
        assert_eq!(keysym_to_key(0xff0d), Some(Key::Enter));
        assert_eq!(keysym_to_key(0xff09), Some(Key::Tab));
        assert_eq!(keysym_to_key(0xff1b), Some(Key::Escape));
        assert_eq!(keysym_to_key(0xff51), Some(Key::Left));
        assert_eq!(keysym_to_key(0xff53), Some(Key::Right));
        assert_eq!(keysym_to_key(0xff50), Some(Key::Home));
        assert_eq!(keysym_to_key(0xff57), Some(Key::End));
        // 纯修饰键/未知键不产生按键事件
        assert_eq!(keysym_to_key(0xffe1), None);
        assert_eq!(keysym_to_key(0xffe3), None);
        assert_eq!(keysym_to_key(0xffff_ffff), None);
    }

    #[test]
    fn ctrl_control_chars_normalize_to_letters() {
        // Ctrl+A=0x01 … Ctrl+Z=0x1a
        assert_eq!(keysym_to_key(0x01), Some(Key::Char('a')));
        assert_eq!(keysym_to_key(0x16), Some(Key::Char('v')));
        assert_eq!(keysym_to_key(0x1a), Some(Key::Char('z')));
        assert_eq!(keysym_to_key(0x1b), None);
    }

    #[test]
    fn resolve_key_applies_shift_and_ctrl() {
        let letter = syms(0x76, 0x56, 0x76); // v V v
        assert_eq!(resolve_key(letter, false, false), Some(Key::Char('v')));
        assert_eq!(resolve_key(letter, true, false), Some(Key::Char('V')));
        // Ctrl+V：ctrl 列不是控制字符时退回 base，ctrl 标志由事件状态位给出
        assert_eq!(resolve_key(letter, false, true), Some(Key::Char('v')));
        // 有的布局 ctrl 列直接是控制字符 0x16
        let control = syms(0x76, 0x56, 0x16);
        assert_eq!(resolve_key(control, false, true), Some(Key::Char('v')));
        // Shift 列缺失时退回 base
        let no_shift = syms(0x76, 0, 0);
        assert_eq!(resolve_key(no_shift, true, false), Some(Key::Char('v')));
        // 功能键不受 Shift 影响
        let backspace = syms(0xff08, 0, 0);
        assert_eq!(resolve_key(backspace, true, false), Some(Key::Backspace));
        // 纯修饰键
        assert_eq!(resolve_key(syms(0xffe1, 0, 0), false, false), None);
    }

    #[test]
    fn parses_scale_env() {
        assert_eq!(parse_scale("1.25"), Some(1.25));
        assert_eq!(parse_scale(" 2 "), Some(2.0));
        assert_eq!(parse_scale("1.0"), Some(1.0));
        assert_eq!(parse_scale("abc"), None);
        assert_eq!(parse_scale(""), None);
        assert_eq!(parse_scale("0"), None);
        assert_eq!(parse_scale("-1"), None);
        assert_eq!(parse_scale("NaN"), None);
        assert_eq!(parse_scale("inf"), None);
    }

    #[test]
    fn parses_xft_dpi_from_resource_manager() {
        let text = "Xft.antialias:\t1\nXft.dpi:\t120\nXft.rgba:\trgb\n";
        assert_eq!(parse_xft_dpi(text), Some(120.0));
        assert_eq!(parse_xft_dpi("Xft.dpi: 96"), Some(96.0));
        assert_eq!(parse_xft_dpi("Xft.dpi:\t96.0"), Some(96.0));
        assert_eq!(parse_xft_dpi("Xft.rgba: rgb"), None);
        assert_eq!(parse_xft_dpi(""), None);
        assert_eq!(parse_xft_dpi("Xft.dpi: abc"), None);
    }

    #[test]
    fn resolves_scale_precedence_and_clamp() {
        // 环境变量优先于 Xft.dpi
        assert_eq!(resolve_scale(Some("1.25"), Some(192.0)), 1.25);
        // 没配环境变量 → Xft.dpi / 96
        assert_eq!(resolve_scale(None, Some(144.0)), 1.5);
        assert_eq!(resolve_scale(None, Some(96.0)), 1.0);
        // clamp 1.0..=3.0
        assert_eq!(resolve_scale(Some("7"), None), 3.0);
        assert_eq!(resolve_scale(Some("0.5"), None), 1.0);
        assert_eq!(resolve_scale(None, Some(48.0)), 1.0);
        assert_eq!(resolve_scale(None, Some(999.0)), 3.0);
        // 环境变量非法 → 回退 Xft.dpi
        assert_eq!(resolve_scale(Some("oops"), Some(120.0)), 1.25);
        // 两个都没有 → 默认 1.0
        assert_eq!(resolve_scale(None, None), 1.0);
    }

    #[test]
    fn device_size_rounds_and_clamps() {
        assert_eq!(device_size(640, 620, 1.0), (640, 620));
        assert_eq!(device_size(640, 620, 1.25), (800, 775));
        assert_eq!(device_size(640, 620, 1.5), (960, 930));
        assert_eq!(device_size(640, 620, 2.0), (1280, 1240));
        // 至少 1 像素
        assert_eq!(device_size(0, 0, 1.0), (1, 1));
        // 非法 scale 退化成 1.0
        assert_eq!(device_size(100, 50, 0.0), (100, 50));
        assert_eq!(device_size(100, 50, f32::NAN), (100, 50));
    }

    #[test]
    fn logical_coordinates_undo_scale() {
        assert_eq!(logical_coord(100.0, 2.0), 50.0);
        assert_eq!(logical_coord(96.0, 1.25), 76.8);
        assert_eq!(logical_coord(10.0, 1.0), 10.0);
        // 非法 scale 原样返回
        assert_eq!(logical_coord(10.0, 0.0), 10.0);
        assert_eq!(logical_coord(10.0, f32::NAN), 10.0);
    }
}
