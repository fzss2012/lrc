//! 面板控件：布局、状态文案、交互状态机。
//!
//! 面向普通用户（和 Windows 面板同一套文案口径）：一个主开关 + 重启 +
//! 远程接入 + 设置 + 远程视口。技术细节只在出错时出现。
//!
//! 坐标全部是逻辑像素（DPI 由 window 层处理），布局常量集中在文件顶部，
//! `layout_regions()` 给 `--dump-layout`（验收脚本算点击坐标）用。

use std::time::Instant;

use crate::draw::{Canvas, Color};
use crate::text::{TextRenderer, TextStyle};
use crate::window::{Cursor, Event, Key, MouseButton};

// ─────────────────────────── 布局 ───────────────────────────

/// 窗口逻辑尺寸（固定）。
pub const WINDOW_W: u32 = 660;
pub const WINDOW_H: u32 = 600;

const MARGIN: f32 = 20.0;
const TITLE_Y: f32 = 16.0;
const TITLE_SIZE: f32 = 20.0;

const CARD: Rect = Rect::new(20.0, 54.0, 620.0, 268.0);
const CARD_PAD: f32 = 16.0;
const CARD_LINE_H: f32 = 20.0;
const CARD_HEAD_H: f32 = 26.0;
const INNER_X: f32 = CARD.x + CARD_PAD;
const INNER_Y: f32 = CARD.y + CARD_PAD;
const INNER_W: f32 = CARD.w - CARD_PAD * 2.0;
const INNER_H: f32 = CARD.h - CARD_PAD * 2.0;
/// 状态区“画面服务 / 远程连接”这类两列文案的值列偏移
const VALUE_COL: f32 = 104.0;

const SECTION1_Y: f32 = 338.0;
const BTN_Y: f32 = 364.0;
const BTN_H: f32 = 40.0;
const SECTION2_Y: f32 = 420.0;
const INPUT_Y: f32 = 446.0;
const INPUT_H: f32 = 40.0;
const CHECK_Y: f32 = 498.0;
const FOOTER_Y: f32 = 544.0;

const BTN_TOGGLE: Rect = Rect::new(20.0, BTN_Y, 168.0, BTN_H);
const BTN_RESTART: Rect = Rect::new(202.0, BTN_Y, 116.0, BTN_H);
const BTN_TUNNEL: Rect = Rect::new(332.0, BTN_Y, 160.0, BTN_H);
const BTN_SETTINGS: Rect = Rect::new(506.0, BTN_Y, 134.0, BTN_H);
const ADDR_INPUT: Rect = Rect::new(20.0, INPUT_Y, 430.0, INPUT_H);
const BTN_VIEWER: Rect = Rect::new(464.0, INPUT_Y, 176.0, INPUT_H);
const CHK_AUTOSTART: Rect = Rect::new(20.0, CHECK_Y, 200.0, 28.0);
const BTN_QUIT: Rect = Rect::new(520.0, 496.0, 120.0, 32.0);

/// 直角矩形（逻辑像素；右/下是开区间）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

/// 可交互控件（顺序 = 布局/命中顺序）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Widget {
    Toggle,
    Restart,
    Tunnel,
    Settings,
    Addr,
    Viewer,
    Autostart,
    Quit,
}

/// 控件矩形表。`--dump-layout` 和命中测试共用，避免两处写死后漂移。
fn widgets() -> [(Widget, Rect); 8] {
    [
        (Widget::Toggle, BTN_TOGGLE),
        (Widget::Restart, BTN_RESTART),
        (Widget::Tunnel, BTN_TUNNEL),
        (Widget::Settings, BTN_SETTINGS),
        (Widget::Addr, ADDR_INPUT),
        (Widget::Viewer, BTN_VIEWER),
        (Widget::Autostart, CHK_AUTOSTART),
        (Widget::Quit, BTN_QUIT),
    ]
}

/// 给 `--dump-layout` 用：控件名 + 逻辑矩形（顺序固定）。
pub fn layout_regions() -> Vec<(&'static str, Rect)> {
    let mut out = vec![("status", CARD)];
    for (w, r) in widgets() {
        let name = match w {
            Widget::Toggle => "btn_toggle",
            Widget::Restart => "btn_restart",
            Widget::Tunnel => "btn_tunnel",
            Widget::Settings => "btn_settings",
            Widget::Addr => "addr_input",
            Widget::Viewer => "btn_viewer",
            Widget::Autostart => "chk_autostart",
            Widget::Quit => "btn_quit",
        };
        out.push((name, r));
    }
    out
}

// ─────────────────────────── 配色 ───────────────────────────

mod theme {
    use super::Color;

    pub const BG: Color = Color::hex(0xF3F5F9);
    pub const CARD_BG: Color = Color::hex(0xFFFFFF);
    pub const CARD_BORDER: Color = Color::hex(0xE1E5EC);
    pub const TEXT: Color = Color::hex(0x20242C);
    pub const TEXT_MUTED: Color = Color::hex(0x6B7280);
    pub const TEXT_HINT: Color = Color::hex(0x7A8290);
    pub const SECTION: Color = Color::hex(0x4A5160);

    pub const BTN_PRIMARY: Color = Color::hex(0x2F6FED);
    pub const BTN_PRIMARY_HOVER: Color = Color::hex(0x4A83F0);
    pub const BTN_PRIMARY_PRESSED: Color = Color::hex(0x2559C7);
    pub const BTN_PRIMARY_DISABLED: Color = Color::hex(0xA9C1F5);
    pub const BTN_BG: Color = Color::hex(0xFFFFFF);
    pub const BTN_BG_HOVER: Color = Color::hex(0xF0F4FB);
    pub const BTN_BG_PRESSED: Color = Color::hex(0xE3EAF7);
    pub const BTN_BORDER: Color = Color::hex(0xD5DAE3);
    pub const BTN_TEXT: Color = Color::hex(0x2A2F3A);
    pub const DANGER: Color = Color::hex(0xC0392B);
    pub const DANGER_BG: Color = Color::hex(0xFDECEA);

