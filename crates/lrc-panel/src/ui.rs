//! Windows personal-device panel. Passwords stay in the panel/supervisor process.
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;

use lrc_directory::DeviceStatus;
use lrc_supervisor::{
    autostart,
    personal::{PersonalHandle, PersonalSnapshot},
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetStockObject, DEFAULT_GUI_FONT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::devices::{display_name, local_time, path_name, row};
use crate::viewer::{Display, Phase, Viewer};

const REFRESH_MS: u32 = 300;
const WM_TRAY: u32 = WM_USER + 1;
const ACCOUNT_LABEL: usize = 100;
const ACCOUNT: usize = 101;
const PASSWORD_LABEL: usize = 102;
const PASSWORD: usize = 103;
const LOGIN_HINT: usize = 104;
const LOGIN_ALLOW: usize = 105;
const LOGIN: usize = 106;
const LOCAL: usize = 110;
const NAME: usize = 111;
const RENAME: usize = 112;
const ALLOW: usize = 113;
const END: usize = 114;
const LOGOUT: usize = 115;
const OTHERS: usize = 116;
const LIST: usize = 117;
const CONNECT: usize = 118;
const FRESHNESS: usize = 119;
const DETAIL_BUTTON: usize = 120;
const DETAIL_TEXT: usize = 121;
const SSH: usize = 122;
const CONNECTION: usize = 123;
const DISPLAYS_LABEL: usize = 124;
const DISPLAYS: usize = 125;
const NOTICE: usize = 130;

const ID_TRAY_SHOW: usize = 300;
const ID_TRAY_SETTINGS: usize = 301;
const ID_TRAY_AUTOSTART: usize = 302;
const ID_TRAY_EXIT: usize = 303;

struct App {
    personal: PersonalHandle,
    config_path: PathBuf,
    tray: bool,
    icon_added: Cell<bool>,
    screen: Cell<Option<bool>>,
    details: Cell<bool>,
    rows: RefCell<Vec<(String, String)>>,
    last_name: RefCell<String>,
    /// 下拉框里已经填过的显示列表（列表变了才重建）
    displays_shown: RefCell<Vec<Display>>,
    pending: RefCell<Option<mpsc::Receiver<Result<(), String>>>>,
    notice: RefCell<String>,
    viewer: RefCell<Option<Viewer>>,
}

fn window_class() -> PCWSTR {
    windows::core::w!("lrc_panel_window_v3")
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn run(personal: PersonalHandle, config_path: PathBuf, tray: bool) -> Result<(), String> {
    let app = Box::new(App {
        personal,
        config_path,
        tray,
        icon_added: Cell::new(false),
        screen: Cell::new(None),
        details: Cell::new(false),
        rows: RefCell::new(Vec::new()),
        pending: RefCell::new(None),
        notice: RefCell::new(String::new()),
        last_name: RefCell::new(String::new()),
        displays_shown: RefCell::new(Vec::new()),
        viewer: std::cell::RefCell::new(None),
    });
    let app_ptr: *const App = app.as_ref();

    let module =
        unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(|e| format!("取模块句柄失败: {e}"))?;
    let hinstance = HINSTANCE(module.0);
    let cursor =
        unsafe { LoadCursorW(None, IDC_ARROW) }.map_err(|e| format!("加载光标失败: {e}"))?;

    let class_name = window_class();
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        hCursor: cursor,
        hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
            (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 as isize + 1) as *mut core::ffi::c_void,
        ),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: class_name,
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(String::from("RegisterClassW 失败"));
    }

    let title = wide("远程控制服务");
    let hwnd = unsafe {
        CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
            class_name,
            PCWSTR::from_raw(title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            640,
            660,
            None,
            None,
            Some(hinstance),
            Some(app_ptr as *const core::ffi::c_void),
        )
    }
    .map_err(|e| format!("CreateWindowExW 失败: {e}"))?;

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = SetTimer(Some(hwnd), 1, REFRESH_MS, None);
    }

    unsafe {
        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == -1 || ret.0 == 0 {
                break;
            }
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let app = &*(app_ptr as *const App);
        if app.icon_added.get() {
            let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
            nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
            nid.hWnd = hwnd;
            nid.uID = 1;
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }
    Ok(())
}

