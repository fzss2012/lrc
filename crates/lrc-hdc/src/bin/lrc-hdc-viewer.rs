//! HDC 远控窗口：Win32 + D3D11（lrc-render）+ 输入转发。
//!
//! 一个进程一条 HDC 会话（规范 §3.3：同一设备同一时刻只允许一个 HDC 会话）。
//! 窗口坐标按「铺满拉伸」映射到视频帧，再按规范 §5.3 映射到设备屏幕坐标。

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lrc_hdc::decoder::Frame;
use lrc_hdc::input::{client_to_frame, frame_to_device, key, MouseButton, Throttle};
use lrc_hdc::license;
use lrc_hdc::session::{HdcConfig, HdcEvent, HdcSession};
use lrc_render::Presenter;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GetStockObject, InvalidateRect,
    SelectObject, SetBkMode, SetTextColor, TextOutW, COLOR_WINDOW, DEFAULT_GUI_FONT, HBRUSH,
    PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::*;

const TIMER_PRESENT: usize = 1;
const TIMER_STATUS: usize = 2;
const PRESENT_INTERVAL_MS: u32 = 8;
const STATUS_INTERVAL_MS: u32 = 300;
const VK_CONTROL_CODE: i32 = 0x11;
const VK_MENU_CODE: i32 = 0x12;

struct Config {
    sn: String,
    title: String,
    assets: Option<PathBuf>,
    hdc: Option<PathBuf>,
    accept_license: bool,
}

struct App {
    hwnd: HWND,
    session: Option<HdcSession>,
    presenter: Option<Presenter>,
    status: String,
    frame_size: (u32, u32),
    device_size: Option<(u32, u32)>,
    frames: u64,
    last_seq: u64,
    first_frame_at: Option<Instant>,
    fps_counter: u32,
    fps: f32,
    left_down: bool,
    mouse_button: Option<MouseButton>,
    touch_throttle: Throttle,
    pointer_throttle: Throttle,
    pending_text: String,
    text_flush_at: Option<Instant>,
    exiting: bool,
}

impl App {
    fn new(hwnd: HWND) -> Self {
        Self {
            hwnd,
            session: None,
            presenter: None,
            status: "启动中…".into(),
            frame_size: (0, 0),
            device_size: None,
            frames: 0,
            last_seq: 0,
            first_frame_at: None,
            fps_counter: 0,
            fps: 0.0,
            left_down: false,
            mouse_button: None,
            touch_throttle: Throttle::new(60),
            pointer_throttle: Throttle::new(120),
            pending_text: String::new(),
            text_flush_at: None,
            exiting: false,
        }
    }

    fn start(&mut self, cfg: &Config) {
        let mut hdc_cfg = HdcConfig::new(cfg.sn.clone());
        hdc_cfg.assets = cfg.assets.clone();
        hdc_cfg.hdc_exe = cfg.hdc.clone();
        match HdcSession::start(hdc_cfg) {
            Ok(session) => {
                self.device_size = session.screen_info().map(|s| (s.width, s.height));
                self.session = Some(session);
                self.status = "正在连接设备…".into();
            }
            Err(e) => {
                self.status = format!("连接失败：{e}");
                self.show_error(&e.to_string());
            }
        }
    }