    pub const INPUT_BG: Color = Color::hex(0xFFFFFF);
    pub const INPUT_BORDER: Color = Color::hex(0xC9D0DC);
    pub const INPUT_FOCUS: Color = Color::hex(0x2F6FED);
    pub const PLACEHOLDER: Color = Color::hex(0x9AA1AD);
    pub const CARET: Color = Color::hex(0x20242C);

    pub const CHECK_BORDER: Color = Color::hex(0xB7C0CD);
    pub const CHECK_ON: Color = Color::hex(0x2F6FED);

    pub const SCROLLBAR: Color = Color::hex(0xC6CCD8);

    pub const GOOD: Color = Color::hex(0x1E7B3C);
    pub const WARN: Color = Color::hex(0xB26B00);
    pub const ACTIVE: Color = Color::hex(0x1C5FD0);
    pub const HINT_BLUE: Color = Color::hex(0x1C5FD0);
}

const TITLE_STYLE: TextStyle = TextStyle::new(TITLE_SIZE, theme::TEXT).bold();
const SECTION_STYLE: TextStyle = TextStyle::new(14.0, theme::SECTION).bold();
const CARD_HEAD_STYLE: TextStyle = TextStyle::new(16.0, theme::TEXT).bold();
const CARD_TEXT_STYLE: TextStyle = TextStyle::new(13.0, theme::TEXT);
const CARD_MUTED_STYLE: TextStyle = TextStyle::new(13.0, theme::TEXT_MUTED);
const CARD_HINT_STYLE: TextStyle = TextStyle::new(13.0, theme::HINT_BLUE);
const BTN_STYLE: TextStyle = TextStyle::new(14.0, theme::BTN_TEXT);
const BTN_PRIMARY_STYLE: TextStyle = TextStyle::new(14.0, Color::hex(0xFFFFFF));
const SMALL_STYLE: TextStyle = TextStyle::new(12.0, theme::TEXT_HINT);
const PLACEHOLDER_STYLE: TextStyle = TextStyle::new(13.0, theme::PLACEHOLDER);

// ─────────────────────────── 对外类型 ───────────────────────────

/// 用户操作。App 收到后转发给监督器/进程管理。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// 主开关：true=启动服务，false=暂停服务
    SetServiceEnabled(bool),
    /// 重启被控端
    RestartHost,
    /// 远程接入（反向隧道）开关
    SetTunnel(bool),
    /// 打开配置文件
    OpenSettings,
    /// 打开/关闭远程画面（地址由面板输入框给）
    ToggleViewer { addr: String },
    /// 开机自动启动开关
    SetAutostart(bool),
    /// 请求 App 读系统剪贴板（Ctrl+V）
    RequestPaste,
    /// 退出面板（同时停止服务）
    Quit,
}

/// 远程视口（lrc-client-linux）的实时链路数据。
///
/// 面板显示它是为了回答用户最常问的两个问题：现在到底是不是 P2P？帧率多少？
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewerInfo {
    /// 链路：direct_udp / relay_udp / tcp（空 = 还没连上）
    pub path: String,
    /// 客户端统计的帧率
    pub fps: f64,
    /// P2P 的 UDP RTT（毫秒）
    pub udp_rtt_ms: f64,
    /// blocks / video 等
    pub mode: String,
}

impl ViewerInfo {
    /// 面向普通用户的一行摘要。例如：
    /// "P2P 中继 · 27 fps · 74 ms · 块模式" / "TCP（未走 P2P）· 24 fps"
    pub fn summary(&self) -> String {
        if self.path.is_empty() {
            return String::from("正在连接…");
        }
        let mut parts: Vec<String> = Vec::new();
        parts.push(match self.path.as_str() {
            "direct_udp" => String::from("P2P 直连"),
            "relay_udp" => String::from("P2P 中继"),
            "tcp" => String::from("TCP（未走 P2P）"),
            other => other.to_string(),
        });
        if self.fps > 0.0 {
            parts.push(format!("{:.0} fps", self.fps));
        }
        if self.udp_rtt_ms > 0.0 {
            parts.push(format!("{:.0} ms", self.udp_rtt_ms));
        }
        match self.mode.as_str() {
            "video" => parts.push(String::from("视频")),
            "blocks" => parts.push(String::from("块模式")),
            _ => {}
        }
        parts.join(" · ")
    }
}

/// 一次状态刷新需要的全部输入。
#[derive(Clone, Debug, Default)]
pub struct PanelStatus {
    /// 监督器 status 的原始文本（key=value 行）
    pub raw: String,
    /// 远程视口进程是否在跑
    pub viewer_running: bool,
    /// 远程视口最近的链路/帧率数据
    pub viewer: Option<ViewerInfo>,
    /// 当前是否已登记开机自启
    pub autostart: bool,
}

// ─────────────────────────── 状态文案 ───────────────────────────

/// 一行状态文案的类型（决定字体/颜色/两列布局）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineKind {
    Headline(Tone),
    Labeled,
    Normal,
    Detail,
    Hint,
    Blank,
}

/// 标题的状态色调。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Active,
    Warn,
    Muted,
}

/// 一条逻辑状态文案。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusLine {
    pub kind: LineKind,
    /// 两列行的左列（Labeled 用）；其它行是整行文本
    pub left: String,
    /// 两列行的右列；其它行为空
    pub right: String,
}

impl StatusLine {
    fn headline(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            kind: LineKind::Headline(tone),
            left: text.into(),
            right: String::new(),
        }
    }

    fn labeled(left: impl Into<String>, right: impl Into<String>) -> Self {
        Self {
            kind: LineKind::Labeled,
            left: left.into(),
            right: right.into(),
        }
    }

    fn normal(text: impl Into<String>) -> Self {
        Self {
            kind: LineKind::Normal,
            left: text.into(),
            right: String::new(),
        }
    }

    fn detail(text: impl Into<String>) -> Self {
        Self {
            kind: LineKind::Detail,
            left: text.into(),
            right: String::new(),
        }
    }

    fn hint(text: impl Into<String>) -> Self {
        Self {
            kind: LineKind::Hint,
            left: text.into(),
            right: String::new(),
        }
    }

    fn blank() -> Self {
        Self {
            kind: LineKind::Blank,
            left: String::new(),
            right: String::new(),
        }
    }
}