unsafe fn app_of(hwnd: HWND) -> &'static App {
    &*(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const App)
}

pub fn startup_error(text: &str) {
    let msg = wide(text);
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(msg.as_ptr()),
            windows::core::w!("LRC"),
            MB_OK | MB_ICONERROR,
        );
    }
}
unsafe fn add_tray_icon(hwnd: HWND) {
    let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icon;
    let tip = wide("远程控制服务");
    for (dst, src) in nid.szTip.iter_mut().zip(tip.iter()) {
        *dst = *src;
    }
    app_of(hwnd)
        .icon_added
        .set(Shell_NotifyIconW(NIM_ADD, &nid).as_bool());
}

unsafe fn show_tray_menu(hwnd: HWND) {
    let menu = match CreatePopupMenu() {
        Ok(m) => m,
        Err(_) => return,
    };
    let show = wide("显示窗口");
    let settings = wide("设置");
    let auto = match autostart::query() {
        autostart::Autostart::Enabled { .. } => wide("开机自动启动：已开启（点击关闭）"),
        _ => wide("开机自动启动：已关闭（点击开启）"),
    };
    let exit = wide("退出（同时停止服务）");
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        ID_TRAY_SHOW,
        PCWSTR::from_raw(show.as_ptr()),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        ID_TRAY_SETTINGS,
        PCWSTR::from_raw(settings.as_ptr()),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        ID_TRAY_AUTOSTART,
        PCWSTR::from_raw(auto.as_ptr()),
    );
    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        ID_TRAY_EXIT,
        PCWSTR::from_raw(exit.as_ptr()),
    );

    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let _ = SetForegroundWindow(hwnd);
    let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, pt.x, pt.y, Some(0), hwnd, None);
    let _ = DestroyMenu(HMENU(menu.0));
}

fn toggle_autostart(hwnd: HWND) {
    let enabled = matches!(autostart::query(), autostart::Autostart::Enabled { .. });
    let r = if enabled {
        autostart::disable().map(|_| "已取消开机自动启动")
    } else {
        let exe = std::env::current_exe().unwrap_or_default();
        let cfg = unsafe { app_of(hwnd) }.config_path.clone();
        autostart::enable(&exe, &cfg).map(|_| "已开启开机自动启动")
    };
    if let Err(e) = r {
        *unsafe { app_of(hwnd) }.notice.borrow_mut() = e;
    }
}

fn create_controls(hwnd: HWND) {
    create(hwnd, "STATIC", "账号", 20, 24, 90, 24, ACCOUNT_LABEL);
    create(hwnd, "EDIT", "", 116, 20, 300, 29, ACCOUNT);
    create(hwnd, "STATIC", "密码", 20, 67, 90, 24, PASSWORD_LABEL);
    create(hwnd, "PASSWORD", "", 116, 62, 300, 29, PASSWORD);
    create(
        hwnd,
        "STATIC",
        "登录后，这台电脑会加入我的电脑，并允许你从其他电脑连接。",
        20,
        116,
        572,
        40,
        LOGIN_HINT,
    );
    create(hwnd, "CHECK", "允许本机被控", 20, 160, 260, 28, LOGIN_ALLOW);
    create(hwnd, "BUTTON", "登录", 20, 208, 120, 34, LOGIN);

    create(hwnd, "STATIC", "", 20, 18, 470, 45, LOCAL);
    create(hwnd, "BUTTON", "退出账号", 500, 14, 100, 30, LOGOUT);
    create(hwnd, "EDIT", "", 20, 67, 260, 29, NAME);
    create(hwnd, "BUTTON", "保存设备名", 290, 66, 114, 31, RENAME);
    create(hwnd, "CHECK", "允许本机被控", 20, 106, 168, 28, ALLOW);
    create(hwnd, "BUTTON", "结束当前会话", 192, 104, 133, 31, END);

    create(hwnd, "STATIC", "我的设备（App 内被控）", 20, 159, 330, 24, OTHERS);
    create(hwnd, "STATIC", "", 175, 158, 425, 34, FRESHNESS);
    create(hwnd, "LISTBOX", "", 20, 197, 580, 105, LIST);
    create(hwnd, "BUTTON", "连接", 20, 311, 139, 33, CONNECT);
    create(hwnd, "STATIC", "", 170, 311, 430, 56, CONNECTION);
    create(hwnd, "BUTTON", "连接详情", 20, 376, 140, 31, DETAIL_BUTTON);
    create(hwnd, "STATIC", "", 20, 418, 580, 50, DETAIL_TEXT);
    create(hwnd, "CHECK", "启用 SSH 隧道", 20, 469, 200, 25, SSH);
    // 切屏：只有连上视口、被控端报来多路显示输出时才显示（见 sync_displays）
    create(hwnd, "STATIC", "显示器", 20, 505, 64, 24, DISPLAYS_LABEL);
    create(hwnd, "COMBO", "", 90, 501, 330, 240, DISPLAYS);
    create(hwnd, "STATIC", "", 20, 556, 580, 44, NOTICE);
    show(hwnd, DISPLAYS_LABEL, false);
    show(hwnd, DISPLAYS, false);
}

