//! 窗口模式 v1 的被控端实现（W-A 裁剪式）。
//!
//! 规范：spec/PROTOCOL.md §5、apps/pico/docs/window-mode-spec.md §8（对端契约 C1–C7）。
//!
//! 分两层：
//! - 纯逻辑层（RectI / WindowRegistry / Viewport / WindowHost 的状态推进）可以单测，
//!   不碰 Win32；
//! - 系统层（sys::enumerate_impl、sys::window_rect 等）只在 Windows 上编译，把系统
//!   窗口转成 WindowRow 交给纯逻辑层。
//!
//! 契约分工：
//! - C1（鉴权后 1 秒内发 WindowList）：session 在 caps 协商后立刻调首次 tick 下发；
//! - C2（先 CaptureRect 再紧跟 FULL）：Viewport::poll 只会返回"还没下发"的矩形，
//!   调用方拿到后必须先发 CaptureRect、再强制下一帧 FULL；
//! - C3（块坐标以 viewport 左上角为原点）：session 按 Viewport::rect 裁剪像素；
//! - C4（输入加 origin）：session 用 Viewport::rect 的原点调 Shared::set_origin；
//! - C5（关闭/最小化更新列表或暂停）：WindowHost::tick 自动回桌面或置 paused；
//! - C6（CaptureRect 节流 ≤10 次/秒）：Viewport 内部合并 + RECT_THROTTLE；
//! - C7（会话内 id 稳定）：WindowRegistry 按 handle 分配单调递增 id 并保留。
//!
//! W-A 裁剪式：仍然抓整屏，但只编码/发送窗口外接矩形。被遮挡时看到的是遮挡它的
//! 内容（截屏语义），这是 v1 明确的取舍（window-mode-spec §4.2）。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use lrc_proto::{capture_reason, window_flags, CaptureRect, WindowInfo, MAX_WINDOWS};

/// 窗口列表变化后的最小下发间隔（规范 §5.1：集合变化节流 ≥500ms）。
pub const LIST_REFRESH: Duration = Duration::from_millis(500);
/// CaptureRect 节流上限（C6：≤10 次/秒）。
pub const RECT_THROTTLE: Duration = Duration::from_millis(100);
/// 选中窗口矩形的跟随轮询间隔（拖动/缩放跟随；配合 RECT_THROTTLE）。
pub const FOLLOW_POLL: Duration = Duration::from_millis(100);
/// 可投送窗口的最小边长（像素）：太小的窗口裁剪没有意义。
pub const MIN_WINDOW_SIDE: u32 = 24;
/// 整桌面视口尺寸上限（与 proto 的 MAX_VIEWPORT 一致，防止裁剪出去巨大缓冲）。
const MAX_VIEWPORT_SIDE: u32 = lrc_proto::MAX_VIEWPORT;

/// 桌面物理像素矩形（可以为负；w/h 为 0 表示空）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl RectI {
    pub const fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> i64 {
        i64::from(self.x) + i64::from(self.w)
    }

    pub fn bottom(&self) -> i64 {
        i64::from(self.y) + i64::from(self.h)
    }

    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// 是否完全包含在 bounds 内。
    pub fn inside(&self, bounds: RectI) -> bool {
        self.x >= bounds.x
            && self.y >= bounds.y
            && self.right() <= bounds.right()
            && self.bottom() <= bounds.bottom()
    }

    /// 与 bounds 求交；无交集或结果非法返回 None。
    pub fn intersect(&self, bounds: RectI) -> Option<RectI> {
        let x0 = i64::from(self.x).max(i64::from(bounds.x));
        let y0 = i64::from(self.y).max(i64::from(bounds.y));
        let x1 = self.right().min(bounds.right());
        let y1 = self.bottom().min(bounds.bottom());
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let w = x1 - x0;
        let h = y1 - y0;
        if w > i64::from(bounds.w) || h > i64::from(bounds.h) {
            return None;
        }
        Some(RectI {
            x: i32::try_from(x0).ok()?,
            y: i32::try_from(y0).ok()?,
            w: u32::try_from(w).ok()?,
            h: u32::try_from(h).ok()?,
        })
    }

    /// 尺寸合法（1..=MAX_VIEWPORT）。
    pub fn valid_viewport(&self) -> bool {
        self.w >= 1 && self.h >= 1 && self.w <= MAX_VIEWPORT_SIDE && self.h <= MAX_VIEWPORT_SIDE
    }
}