/// 把监督器状态渲染成面向普通用户的文案。
///
/// 与 Windows 面板 `lrc-panel/src/ui.rs::render` 同一口径：
/// 先说结论，再给细节；服务暂停时不把“探测必然失败”当故障报给用户。
pub fn render_status(st: &PanelStatus, hint: Option<&str>) -> Vec<StatusLine> {
    let raw = st.raw.trim();
    if raw.is_empty() {
        let mut lines = vec![
            StatusLine::headline("无法连接后台服务", Tone::Warn),
            StatusLine::normal("请确认面板程序正在运行，或检查设置。"),
        ];
        if let Some(h) = hint {
            lines.insert(1, StatusLine::hint(h));
        }
        return lines;
    }

    let enabled = parse_bool(raw, "service_enabled")
        .or_else(|| parse_bool(raw, "accept_clients"))
        .unwrap_or(true);
    let healthy = parse_bool(raw, "host.healthy") == Some(true);
    let busy = parse_bool(raw, "host.busy") == Some(true);
    let tunnel_running = parse_bool(raw, "tunnel.running") == Some(true);
    let tunnel_healthy = parse_bool(raw, "tunnel.healthy") == Some(true);

    let (headline, tone) = if !enabled {
        ("服务已暂停", Tone::Muted)
    } else if busy {
        ("正在被远程控制", Tone::Active)
    } else if healthy {
        ("服务运行中", Tone::Good)
    } else {
        ("服务正在恢复…", Tone::Warn)
    };

    let secs = parse_value(raw, "supervisor.uptime_s")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);

    let mut lines = vec![StatusLine::headline(headline, tone)];
    if let Some(h) = hint {
        lines.push(StatusLine::hint(h));
    }
    lines.push(StatusLine::labeled("已运行", format_uptime(secs)));
    lines.push(StatusLine::blank());

    // 画面服务
    let stream = if !enabled {
        "已暂停"
    } else if busy {
        "使用中"
    } else if healthy {
        "正常"
    } else {
        "正在恢复"
    };
    lines.push(StatusLine::labeled("画面服务", stream));

    // 远程连接（本机被别人连：反向隧道）
    let remote = if !enabled {
        String::from("已暂停")
    } else if tunnel_running && tunnel_healthy {
        let addr = parse_value(raw, "tunnel.remote").unwrap_or_default();
        if addr.is_empty() || addr == "-" {
            String::from("已连接")
        } else {
            format!("已连接（{addr}）")
        }
    } else if tunnel_running {
        String::from("正在连接…")
    } else {
        String::from("未连接")
    };
    lines.push(StatusLine::labeled("远程连接", remote));

    // 我连别人的那条链路（远程视口）：直接显示是不是 P2P、帧率多少
    if st.viewer_running {
        let summary = st
            .viewer
            .as_ref()
            .map(|v| v.summary())
            .unwrap_or_else(|| String::from("正在连接…"));
        lines.push(StatusLine::labeled("远程画面", summary));
    }

    // 自动修复次数只在异常时显示，避免噪音
    let restarts = parse_value(raw, "host.restarts")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if restarts > 0 {
        lines.push(StatusLine::labeled("自动修复", format!("{restarts} 次")));
    }
    let reconnects = parse_value(raw, "tunnel.reconnects")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    if reconnects > 0 {
        lines.push(StatusLine::labeled("远程重连", format!("{reconnects} 次")));
    }

    // 版本状态只在需要用户行动时显示
    if parse_value(raw, "host.exe_freshness").as_deref() == Some("stale") {
        lines.push(StatusLine::blank());
        lines.push(StatusLine::hint("程序已更新，请点「重启服务」生效"));
    }

    // 错误信息：技术细节收在这里。暂停时 host/隧道本来就是停的，
    // 探测必然失败——那些错误不该报给用户看。
    if enabled {
        let err = error_of(raw, "host.last_error");
        let terr = error_of(raw, "tunnel.last_error");
        if err.is_some() || terr.is_some() {
            lines.push(StatusLine::blank());
            lines.push(StatusLine::normal("详细信息："));
            if let Some(e) = err {
                lines.push(StatusLine::detail(format!("画面服务：{e}")));
            }
            if let Some(e) = terr {
                lines.push(StatusLine::detail(format!("远程连接：{e}")));
            }
        }
    }

    lines
}

fn error_of(raw: &str, key: &str) -> Option<String> {
    let v = parse_value(raw, key)?;
    if v.is_empty() || v == "-" {
        None
    } else {
        Some(v)
    }
}

/// 运行时长：秒 → 人类可读（普通用户不关心毫秒）。
pub fn format_uptime(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分 {} 秒", secs / 60, secs % 60)
    } else {
        format!("{} 小时 {} 分", secs / 3600, (secs % 3600) / 60)
    }
}

/// 从 key=value 状态里读布尔值。
pub fn parse_bool(raw: &str, key: &str) -> Option<bool> {
    parse_value(raw, key).map(|v| v == "true")
}

/// 从 key=value 状态里读字符串值（去掉尾部 \r，兼容 Windows 手写文本）。
pub fn parse_value(raw: &str, key: &str) -> Option<String> {
    raw.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
        .map(|v| v.trim().to_string())
}

// ─────────────────────────── 面板 ───────────────────────────

/// 面板状态机。
pub struct Panel {
    address: String,
    /// 地址输入框光标（字符下标，非字节）
    caret: usize,
    focus: bool,
    caret_epoch: Instant,
    pressed: Option<Widget>,
    hover: Option<Widget>,
    status: PanelStatus,
    /// 临时提示（例如“请先填写地址”），几秒后自动消失
    hint: Option<String>,
    hint_at: Option<Instant>,
    scroll: f32,
    /// 上一次画出的内容总高度（draw 里算，滚轮 clamp 用）
    last_total_h: f32,
}

impl Default for Panel {
    fn default() -> Self {
        Self::new()
    }
}