    fn show_error(&self, text: &str) {
        let msg: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let _ = MessageBoxW(
                Some(self.hwnd),
                PCWSTR(msg.as_ptr()),
                windows::core::w!("LRC HDC 远控"),
                MB_OK | MB_ICONERROR,
            );
        }
    }

    fn poll_events(&mut self) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        while let Some(event) = session.try_recv() {
            match event {
                HdcEvent::State(state) => {
                    self.status = state.label_cn().to_string();
                }
                HdcEvent::VideoSize { width, height } => {
                    self.frame_size = (width, height);
                    self.device_size = Some((width, height));
                    if let Some(presenter) = self.presenter.as_mut() {
                        let _ = presenter.resize(width.max(1), height.max(1));
                    }
                    log::info!("viewer: 画面尺寸 {width}x{height}");
                }
                HdcEvent::FirstFrame => {
                    self.status = "投屏中".into();
                }
                HdcEvent::Degraded { .. } => {
                    self.status = "画面静止（等待操作）".into();
                }
                HdcEvent::Reconnecting { attempt, reason } => {
                    self.status = format!("重连中（第 {attempt} 次）：{reason}");
                }
                HdcEvent::Notice(msg) => {
                    self.status = msg;
                }
                HdcEvent::Error(e) => {
                    self.status = format!("连接中断：{e}");
                    self.show_error(&format!("HDC 远控连接结束：{e}"));
                    self.exiting = true;
                }
            }
        }
    }

    fn present(&mut self) {
        let Some(session) = self.session.as_ref() else {
            self.paint_fallback();
            return;
        };
        let Some(frame) = session.latest_frame() else {
            self.paint_fallback();
            return;
        };
        if frame.seq == self.last_seq && self.presenter.is_some() {
            // 没有新帧时不重复上传（D3D backbuffer 保持上一帧）
            if let Some(presenter) = self.presenter.as_mut() {
                let _ = presenter.present();
            }
            return;
        }
        self.last_seq = frame.seq;
        self.frames += 1;
        self.fps_counter += 1;
        if self.first_frame_at.is_none() {
            self.first_frame_at = Some(Instant::now());
        }
        self.ensure_presenter(&frame);
        if let Some(presenter) = self.presenter.as_mut() {
            if presenter
                .update_full(frame.width, frame.height, &frame.bgra, frame.width as usize * 4)
                .is_err()
            {
                self.presenter = None;
                return;
            }
            let _ = presenter.present();
        }
    }

    fn ensure_presenter(&mut self, frame: &Arc<Frame>) {
        if self.presenter.is_some() {
            return;
        }
        match Presenter::new(self.hwnd.0 as isize, frame.width, frame.height) {
            Ok(presenter) => {
                self.presenter = Some(presenter);
                self.frame_size = (frame.width, frame.height);
                log::info!("viewer: D3D11 呈现器就绪 {}x{}", frame.width, frame.height);
            }
            Err(e) => {
                log::warn!("viewer: D3D11 初始化失败，退回 GDI：{e}");
                self.presenter = None;
                self.paint_fallback();
            }
        }
    }

    fn paint_fallback(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut rect = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut rect);
            let brush = CreateSolidBrush(COLORREF(0));
            FillRect(hdc, &rect, brush);
            let _ = DeleteObject(brush.into());
            let _ = SetBkMode(hdc, TRANSPARENT);
            let _ = SetTextColor(hdc, COLORREF(0x00D0_D0D0));
            let font = GetStockObject(DEFAULT_GUI_FONT);
            let _ = SelectObject(hdc, font);
            let mut text: Vec<u16> = self.status.encode_utf16().collect();
            text.push(0);
            let y = (rect.bottom - 40).max(10);
            let _ = TextOutW(hdc, 20, y, &text[..text.len() - 1]);
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn update_title(&self) {
        let text: Vec<u16> = self
            .status
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(text.as_ptr()));
        }
    }

    fn client_size(&self) -> (u32, u32) {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rect);
        }
        (
            (rect.right - rect.left).max(0) as u32,
            (rect.bottom - rect.top).max(0) as u32,
        )
    }

    fn device_point(&self, cx: i32, cy: i32) -> Option<(i32, i32)> {
        let session = self.session.as_ref()?;
        let frame = session.latest_frame()?;
        let client = self.client_size();
        let (fx, fy) = client_to_frame(cx, cy, client, (frame.width, frame.height));
        let device = self.device_size?;
        Some(frame_to_device(fx, fy, (frame.width, frame.height), device))
    }

    fn input(&self) -> Option<lrc_hdc::session::InputHandle> {
        self.session.as_ref().map(|s| s.input().clone())
    }

    fn flush_text(&mut self) {
        if self.pending_text.is_empty() {
            return;
        }
        let text = std::mem::take(&mut self.pending_text);
        if let Some(input) = self.input() {
            input.text(text);
        }
        self.text_flush_at = None;
    }

    fn on_char(&mut self, ch: u32) {
        match ch {
            0x08 => {
                self.flush_text();
                if let Some(input) = self.input() {
                    input.key(key::BACKSPACE);
                }
            }
            0x0d | 0x0a => {
                self.flush_text();
                if let Some(input) = self.input() {
                    input.key(key::ENTER);
                }
            }
            0x09 => {
                self.flush_text();
                if let Some(input) = self.input() {
                    input.key(key::TAB);
                }
            }
            0x1b => {}
            c if c >= 0x20 && c != 0x7f => {
                let ch = char::from_u32(c).unwrap_or('?');
                self.pending_text.push(ch);
                self.text_flush_at = Some(Instant::now() + Duration::from_millis(120));
            }
            _ => {}
        }
    }

    fn tick_text(&mut self) {
        if let Some(at) = self.text_flush_at {
            if Instant::now() >= at {
                self.flush_text();
            }
        }
    }

    fn send_special_key(&mut self, code: u16) {
        self.flush_text();
        if let Some(input) = self.input() {
            input.key(code);
        }
    }

    fn key_down(&mut self, vk: u32) -> bool {
        let ctrl = unsafe { GetKeyState(VK_CONTROL_CODE) } < 0;
        let alt = unsafe { GetKeyState(VK_MENU_CODE) } < 0;
        if ctrl && alt {
            match vk {
                0x48 => {
                    self.send_special_key(key::HOME);
                    return true;
                }
                0x42 => {
                    self.send_special_key(key::BACK);
                    return true;
                }
                0x50 => {
                    self.send_special_key(key::POWER);
                    return true;
                }
                0x52 => {
                    self.send_special_key(key::RECENT);
                    return true;
                }
                0x26 => {
                    self.send_special_key(key::VOLUME_UP);
                    return true;
                }
                0x28 => {
                    self.send_special_key(key::VOLUME_DOWN);
                    return true;
                }
                0x4C => {
                    if let Some(input) = self.input() {
                        input.rotate(true);
                    }
                    return true;
                }
                0x4F => {
                    if let Some(input) = self.input() {
                        input.rotate(false);
                    }
                    return true;
                }
                _ => {}
            }
        }
        match vk {
            0x25 => {
                self.send_special_key(key::DPAD_LEFT);
                true
            }
            0x26 => {
                self.send_special_key(key::DPAD_UP);
                true
            }
            0x27 => {
                self.send_special_key(key::DPAD_RIGHT);
                true
            }
            0x28 => {
                self.send_special_key(key::DPAD_DOWN);
                true
            }
            0x24 => {
                self.send_special_key(key::HOME);
                true
            }
            _ => false,
        }
    }
}