/// 一个系统窗口的纯数据快照（win32 层构造，纯逻辑层消费，可单测）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowRow {
    /// 不透明的系统句柄（HWND 的整数形式）；0 保留。
    pub handle: u64,
    pub rect: RectI,
    pub minimized: bool,
    pub focused: bool,
    pub topmost: bool,
    /// 窗口没有完整落在采集屏内（跨显示器/超出边界）→ 单矩形无法完整裁剪。
    pub cross_display: bool,
    pub title: String,
}

/// 从窗口列表快照里分配会话内稳定 id（C7）。
#[derive(Debug, Default)]
pub struct WindowRegistry {
    next_id: u32,
    ids: HashMap<u64, u32>,
    handles: HashMap<u32, u64>,
    /// 最近一次生成的列表（含当前 flags/title/矩形）。
    current: Vec<WindowInfo>,
    /// 变化检测用的指纹（id / 几何 / flags / 标题）。
    signature: Vec<(u32, i64, i64, u32, u32, u8, String)>,
    pending: bool,
    last_list_at: Option<Instant>,
}

impl WindowRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 合并一份枚举快照。返回"列表内容是否变化"。
    ///
    /// - 新句柄分配新 id（从 1 开始，跳过 0 和 u32::MAX 两个保留值）；
    /// - 已消失的句柄删除映射（不回收 id）；
    /// - 列表按枚举顺序（系统给的是 z 序，顶层在前）截断到 MAX_WINDOWS。
    pub fn update(&mut self, rows: &[WindowRow]) -> bool {
        let mut seen: Vec<u64> = Vec::with_capacity(rows.len());
        let mut signature: Vec<(u32, i64, i64, u32, u32, u8, String)> =
            Vec::with_capacity(rows.len());
        let mut current: Vec<WindowInfo> = Vec::with_capacity(rows.len());
        for row in rows {
            if row.handle == 0 || row.rect.is_empty() {
                continue;
            }
            if seen.contains(&row.handle) {
                continue;
            }
            seen.push(row.handle);
            let id = match self.ids.get(&row.handle).copied() {
                Some(id) => id,
                None => {
                    let id = self.alloc_id();
                    self.ids.insert(row.handle, id);
                    self.handles.insert(id, row.handle);
                    id
                }
            };
            let mut flags = 0u8;
            if row.focused {
                flags |= window_flags::FOCUSED;
            }
            if row.minimized {
                flags |= window_flags::MINIMIZED;
            }
            if row.topmost {
                flags |= window_flags::TOPMOST;
            }
            if row.cross_display {
                flags |= window_flags::CROSS_DISPLAY;
            }
            if current.len() < MAX_WINDOWS {
                current.push(WindowInfo {
                    id,
                    x: row.rect.x,
                    y: row.rect.y,
                    width: row.rect.w,
                    height: row.rect.h,
                    flags,
                    title: row.title.clone(),
                });
                signature.push((
                    id,
                    i64::from(row.rect.x),
                    i64::from(row.rect.y),
                    row.rect.w,
                    row.rect.h,
                    flags,
                    row.title.clone(),
                ));
            }
        }
        // 已经消失的窗口：删掉映射，下次出现会拿新 id（C7 只承诺"在列表内稳定"）
        self.ids.retain(|handle, _| seen.contains(handle));
        self.handles.retain(|_, handle| seen.contains(handle));
        let changed = signature != self.signature;
        self.signature = signature;
        self.current = current;
        if changed {
            self.pending = true;
        }
        changed
    }

    fn alloc_id(&mut self) -> u32 {
        loop {
            let id = self.next_id.saturating_add(1);
            // next_id 从 0 开始，所以第一个分配出来的是 1；0 和 u32::MAX 是保留值
            self.next_id = if id >= u32::MAX { 1 } else { id };
            if id != 0 && id != u32::MAX && !self.handles.contains_key(&id) {
                return id;
            }
        }
    }

    /// 到点且有变化 / 被强制刷新时返回要下发的列表。
    pub fn poll(&mut self, now: Instant, force: bool) -> Option<Vec<WindowInfo>> {
        if !self.pending && !force {
            return None;
        }
        if !force {
            if let Some(last) = self.last_list_at {
                if now.saturating_duration_since(last) < LIST_REFRESH {
                    return None;
                }
            }
        }
        self.pending = false;
        self.last_list_at = Some(now);
        Some(self.current.clone())
    }

    /// 句柄 → 稳定 id（诊断/测试用；主流程走 handle_of）。
    #[allow(dead_code)]
    pub fn id_of(&self, handle: u64) -> Option<u32> {
        self.ids.get(&handle).copied()
    }

    pub fn handle_of(&self, id: u32) -> Option<u64> {
        self.handles.get(&id).copied()
    }

    /// 最近一次生成的列表（诊断用）。
    #[allow(dead_code)]
    pub fn list(&self) -> &[WindowInfo] {
        &self.current
    }
}