fn create(parent: HWND, kind: &str, title: &str, x: i32, y: i32, w: i32, h: i32, id: usize) {
    let (class, style) = match kind {
        "PASSWORD" => (
            "EDIT",
            WS_BORDER | WS_TABSTOP | WINDOW_STYLE((ES_PASSWORD | ES_AUTOHSCROLL) as u32),
        ),
        "EDIT" => (
            kind,
            WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
        ),
        "CHECK" => ("BUTTON", WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32)),
        "LISTBOX" => (
            kind,
            WS_BORDER
                | WS_VSCROLL
                | WS_TABSTOP
                | WINDOW_STYLE((LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32),
        ),
        "COMBO" => (
            kind,
            WS_TABSTOP | WS_VSCROLL | WINDOW_STYLE(CBS_DROPDOWNLIST as u32),
        ),
        "BUTTON" => (kind, WS_TABSTOP),
        _ => (kind, WINDOW_STYLE(SS_NOPREFIX_STYLE)),
    };
    let class = wide(class);
    let title = wide(title);
    unsafe {
        let handle = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_CHILD | style,
            x,
            y,
            w,
            h,
            Some(parent),
            Some(HMENU(id as *mut _)),
            None,
            None,
        )
        .unwrap_or_default();
        let font = GetStockObject(DEFAULT_GUI_FONT);
        SendMessageW(
            handle,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(0)),
        );
    }
}
// SS_NOPREFIX prevents ampersands in a device name being displayed as accelerators.
const SS_NOPREFIX_STYLE: u32 = 0x0080;

fn control(hwnd: HWND, id: usize) -> HWND {
    unsafe { GetDlgItem(Some(hwnd), id as i32).unwrap_or_default() }
}

fn message(hwnd: HWND, id: usize, msg: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(control(hwnd, id), msg, Some(WPARAM(w)), Some(LPARAM(l))).0 }
}