impl Panel {
    pub fn new() -> Self {
        Self {
            address: String::new(),
            caret: 0,
            focus: false,
            caret_epoch: Instant::now(),
            pressed: None,
            hover: None,
            status: PanelStatus::default(),
            hint: None,
            hint_at: None,
            scroll: 0.0,
            last_total_h: 0.0,
        }
    }

    /// 当前地址输入框内容。
    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn set_address(&mut self, addr: &str) {
        self.address.clear();
        self.address.push_str(&addr.chars().filter(|c| !c.is_whitespace()).collect::<String>());
        self.caret = self.address.chars().count();
    }

    /// 剪贴板粘贴：把可打印字符插到光标处（地址里不允许空白）。
    pub fn insert_text(&mut self, text: &str) {
        let cleaned: String = text
            .chars()
            .filter(|c| c.is_ascii_graphic())
            .collect();
        if cleaned.is_empty() {
            return;
        }
        let mut chars: Vec<char> = self.address.chars().collect();
        let at = self.caret.min(chars.len());
        for (i, c) in cleaned.chars().enumerate() {
            chars.insert(at + i, c);
        }
        self.address = chars.into_iter().collect();
        self.caret = at + cleaned.chars().count();
        self.focus = true;
        self.caret_epoch = Instant::now();
    }

    /// 在状态区顶部显示一条提示（非阻塞，几秒后消失）。
    pub fn show_hint(&mut self, text: impl Into<String>) {
        self.hint = Some(text.into());
        self.hint_at = Some(Instant::now());
    }

    /// 状态是否显示为“服务运行中”。
    pub fn service_enabled(&self) -> bool {
        parse_bool(&self.status.raw, "service_enabled")
            .or_else(|| parse_bool(&self.status.raw, "accept_clients"))
            .unwrap_or(true)
    }

    /// 应用一次状态刷新。
    pub fn update_status(&mut self, status: PanelStatus) {
        self.status = status;
        // 不重置滚动位置：host.probe_ms 每两秒都会变，重置会把用户正在看的位置顶回去。
        // 越界在 draw 里统一 clamp。
    }

    /// 地址输入框是否聚焦（聚焦时光标要闪，App 据此持续重画）。
    pub fn is_editing(&self) -> bool {
        self.focus
    }

    /// 当前应该用的鼠标光标。
    pub fn cursor(&self) -> Cursor {
        match self.hover {
            Some(Widget::Addr) => Cursor::IBeam,
            Some(_) => Cursor::Hand,
            None => {
                if self.focus {
                    Cursor::IBeam
                } else {
                    Cursor::Arrow
                }
            }
        }
    }

    /// 处理一个窗口事件，返回需要执行的操作。
    pub fn on_event(&mut self, ev: &Event) -> Option<Action> {
        match *ev {
            Event::MouseMove { x, y } => {
                self.hover = hit(x, y);
                None
            }
            Event::MouseDown { x, y, button } => {
                if button != MouseButton::Left {
                    return None;
                }
                let w = hit(x, y);
                if let Some(Widget::Addr) = w {
                    self.focus = true;
                    self.caret = caret_for_click(&self.address, x - (ADDR_INPUT.x + 12.0));
                    self.caret_epoch = Instant::now();
                } else {
                    self.focus = false;
                }
                self.pressed = w;
                None
            }
            Event::MouseUp { x, y, button } => {
                if button != MouseButton::Left {
                    return None;
                }
                let released = self.pressed.take()?;
                if hit(x, y) != Some(released) {
                    return None;
                }
                self.activate(released)
            }
            Event::Wheel { x, y, dy } => {
                if CARD.contains(x, y) {
                    let max_scroll = (self.last_total_h - INNER_H).max(0.0);
                    self.scroll = (self.scroll - dy * CARD_LINE_H).clamp(0.0, max_scroll);
                }
                None
            }
            Event::KeyDown(k) => self.on_key(k),
            Event::Focus(false) => {
                self.focus = false;
                None
            }
            _ => None,
        }
    }

    fn on_key(&mut self, k: crate::window::KeyEvent) -> Option<Action> {
        if !self.focus {
            return None;
        }
        self.caret_epoch = Instant::now();
        let mut chars: Vec<char> = self.address.chars().collect();
        let at = self.caret.min(chars.len());
        match k.key {
            Key::Char(c) => {
                if k.ctrl {
                    match c.to_ascii_lowercase() {
                        'v' => return Some(Action::RequestPaste),
                        // Ctrl+A 先不做全选（地址输入框用不到）
                        _ => return None,
                    }
                }
                if !c.is_ascii_graphic() {
                    return None;
                }
                if chars.len() >= 64 {
                    return None;
                }
                chars.insert(at, c);
                self.address = chars.into_iter().collect();
                self.caret = at + 1;
                None
            }
            Key::Backspace => {
                if at > 0 {
                    chars.remove(at - 1);
                    self.address = chars.into_iter().collect();
                    self.caret = at - 1;
                }
                None
            }
            Key::Delete => {
                if at < chars.len() {
                    chars.remove(at);
                    self.address = chars.into_iter().collect();
                }
                None
            }
            Key::Left => {
                self.caret = at.saturating_sub(1);
                None
            }
            Key::Right => {
                self.caret = (at + 1).min(chars.len());
                None
            }
            Key::Home => {
                self.caret = 0;
                None
            }
            Key::End => {
                self.caret = chars.len();
                None
            }
            Key::Enter => self.try_open_viewer(),
            Key::Escape => {
                self.focus = false;
                None
            }
            Key::Tab => None,
        }
    }

    fn activate(&mut self, w: Widget) -> Option<Action> {
        Some(match w {
            Widget::Toggle => Action::SetServiceEnabled(!self.service_enabled()),
            Widget::Restart => Action::RestartHost,
            Widget::Tunnel => {
                let running = parse_bool(&self.status.raw, "tunnel.running") == Some(true);
                Action::SetTunnel(!running)
            }
            Widget::Settings => Action::OpenSettings,
            Widget::Viewer => return self.try_open_viewer(),
            Widget::Autostart => Action::SetAutostart(!self.status.autostart),
            Widget::Quit => Action::Quit,
            // 地址输入框在 MouseDown 时已经聚焦/定位光标，抬起不再产生动作
            Widget::Addr => return None,
        })
    }