/// 当前帧空间的目标：整桌面或某个窗口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewportTarget {
    Desktop,
    Window(u32),
}

/// SELECT_WINDOW 的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectOutcome {
    /// 已排队切换，下一次 tick 会给出 CaptureRect。
    Queued,
    /// id 不存在（客户端应重新拉列表，当前视口保持）。
    Unknown,
    /// 客户端要求刷新列表（0xFFFFFFFF）。
    Refresh,
}

/// 视口状态机：唯一决定"当前采集矩形"和"何时发 CaptureRect"的地方。
#[derive(Debug)]
pub struct Viewport {
    desktop: RectI,
    target: ViewportTarget,
    /// 已经下发给客户端的矩形（客户端当前的帧空间）。
    rect: RectI,
    /// 待下发：只保留最后一次（拖动/缩放合并，C6）。
    pending: Option<(RectI, u8)>,
    last_announce: Option<Instant>,
    /// 还没有任何 CAPTURE_RECT 下发过（桌面模式首帧不需要发）。
    announced: bool,
}

impl Viewport {
    pub fn new(desktop: RectI) -> Self {
        Self {
            desktop,
            target: ViewportTarget::Desktop,
            rect: desktop,
            pending: None,
            last_announce: None,
            announced: false,
        }
    }

    #[allow(dead_code)]
    pub fn target(&self) -> ViewportTarget {
        self.target
    }

    pub fn is_window(&self) -> bool {
        matches!(self.target, ViewportTarget::Window(_))
    }

    /// 已经下发的视口矩形（裁剪与输入 origin 都用它）。
    pub fn rect(&self) -> RectI {
        self.rect
    }

    #[allow(dead_code)]
    pub fn announced(&self) -> bool {
        self.announced
    }

    /// 选择窗口 / 回桌面。调用方负责确认 id 存在。
    pub fn select(&mut self, id: u32, window_rect: RectI, is_minimized: bool) -> SelectOutcome {
        if id == lrc_proto::WINDOW_DESKTOP {
            if self.target != ViewportTarget::Desktop || self.rect != self.desktop {
                self.pending = Some((self.desktop, capture_reason::DESKTOP));
            }
            self.target = ViewportTarget::Desktop;
            return SelectOutcome::Queued;
        }
        if id == lrc_proto::WINDOW_REFRESH {
            return SelectOutcome::Refresh;
        }
        let Some(rect) = window_rect.intersect(self.desktop) else {
            return SelectOutcome::Unknown;
        };
        let reason = match self.target {
            ViewportTarget::Window(prev) if prev == id => {
                // 同一个窗口再选一次：尺寸变了算缩放，否则不动
                if rect.w == self.rect.w
                    && rect.h == self.rect.h
                    && rect.x == self.rect.x
                    && rect.y == self.rect.y
                {
                    return SelectOutcome::Queued;
                }
                if rect.w == self.rect.w && rect.h == self.rect.h {
                    capture_reason::MOVE
                } else {
                    capture_reason::RESIZE
                }
            }
            _ => capture_reason::SWITCH,
        };
        // 最小化时视口保持当前矩形（窗口恢复前不裁 -32000 的假坐标）
        if !is_minimized && rect != self.rect {
            self.pending = Some((rect, reason));
        }
        self.target = ViewportTarget::Window(id);
        SelectOutcome::Queued
    }

    /// 跟随选中窗口的几何变化（每 FOLLOW_POLL 一次）。
    ///
    /// - 尺寸/位置变化 → 排队 CaptureRect（合并后节流，C6）；
    /// - 最小化 → 调用方暂停发帧，这里不改视口（避免裁剪假坐标）；
    /// - 与采集屏无交集 → 返回 false，调用方应回桌面。
    pub fn follow(&mut self, window_rect: RectI, is_minimized: bool) -> bool {
        if !self.is_window() {
            return true;
        }
        // 最小化时窗口矩形是 (-32000,-32000) 的假坐标：先判最小化，不参与裁剪判断
        if is_minimized {
            return true;
        }
        let Some(rect) = window_rect.intersect(self.desktop) else {
            return false;
        };
        if rect != self.rect {
            // 切换/回桌面这类一次性 reason 优先保留：第一次 tick 往往先 select 再 follow，
            // 不能把"切换到窗口"改写成"移动/缩放"，否则客户端会误判为视口微调。
            let reason = match self.pending {
                Some((_, r)) if r == capture_reason::SWITCH || r == capture_reason::DESKTOP => r,
                _ if rect.w == self.rect.w && rect.h == self.rect.h => capture_reason::MOVE,
                _ => capture_reason::RESIZE,
            };
            self.pending = Some((rect, reason));
        }
        true
    }