fn input(hwnd: HWND, id: usize) -> String {
    let len = message(hwnd, id, WM_GETTEXTLENGTH, 0, 0).max(0) as usize;
    let mut buf = vec![0; len + 1];
    let n = message(hwnd, id, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize).max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn label(hwnd: HWND, id: usize, value: &str) {
    if input(hwnd, id) != value {
        let value = wide(value);
        unsafe {
            let _ = SetWindowTextW(control(hwnd, id), PCWSTR(value.as_ptr()));
        }
    }
}

fn show(hwnd: HWND, id: usize, on: bool) {
    unsafe {
        let _ = ShowWindow(control(hwnd, id), if on { SW_SHOW } else { SW_HIDE });
    }
}
fn enable(hwnd: HWND, id: usize, on: bool) {
    unsafe {
        let _ = EnableWindow(control(hwnd, id), on);
    }
}
fn check(hwnd: HWND, id: usize, on: bool) {
    message(hwnd, id, BM_SETCHECK, usize::from(on), 0);
}
fn checked(hwnd: HWND, id: usize) -> bool {
    message(hwnd, id, BM_GETCHECK, 0, 0) == 1
}

fn open_settings(hwnd: HWND) {
    let path = &unsafe { app_of(hwnd) }.config_path;
    let _ = std::process::Command::new("notepad").arg(path).spawn();
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            let cs = &*(lparam.0 as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            create_controls(hwnd);
            if app_of(hwnd).tray {
                add_tray_icon(hwnd);
            }
            refresh(hwnd);
        }
        WM_TIMER => refresh(hwnd),
        WM_COMMAND => {
            let id = wparam.0 & 0xffff;
            let event = (wparam.0 >> 16) as u32;
            if id == LIST && event == LBN_SELCHANGE {
                refresh(hwnd);
            } else if id == LIST && event == LBN_DBLCLK {
                connect(hwnd, false);
            } else if id == DISPLAYS && event == CBN_SELCHANGE {
                switch_display(hwnd);
            } else if event == 0 {
                action(hwnd, id);
            }
        }
        WM_TRAY => match lparam.0 as u32 {
            WM_LBUTTONUP => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
            WM_RBUTTONUP => show_tray_menu(hwnd),
            _ => {}
        },
        WM_CLOSE => {
            if app_of(hwnd).icon_added.get() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            } else {
                let _ = DestroyWindow(hwnd);
            }
        }
        WM_DESTROY => {
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    LRESULT(0)
}

fn run_action(
    hwnd: HWND,
    work: impl FnOnce(PersonalHandle) -> Result<(), String> + Send + 'static,
) {
    let app = unsafe { app_of(hwnd) };
    if app.pending.borrow().is_some() {
        return;
    }
    let (tx, rx) = mpsc::channel();
    *app.pending.borrow_mut() = Some(rx);
    app.notice.borrow_mut().clear();
    let handle = app.personal.clone();
    thread::spawn(move || {
        let _ = tx.send(work(handle));
    });
    refresh(hwnd);
}

fn action(hwnd: HWND, id: usize) {
    let app = unsafe { app_of(hwnd) };
    match id {
        LOGIN => {
            let account = input(hwnd, ACCOUNT).trim().to_owned();
            let password = input(hwnd, PASSWORD);
            let allow = checked(hwnd, LOGIN_ALLOW);
            if account.is_empty() || password.is_empty() {
                *app.notice.borrow_mut() = "请输入账号和密码".into();
                refresh(hwnd);
                return;
            }
            run_action(hwnd, move |handle| handle.login(account, password, allow));
        }
        RENAME => {
            let name = input(hwnd, NAME).trim().to_owned();
            run_action(hwnd, move |handle| handle.rename(name));
        }
        ALLOW => {
            let allow = checked(hwnd, ALLOW);
            run_action(hwnd, move |handle| handle.set_allow(allow));
        }
        END => run_action(hwnd, |handle| handle.end_incoming()),
        SSH => {
            let enabled = checked(hwnd, SSH);
            run_action(hwnd, move |handle| handle.set_ssh(enabled));
        }
        LOGOUT => {
            if let Some(viewer) = app.viewer.borrow_mut().as_mut() {
                viewer.stop();
            }
            run_action(hwnd, |handle| handle.logout());
        }
        CONNECT => connect(hwnd, true),
        DETAIL_BUTTON => {
            app.details.set(!app.details.get());
            refresh(hwnd);
        }
        ID_TRAY_SHOW => unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        },
        ID_TRAY_SETTINGS => open_settings(hwnd),
        ID_TRAY_AUTOSTART => toggle_autostart(hwnd),
        ID_TRAY_EXIT => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        _ => {}
    }
}

fn selected_id(hwnd: HWND, rows: &[(String, String)]) -> Option<String> {
    let idx = usize::try_from(message(hwnd, LIST, LB_GETCURSEL, 0, 0)).ok()?;
    rows.get(idx).map(|(id, _)| id.clone())
}

fn connect(hwnd: HWND, cancel_if_running: bool) {
    let app = unsafe { app_of(hwnd) };
    let mut slot = app.viewer.borrow_mut();
    if let Some(viewer) = slot.as_mut().filter(|v| v.running()) {
        if cancel_if_running {
            viewer.stop();
        }
    } else {
        let snapshot = app.personal.snapshot();
        let selected = selected_id(hwnd, &app.rows.borrow());
        if app.pending.borrow().is_some() || !snapshot.directory_fresh {
            return;
        }
        if let Some(d) = snapshot.devices.iter().find(|d| {
            Some(&d.id) == selected.as_ref()
                && d.id != snapshot.device_id
                && d.status == DeviceStatus::Available
        }) {
            app.notice.borrow_mut().clear();
            *slot = Some(Viewer::connect(
                app.personal.clone(),
                d.id.clone(),
                display_name(&d.id, &d.name, &snapshot.devices),
            ));
        }
    }
    drop(slot);
    refresh(hwnd);
}

