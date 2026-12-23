//! Win32 剪贴板：一个消息窗口 + 一个 watcher 线程。
//!
//! 为什么不用轮询：`OpenClipboard` 是独占的，轮询会跟用户正在复制的程序互抢；
//! 而 `AddClipboardFormatListener` + `WM_CLIPBOARDUPDATE` 只在真正变化时叫醒我们。

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage,
    RegisterClassW, TranslateMessage, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WM_APP,
    WM_CLIPBOARDUPDATE, WNDCLASSW,
};

/// CF_UNICODETEXT（windows-rs 0.62 不再导出该常量，直接用 Win32 的数值 13）。
const CF_UNICODETEXT: u32 = 13;
const WM_APP_SET: u32 = WM_APP + 1;
const WM_APP_STOP: u32 = WM_APP + 2;
const CLASS_NAME: PCWSTR = w!("lrc-clipboard-window");

// 网络读线程与消息窗口线程只共享这一格。连续更新只需保留最新的剪贴板。
type Pending = Arc<Mutex<Option<String>>>;

struct State {
    pending: Pending,
    /// 本端最近一次见到的文本（自己写进去的、或从对端推来的）
    last: Option<String>,
    sink: Box<dyn Fn(String)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// 会话级句柄：跨线程投递文本，实际写入和回声抑制都在 watcher 线程执行。
pub struct Watcher {
    hwnd: Arc<AtomicIsize>,
    pending: Pending,
}

impl Watcher {
    /// 把文本写进本机剪贴板（投递给 watcher 线程执行）。
    pub fn set_text(&self, text: &str) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.to_owned());
        post(self.hwnd.load(Ordering::Relaxed), WM_APP_SET);
    }

    pub fn stop(&self) {
        post(self.hwnd.load(Ordering::Relaxed), WM_APP_STOP);
    }
}

fn post(raw: isize, msg: u32) {
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    if !hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), msg, WPARAM(0), LPARAM(0));
        }
    }
}

/// 读当前剪贴板文本（`OpenClipboard` 被占用时重试几次）。
pub fn read_text() -> Option<String> {
    for _ in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            let text = unsafe { read_locked() };
            unsafe {
                let _ = CloseClipboard();
            }
            return text;
        }
        thread::sleep(Duration::from_millis(10));
    }
    None
}

unsafe fn read_locked() -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return None;
    }
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
    let ptr = unsafe { GlobalLock(HGLOBAL(handle.0)) } as *const u16;
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while len < 1_048_576 && unsafe { *ptr.add(len) } != 0 {
        len += 1;
    }
    let units = unsafe { std::slice::from_raw_parts(ptr, len) };
    let text = String::from_utf16_lossy(units);
    unsafe {
        let _ = GlobalUnlock(HGLOBAL(handle.0));
    }
    Some(text)
}

/// 写剪贴板文本（失败返回 false）。
pub fn write_text(text: &str) -> bool {
    write_with_owner(None, text)
}

fn write_with_owner(owner: Option<HWND>, text: &str) -> bool {
    let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = units.len() * 2;
    unsafe {
        if OpenClipboard(owner).is_err() {
            return false;
        }
        let ok = (|| -> bool {
            if EmptyClipboard().is_err() {
                return false;
            }
            let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
                return false;
            };
            let dst = GlobalLock(mem) as *mut u16;
            if dst.is_null() {
                return false;
            }
            std::ptr::copy_nonoverlapping(units.as_ptr(), dst, units.len());
            let _ = GlobalUnlock(mem);
            SetClipboardData(CF_UNICODETEXT, Some(HANDLE(mem.0))).is_ok()
        })();
        let _ = CloseClipboard();
        ok
    }
}

/// 起 watcher：本机剪贴板变化时调用 `sink`。
pub fn spawn(sink: impl Fn(String) + Send + 'static) -> Option<Watcher> {
    let hwnd_slot = Arc::new(AtomicIsize::new(0));
    let slot = Arc::clone(&hwnd_slot);
    let pending = Arc::new(Mutex::new(None));
    let inbox = Arc::clone(&pending);
    let (tx, rx) = std::sync::mpsc::channel::<bool>();
    thread::Builder::new()
        .name("lrc-clipboard-win".to_string())
        .spawn(move || {
            let _ = message_loop(&slot, inbox, sink, tx);
        })
        .ok()?;
    match rx.recv_timeout(Duration::from_millis(500)) {
        Ok(true) => Some(Watcher { hwnd: hwnd_slot, pending }),
        _ => None,
    }
}