    /// 回桌面（窗口关闭 / 客户端请求）。
    pub fn to_desktop(&mut self) {
        self.target = ViewportTarget::Desktop;
        self.pending = Some((self.desktop, capture_reason::DESKTOP));
    }

    /// 到点则返回要下发的 CaptureRect（调用方必须先发它、再强制紧跟 FULL 帧，C2）。
    pub fn poll(&mut self, now: Instant) -> Option<CaptureRect> {
        let (rect, reason) = self.pending?;
        if let Some(last) = self.last_announce {
            if now.saturating_duration_since(last) < RECT_THROTTLE {
                return None;
            }
        }
        if !rect.valid_viewport() {
            log::warn!("忽略非法视口 {}x{}", rect.w, rect.h);
            self.pending = None;
            return None;
        }
        self.pending = None;
        self.last_announce = Some(now);
        self.announced = true;
        self.rect = rect;
        Some(CaptureRect {
            origin_x: rect.x,
            origin_y: rect.y,
            width: rect.w,
            height: rect.h,
            reason,
        })
    }
}

/// 一次 tick 的产出（调用方按顺序处理：先 list，再 rect）。
#[derive(Debug, Default)]
pub struct WindowTick {
    pub list: Option<Vec<WindowInfo>>,
    pub rect: Option<CaptureRect>,
    /// 选中窗口最小化：暂停发帧（C5）。
    pub paused: bool,
}

/// 一个会话里的窗口模式运行时：枚举 + 注册表 + 视口 + 节流。
pub struct WindowHost {
    display: RectI,
    registry: WindowRegistry,
    viewport: Viewport,
    /// 上一次枚举窗口的时刻（列表节流）
    last_enum: Option<Instant>,
    /// 上一次跟随选中窗口的时刻
    last_follow: Option<Instant>,
    /// 下一次 tick 强制下发列表（首帧 / 刷新 / 未知 id / 窗口关闭回桌面）
    refresh: bool,
    /// 选中窗口当前是否最小化
    paused: bool,
    /// 选中窗口句柄（避免每 tick 从注册表反查；注册表更新后仍以 handle 为准）
    selected_handle: Option<u64>,
    /// 是否已经枚举过一次
    started: bool,
}

impl WindowHost {
    pub fn new(display: RectI) -> Self {
        Self {
            display,
            registry: WindowRegistry::new(),
            viewport: Viewport::new(display),
            last_enum: None,
            last_follow: None,
            refresh: true,
            paused: false,
            selected_handle: None,
            started: false,
        }
    }

    /// 处理客户端 SELECT_WINDOW。
    ///
    /// 未知 id → 置强制刷新，保持当前视口（规范 §5.3）。
    /// 最小化的窗口可以选中：先暂停发帧，恢复后再切视口。
    pub fn request(&mut self, id: u32) -> SelectOutcome {
        let outcome = match id {
            lrc_proto::WINDOW_DESKTOP => {
                self.selected_handle = None;
                let r = self.viewport.select(id, self.display, false);
                if matches!(r, SelectOutcome::Queued) {
                    log::info!("窗口模式：切回整桌面");
                    self.refresh = true;
                }
                r
            }
            lrc_proto::WINDOW_REFRESH => {
                self.refresh = true;
                SelectOutcome::Refresh
            }
            _ => {
                let Some(handle) = self.registry.handle_of(id) else {
                    log::info!("窗口模式：未知窗口 id={id}，回发列表");
                    self.refresh = true;
                    return SelectOutcome::Unknown;
                };
                let row = self.row_of(handle);
                match row {
                    Some(row) => {
                        self.selected_handle = Some(handle);
                        let r = self.viewport.select(id, row.rect, row.minimized);
                        self.paused = row.minimized;
                        if matches!(r, SelectOutcome::Queued) {
                            log::info!(
                                "窗口模式：选择窗口 id={} 标题={:?} 矩形={}x{}+{}+{}（最小化={}）",
                                id,
                                row.title,
                                row.rect.w,
                                row.rect.h,
                                row.rect.x,
                                row.rect.y,
                                row.minimized
                            );
                        }
                        r
                    }
                    None => {
                        self.refresh = true;
                        SelectOutcome::Unknown
                    }
                }
            }
        };
        outcome
    }