    fn try_open_viewer(&mut self) -> Option<Action> {
        let addr = self.address.trim().to_string();
        if addr.is_empty() {
            self.show_hint("请先填写要连接的对方地址，例如 192.168.1.10:7805");
            return None;
        }
        if !addr.contains(':') {
            self.show_hint("地址格式应为 主机:端口，例如 192.168.1.10:7805");
            return None;
        }
        Some(Action::ToggleViewer { addr })
    }

    /// 画整块面板。
    pub fn draw(&mut self, canvas: &mut Canvas, text: &mut TextRenderer) {
        // 提示过期自动消失
        if let Some(at) = self.hint_at {
            if at.elapsed().as_secs() >= 6 {
                self.hint = None;
                self.hint_at = None;
            }
        }

        let w = canvas.width() as f32 / canvas.scale();
        let _ = w;
        canvas.clear(theme::BG);

        // 标题
        text.draw(canvas, MARGIN, TITLE_Y, "远程控制服务", &TITLE_STYLE);

        // 状态卡片
        canvas.fill_round_rect(CARD.x, CARD.y, CARD.w, CARD.h, 10.0, theme::CARD_BG);
        self.draw_status(canvas, text);
        canvas.stroke_round_rect(CARD.x, CARD.y, CARD.w, CARD.h, 10.0, 1.0, theme::CARD_BORDER);

        // 第一节：本机被控
        text.draw(canvas, MARGIN, SECTION1_Y, "本机允许被远程控制", &SECTION_STYLE);
        let enabled = self.service_enabled();
        let tunnel_running = parse_bool(&self.status.raw, "tunnel.running") == Some(true);
        self.draw_button(
            canvas,
            text,
            BTN_TOGGLE,
            if enabled { "暂停服务" } else { "启动服务" },
            BtnKind::Primary,
            Widget::Toggle,
            false,
        );
        self.draw_button(canvas, text, BTN_RESTART, "重启服务", BtnKind::Secondary, Widget::Restart, false);
        self.draw_button(
            canvas,
            text,
            BTN_TUNNEL,
            if tunnel_running { "停止远程接入" } else { "允许远程接入" },
            BtnKind::Secondary,
            Widget::Tunnel,
            false,
        );
        self.draw_button(canvas, text, BTN_SETTINGS, "设置", BtnKind::Secondary, Widget::Settings, false);

        // 第二节：远程视口
        text.draw(canvas, MARGIN, SECTION2_Y, "远程控制其他电脑", &SECTION_STYLE);
        self.draw_address_input(canvas, text);
        self.draw_button(
            canvas,
            text,
            BTN_VIEWER,
            if self.status.viewer_running { "关闭远程画面" } else { "打开远程画面" },
            BtnKind::Secondary,
            Widget::Viewer,
            false,
        );

        // 开机自启 + 退出
        self.draw_checkbox(canvas, text);
        self.draw_button(canvas, text, BTN_QUIT, "退出程序", BtnKind::DangerText, Widget::Quit, false);

        // 底部提示
        text.draw_wrapped(
            canvas,
            MARGIN,
            FOOTER_Y,
            WINDOW_W as f32 - MARGIN * 2.0,
            2,
            "关闭窗口后服务继续在后台运行；再次打开面板可回到这里。",
            &SMALL_STYLE,
        );
    }

    /// 状态卡片内部：滚动列表 + 滚动条 + 底部内边距清理。
    fn draw_status(&mut self, canvas: &mut Canvas, text: &mut TextRenderer) {
        let lines = build_visual_lines(render_status(&self.status, self.hint.as_deref()), text);
        let total_h: f32 = lines.iter().map(|l| l.height).sum();
        self.last_total_h = total_h;
        let max_scroll = (total_h - INNER_H).max(0.0);
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }

        let mut y = INNER_Y - self.scroll;
        for line in &lines {
            let visible = y + line.height > INNER_Y && y < INNER_Y + INNER_H;
            if visible {
                match line.kind {
                    LineKind::Headline(tone) => {
                        let mut style = CARD_HEAD_STYLE;
                        style.color = match tone {
                            Tone::Good => theme::GOOD,
                            Tone::Active => theme::ACTIVE,
                            Tone::Warn => theme::WARN,
                            Tone::Muted => theme::TEXT_MUTED,
                        };
                        text.draw(canvas, INNER_X, y + 2.0, &line.left, &style);
                    }
                    LineKind::Labeled => {
                        text.draw(canvas, INNER_X, y, &line.left, &CARD_MUTED_STYLE);
                        let value = ellipsize(text, &line.right, &CARD_TEXT_STYLE, INNER_W - VALUE_COL);
                        text.draw(canvas, INNER_X + VALUE_COL, y, &value, &CARD_TEXT_STYLE);
                    }
                    LineKind::Normal => {
                        text.draw(canvas, INNER_X, y, &line.left, &CARD_TEXT_STYLE);
                    }
                    LineKind::Detail => {
                        text.draw(canvas, INNER_X + 12.0, y, &line.left, &CARD_MUTED_STYLE);
                    }
                    LineKind::Hint => {
                        text.draw(canvas, INNER_X, y, &line.left, &CARD_HINT_STYLE);
                    }
                    LineKind::Blank => {}
                }
            }
            y += line.height;
        }

        // 滚出卡片底部的文字用卡片底色盖掉（不用裁剪也能保证不出界）
        canvas.fill_rect(
            CARD.x + 2.0,
            INNER_Y + INNER_H,
            CARD.w - 4.0,
            CARD_PAD - 1.0,
            theme::CARD_BG,
        );

