//! Win32 窗口适配层。
//!
//! 纯逻辑（RectI / WindowRegistry / Viewport / WindowHost）在 `lrc-window`，
//! 这里只保留系统枚举、窗口分类与探测，并实现 `WindowSource`。

pub use lrc_window::{
    crop_bgra, map_dirty_rects, RectI, WindowHost, WindowRow, WindowSource, WindowTick,
    MIN_WINDOW_SIDE,
};

/// Win32 窗口源。
pub struct Win32Source;

impl WindowSource for Win32Source {
    fn enumerate(&mut self, display: RectI) -> Vec<WindowRow> {
        sys::enumerate(display)
    }

    fn alive(&mut self, handle: u64) -> bool {
        sys::alive(handle)
    }

    fn minimized(&mut self, handle: u64) -> bool {
        sys::minimized(handle)
    }

    fn window_rect(&mut self, handle: u64) -> Option<RectI> {
        sys::window_rect(handle)
    }

    fn window_row(&mut self, handle: u64, display: RectI) -> Option<WindowRow> {
        sys::window_row(handle, display)
    }
}

/// 系统层：把 Win32 窗口转成 WindowRow / 查询矩形。非 Windows 平台为空实现。
#[cfg(windows)]
mod sys {
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, RECT, TRUE};
    use windows::Win32::Graphics::Dwm::{
        DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
        GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, GWL_EXSTYLE,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    use super::{RectI, WindowRow, MIN_WINDOW_SIDE};

    /// 系统外壳窗口：列出来也没法裁剪，直接跳过。
    const SKIP_CLASSES: &[&str] = &[
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "Windows.UI.Core.CoreWindow",
        "ApplicationManager_DesktopShellWindow",
        "TaskManagerWindow",
    ];

    struct EnumCtx {
        display: RectI,
        self_pid: u32,
        out: Vec<WindowRow>,
    }

    unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx);
        if let Some(row) = classify(hwnd, ctx.display, ctx.self_pid) {
            ctx.out.push(row);
        }
        TRUE
    }

    pub fn enumerate(display: RectI) -> Vec<WindowRow> {
        let mut ctx = EnumCtx {
            display,
            self_pid: std::process::id(),
            out: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(Some(enum_cb), LPARAM(&mut ctx as *mut EnumCtx as isize));
        }
        ctx.out
    }

    fn class_name(hwnd: HWND) -> Option<String> {
        let mut buf = [0u16; 256];
        unsafe {
            let n = GetClassNameW(hwnd, &mut buf);
            if n <= 0 {
                return None;
            }
            Some(String::from_utf16_lossy(&buf[..n as usize]))
        }
    }

    fn title_of(hwnd: HWND) -> String {
        let mut buf = [0u16; 512];
        unsafe {
            let n = GetWindowTextW(hwnd, &mut buf);
            if n > 0 {
                return String::from_utf16_lossy(&buf[..n as usize]);
            }
        }
        // 标题为空时退回类名，列表里至少有一个可辨认的标签
        class_name(hwnd).unwrap_or_default()
    }

    fn is_cloaked(hwnd: HWND) -> bool {
        let mut cloaked: u32 = 0;
        let hr = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            )
        };
        hr.is_ok() && cloaked != 0
    }

    /// 窗口在屏幕上的矩形（优先 DWM 扩展边框，排除阴影；失败退回 GetWindowRect）。
    fn raw_rect(hwnd: HWND) -> Option<RectI> {
        let mut rect = RECT::default();
        let hr = unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut rect as *mut RECT as *mut core::ffi::c_void,
                std::mem::size_of::<RECT>() as u32,
            )
        };
        if hr.is_err() {
            if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
                return None;
            }
        }
        let w = (rect.right - rect.left).max(0) as u32;
        let h = (rect.bottom - rect.top).max(0) as u32;
        if w == 0 || h == 0 {
            return None;
        }
        Some(RectI::new(rect.left, rect.top, w, h))
    }

    fn ex_style(hwnd: HWND) -> i32 {
        unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) }
    }

    fn is_topmost(hwnd: HWND) -> bool {
        ex_style(hwnd) & (WS_EX_TOPMOST.0 as i32) != 0
    }

    pub fn classify(hwnd: HWND, display: RectI, self_pid: u32) -> Option<WindowRow> {
        if hwnd.0.is_null() || !unsafe { IsWindowVisible(hwnd).as_bool() } {
            return None;
        }
        if is_cloaked(hwnd) {
            return None;
        }
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == self_pid {
            return None;
        }
        if ex_style(hwnd) & (WS_EX_TOOLWINDOW.0 as i32) != 0 {
            return None;
        }
        let class = class_name(hwnd)?;
        if SKIP_CLASSES.iter().any(|c| *c == class) {
            return None;
        }
        let minimized = unsafe { IsIconic(hwnd).as_bool() };
        // 最小化窗口的 GetWindowRect 是 (-32000,-32000)，没有意义：保留给上层用缓存矩形
        let rect = if minimized { None } else { raw_rect(hwnd) };
        let rect = match rect {
            Some(r) => r,
            None => {
                // 最小化 / 刚创建：用恢复位置兜底；都拿不到就不列出
                super::sys::last_known_rect(hwnd)?
            }
        };
        if rect.w < MIN_WINDOW_SIDE || rect.h < MIN_WINDOW_SIDE {
            return None;
        }
        // 与采集屏无交集 → 不列出（在别的屏上，单矩形裁不到）
        let intersected = rect.intersect(display)?;
        let cross_display = !rect.inside(display) && intersected != rect;
        let title = title_of(hwnd);
        Some(WindowRow {
            handle: hwnd.0 as usize as u64,
            rect: if minimized {
                // 最小化时用恢复前的矩形（上层据此保持视口不变）
                rect
            } else {
                intersected
            },
            minimized,
            focused: unsafe { GetForegroundWindow() } == hwnd,
            topmost: is_topmost(hwnd),
            cross_display,
            title,
        })
    }

    /// 最小化窗口没有可用矩形时，用 GetWindowPlacement 的恢复位置。
    fn last_known_rect(hwnd: HWND) -> Option<RectI> {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowPlacement, WINDOWPLACEMENT};
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        if unsafe { GetWindowPlacement(hwnd, &mut placement) }.is_err() {
            return None;
        }
        let r = placement.rcNormalPosition;
        let w = (r.right - r.left).max(0) as u32;
        let h = (r.bottom - r.top).max(0) as u32;
        if w == 0 || h == 0 {
            return None;
        }
        Some(RectI::new(r.left, r.top, w, h))
    }

    pub fn alive(handle: u64) -> bool {
        unsafe { IsWindow(Some(HWND(handle as usize as *mut core::ffi::c_void))).as_bool() }
    }

    pub fn minimized(handle: u64) -> bool {
        unsafe { IsIconic(HWND(handle as usize as *mut core::ffi::c_void)).as_bool() }
    }

    pub fn window_rect(handle: u64) -> Option<RectI> {
        let hwnd = HWND(handle as usize as *mut core::ffi::c_void);
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return None;
        }
        raw_rect(hwnd).or_else(|| last_known_rect(hwnd))
    }

    pub fn window_row(handle: u64, display: RectI) -> Option<WindowRow> {
        let hwnd = HWND(handle as usize as *mut core::ffi::c_void);
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            return None;
        }
        classify(hwnd, display, std::process::id())
    }
}

/// 非 Windows：窗口模式不可用（Phase 0 只要求 Windows 被控端实现 C1–C7）。
#[cfg(not(windows))]
mod sys {
    use super::{RectI, WindowRow};

    pub fn enumerate(_display: RectI) -> Vec<WindowRow> {
        Vec::new()
    }

    pub fn alive(_handle: u64) -> bool {
        false
    }

    pub fn minimized(_handle: u64) -> bool {
        false
    }

    pub fn window_rect(_handle: u64) -> Option<RectI> {
        None
    }

    pub fn window_row(_handle: u64, _display: RectI) -> Option<WindowRow> {
        None
    }
}