    /// 每次采集循环调一次：推进列表/视口状态，返回需要下发的消息。
    pub fn tick(&mut self, now: Instant) -> WindowTick {
        // 1) 枚举（节流）：集合/属性变化时更新注册表
        let enum_due = !self.started
            || self.refresh
            || self
                .last_enum
                .map(|t| now.saturating_duration_since(t) >= LIST_REFRESH)
                .unwrap_or(true);
        if enum_due {
            let rows = sys::enumerate(self.display);
            self.started = true;
            self.last_enum = Some(now);
            self.registry.update(&rows);
        }

        // 2) 选中窗口还活着吗（比枚举节流快，避免窗口关闭后继续发旧画面）
        if let Some(handle) = self.selected_handle {
            if !sys::alive(handle) {
                log::info!("窗口模式：选中的窗口已关闭 → 回整桌面");
                self.selected_handle = None;
                self.paused = false;
                self.viewport.to_desktop();
                self.refresh = true;
            }
        }

        // 3) 跟随选中窗口的几何 / 最小化
        if self.selected_handle.is_some() && !self.paused {
            let follow_due = self
                .last_follow
                .map(|t| now.saturating_duration_since(t) >= FOLLOW_POLL)
                .unwrap_or(true);
            if follow_due {
                self.last_follow = Some(now);
                if let Some(handle) = self.selected_handle {
                    let minimized = sys::minimized(handle);
                    match sys::window_rect(handle) {
                        Some(rect) => {
                            if !self.viewport.follow(rect, minimized) {
                                log::info!("窗口模式：选中窗口已移出采集屏 → 回整桌面");
                                self.selected_handle = None;
                                self.viewport.to_desktop();
                                self.refresh = true;
                            } else if minimized {
                                log::info!("窗口模式：选中窗口已最小化，暂停发帧");
                                self.paused = true;
                                self.refresh = true;
                            }
                        }
                        None => {
                            log::info!("窗口模式：选中窗口矩形不可用 → 回整桌面");
                            self.selected_handle = None;
                            self.viewport.to_desktop();
                            self.refresh = true;
                        }
                    }
                }
            }
        } else if self.paused {
            // 最小化后每秒跟随一次，恢复后继续推流
            let follow_due = self
                .last_follow
                .map(|t| now.saturating_duration_since(t) >= LIST_REFRESH)
                .unwrap_or(true);
            if follow_due {
                self.last_follow = Some(now);
                if let Some(handle) = self.selected_handle {
                    if !sys::minimized(handle) {
                        if let Some(rect) = sys::window_rect(handle) {
                            log::info!("窗口模式：选中窗口已恢复，继续推流");
                            self.paused = false;
                            self.refresh = true;
                            self.viewport.follow(rect, false);
                        }
                    }
                }
            }
        }

        // 4) 下发列表 + 视口变更
        let force_list = std::mem::take(&mut self.refresh);
        let list = self.registry.poll(now, force_list);
        let rect = self.viewport.poll(now);
        WindowTick {
            list,
            rect,
            paused: self.paused,
        }
    }

    /// 回到整桌面视口并强制下发一次 CaptureRect（切屏 / 采集器重建后原点可能变了）。
    pub fn announce_desktop(&mut self) {
        self.selected_handle = None;
        self.paused = false;
        self.viewport.to_desktop();
        self.refresh = true;
    }

    #[allow(dead_code)]
    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    pub fn is_window(&self) -> bool {
        self.viewport.is_window()
    }

    #[allow(dead_code)]
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// 当前应该裁剪的矩形（桌面坐标）；桌面模式下就是整屏。
    pub fn capture_rect(&self) -> RectI {
        self.viewport.rect()
    }

    fn row_of(&self, handle: u64) -> Option<WindowRow> {
        sys::window_row(handle, self.display)
    }
}