fn update_rows(
    hwnd: HWND,
    rows: &mut Vec<(String, String)>,
    snapshot: &PersonalSnapshot,
) {
    let next: Vec<_> = snapshot
        .devices
        .iter()
        .filter(|d| d.id != snapshot.device_id)
        .map(|d| (d.id.clone(), row(d, &snapshot.devices)))
        .collect();
    if *rows == next {
        return;
    }
    let selected = selected_id(hwnd, rows);
    let index = match selected {
        Some(id) => next.iter().position(|(k, _)| k == &id),
        None if next.len() == 1 => Some(0),
        None => None,
    };
    message(hwnd, LIST, LB_RESETCONTENT, 0, 0);
    for (_, line) in &next {
        let w = wide(line);
        message(hwnd, LIST, LB_ADDSTRING, 0, w.as_ptr() as isize);
    }
    if let Some(index) = index {
        message(hwnd, LIST, LB_SETCURSEL, index, 0);
    }
    *rows = next;
}

/// 显示输出下拉框：连接中且被控端报来多路输出时才出现。
///
/// 只有一路（普通单屏）时不打扰用户；列表变化才重建条目，避免每 300ms 刷新闪一下。
fn sync_displays(hwnd: HWND, app: &App, displays: &[Display], active: Option<u8>) {
    let visible = displays.len() > 1;
    show(hwnd, DISPLAYS_LABEL, visible);
    show(hwnd, DISPLAYS, visible);
    if !visible {
        if !app.displays_shown.borrow().is_empty() {
            message(hwnd, DISPLAYS, CB_RESETCONTENT, 0, 0);
            app.displays_shown.borrow_mut().clear();
        }
        return;
    }
    if *app.displays_shown.borrow() != displays {
        message(hwnd, DISPLAYS, CB_RESETCONTENT, 0, 0);
        for d in displays {
            let text = wide(&display_label(d));
            message(hwnd, DISPLAYS, CB_ADDSTRING, 0, text.as_ptr() as isize);
        }
        *app.displays_shown.borrow_mut() = displays.to_vec();
    }
    let selected = active
        .and_then(|a| displays.iter().position(|d| d.index == a))
        .unwrap_or(0);
    if message(hwnd, DISPLAYS, CB_GETCURSEL, 0, 0) != selected as isize {
        message(hwnd, DISPLAYS, CB_SETCURSEL, selected, 0);
    }
}

fn display_label(d: &Display) -> String {
    format!(
        "第 {} 屏 · {}×{}{}",
        u32::from(d.index) + 1,
        d.width,
        d.height,
        if d.primary { "（主）" } else { "" }
    )
}

/// 用户在下拉框里选了另一路显示输出：通过视口转给被控端。
fn switch_display(hwnd: HWND) {
    let app = unsafe { app_of(hwnd) };
    let Ok(pos) = usize::try_from(message(hwnd, DISPLAYS, CB_GETCURSEL, 0, 0)) else {
        return;
    };
    let shown = app.displays_shown.borrow().clone();
    let Some(display) = shown.get(pos) else {
        return;
    };
    let mut slot = app.viewer.borrow_mut();
    let Some(viewer) = slot.as_mut() else { return };
    if !viewer.switch(display.index) {
        *app.notice.borrow_mut() = "远程画面已断开，切屏请求没有发出去".into();
    }
}