        // 滚动条
        if total_h > INNER_H {
            let track_x = CARD.x + CARD.w - 9.0;
            let track_y = INNER_Y;
            let track_h = INNER_H;
            let thumb_h = (track_h * (INNER_H / total_h)).max(24.0);
            let t = if max_scroll <= 0.0 { 0.0 } else { self.scroll / max_scroll };
            let thumb_y = track_y + (track_h - thumb_h) * t;
            canvas.fill_round_rect(track_x, thumb_y, 4.0, thumb_h, 2.0, theme::SCROLLBAR);
        }
    }

    fn draw_button(
        &self,
        canvas: &mut Canvas,
        text: &mut TextRenderer,
        r: Rect,
        label: &str,
        kind: BtnKind,
        w: Widget,
        disabled: bool,
    ) {
        let hovered = self.hover == Some(w) && !disabled;
        let pressed = self.pressed == Some(w) && !disabled;
        let (bg, fg) = match kind {
            BtnKind::Primary => {
                let bg = if disabled {
                    theme::BTN_PRIMARY_DISABLED
                } else if pressed {
                    theme::BTN_PRIMARY_PRESSED
                } else if hovered {
                    theme::BTN_PRIMARY_HOVER
                } else {
                    theme::BTN_PRIMARY
                };
                (bg, Color::hex(0xFFFFFF))
            }
            BtnKind::Secondary => {
                let bg = if pressed {
                    theme::BTN_BG_PRESSED
                } else if hovered {
                    theme::BTN_BG_HOVER
                } else {
                    theme::BTN_BG
                };
                (bg, theme::BTN_TEXT)
            }
            BtnKind::DangerText => {
                let bg = if pressed {
                    theme::DANGER_BG
                } else if hovered {
                    Color::hex(0xFBEFED)
                } else {
                    theme::BG
                };
                (bg, theme::DANGER)
            }
        };

        match kind {
            BtnKind::DangerText => {
                if hovered || pressed {
                    canvas.fill_round_rect(r.x, r.y, r.w, r.h, 8.0, bg);
                }
                canvas.stroke_round_rect(r.x, r.y, r.w, r.h, 8.0, 1.0, if pressed { theme::DANGER } else { theme::BTN_BORDER });
            }
            _ => {
                canvas.fill_round_rect(r.x, r.y, r.w, r.h, 8.0, bg);
                if matches!(kind, BtnKind::Secondary) {
                    canvas.stroke_round_rect(r.x, r.y, r.w, r.h, 8.0, 1.0, theme::BTN_BORDER);
                }
            }
        }

        let style = if matches!(kind, BtnKind::Primary) {
            TextStyle {
                color: fg,
                ..BTN_PRIMARY_STYLE
            }
        } else {
            TextStyle {
                color: fg,
                ..BTN_STYLE
            }
        };
        let tw = text.measure(label, &style);
        let lh = text.line_height(style.size);
        text.draw(
            canvas,
            r.x + (r.w - tw) / 2.0,
            r.y + (r.h - lh) / 2.0,
            label,
            &style,
        );
    }

    fn draw_address_input(&self, canvas: &mut Canvas, text: &mut TextRenderer) {
        let r = ADDR_INPUT;
        canvas.fill_round_rect(r.x, r.y, r.w, r.h, 8.0, theme::INPUT_BG);
        let border = if self.focus {
            theme::INPUT_FOCUS
        } else if self.hover == Some(Widget::Addr) {
            theme::TEXT_MUTED
        } else {
            theme::INPUT_BORDER
        };
        canvas.stroke_round_rect(r.x, r.y, r.w, r.h, 8.0, if self.focus { 2.0 } else { 1.0 }, border);

        let inner_x = r.x + 12.0;
        let max_w = r.w - 24.0;
        let line_h = text.line_height(CARD_TEXT_STYLE.size);
        let ty = r.y + (r.h - line_h) / 2.0;

        if self.address.is_empty() && !self.focus {
            text.draw(canvas, inner_x, ty, "要连接的对方地址，例如 192.168.1.10:7805", &PLACEHOLDER_STYLE);
            return;
        }

        // 太长时横向滚动：保证光标可见
        let chars: Vec<char> = self.address.chars().collect();
        let mut start = 0usize;
        let caret = self.caret.min(chars.len());
        loop {
            let shown: String = chars[start..].iter().collect();
            if text.measure(&shown, &CARD_TEXT_STYLE) <= max_w || start >= caret {
                break;
            }
            start += 1;
        }
        let shown: String = chars[start..].iter().collect();
        let shown = ellipsize(text, &shown, &CARD_TEXT_STYLE, max_w);
        text.draw(canvas, inner_x, ty, &shown, &CARD_TEXT_STYLE);

        // 光标（聚焦时闪烁）
        if self.focus {
            let elapsed = self.caret_epoch.elapsed().as_millis();
            if elapsed % 1100 < 550 {
                let prefix: String = chars[start..caret].iter().collect();
                let cx = inner_x + text.measure(&prefix, &CARD_TEXT_STYLE);
                canvas.fill_rect(cx, r.y + 10.0, 1.5, r.h - 20.0, theme::CARET);
            }
        }
    }

    fn draw_checkbox(&self, canvas: &mut Canvas, text: &mut TextRenderer) {
        let r = CHK_AUTOSTART;
        let checked = self.status.autostart;
        let hovered = self.hover == Some(Widget::Autostart);
        let bx = r.x;
        let by = r.y + (r.h - 18.0) / 2.0;
        let border = if checked {
            theme::CHECK_ON
        } else if hovered {
            theme::TEXT_MUTED
        } else {
            theme::CHECK_BORDER
        };
        if checked {
            canvas.fill_round_rect(bx, by, 18.0, 18.0, 4.0, theme::CHECK_ON);
            // 对勾用字体里的 ✓（扫描文案时会一起进子集）
            text.draw(canvas, bx + 2.0, by - 1.0, "✓", &TextStyle::new(14.0, Color::hex(0xFFFFFF)).bold());
        } else {
            canvas.stroke_round_rect(bx, by, 18.0, 18.0, 4.0, 1.0, border);
        }
        let lh = text.line_height(BTN_STYLE.size);
        let ty = r.y + (r.h - lh) / 2.0;
        text.draw(canvas, bx + 26.0, ty, "开机自动启动", &TextStyle::new(13.0, theme::TEXT));
    }
}

/// 按钮视觉种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BtnKind {
    Primary,
    Secondary,
    DangerText,
}
/// 一行“已经折好行”的展示行（在 draw 时由逻辑行展开，滚动按视觉行算）。
struct VLine {
    kind: LineKind,
    left: String,
    right: String,
    height: f32,
}