/// 把整屏 BGRA 的一行区间裁到目标矩形（W-A 裁剪式）。
///
/// src: 整屏 BGRA；src_stride: 行字节数；rect 必须以整屏左上角为原点。
/// dst 会被 resize 成 rect.w * rect.h * 4（紧凑行）。越界矩形返回 false。
pub fn crop_bgra(
    src: &[u8],
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    rect: RectI,
    dst: &mut Vec<u8>,
) -> bool {
    if rect.is_empty() || !rect.valid_viewport() {
        return false;
    }
    let need_src = src_stride
        .saturating_mul(src_h as usize)
        .max((rect.x.max(0) as usize + rect.w as usize) * 4);
    if src.len() < need_src || rect.x < 0 || rect.y < 0 {
        return false;
    }
    let (x0, y0) = (rect.x as usize, rect.y as usize);
    if x0 + rect.w as usize > src_w as usize || y0 + rect.h as usize > src_h as usize {
        return false;
    }
    let dst_stride = rect.w as usize * 4;
    dst.clear();
    dst.resize(dst_stride * rect.h as usize, 0);
    let row_bytes = dst_stride;
    for row in 0..rect.h as usize {
        let src_off = (y0 + row) * src_stride + x0 * 4;
        let dst_off = row * dst_stride;
        dst[dst_off..dst_off + row_bytes].copy_from_slice(&src[src_off..src_off + row_bytes]);
    }
    true
}