fn refresh(hwnd: HWND) {
    let app = unsafe { app_of(hwnd) };
    let response = app.pending.borrow().as_ref().map(|rx| rx.try_recv());
    match response {
        Some(Ok(result)) => {
            app.pending.borrow_mut().take();
            *app.notice.borrow_mut() = result.err().unwrap_or_default();
        }
        Some(Err(mpsc::TryRecvError::Disconnected)) => {
            app.pending.borrow_mut().take();
            *app.notice.borrow_mut() = "后台操作中断，请重试".into();
        }
        _ => {}
    }
    let busy = app.pending.borrow().is_some();
    let snapshot = app.personal.snapshot();
    let signed_in = snapshot.account.is_some();
    if app.screen.replace(Some(signed_in)) != Some(signed_in) {
        for id in ACCOUNT_LABEL..=LOGIN {
            show(hwnd, id, !signed_in);
        }
        for id in LOCAL..=CONNECTION {
            show(hwnd, id, signed_in);
        }
        for id in DISPLAYS_LABEL..=DISPLAYS {
            show(hwnd, id, signed_in);
        }
        show(hwnd, NOTICE, true);
        let password = wide("");
        unsafe {
            let _ = SetWindowTextW(control(hwnd, PASSWORD), PCWSTR(password.as_ptr()));
        }
        if !signed_in {
            check(hwnd, LOGIN_ALLOW, snapshot.allow);
            app.details.set(false);
            app.last_name.borrow_mut().clear();
            app.viewer.borrow_mut().take();
            message(hwnd, LIST, LB_RESETCONTENT, 0, 0);
            app.rows.borrow_mut().clear();
            unsafe {
                let _ = SetFocus(Some(control(hwnd, ACCOUNT)));
            }
        }
    }
    if signed_in {
        let local = display_name(&snapshot.device_id, &snapshot.name, &snapshot.devices);
        let state = if !snapshot.allow {
            "被控已关闭".into()
        } else if let Some(name) = &snapshot.incoming_name {
            format!("正在被{name}控制")
        } else if let Some(session) = snapshot
            .sessions
            .iter()
            .find(|s| s.target_id == snapshot.device_id && s.phase == "recovering")
        {
            let name = snapshot
                .devices
                .iter()
                .find(|d| d.id == session.controller_id)
                .map(|d| display_name(&d.id, &d.name, &snapshot.devices))
                .unwrap_or_else(|| "对方".into());
            format!("等待{name}重新连接")
        } else if snapshot.host_ready {
            "等待连接".into()
        } else {
            "正在准备".into()
        };
        label(hwnd, LOCAL, &format!("{local}（本机）\r\n{state}"));
        if *app.last_name.borrow() != snapshot.name {
            label(hwnd, NAME, &snapshot.name);
            *app.last_name.borrow_mut() = snapshot.name.clone();
        }
        if !busy {
            check(hwnd, ALLOW, snapshot.allow);
            check(hwnd, SSH, snapshot.ssh_enabled);
        }
        enable(hwnd, ALLOW, !busy);
        enable(hwnd, RENAME, !busy);
        enable(hwnd, LOGOUT, !busy);
        let has_incoming = snapshot.incoming_name.is_some()
            || snapshot
                .sessions
                .iter()
                .any(|s| s.target_id == snapshot.device_id);
        enable(hwnd, END, !busy && has_incoming);
        enable(hwnd, SSH, !busy && snapshot.ssh_configured);
        update_rows(
            hwnd,
            &mut app.rows.borrow_mut(),
            &snapshot,
        );
        let freshness = if !snapshot.directory_fresh {
            format!(
                "设备列表未更新 · 上次更新 {}",
                local_time(snapshot.updated_at)
            )
        } else if app.rows.borrow().is_empty() {
            "在另一台电脑登录同一账号".into()
        } else {
            String::new()
        };
        label(hwnd, FRESHNESS, &freshness);
        let selected = selected_id(hwnd, &app.rows.borrow());
        let available = snapshot.directory_fresh
            && snapshot
                .devices
                .iter()
                .any(|d| Some(&d.id) == selected.as_ref() && d.status == DeviceStatus::Available);
        let mut slot = app.viewer.borrow_mut();
        if let Some(v) = slot.as_mut() {
            v.poll();
        }
        let mut outgoing_path = None;
        let (button, message, enabled) = match slot.as_ref().map(|v| (&v.phase, v)) {
            Some((Phase::Connecting, v)) => ("取消连接", format!("正在连接{}", v.name), true),
            Some((Phase::Reconnecting, v)) => {
                ("取消重连", format!("正在重新连接{}", v.name), true)
            }
            Some((Phase::Connected(p), v)) => {
                outgoing_path = Some(path_name(p));
                ("关闭远程画面", format!("正在控制{}", v.name), true)
            }
            Some((Phase::Cancelling, _)) => ("正在断开", String::new(), false),
            Some((Phase::Finished(msg), v)) if selected.as_ref() == Some(&v.target) => {
                ("重新连接", msg.clone(), available && !busy)
            }
            _ => ("连接", String::new(), available && !busy),
        };
        label(hwnd, CONNECT, button);
        label(hwnd, CONNECTION, &message);
        enable(hwnd, CONNECT, enabled);
        let displays = slot
            .as_ref()
            .filter(|v| matches!(v.phase, Phase::Connected(_)))
            .map(|v| v.displays())
            .unwrap_or_default();
        let active = slot.as_ref().and_then(|v| v.active());
        sync_displays(hwnd, app, &displays, active);
        let details = app.details.get();
        show(hwnd, DETAIL_TEXT, details);
        show(hwnd, SSH, details);
        label(
            hwnd,
            DETAIL_BUTTON,
            if details {
                "收起连接详情"
            } else {
                "连接详情"
            },
        );
        if details {
            let host = if !snapshot.allow {
                "已关闭"
            } else if snapshot.host_ready {
                "就绪"
            } else {
                "正在准备"
            };
            let tunnel = if !snapshot.ssh_configured {
                "未配置"
            } else if !snapshot.ssh_enabled || !snapshot.allow {
                "已关闭"
            } else if snapshot.ssh_ready {
                "就绪"
            } else {
                "正在准备"
            };
            let paths = match (
                snapshot.incoming_path.as_deref().map(path_name),
                outgoing_path,
            ) {
                (Some(incoming), Some(outgoing)) => format!("被控 {incoming}　主控 {outgoing}"),
                (Some(path), None) | (None, Some(path)) => path.into(),
                (None, None) => "尚无活动会话".into(),
            };
            label(
                hwnd,
                DETAIL_TEXT,
                &format!("传输路径　{paths}\r\n本机画面服务　{host}　　 SSH 隧道　{tunnel}"),
            );
        }
    } else {
        enable(hwnd, LOGIN, !busy);
        enable(hwnd, LOGIN_ALLOW, !busy);
        label(hwnd, LOGIN, if busy { "正在登录…" } else { "登录" });
    }
    let notice = app.notice.borrow();
    label(
        hwnd,
        NOTICE,
        if notice.is_empty() {
            snapshot.error.as_deref().unwrap_or("")
        } else {
            &notice
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_directory::Device;

    #[test]
    fn selection_follows_device_id_through_directory_refresh() {
        // A hidden native window exercises the actual listbox messages used by the panel.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                640,
                600,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        create_controls(hwnd);
        let mut snapshot = PersonalSnapshot {
            device_id: "A".into(),
            devices: ["A", "B", "C"]
                .map(|id| Device {
                    id: id.into(),
                    name: "同名电脑".into(),
                    status: DeviceStatus::Available,
                    last_seen: 1,
                    room: 1,
                })
                .to_vec(),
            ..Default::default()
        };
        let mut rows = Vec::new();
        update_rows(hwnd, &mut rows, &snapshot);
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].1, rows[1].1);
        message(hwnd, LIST, LB_SETCURSEL, 1, 0);
        assert_eq!(selected_id(hwnd, &rows).as_deref(), Some("C"));
        snapshot.devices.reverse();
        snapshot.devices[0].name = "新的名称".into();
        update_rows(hwnd, &mut rows, &snapshot);
        assert_eq!(selected_id(hwnd, &rows).as_deref(), Some("C"));
        snapshot.devices.retain(|d| d.id != "C");
        update_rows(hwnd, &mut rows, &snapshot);
        assert_eq!(selected_id(hwnd, &rows), None);
        assert_ne!(
            unsafe { GetWindowLongW(control(hwnd, PASSWORD), GWL_STYLE) } & ES_PASSWORD,
            0
        );
        unsafe {
            DestroyWindow(hwnd).unwrap();
        }
    }
}