/// 把逻辑状态行展开成视觉行：提示/普通行按卡片宽度折行，标题/两列行保持单行。
fn build_visual_lines(lines: Vec<StatusLine>, text: &mut TextRenderer) -> Vec<VLine> {
    let mut out = Vec::new();
    for l in lines {
        match l.kind {
            LineKind::Headline(_) => out.push(VLine {
                kind: l.kind,
                left: l.left,
                right: String::new(),
                height: CARD_HEAD_H,
            }),
            LineKind::Blank => out.push(VLine {
                kind: LineKind::Blank,
                left: String::new(),
                right: String::new(),
                height: 10.0,
            }),
            LineKind::Labeled => out.push(VLine {
                kind: LineKind::Labeled,
                left: l.left,
                right: l.right,
                height: CARD_LINE_H,
            }),
            LineKind::Hint => {
                for wrapped in text.wrap(&l.left, &CARD_HINT_STYLE, INNER_W) {
                    out.push(VLine {
                        kind: LineKind::Hint,
                        left: wrapped,
                        right: String::new(),
                        height: CARD_LINE_H,
                    });
                }
            }
            LineKind::Normal | LineKind::Detail => {
                let detail = matches!(l.kind, LineKind::Detail);
                let (indent, style) = if detail {
                    (12.0, CARD_MUTED_STYLE)
                } else {
                    (0.0, CARD_TEXT_STYLE)
                };
                for wrapped in text.wrap(&l.left, &style, INNER_W - indent) {
                    out.push(VLine {
                        kind: l.kind.clone(),
                        left: wrapped,
                        right: String::new(),
                        height: CARD_LINE_H,
                    });
                }
            }
        }
    }
    out
}

fn hit(x: f32, y: f32) -> Option<Widget> {
    widgets()
        .into_iter()
        .find_map(|(w, r)| r.contains(x, y).then_some(w))
}

/// 点击地址输入框后，算光标该落在第几个字符上。
fn caret_for_click(address: &str, click_x: f32) -> usize {
    let mut acc = 0.0f32;
    for (i, c) in address.chars().enumerate() {
        let adv = char_advance_hint(c);
        if click_x < acc + adv / 2.0 {
            return i;
        }
        acc += adv;
    }
    address.chars().count()
}

/// 没有 TextRenderer 时的近似字宽（只用来算点击落点，13px 下够用）。
fn char_advance_hint(c: char) -> f32 {
    if c.is_ascii() {
        7.2
    } else {
        13.0
    }
}