/// 把整屏坐标的脏矩形映射到视口局部坐标（窗口模式复用 DXGI 脏区，省全盘哈希）。
pub fn map_dirty_rects(dirty: &[lrc_proto::Rect], viewport: RectI, out: &mut Vec<lrc_proto::Rect>) {
    out.clear();
    for r in dirty {
        if r.w == 0 || r.h == 0 {
            continue;
        }
        let x0 = i64::from(r.x.max(0).max(viewport.x));
        let y0 = i64::from(r.y.max(0).max(viewport.y));
        let x1 = (i64::from(r.x) + i64::from(r.w)).min(viewport.right());
        let y1 = (i64::from(r.y) + i64::from(r.h)).min(viewport.bottom());
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let Ok(x) = i32::try_from(x0 - i64::from(viewport.x)) else {
            continue;
        };
        let Ok(y) = i32::try_from(y0 - i64::from(viewport.y)) else {
            continue;
        };
        let Ok(w) = u32::try_from(x1 - x0) else {
            continue;
        };
        let Ok(h) = u32::try_from(y1 - y0) else {
            continue;
        };
        out.push(lrc_proto::Rect::new(x, y, w, h));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(handle: u64, x: i32, y: i32, w: u32, h: u32, title: &str) -> WindowRow {
        WindowRow {
            handle,
            rect: RectI::new(x, y, w, h),
            minimized: false,
            focused: false,
            topmost: false,
            cross_display: false,
            title: title.to_string(),
        }
    }

    fn display() -> RectI {
        RectI::new(0, 0, 1920, 1080)
    }

    #[test]
    fn registry_assigns_stable_ids_and_detects_changes() {
        let mut reg = WindowRegistry::new();
        let t0 = Instant::now();
        assert!(reg.update(&[row(11, 0, 0, 800, 600, "a"), row(22, 10, 10, 400, 300, "b")]));
        let list = reg.poll(t0, false).expect("first list");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, 1);
        assert_eq!(list[1].id, 2);
        // 同一个集合再来一次：没有变化 → 不下发
        reg.update(&[row(11, 0, 0, 800, 600, "a"), row(22, 10, 10, 400, 300, "b")]);
        assert!(reg.poll(t0 + LIST_REFRESH, false).is_none());
        // 顺序变化也算变化（z 序），但 id 跟着 handle 走（C7）
        reg.update(&[row(22, 10, 10, 400, 300, "b"), row(11, 0, 0, 800, 600, "a")]);
        let list = reg
            .poll(t0 + LIST_REFRESH * 2, false)
            .expect("order change list");
        assert_eq!(list[0].id, 2);
        assert_eq!(list[1].id, 1);
        // 窗口消失后重新出现 → 新 id（旧 id 不复用）
        reg.update(&[row(22, 10, 10, 400, 300, "b")]);
        let list = reg
            .poll(t0 + LIST_REFRESH * 3, false)
            .expect("removal list");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, 2);
        reg.update(&[row(11, 0, 0, 800, 600, "a"), row(22, 10, 10, 400, 300, "b")]);
        let list = reg
            .poll(t0 + LIST_REFRESH * 4, false)
            .expect("reappear list");
        assert_eq!(list[0].id, 3);
    }

    #[test]
    fn registry_throttles_list_refresh_but_force_bypasses() {
        let mut reg = WindowRegistry::new();
        let t0 = Instant::now();
        reg.update(&[row(1, 0, 0, 100, 100, "a")]);
        assert!(reg.poll(t0, false).is_some());
        reg.update(&[row(1, 0, 0, 100, 100, "a"), row(2, 0, 0, 100, 100, "b")]);
        assert!(reg.poll(t0 + Duration::from_millis(100), false).is_none());
        assert!(
            reg.poll(t0 + Duration::from_millis(100), true).is_some(),
            "强制刷新不受节流影响"
        );
        reg.update(&[row(1, 0, 0, 100, 100, "a")]);
        assert!(reg.poll(t0 + Duration::from_millis(200), false).is_none());
        // 强制刷新会推进 last_list_at，所以从它起算 500ms 后才放行
        assert!(reg
            .poll(t0 + Duration::from_millis(100) + LIST_REFRESH, false)
            .is_some());
    }

    #[test]
    fn registry_caps_at_max_windows_and_skips_invalid() {
        let mut reg = WindowRegistry::new();
        let rows: Vec<WindowRow> = (0..(MAX_WINDOWS as u64 + 5))
            .map(|i| row(i + 1, 0, 0, 100, 100, &format!("w{i}")))
            .collect();
        let t0 = Instant::now();
        reg.update(&rows);
        let list = reg.poll(t0, false).expect("list");
        assert_eq!(list.len(), MAX_WINDOWS);
        // 0 句柄 / 空矩形被忽略
        let mut reg = WindowRegistry::new();
        reg.update(&[row(0, 0, 0, 100, 100, "zero"), row(9, 0, 0, 0, 0, "empty")]);
        assert!(reg.poll(t0, true).expect("empty list").is_empty());
    }

    #[test]
    fn viewport_selects_window_then_desktop_with_reasons() {
        let mut vp = Viewport::new(display());
        let t0 = Instant::now();
        assert!(!vp.is_window());
        let outcome = vp.select(7, RectI::new(100, 50, 640, 480), false);
        assert_eq!(outcome, SelectOutcome::Queued);
        assert!(vp.is_window());
        assert_eq!(vp.rect(), display(), "下发前视口不变");
        let rect = vp.poll(t0).expect("capture rect");
        assert_eq!(rect.reason, capture_reason::SWITCH);
        assert_eq!((rect.origin_x, rect.origin_y), (100, 50));
        assert_eq!((rect.width, rect.height), (640, 480));
        assert_eq!(vp.rect(), RectI::new(100, 50, 640, 480));
        assert!(vp.poll(t0).is_none());
        // 回桌面：reason = DESKTOP，紧跟 FULL 由调用方负责
        vp.select(lrc_proto::WINDOW_DESKTOP, display(), false);
        let rect = vp.poll(t0 + RECT_THROTTLE).expect("desktop rect");
        assert_eq!(rect.reason, capture_reason::DESKTOP);
        assert_eq!((rect.width, rect.height), (1920, 1080));
        assert!(!vp.is_window());
    }

    #[test]
    fn viewport_merges_and_throttles_moves() {
        let mut vp = Viewport::new(display());
        let t0 = Instant::now();
        vp.select(7, RectI::new(100, 50, 640, 480), false);
        vp.poll(t0).expect("first");
        // 拖动：100ms 内多次变化只保留最后一次（C6）
        assert!(vp.follow(RectI::new(110, 50, 640, 480), false));
        assert!(vp.follow(RectI::new(130, 60, 640, 480), false));
        assert!(vp.poll(t0 + Duration::from_millis(50)).is_none(), "节流中");
        let rect = vp.poll(t0 + RECT_THROTTLE).expect("合并后的移动");
        assert_eq!(rect.reason, capture_reason::MOVE);
        assert_eq!((rect.origin_x, rect.origin_y), (130, 60));
        // 缩放：reason = RESIZE
        assert!(vp.follow(RectI::new(130, 60, 800, 500), false));
        let rect = vp.poll(t0 + RECT_THROTTLE * 2).expect("resize");
        assert_eq!(rect.reason, capture_reason::RESIZE);
        assert_eq!(vp.rect(), RectI::new(130, 60, 800, 500));
    }

    #[test]
    fn follow_keeps_switch_reason_until_announced() {
        let mut vp = Viewport::new(display());
        let t0 = Instant::now();
        // 选择窗口：先排队 SWITCH
        vp.select(7, RectI::new(100, 50, 640, 480), false);
        // 同一 tick 里跟随窗口几何（尺寸和桌面不同）不能把 reason 改成 RESIZE
        assert!(vp.follow(RectI::new(100, 50, 640, 480), false));
        let rect = vp.poll(t0).expect("announce");
        assert_eq!(rect.reason, capture_reason::SWITCH);
        assert_eq!((rect.width, rect.height), (640, 480));
        // 已下发后跟随移动 → MOVE
        assert!(vp.follow(RectI::new(110, 60, 640, 480), false));
        let rect = vp.poll(t0 + RECT_THROTTLE).expect("move");
        assert_eq!(rect.reason, capture_reason::MOVE);
    }

    #[test]
    fn viewport_clamps_window_to_display_and_handles_off_screen() {
        let mut vp = Viewport::new(display());
        let t0 = Instant::now();
        // 右下角超出屏幕：裁剪到屏内
        vp.select(7, RectI::new(1800, 1000, 400, 400), false);
        let rect = vp.poll(t0).expect("clamped");
        assert_eq!((rect.origin_x, rect.origin_y), (1800, 1000));
        assert_eq!((rect.width, rect.height), (120, 80));
        // 完全在另一块屏（负坐标左侧）：无法裁剪 → 未知，视口不变
        let before = vp.rect();
        assert_eq!(
            vp.select(8, RectI::new(-1920, 0, 800, 600), false),
            SelectOutcome::Unknown
        );
        assert_eq!(vp.rect(), before);
        // 选中窗口被拖出采集屏 → follow 返回 false，调用方回桌面
        assert!(!vp.follow(RectI::new(-1920, 0, 800, 600), false));
    }

    #[test]
    fn viewport_minimized_freezes_geometry() {
        let mut vp = Viewport::new(display());
        let t0 = Instant::now();
        vp.select(7, RectI::new(100, 50, 640, 480), false);
        vp.poll(t0).expect("first");
        // 最小化：follow 不应改视口（避免裁 -32000 假坐标）
        assert!(vp.follow(RectI::new(-32000, -32000, 160, 28), true));
        assert!(vp.poll(t0 + RECT_THROTTLE).is_none());
        assert_eq!(vp.rect(), RectI::new(100, 50, 640, 480));
    }

    #[test]
    fn reject_invalid_viewport() {
        let mut vp = Viewport::new(display());
        let t0 = Instant::now();
        // 0 尺寸 / 超过 16384：忽略，保持当前视口
        vp.select(7, RectI::new(0, 0, 0, 0), false);
        assert!(vp.poll(t0).is_none());
        assert_eq!(vp.rect(), display());
    }

    #[test]
    fn crop_bgra_copies_rows() {
        // 4x3 整屏，每像素 4 字节，行距 16
        let mut src = vec![0u8; 16 * 3];
        for y in 0..3 {
            for x in 0..4 {
                let off = y * 16 + x * 4;
                src[off] = (y * 10 + x) as u8;
            }
        }
        let mut dst = Vec::new();
        assert!(crop_bgra(&src, 16, 4, 3, RectI::new(1, 1, 2, 2), &mut dst));
        assert_eq!(dst.len(), 2 * 2 * 4);
        let row0 = 1 * 16 + 1 * 4;
        assert_eq!(dst[0], src[row0]);
        assert_eq!(dst[4], src[row0 + 4]);
        assert_eq!(dst[8], src[row0 + 16]);
        // 越界
        assert!(!crop_bgra(&src, 16, 4, 3, RectI::new(3, 2, 2, 2), &mut dst));
        // 负坐标
        assert!(!crop_bgra(
            &src,
            16,
            4,
            3,
            RectI::new(-1, 0, 2, 2),
            &mut dst
        ));
    }

    #[test]
    fn map_dirty_rects_to_viewport_space() {
        let vp = RectI::new(100, 50, 640, 480);
        let mut out = Vec::new();
        // 一部分在视口外、一部分在视口内的脏矩形
        let dirty = [
            lrc_proto::Rect::new(0, 0, 120, 80), // 只有右侧 20x30 在视口里? x:100..120, y:50..80
            lrc_proto::Rect::new(200, 100, 50, 50), // 完整在视口内 → (100,50)
            lrc_proto::Rect::new(-50, -50, 10, 10), // 完全在视口外
        ];
        map_dirty_rects(&dirty, vp, &mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], lrc_proto::Rect::new(0, 0, 20, 30));
        assert_eq!(out[1], lrc_proto::Rect::new(100, 50, 50, 50));
    }
}