thread_local! {
    static APP: RefCell<Option<Box<App>>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|slot| slot.borrow_mut().as_mut().map(|app| f(app)))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cfg = match parse_args(&args) {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if !license::is_accepted() {
        let notice = wide(&format!(
            "{}\n\n继续使用即表示接受以上说明。",
            license::NOTICE
        ));
        let result = unsafe {
            MessageBoxW(
                None,
                PCWSTR(notice.as_ptr()),
                windows::core::w!("LRC HDC 远控"),
                MB_OKCANCEL | MB_ICONWARNING,
            )
        };
        if result != IDOK {
            eprintln!("[E_LICENSE] 未接受使用提示");
            std::process::exit(3);
        }
        if let Err(e) = license::accept() {
            eprintln!("写入许可标记失败：{e}");
        }
    }
    let _ = cfg.accept_license;
    let module = match unsafe { GetModuleHandleW(PCWSTR::null()) } {
        Ok(m) => m,
        Err(e) => {
            eprintln!("取模块句柄失败：{e}");
            std::process::exit(1);
        }
    };
    let hinstance = HINSTANCE(module.0);
    let class_name = wide("lrc_hdc_viewer_window");
    let cursor = match unsafe { LoadCursorW(None, IDC_ARROW) } {
        Ok(c) => c,
        Err(e) => {
            eprintln!("加载光标失败：{e}");
            std::process::exit(1);
        }
    };
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        hCursor: cursor,
        hbrBackground: HBRUSH((COLOR_WINDOW.0 as isize + 1) as *mut core::ffi::c_void),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        eprintln!("RegisterClassW 失败");
        std::process::exit(1);
    }
    let title = wide(&format!("HDC 远控 · {}", cfg.title));
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            540,
            960,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            eprintln!("CreateWindowExW 失败：{e}");
            std::process::exit(1);
        }
    };
    APP.with(|slot| {
        let mut app = App::new(hwnd);
        app.start(&cfg);
        *slot.borrow_mut() = Some(Box::new(app));
    });
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetTimer(Some(hwnd), TIMER_PRESENT, PRESENT_INTERVAL_MS, None);
        let _ = SetTimer(Some(hwnd), TIMER_STATUS, STATUS_INTERVAL_MS, None);
        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == -1 || ret.0 == 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn parse_args(args: &[String]) -> Result<Config, String> {
    let mut cfg = Config {
        sn: String::new(),
        title: "HarmonyOS 设备".into(),
        assets: None,
        hdc: None,
        accept_license: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sn" => {
                cfg.sn = args.get(i + 1).cloned().ok_or("--sn 缺少值")?;
                i += 2;
            }
            "--title" => {
                cfg.title = args.get(i + 1).cloned().ok_or("--title 缺少值")?;
                i += 2;
            }
            "--assets" => {
                cfg.assets = Some(PathBuf::from(args.get(i + 1).cloned().ok_or("--assets 缺少值")?));
                i += 2;
            }
            "--hdc" => {
                cfg.hdc = Some(PathBuf::from(args.get(i + 1).cloned().ok_or("--hdc 缺少值")?));
                i += 2;
            }
            "--accept-license" => {
                cfg.accept_license = true;
                i += 1;
            }
            other => return Err(format!("未知参数：{other}")),
        }
    }
    if cfg.sn.is_empty() {
        return Err("缺少 --sn（设备序列号；用 lrc-hdc list 查看）".into());
    }
    Ok(cfg)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => LRESULT(0),
        WM_TIMER => {
            let which = wparam.0;
            with_app(|app| {
                if which == TIMER_PRESENT {
                    app.poll_events();
                    app.tick_text();
                    app.present();
                    if app.exiting {
                        let _ = DestroyWindow(hwnd);
                    }
                } else if which == TIMER_STATUS {
                    app.update_title();
                    let _ = InvalidateRect(Some(hwnd), None, false);
                    if let Some(started) = app.first_frame_at {
                        let seconds = started.elapsed().as_secs_f32().max(0.001);
                        app.fps = app.fps_counter as f32 / seconds;
                    }
                }
            });
            LRESULT(0)
        }
        WM_PAINT => {
            with_app(|app| {
                if app.presenter.is_none() {
                    app.paint_fallback();
                } else {
                    let mut ps = PAINTSTRUCT::default();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                    let _ = hdc;
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let capture = with_app(|app| {
                app.flush_text();
                if let Some(point) = app.device_point(lparam.0 as i32 & 0xffff, (lparam.0 as i32 >> 16) & 0xffff) {
                    app.left_down = true;
                    app.mouse_button = Some(MouseButton::Left);
                    if let Some(input) = app.input() {
                        input.touch_down(point.0, point.1);
                    }
                }
            });
            let _ = capture;
            let _ = SetCapture(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = lparam.0 as i32 & 0xffff;
            let y = (lparam.0 as i32 >> 16) & 0xffff;
            with_app(|app| {
                if !app.left_down || !app.touch_throttle.allow(Instant::now()) {
                    return;
                }
                if let Some(point) = app.device_point(x, y) {
                    if let Some(input) = app.input() {
                        input.touch_move(point.0, point.1);
                    }
                }
            });
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let x = lparam.0 as i32 & 0xffff;
            let y = (lparam.0 as i32 >> 16) & 0xffff;
            with_app(|app| {
                app.left_down = false;
                app.mouse_button = None;
                app.touch_throttle.reset();
                if let Some(point) = app.device_point(x, y) {
                    if let Some(input) = app.input() {
                        input.touch_up(point.0, point.1);
                    }
                }
            });
            let _ = ReleaseCapture();
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let button = if msg == WM_RBUTTONDOWN {
                MouseButton::Right
            } else {
                MouseButton::Middle
            };
            let x = lparam.0 as i32 & 0xffff;
            let y = (lparam.0 as i32 >> 16) & 0xffff;
            with_app(|app| {
                if let Some(point) = app.device_point(x, y) {
                    if let Some(input) = app.input() {
                        input.mouse_down(button, point.0, point.1);
                    }
                }
            });
            LRESULT(0)
        }
        WM_RBUTTONUP | WM_MBUTTONUP => {
            let button = if msg == WM_RBUTTONUP {
                MouseButton::Right
            } else {
                MouseButton::Middle
            };
            let x = lparam.0 as i32 & 0xffff;
            let y = (lparam.0 as i32 >> 16) & 0xffff;
            with_app(|app| {
                if let Some(point) = app.device_point(x, y) {
                    if let Some(input) = app.input() {
                        input.mouse_up(button, point.0, point.1);
                    }
                }
            });
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let raw = wparam.0 as u32;
            let delta = ((raw >> 16) & 0xffff) as u16 as i16 as i32;
            let x = lparam.0 as i32 & 0xffff;
            let y = (lparam.0 as i32 >> 16) & 0xffff;
            with_app(|app| {
                if !app.pointer_throttle.allow(Instant::now()) {
                    return;
                }
                if let Some(point) = app.device_point(x, y) {
                    if let Some(input) = app.input() {
                        input.wheel(delta, point.0, point.1);
                    }
                }
            });
            LRESULT(0)
        }
        WM_CHAR => {
            let ch = wparam.0 as u32;
            with_app(|app| app.on_char(ch));
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u32;
            let handled = with_app(|app| app.key_down(vk)).unwrap_or(false);
            if handled {
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        WM_CLOSE => {
            with_app(|app| {
                app.exiting = true;
                if let Some(session) = app.session.as_mut() {
                    session.request_stop();
                }
            });
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            APP.with(|slot| {
                if let Some(mut app) = slot.borrow_mut().take() {
                    if let Some(mut session) = app.session.take() {
                        session.shutdown();
                    }
                }
            });
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