/// 单行过长时截断并加省略号。
fn ellipsize(text: &mut TextRenderer, s: &str, style: &TextStyle, max_w: f32) -> String {
    if text.measure(s, style) <= max_w {
        return s.to_string();
    }
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    for c in chars {
        let mut probe = out.clone();
        probe.push(c);
        probe.push('…');
        if text.measure(&probe, style) > max_w {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{Key, KeyEvent};

    fn raw(extra: &str) -> String {
        let base = "service_enabled=true
accept_clients=true
host.healthy=true
host.busy=false
host.running=true
host.probe_ms=12
host.restarts=0
supervisor.pid=42
supervisor.uptime_s=200
tunnel.enabled=true
tunnel.running=true
tunnel.healthy=true
tunnel.remote=yanfa2:17800
tunnel.reconnects=0
host.exe_freshness=match
host.last_error=-
tunnel.last_error=-
host.exe=/x
host.exe_built=2026-01-01T00:00
";
        format!("{base}{extra}")
    }

    fn status(raw: &str) -> PanelStatus {
        PanelStatus {
            raw: raw.to_string(),
            viewer_running: false,
            viewer: None,
            autostart: false,
        }
    }

    fn text_of(lines: &[StatusLine]) -> String {
        lines.iter().map(|l| format!("{}|{}", l.left, l.right)).collect::<Vec<_>>().join("
")
    }

    #[test]
    fn render_running_uses_plain_words() {
        let lines = render_status(&status(&raw("")), None);
        let s = text_of(&lines);
        assert!(s.contains("服务运行中"), "{s}");
        assert!(s.contains("已连接（yanfa2:17800）"), "{s}");
        assert!(s.contains("3 分 20 秒"), "{s}");
        assert!(!s.contains("PID"), "{s}");
    }

    #[test]
    fn render_paused_is_clear() {
        let r = raw("").replace("service_enabled=true", "service_enabled=false");
        let lines = render_status(&status(&r), None);
        let s = text_of(&lines);
        assert!(s.contains("服务已暂停"), "{s}");
        assert!(s.contains("已暂停"), "{s}");
    }

    #[test]
    fn render_stale_hints_restart() {
        let r = raw("").replace("host.exe_freshness=match", "host.exe_freshness=stale");
        let s = text_of(&render_status(&status(&r), None));
        assert!(s.contains("重启服务"), "{s}");
    }

    #[test]
    fn render_busy_is_not_treated_as_failure() {
        let r = raw("").replace("host.busy=false", "host.busy=true");
        let s = text_of(&render_status(&status(&r), None));
        assert!(s.contains("正在被远程控制"), "{s}");
        assert!(!s.contains("正在恢复"), "{s}");
    }

    #[test]
    fn render_hides_expected_errors_while_paused() {
        let r = raw("")
            .replace("service_enabled=true", "service_enabled=false")
            .replace("tunnel.last_error=-", "tunnel.last_error=连接失败: connection timed out");
        let s = text_of(&render_status(&status(&r), None));
        assert!(!s.contains("详细信息"), "暂停时不该显示错误详情: {s}");
        assert!(!s.contains("connection timed out"), "{s}");
    }

    #[test]
    fn render_shows_tunnel_error_while_running() {
        let r = raw("").replace("tunnel.last_error=-", "tunnel.last_error=远端未监听");
        let s = text_of(&render_status(&status(&r), None));
        assert!(s.contains("远端未监听"), "{s}");
    }

    #[test]
    fn render_without_daemon_is_actionable() {
        let s = text_of(&render_status(&status(""), None));
        assert!(s.contains("无法连接后台服务"), "{s}");
    }

    #[test]
    fn render_hint_is_shown() {
        let lines = render_status(&status(&raw("")), Some("请先填写地址"));
        let s = text_of(&lines);
        assert!(s.contains("请先填写地址"), "{s}");
    }

    #[test]
    fn uptime_formats() {
        assert_eq!(format_uptime(0), "0 秒");
        assert_eq!(format_uptime(59), "59 秒");
        assert_eq!(format_uptime(60), "1 分 0 秒");
        assert_eq!(format_uptime(3661), "1 小时 1 分");
    }

    #[test]
    fn layout_is_inside_window_and_does_not_overlap() {
        let regions = layout_regions();
        for (name, r) in &regions {
            assert!(r.x >= 0.0 && r.y >= 0.0, "{name} 越界: {r:?}");
            assert!(r.x + r.w <= WINDOW_W as f32, "{name} 右边越界: {r:?}");
            assert!(r.y + r.h <= WINDOW_H as f32, "{name} 下边越界: {r:?}");
        }
        for (i, (an, a)) in regions.iter().enumerate() {
            for (bn, b) in regions.iter().skip(i + 1) {
                if a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h {
                    panic!("控件 {an} 与 {bn} 重叠: {a:?} / {b:?}");
                }
            }
        }
    }

    #[test]
    fn hit_test_covers_each_control_center() {
        for (name, r) in layout_regions() {
            if name == "status" {
                continue;
            }
            let (cx, cy) = r.center();
            assert!(hit(cx, cy).is_some(), "{name} 中心点没命中: {r:?}");
        }
        assert_eq!(hit(-5.0, -5.0), None);
    }

    #[test]
    fn viewer_row_shows_p2p_path_and_fps() {
        let mut st = status(&raw(""));
        st.viewer_running = true;
        st.viewer = Some(ViewerInfo {
            path: String::from("relay_udp"),
            fps: 27.4,
            udp_rtt_ms: 74.0,
            mode: String::from("blocks"),
        });
        let s = text_of(&render_status(&st, None));
        assert!(s.contains("远程画面"), "{s}");
        assert!(s.contains("P2P 中继"), "要明确告诉用户是 P2P: {s}");
        assert!(s.contains("27 fps"), "{s}");
        assert!(s.contains("74 ms"), "{s}");
    }

    #[test]
    fn viewer_row_warns_when_tcp_fallback() {
        let mut st = status(&raw(""));
        st.viewer_running = true;
        st.viewer = Some(ViewerInfo {
            path: String::from("tcp"),
            fps: 24.0,
            ..ViewerInfo::default()
        });
        let s = text_of(&render_status(&st, None));
        assert!(s.contains("TCP（未走 P2P）"), "{s}");
    }

    #[test]
    fn viewer_row_hidden_when_viewer_closed() {
        let st = status(&raw(""));
        assert!(!text_of(&render_status(&st, None)).contains("远程画面"));
    }

    #[test]
    fn address_editing_works() {
        let mut p = Panel::new();
        // 点输入框再输入
        let (ax, ay) = ADDR_INPUT.center();
        p.on_event(&Event::MouseDown { x: ax, y: ay, button: MouseButton::Left });
        p.on_event(&Event::MouseUp { x: ax, y: ay, button: MouseButton::Left });
        for c in "127.0.0.1:7805".chars() {
            p.on_event(&Event::KeyDown(KeyEvent {
                key: Key::Char(c),
                shift: false,
                ctrl: false,
                alt: false,
            }));
        }
        assert_eq!(p.address(), "127.0.0.1:7805");
        // 退格
        p.on_event(&Event::KeyDown(KeyEvent { key: Key::Backspace, shift: false, ctrl: false, alt: false }));
        assert_eq!(p.address(), "127.0.0.1:780");
        // Ctrl+V 交给 App 读剪贴板
        let act = p.on_event(&Event::KeyDown(KeyEvent {
            key: Key::Char('v'),
            shift: false,
            ctrl: true,
            alt: false,
        }));
        assert_eq!(act, Some(Action::RequestPaste));
        p.insert_text("0.5 ");
        assert_eq!(p.address(), "127.0.0.1:7800.5");
    }

    #[test]
    fn viewer_requires_address() {
        let mut p = Panel::new();
        let (vx, vy) = BTN_VIEWER.center();
        p.on_event(&Event::MouseDown { x: vx, y: vy, button: MouseButton::Left });
        let act = p.on_event(&Event::MouseUp { x: vx, y: vy, button: MouseButton::Left });
        assert_eq!(act, None, "空地址不应拉起视口");
        assert!(p.hint.is_some());
        p.set_address("192.168.1.10:7805");
        let act = p.on_event(&Event::MouseDown { x: vx, y: vy, button: MouseButton::Left });
        assert_eq!(act, None);
        let act = p.on_event(&Event::MouseUp { x: vx, y: vy, button: MouseButton::Left });
        assert_eq!(act, Some(Action::ToggleViewer { addr: "192.168.1.10:7805".into() }));
    }

    #[test]
    fn toggle_action_matches_current_service_state() {
        let mut p = Panel::new();
        p.update_status(status(&raw("")));
        let (x, y) = BTN_TOGGLE.center();
        p.on_event(&Event::MouseDown { x, y, button: MouseButton::Left });
        assert_eq!(
            p.on_event(&Event::MouseUp { x, y, button: MouseButton::Left }),
            Some(Action::SetServiceEnabled(false))
        );
        p.update_status(status(&raw("").replace("service_enabled=true", "service_enabled=false")));
        p.on_event(&Event::MouseDown { x, y, button: MouseButton::Left });
        assert_eq!(
            p.on_event(&Event::MouseUp { x, y, button: MouseButton::Left }),
            Some(Action::SetServiceEnabled(true))
        );
    }

    #[test]
    fn escape_blurs_input() {
        let mut p = Panel::new();
        let (ax, ay) = ADDR_INPUT.center();
        p.on_event(&Event::MouseDown { x: ax, y: ay, button: MouseButton::Left });
        assert!(p.focus);
        p.on_event(&Event::KeyDown(KeyEvent { key: Key::Escape, shift: false, ctrl: false, alt: false }));
        assert!(!p.focus);
    }
}