fn class_registered() -> bool {
    static DONE: OnceLock<bool> = OnceLock::new();
    *DONE.get_or_init(|| {
        let hinstance = unsafe { GetModuleHandleW(None) }.ok().unwrap_or_default();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            log::warn!("注册剪贴板窗口类失败");
            return false;
        }
        true
    })
}

fn message_loop(
    hwnd_slot: &AtomicIsize,
    pending: Pending,
    sink: impl Fn(String) + 'static,
    ready: std::sync::mpsc::Sender<bool>,
) -> bool {
    if !class_registered() {
        let _ = ready.send(false);
        return false;
    }
    STATE.with(|s| {
        *s.borrow_mut() = Some(State { pending, last: None, sink: Box::new(sink) });
    });
    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            w!("lrc clipboard"),
            windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        log::warn!("创建剪贴板窗口失败");
        let _ = ready.send(false);
        return false;
    };
    if hwnd.is_invalid() {
        let _ = ready.send(false);
        return false;
    }
    if unsafe { AddClipboardFormatListener(hwnd) }.is_err() {
        log::warn!("订阅剪贴板变化失败");
    }
    hwnd_slot.store(hwnd.0 as isize, Ordering::Relaxed);
    // 记住本端已有内容，避免刚连上就把老内容当成“新变化”再发一遍
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().as_mut() {
            st.last = read_text();
        }
    });
    // 从这里开始外部才允许写：否则刚写的文本会被启动时读到的内容“吞掉”（回声抑制误判）
    let _ = ready.send(true);
    let mut msg = MSG::default();
    loop {
        if !unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    hwnd_slot.store(0, Ordering::Relaxed);
    true
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            if let Some(text) = read_text() {
                STATE.with(|s| {
                    if let Some(st) = s.borrow_mut().as_mut() {
                        if st.last.as_deref() != Some(text.as_str()) {
                            st.last = Some(text.clone());
                            (st.sink)(text);
                        }
                    }
                });
            }
            return LRESULT(0);
        }
        WM_APP_SET => {
            let text = STATE.with(|s| {
                s.borrow().as_ref().and_then(|st| {
                    st.pending.lock().unwrap_or_else(|e| e.into_inner()).take()
                })
            });
            if let Some(text) = text {
                let ok = write_with_owner(Some(hwnd), &text);
                STATE.with(|s| {
                    if let Some(st) = s.borrow_mut().as_mut() {
                        if ok {
                            st.last = Some(text);
                        }
                    }
                });
            }
            return LRESULT(0);
        }
        WM_APP_STOP => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}
#[cfg(test)]
mod tests {
    use super::*;

    // 单个桌面只有一个剪贴板，测试不可并发覆盖彼此的内容。
    static CLIPBOARD: Mutex<()> = Mutex::new(());

    /// 写进去再读回来：验证 CF_UNICODETEXT 的分配/锁定/编码全链路。
    /// 会短暂占用本机剪贴板，结束后还原。
    #[test]
    fn write_then_read_roundtrip() {
        let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
        let before = read_text();
        let sample = "lrc 剪贴板 roundtrip 🚀";
        assert!(write_text(sample), "写剪贴板失败");
        let got = read_text().unwrap_or_default();
        assert_eq!(got, sample);
        match before {
            Some(text) => {
                let _ = write_text(&text);
            }
            None => {
                let _ = write_text("");
            }
        }
    }

    /// 从网络线程投递的文本要写入本地且不回传，随后本地复制仍能正常回调。
    #[test]
    fn watcher_accepts_cross_thread_writes_and_only_reports_local_change() {
        let _guard = CLIPBOARD.lock().unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let watcher = spawn(move |text| {
            let _ = tx.send(text);
        })
        .expect("watcher 启动失败");
        let before = read_text();
        let remote = "PICO 远端剪贴板 🚀";
        watcher.set_text(remote);
        let until = std::time::Instant::now() + Duration::from_secs(3);
        let received = loop {
            thread::sleep(Duration::from_millis(20));
            let value = read_text();
            if value.as_deref() == Some(remote) || std::time::Instant::now() >= until {
                break value;
            }
        };
        let echo = rx.recv_timeout(Duration::from_millis(150)).ok();
        assert!(write_text("lrc watcher 测试"));
        let got = rx.recv_timeout(Duration::from_secs(3)).ok();
        watcher.stop();
        match before {
            Some(text) => {
                let _ = write_text(&text);
            }
            None => {
                let _ = write_text("");
            }
        }
        assert_eq!(received.as_deref(), Some(remote));
        assert_eq!(echo, None);
        assert_eq!(got.as_deref(), Some("lrc watcher 测试"));
    }
}
