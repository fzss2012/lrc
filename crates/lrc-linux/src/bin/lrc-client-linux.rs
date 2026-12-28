//! Linux 控制端：X11 窗口 + 收流解码 + 呈现 + 输入转发。
//!
//! 用法：
//!   lrc-client-linux --password 1234 --connect 127.0.0.1:7800
//!                    [--signal <vps>:7801 --room 1 --p2p auto]
//!                    [--title "lrc viewer"] [--stats] [--snapshot out.ppm]
//!
//! 结构：
//! - 网络线程：建连（TCP / P2P）+ 握手 + 收消息，块/视频帧解到共享画布；
//! - 主线程：X11 事件循环（输入转发）+ 脏帧缩放后 put_image 到窗口。
//!
//! 协议/编码/解码与 Windows 版一致（复用 lrc-proto / lrc-codec / lrc-video）。

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use lrc_codec as codec;
use lrc_proto::{
    auth_reason, codec_bits, codec_tag, feature_bits, legacy_peer_caps, Caps, ClientHello,
    DisplayInfo, FrameAck, FrameRate, Grid, InputEvent, Message, NegotiatedCaps, Pong,
    SelectDisplay, SelectWindow, SessionRoute, VideoAu, VideoFrame, WindowInfo, MSG_INPUT_EVENT,
    PROTO_VERSION, PROTO_VERSION_V1, PROTO_VERSION_V2, WINDOW_DESKTOP, WINDOW_REFRESH,
};
use lrc_transport::link::{self, LinkReader, LinkWriter};
use lrc_transport::account::{self, Role, ViewerGrant};
use lrc_transport::Conn;
use lrc_udp::UdpStats;
use lrc_video::{DecoderConfig, FfmpegDecoder, VideoDecoder};
use sha2::Sha256;
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask,
    ImageFormat, PropMode, WindowClass,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

#[path = "lrc_client/display.rs"]
mod display_geometry;
#[path = "lrc_client/v2.rs"]
mod v2;

type HmacSha256 = Hmac<Sha256>;

// ---------------------------------------------------------------- 参数

/// P2P 模式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum P2pMode {
    Auto,
    Off,
    Direct,
    Relay,
}

impl P2pMode {
    fn enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

#[derive(Clone)]
struct Config {
    session_id: Option<[u8; 16]>,
    tunnel: Option<String>,
    password: String,
    connect: Option<String>,
    signal: Option<String>,
    room: u32,
    p2p: P2pMode,
    title: String,
    stats: bool,
    /// 渲染出一帧后把窗口内容写成 PPM（验收/排障用）
    snapshot: Option<String>,
    width: u32,
    height: u32,
}

const USAGE: &str = "\
用法: lrc-client-linux --password <密码> [--connect <host:port> | --signal <IP:PORT>]
                       [--room N] [--p2p auto|off|direct|relay] [--title <text>]
                       [--stats] [--snapshot <out.ppm>] [--width N] [--height N]
";

/// 解析 P2P 策略字符串（CLI 与账号视口环境变量共用）。
fn parse_p2p_mode(raw: &str) -> Option<P2pMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(P2pMode::Auto),
        "off" => Some(P2pMode::Off),
        "direct" => Some(P2pMode::Direct),
        "relay" => Some(P2pMode::Relay),
        _ => None,
    }
}

/// 账号视口的 P2P 策略：由面板通过 `LRC_VIEWER_P2P` 下发（缺省 auto）。
///
/// `direct` = 只允许 P2P 直连：打洞失败直接报错重试，绝不回退 UDP 中继/TCP。
fn managed_p2p_mode() -> P2pMode {
    std::env::var("LRC_VIEWER_P2P")
        .ok()
        .as_deref()
        .and_then(parse_p2p_mode)
        .unwrap_or(P2pMode::Auto)
}

fn parse_args() -> Result<Config, String> {
    // 密码也可以走环境变量：面板拉起视口时用，避免密码出现在命令行里
    // （命令行对同机其它用户可见）。
    let mut password: Option<String> = std::env::var("LRC_PASSWORD").ok().filter(|p| !p.is_empty());
    let mut connect: Option<String> = None;
    let mut signal: Option<String> = None;
    let mut room: u32 = 1;
    let mut p2p = P2pMode::Auto;
    let mut title = String::from("lrc viewer");
    let mut stats = false;
    let mut snapshot: Option<String> = None;
    let mut width: u32 = 1280;
    let mut height: u32 = 720;

    let mut it = std::env::args()
        .skip(1)
        .collect::<Vec<String>>()
        .into_iter()
        .peekable();
    if it.peek().is_some_and(|a| a == "--managed") {
        let args: Vec<_> = it.collect();
        let [_, flag, title] = args.as_slice() else {
            return Err("账号视口参数无效".into());
        };
        if flag != "--title" {
            return Err("账号视口参数无效".into());
        }
        let mut line = String::new();
        std::io::stdin()
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        let g = ViewerGrant::parse(&line)?;
        let p2p = managed_p2p_mode();
        // direct = 只允许 P2P 直连：丢掉 grant 里的 TCP/SSH 隧道兜底，
        // 打洞失败就报错重试，不会悄悄回退到中继或 TCP。
        let (connect, tunnel) = if matches!(p2p, P2pMode::Direct) {
            (None, None)
        } else {
            (g.tcp, g.tunnel)
        };
        return Ok(Config {
            session_id: Some(g.id),
            tunnel,
            password: g.secret,
            connect,
            signal: g.signal,
            room: g.room,
            p2p,
            title: title.clone(),
            stats: true,
            snapshot,
            width,
            height,
        });
    }
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) => (f.to_string(), Some(v.to_string())),
            None => (arg, None),
        };
        let value = |it: &mut std::iter::Peekable<std::vec::IntoIter<String>>,
                     inline: &Option<String>,
                     flag: &str|
         -> Result<String, String> {
            match inline {
                Some(v) => Ok(v.clone()),
                None => it.next().ok_or_else(|| format!("{flag} 缺少取值")),
            }
        };
        match flag.as_str() {
            "--password" => password = Some(value(&mut it, &inline, "--password")?),
            "--connect" => connect = Some(value(&mut it, &inline, "--connect")?),
            "--signal" => signal = Some(value(&mut it, &inline, "--signal")?),
            "--room" => {
                room = value(&mut it, &inline, "--room")?
                    .parse()
                    .map_err(|e| format!("--room: {e}"))?
            }
            "--p2p" => {
                let raw = value(&mut it, &inline, "--p2p")?;
                p2p = parse_p2p_mode(&raw).ok_or_else(|| {
                    format!("--p2p 只接受 auto|off|direct|relay（收到 {raw}）")
                })?;
            }
            "--title" => title = value(&mut it, &inline, "--title")?,
            "--stats" => stats = true,
            "--snapshot" => snapshot = Some(value(&mut it, &inline, "--snapshot")?),
            "--width" => {
                width = value(&mut it, &inline, "--width")?
                    .parse()
                    .map_err(|e| format!("--width: {e}"))?
            }
            "--height" => {
                height = value(&mut it, &inline, "--height")?
                    .parse()
                    .map_err(|e| format!("--height: {e}"))?
            }
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            other => return Err(format!("未知参数 {other}")),
        }
    }

    let password = password
        .ok_or_else(|| String::from("缺少 --password <密码>（或环境变量 LRC_PASSWORD）"))?;
    let p2p_available = signal.is_some() && p2p.enabled();
    if connect.is_none() && !p2p_available {
        return Err(String::from(
            "缺少 --connect <host:port>（没给 --signal 时必须提供 TCP 直连地址）",
        ));
    }
    if width == 0 || height == 0 {
        return Err(String::from("--width/--height 必须大于 0"));
    }
    Ok(Config {
        session_id: None,
        tunnel: None,
        password,
        connect,
        signal,
        room,
        p2p,
        title,
        stats,
        snapshot,
        width,
        height,
    })
}

// ---------------------------------------------------------------- 共享状态

/// 远端画布（被控端像素坐标系 BGRA，紧凑行）。
/// 远端脏区（右/下为开区间，便于求并）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirtyRect {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl DirtyRect {
    fn full(w: u32, h: u32) -> Self {
        Self {
            x0: 0,
            y0: 0,
            x1: w,
            y1: h,
        }
    }

    fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    fn is_empty(&self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
}

struct Canvas {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    /// 自上次渲染后有没有新数据
    dirty: bool,
    /// 上次渲染后更新过的远端区域；`dirty_full` 为真时忽略它
    dirty_rect: Option<DirtyRect>,
    /// 整屏脏（尺寸变了/视频整帧/光标之外画面不可局部推断时）
    dirty_full: bool,
}

impl Canvas {
    /// 标记一块远端区域脏了（块帧走这条）。
    fn mark(&mut self, r: DirtyRect) {
        if r.is_empty() {
            return;
        }
        self.dirty = true;
        if self.dirty_full {
            return;
        }
        self.dirty_rect = Some(match self.dirty_rect {
            Some(prev) => prev.union(r),
            None => r,
        });
    }

    /// 整屏脏（视频 AU / 尺寸变化）。
    fn mark_full(&mut self) {
        self.dirty = true;
        self.dirty_full = true;
        self.dirty_rect = None;
    }

    /// 取走脏区并清标志：`None` 表示要重画整屏。
    fn take_dirty(&mut self) -> Option<DirtyRect> {
        let full = self.dirty_full;
        let rect = if full { None } else { self.dirty_rect.take() };
        self.dirty = false;
        self.dirty_full = false;
        self.dirty_rect = None;
        rect
    }
}

/// 写线程的出站单元：控制消息走可靠流，媒体数据报走不可靠路径（spec §5.3）。
#[derive(Debug)]
enum Outbound {
    Control(Vec<u8>),
    Media(Vec<u8>),
}

impl Outbound {
    /// 取出字节（单测里校验发出去的线上字节）。
    #[allow(dead_code)]
    fn into_bytes(self) -> Vec<u8> {
        match self {
            Outbound::Control(bytes) | Outbound::Media(bytes) => bytes,
        }
    }
}

struct SessionOutput {
    tx: Sender<Outbound>,
    generation: u64,
    displays: Vec<u8>,
    windows: Vec<u32>,
}

struct Shared {
    canvas: Mutex<Canvas>,
    /// 发送通道与本会话的显示列表；断线时一同清除。
    out: Mutex<Option<SessionOutput>>,
    /// 被控端画面尺寸（ServerHello / FULL 帧校正）
    remote: Mutex<Option<(u32, u32)>>,
    /// 标题（主线程负责写 WM_NAME）
    title: Mutex<String>,
    quit: AtomicBool,
    ended: AtomicBool,
    frames: AtomicU64,
    decoded_blocks: AtomicU64,
    recv_bytes: AtomicU64,
    video_frames: AtomicU64,
    video_mode: AtomicBool,
    reconnect_count: AtomicU64,
    decode_us: AtomicU64,
    decode_n: AtomicU64,
    render_us: AtomicU64,
    render_n: AtomicU64,
    rtt_micros: AtomicU64,
    udp_rtt_x10: AtomicU64,
    udp_loss: AtomicU64,
    /// 视频模式开启“卡住即丢”后被跳过的消息数（观测用，块模式恒为 0）
    udp_drop: AtomicU64,
    /// 被 UDP 层“卡住即丢”跳过的消息的估算字节数（补进 ack 基准，
    /// 否则 host 的“已发送-已确认”会越漂越大，最终触发在途流控丢帧）。
    udp_drop_bytes: AtomicU64,
    path: Mutex<&'static str>,
    /// 最近收到的帧序号（VideoFrame / VideoAu），ack 用
    last_seq: AtomicU32,
    /// 本会话已收的 payload 字节数。**必须每会话清零**：被控端每个会话都从 0 开始
    /// 记 sent_bytes，如果客户端接着上一次的累计值上报，ack > sent 会让 host 的
    /// inflight 恒为 0，流控从此永久失效。
    ack_bytes: AtomicU64,
    /// 已发出的 ack 条数（只做观测）
    acks_sent: AtomicU64,
    /// 看门狗判定对端失联（半开连接 / 对端被挂起）
    stalled: AtomicBool,
    /// 被控端声明 VIEW_ONLY：本端丢弃键鼠事件（只观看/协助）。
    view_only: AtomicBool,
    /// 单调时钟起点（Ping 用）
    clock: Instant,
    /// 协议版本（1=v1 块/视频，2=v2 媒体管线）与 v2 会话信息，进 --stats。
    proto: AtomicU64,
    media_id: AtomicU32,
    v2_patch_frames: AtomicU64,
    v2_late_drop: AtomicU64,
    v2_fec_recovered: AtomicU64,
    v2_feedback_sent: AtomicU64,
    v2_keyframe_requests: AtomicU64,
}

impl Shared {
    fn new(title: String) -> Self {
        Self {
            canvas: Mutex::new(Canvas {
                width: 0,
                height: 0,
                bgra: Vec::new(),
                dirty: false,
                dirty_rect: None,
                dirty_full: true,
            }),
            out: Mutex::new(None),
            remote: Mutex::new(None),
            title: Mutex::new(title),
            quit: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            decoded_blocks: AtomicU64::new(0),
            recv_bytes: AtomicU64::new(0),
            video_frames: AtomicU64::new(0),
            video_mode: AtomicBool::new(false),
            reconnect_count: AtomicU64::new(0),
            decode_us: AtomicU64::new(0),
            decode_n: AtomicU64::new(0),
            render_us: AtomicU64::new(0),
            render_n: AtomicU64::new(0),
            rtt_micros: AtomicU64::new(0),
            udp_rtt_x10: AtomicU64::new(0),
            udp_loss: AtomicU64::new(0),
            udp_drop: AtomicU64::new(0),
            udp_drop_bytes: AtomicU64::new(0),
            path: Mutex::new("tcp"),
            last_seq: AtomicU32::new(0),
            ack_bytes: AtomicU64::new(0),
            acks_sent: AtomicU64::new(0),
            stalled: AtomicBool::new(false),
            view_only: AtomicBool::new(false),
            clock: Instant::now(),
            proto: AtomicU64::new(1),
            media_id: AtomicU32::new(0),
            v2_patch_frames: AtomicU64::new(0),
            v2_late_drop: AtomicU64::new(0),
            v2_fec_recovered: AtomicU64::new(0),
            v2_feedback_sent: AtomicU64::new(0),
            v2_keyframe_requests: AtomicU64::new(0),
        }
    }

    /// 新会话开始：清掉只属于"这条连接"的计数与看门狗状态。
    fn reset_session(&self) {
        self.last_seq.store(0, Ordering::Relaxed);
        self.ack_bytes.store(0, Ordering::Relaxed);
        self.rtt_micros.store(0, Ordering::Relaxed);
        self.udp_rtt_x10.store(0, Ordering::Relaxed);
        self.udp_loss.store(0, Ordering::Relaxed);
        self.udp_drop.store(0, Ordering::Relaxed);
        self.udp_drop_bytes.store(0, Ordering::Relaxed);
        self.stalled.store(false, Ordering::Relaxed);
        self.view_only.store(false, Ordering::Relaxed);
    }

    /// 记录能力协商结果（CAPABILITIES.md §3），每次新会话覆盖。
    fn set_caps(&self, negotiated: NegotiatedCaps) {
        self.view_only
            .store(negotiated.view_only(), Ordering::Relaxed);
        if negotiated.view_only() {
            log::warn!("被控端声明 VIEW_ONLY：只观看/协助，本端不发键鼠事件");
        }
    }

    /// 记录一条收到的消息：payload 字节计入 ack 统计，帧类消息更新 seq。
    fn note_recv(&self, payload_bytes: usize, seq: Option<u32>) {
        self.ack_bytes
            .fetch_add(payload_bytes as u64, Ordering::Relaxed);
        if let Some(seq) = seq {
            self.last_seq.store(seq, Ordering::Relaxed);
        }
    }

    fn ack_snapshot(&self) -> (u32, u64) {
        (
            self.last_seq.load(Ordering::Relaxed),
            // 被 UDP 层整条跳过的消息不经过 note_recv；把 UDP 侧估算的字节补进来，
            // 否则 host 的“在途字节 = 已发送 - 已确认”会单调虚高（4Mbps 下约
            // 十几秒~1 分钟量级可到 8MB），最终触发 host 在途流控永久丢帧。
            self.ack_bytes.load(Ordering::Relaxed).saturating_add(
                self.udp_drop_bytes.load(Ordering::Relaxed),
            ),
        )
    }

    fn now_ms(&self) -> u64 {
        self.clock.elapsed().as_millis() as u64
    }

    fn set_proto(&self, version: u64) {
        self.proto.store(version, Ordering::Relaxed);
    }

    fn set_media_id(&self, id: u32) {
        self.media_id.store(id, Ordering::Relaxed);
    }

    /// 发一条媒体数据报（不可靠路径，v2 的 feedback 走这里）。
    fn send_media(&self, datagram: Vec<u8>) -> bool {
        if self.ended.load(Ordering::Acquire) {
            return false;
        }
        let guard = lock(&self.out);
        guard
            .as_ref()
            .is_some_and(|out| out.tx.send(Outbound::Media(datagram)).is_ok())
    }

    fn open_session(&self, tx: Sender<Outbound>, generation: u64) -> bool {
        let mut out = lock(&self.out);
        if self.ended.load(Ordering::Acquire) || self.quit.load(Ordering::Acquire) {
            return false;
        }
        *out = Some(SessionOutput {
            tx,
            generation,
            displays: Vec::new(),
            windows: Vec::new(),
        });
        true
    }

    fn send(&self, payload: Vec<u8>) -> bool {
        if self.ended.load(Ordering::Acquire) {
            return false;
        }
        // VIEW_ONLY：被控端只投屏/协助，本端在唯一的发送隘口丢弃键鼠事件。
        if self.view_only.load(Ordering::Relaxed) && payload.first() == Some(&MSG_INPUT_EVENT) {
            return false;
        }
        let guard = lock(&self.out);
        guard.as_ref().is_some_and(|out| out.tx.send(Outbound::Control(payload)).is_ok())
    }

    fn set_display_list(&self, list: &[DisplayInfo]) -> Option<u64> {
        let mut guard = lock(&self.out);
        if self.ended.load(Ordering::Acquire) || self.quit.load(Ordering::Acquire) {
            return None;
        }
        let out = guard.as_mut()?;
        out.displays = list.iter().map(|display| display.index).collect();
        Some(out.generation)
    }

    fn set_window_list(&self, list: &[WindowInfo]) -> Option<u64> {
        let mut guard = lock(&self.out);
        if self.ended.load(Ordering::Acquire) || self.quit.load(Ordering::Acquire) {
            return None;
        }
        let out = guard.as_mut()?;
        out.windows = list.iter().map(|window| window.id).collect();
        Some(out.generation)
    }

    fn select_window(&self, generation: u64, id: u32) -> bool {
        let guard = lock(&self.out);
        if self.ended.load(Ordering::Acquire) || self.quit.load(Ordering::Acquire) {
            return false;
        }
        guard.as_ref().is_some_and(|out| {
            out.generation == generation
                && (id == WINDOW_DESKTOP || id == WINDOW_REFRESH || out.windows.contains(&id))
                && out
                    .tx
                    .send(Outbound::Control(
                        Message::SelectWindow(SelectWindow { id }).encode(),
                    ))
                    .is_ok()
        })
    }

    fn select_display(&self, generation: u64, index: u8) -> bool {
        let guard = lock(&self.out);
        if self.ended.load(Ordering::Acquire) || self.quit.load(Ordering::Acquire) {
            return false;
        }
        guard.as_ref().is_some_and(|out| {
            out.generation == generation
                && out.displays.contains(&index)
                && out
                    .tx
                    .send(Outbound::Control(
                        Message::SelectDisplay(SelectDisplay { index }).encode(),
                    ))
                    .is_ok()
        })
    }

    /// 当前是否有会话（发送通道是否挂着）。
    fn is_connected(&self) -> bool {
        lock(&self.out).is_some()
    }

    /// 画布上还有没渲染的内容（UI 循环用它决定要不要空转）。
    fn canvas_dirty(&self) -> bool {
        lock(&self.canvas).dirty
    }

    /// 让下一帧重画整个窗口（尺寸变化/Expose 之后）。
    fn mark_canvas_full(&self) {
        lock(&self.canvas).mark_full();
    }

    fn remote_size(&self) -> Option<(u32, u32)> {
        *lock(&self.remote)
    }

    /// 确保画布和远端尺寸一致；尺寸变了就重建（内容清空，等下一帧）。
    fn ensure_canvas(&self, width: u32, height: u32) {
        let mut canvas = lock(&self.canvas);
        if canvas.width == width && canvas.height == height && !canvas.bgra.is_empty() {
            return;
        }
        let Some(len) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(4))
        else {
            return;
        };
        canvas.width = width;
        canvas.height = height;
        canvas.bgra = vec![0u8; len];
        canvas.mark_full();
    }

    fn set_path(&self, path: &'static str) {
        *lock(&self.path) = path;
    }

    fn path(&self) -> &'static str {
        *lock(&self.path)
    }

    fn set_udp_stats(&self, stats: UdpStats) {
        if let Some(path) = stats.reprobe_path {
            self.set_path(path);
        }
        self.udp_rtt_x10
            .store((f64::from(stats.rtt_ms) * 10.0) as u64, Ordering::Relaxed);
        self.udp_loss
            .store(u64::from(stats.loss_permille), Ordering::Relaxed);
        self.udp_drop
            .store(stats.dropped_stalled, Ordering::Relaxed);
        self.udp_drop_bytes
            .store(stats.dropped_stalled_bytes, Ordering::Relaxed);
    }

    fn note_pong(&self, ts_ms: u64) {
        if let Some(rtt) = self.clock.elapsed().checked_sub(Duration::from_millis(ts_ms)) {
            self.rtt_micros
                .store(rtt.as_micros() as u64, Ordering::Relaxed);
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

// ---------------------------------------------------------------- 网络线程

enum SessionEnd {
    Ended,
    Quit,
    Disconnected(String),
}

enum HandshakeError {
    Terminal(String),
    Transient(String),
    /// v2 协商失败：本端要退回 v1 重连（老 host / 缺 H.264 / 补丁层不可用）。
    Downgrade(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathKind {
    Tunnel,
    Udp,
    Tcp,
}

/// 本次连接尝试顺序：上次成功的路径优先，失败再换另一条。
fn attempt_order(p2p_enabled: bool, preferred: PathKind) -> Vec<PathKind> {
    if !p2p_enabled {
        return vec![PathKind::Tcp];
    }
    match preferred {
        PathKind::Udp | PathKind::Tunnel => vec![PathKind::Udp, PathKind::Tcp],
        PathKind::Tcp => vec![PathKind::Tcp, PathKind::Udp],
    }
}

fn backoff_delay(attempt: u32) -> Duration {
    match attempt {
        0 | 1 => Duration::from_secs(1),
        2 => Duration::from_secs(2),
        3 => Duration::from_secs(4),
        4 => Duration::from_secs(8),
        _ => Duration::from_secs(10),
    }
}

fn sleep_backoff(shared: &Shared, delay: Duration) -> bool {
    let mut left = delay;
    while !left.is_zero() {
        if shared.quit.load(Ordering::Relaxed) {
            return false;
        }
        let step = left.min(Duration::from_millis(100));
        std::thread::sleep(step);
        left -= step;
    }
    !shared.quit.load(Ordering::Relaxed)
}

/// 连接监督循环：断线退避重连；认证失败才终止（窗口保留）。
fn supervise(cfg: Config, shared: Arc<Shared>) {
    let p2p_enabled = cfg.signal.is_some() && cfg.p2p.enabled();
    let managed = cfg.session_id.is_some();
    let new_deadline = || managed.then(|| Instant::now() + Duration::from_secs(30));
    let mut deadline = new_deadline();
    let mut preferred = if p2p_enabled {
        PathKind::Udp
    } else {
        PathKind::Tcp
    };
    let mut attempt: u32 = 0;
    let mut connected_once = false;
    let mut generation = 0;
    // v2 协商失败后本进程退回 v1（同一台 host 仍可连，只是没有 v2 媒体）。
    let mut force_v1 = false;
    // 连续多少次 v2 协商失败。弱网下单个控制包丢失就会让 500ms 窗口超时，
    // 第一次失败只重试、不永久退回 v1。
    let mut v2_downgrades: u32 = 0;
    let mut last_error = "等待连接超时".to_owned();
    loop {
        if shared.quit.load(Ordering::Acquire) || shared.ended.load(Ordering::Acquire) {
            return;
        }
        if deadline.is_some_and(|end| Instant::now() >= end) {
            println!("failed {last_error}");
            return;
        }
        let mut opened = None;
        let mut order = attempt_order(p2p_enabled, preferred);
        if cfg.connect.is_none() {
            order.retain(|k| *k != PathKind::Tcp);
        }
        if cfg.tunnel.is_some() {
            if preferred == PathKind::Tunnel {
                order.insert(0, PathKind::Tunnel);
            } else {
                order.push(PathKind::Tunnel);
            }
        }
        for kind in order {
            if shared.quit.load(Ordering::Acquire) || shared.ended.load(Ordering::Acquire) {
                return;
            }
            if deadline.is_some_and(|end| Instant::now() >= end) {
                break;
            }
            let result = match kind {
                PathKind::Udp => {
                    open_udp(cfg.signal.as_deref().unwrap(), cfg.room, cfg.p2p, deadline)
                }
                PathKind::Tcp | PathKind::Tunnel => {
                    let addr = if kind == PathKind::Tunnel {
                        &cfg.tunnel
                    } else {
                        &cfg.connect
                    };
                    let Some(addr) = addr else { continue };
                    let timeout = deadline.map_or(CONNECT_TIMEOUT, |end| {
                        Duration::from_secs(2).min(end.saturating_duration_since(Instant::now()))
                    });
                    Conn::connect_timeout(addr, timeout)
                        .and_then(link::from_tcp)
                        .map_err(|e| e.to_string())
                }
            };
            let (writer, reader) = match result {
                Ok(pair) => pair,
                Err(e) => {
                    last_error = e;
                    continue;
                }
            };
            let path = if kind == PathKind::Tunnel {
                "ssh_tunnel"
            } else {
                writer.path()
            };
            let until = deadline.map(|end| end.min(Instant::now() + Duration::from_secs(7)));
            let version = if force_v1 {
                PROTO_VERSION_V1
            } else {
                PROTO_VERSION
            };
            match handshake(writer, reader, &cfg, path, until, &shared, version) {
                Ok((writer, reader, server, pending, setup)) => {
                    if shared.ended.load(Ordering::Acquire) {
                        return;
                    }
                if deadline.is_some_and(|end| Instant::now() >= end) {
                    break;
                }
                *lock(&shared.remote) = Some((server.width, server.height));
                v2_downgrades = 0;
                opened = Some((writer, reader, path, pending, setup));
                    preferred = kind;
                    break;
                }
                Err(HandshakeError::Terminal(e)) if !managed => {
                    *lock(&shared.title) = format!("{} — {e}", cfg.title);
                    log::error!("{e}");
                    return;
                }
                Err(HandshakeError::Downgrade(e)) => {
                    v2_downgrades = v2_downgrades.saturating_add(1);
                    if v2_downgrades >= 2 {
                        log::warn!("v2 协商连续失败（{e}），本进程退回 v1");
                        force_v1 = true;
                    } else {
                        log::warn!("v2 协商失败（{e}），重试一次再决定是否退回 v1");
                    }
                    last_error = e;
                }
                Err(HandshakeError::Terminal(e) | HandshakeError::Transient(e)) => last_error = e,
            }
        }
        let Some((writer, mut reader, path, pending, setup)) = opened else {
            attempt = attempt.saturating_add(1);
            if managed {
                let status = if connected_once {
                    "正在重新连接"
                } else {
                    "正在连接"
                };
                *lock(&shared.title) = format!("{status} {} · {last_error}", cfg.title);
            }
            let delay = if managed {
                Duration::from_secs(1)
            } else {
                backoff_delay(attempt)
            };
            log::warn!(
                "连接失败（第 {attempt} 次）：{last_error}；{}s 后重试",
                delay.as_secs()
            );
            if !sleep_backoff(&shared, delay) {
                return;
            }
            continue;
        };
        connected_once = true;
        shared.set_path(path);

        generation += 1;
        shared.reset_session();
        let (tx, rx) = channel::<Outbound>();
        if !shared.open_session(tx.clone(), generation) {
            return;
        }
        if managed {
            println!("connected {path}");
        }
        *lock(&shared.title) = format!("{} — {path}", cfg.title);
        if attempt > 0 {
            shared.reconnect_count.fetch_add(1, Ordering::Relaxed);
        }
        attempt = 0;
        spawn_writer(writer, rx);
        log::info!("已连接（{path}），开始接收");
        let end = match setup {
            // v2：时间戳/feedback/ClockSync 由会话循环自己维持，不需要 v1 的 ack/Ping 线程。
            Some(setup) => v2::session_loop(&mut reader, &shared, &tx, pending, setup, managed),
            None => {
                shared.send(Message::RequestFull.encode());
                // 会话建立后发一次帧率提示（PROTOCOL §5.4）；被控端按自身 --fps 钳制。
                let _ = tx.send(Outbound::Control(
                    Message::FrameRate(FrameRate { fps: 60 }).encode(),
                ));
                spawn_control(shared.clone());
                shared.set_proto(PROTO_VERSION_V1 as u64);
                shared.set_media_id(0);
                session_loop(&mut reader, &shared, &tx, managed, pending)
            }
        };
        *lock(&shared.out) = None;
        drop(tx);
        match end {
            SessionEnd::Quit => return,
            SessionEnd::Ended => {
                shared.ended.store(true, Ordering::Release);
                *lock(&shared.title) = format!("{} — 对方已结束会话", cfg.title);
                println!("displays {generation}");
                println!("ended");
                return;
            }
            SessionEnd::Disconnected(reason) => {
                deadline = new_deadline();
                if managed {
                    println!("disconnected");
                    println!("displays {generation}");
                    *lock(&shared.title) = format!("正在重新连接 {} · {reason}", cfg.title);
                }
                last_error.clone_from(&reason);
                if shared.quit.load(Ordering::Relaxed) {
                    return;
                }
                attempt = attempt.saturating_add(1);
                shared.reconnect_count.fetch_add(1, Ordering::Relaxed);
                let delay = if managed {
                    Duration::from_secs(1)
                } else {
                    backoff_delay(attempt)
                };
                log::warn!(
                    "连接断开（{reason}）；第 {attempt} 次重连，{}s 后重试",
                    delay.as_secs()
                );
                if !sleep_backoff(&shared, delay) {
                    return;
                }
            }
        }
    }
}

/// P2P：打洞成功 = direct_udp，失败自动 relay_udp。
fn open_udp(
    signal: &str,
    room: u32,
    mode: P2pMode,
    deadline: Option<Instant>,
) -> Result<(LinkWriter, LinkReader), String> {
    let relay: SocketAddr = signal
        .parse()
        .map_err(|e| format!("--signal 地址非法（{signal}）：{e}"))?;
    let punch = match mode {
        P2pMode::Relay => Duration::from_millis(0),
        _ => Duration::from_secs(2),
    };
    link::connect_udp(relay, room, punch, mode == P2pMode::Direct, deadline)
}

fn spawn_writer(mut writer: LinkWriter, rx: Receiver<Outbound>) {
    std::thread::spawn(move || {
        let _ = writer.set_write_timeout(Some(Duration::from_secs(5)));
        loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(Outbound::Control(payload)) => {
                    if let Err(e) = writer.send(&payload) {
                        log::warn!("发送失败：{e}");
                        break;
                    }
                }
                Ok(Outbound::Media(datagram)) => {
                    if let Err(e) = writer.send_media(&datagram) {
                        log::warn!("媒体数据报发送失败：{e}");
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
}

/// 控制面线程：40ms 上报 ack、1s 一个 Ping 用于测量应用层 RTT。
///
/// ack 不是可选装饰：被控端靠它计算"未确认字节"来做背压。没有 ack 时，
/// Windows host 的 ack_fresh() 永远为假，流控整体关闭，拥塞时退化成阻塞写
/// （最长 15s），表现就是"画面卡住、鼠标也点不动"。
fn spawn_control(shared: Arc<Shared>) {
    std::thread::spawn(move || {
        let mut last_ack = Instant::now() - ACK_INTERVAL;
        let mut last_ping = Instant::now();
        // 会话结束（supervise 把 out 置空）就退出，别让每次重连都留下一个轮询线程。
        while !shared.quit.load(Ordering::Relaxed) && shared.is_connected() {
            std::thread::sleep(Duration::from_millis(10));

            if last_ack.elapsed() >= ACK_INTERVAL {
                last_ack = Instant::now();
                let (seq, recv_bytes) = shared.ack_snapshot();
                let ack = Message::VideoAck(FrameAck { seq, recv_bytes });
                if shared.send(ack.encode()) {
                    shared.acks_sent.fetch_add(1, Ordering::Relaxed);
                }
            }

            if last_ping.elapsed() >= PING_INTERVAL {
                last_ping = Instant::now();
                let ping = Message::Ping(lrc_proto::Ping {
                    ts_ms: shared.now_ms(),
                });
                if !shared.send(ping.encode()) {
                    break;
                }
            }
        }
    });
}

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 建 TCP 连接的超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// 会话读的轮询粒度：超时是"没数据"，不是"断开"（断开由 recv_timeout 返回 Err 区分）。
const READ_POLL: Duration = Duration::from_millis(200);
/// ack 上报间隔。被控端用它算未确认字节；40ms 足够跟上流控，又不至于太吵。
const ACK_INTERVAL: Duration = Duration::from_millis(40);
/// 应用层 RTT 采样间隔。
const PING_INTERVAL: Duration = Duration::from_secs(1);
/// TCP 半开时仍可读超时；正常会话有画面或 Pong 到达。
const TCP_MESSAGE_TIMEOUT: Duration = Duration::from_secs(6);
/// UDP 已有独立的断路检测。有序重传可能暂时挡住画面和 Pong，给它更长的恢复时间。
const UDP_MESSAGE_TIMEOUT: Duration = Duration::from_secs(15);
/// 最小重绘间隔（合并同一帧的多个分片，并把窗口刷新限制在 ~125Hz 以内）。
const RENDER_INTERVAL: Duration = Duration::from_millis(8);
/// 视频模式“卡住即丢”的默认阈值：队头消息阻塞超过它就先跳过，避免一条流被一次丢片
/// 的按序交付卡住数百毫秒。块模式必须保持关闭（丢一块就缺一块像素）。
const VIDEO_DROP_MS_DEFAULT: u64 = 250;
/// 视频丢帧阈值的上下限：太小会误伤正常抖动，太大起不到“卡住即丢”的作用。
const VIDEO_DROP_MS_MIN: u64 = 50;
const VIDEO_DROP_MS_MAX: u64 = 2000;
/// 帧序号缺口触发的整帧重同步最小间隔：一波丢包只补一次，避免叠加噪声。
const GAP_RECOVER_INTERVAL: Duration = Duration::from_millis(500);
/// 视频模式请求 IDR 的最小间隔。
///
/// 解码失败/丢帧时如果每一帧都发 RequestFull，被控端会连续输出 IDR（大帧突发），
/// 弱网上形成“丢包 → IDR 突发 → 更多丢包”的正反馈，表现就是帧率剧烈波动。
/// 默认 500ms；`LRC_KEYFRAME_MIN_MS` 可覆盖（下限 100ms）。
const KEYFRAME_MIN_MS_DEFAULT: u64 = 500;
const KEYFRAME_MIN_MS_FLOOR: u64 = 100;

fn send_link(writer: &mut LinkWriter, payload: &[u8]) -> Result<(), HandshakeError> {
    writer
        .send(payload)
        .map_err(|e| HandshakeError::Transient(format!("发送失败: {e}")))
}

/// 统一链路上读一条握手消息；超时返回 Ok(None)。
fn recv_link_msg<'a>(
    reader: &mut LinkReader,
    buf: &'a mut Vec<u8>,
    timeout: Duration,
) -> Result<Option<Message<'a>>, HandshakeError> {
    let is_udp = matches!(reader, LinkReader::Udp(_));
    let read = if is_udp {
        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() >= deadline {
                break Ok(None);
            }
            match reader.recv_timeout(buf, Duration::from_millis(200)) {
                Ok(Some(_)) => break Ok(Some(())),
                Ok(None) => continue,
                Err(e) => break Err(e),
            }
        }
    } else {
        // TCP：同样要尊重 timeout。这里原先直接阻塞 recv，timeout 参数被完全忽略——
        // 对端 accept 之后不说话（或卡在采集器初始化）就会让客户端永久挂住，
        // 既不报错也不重连。改成在同一套 deadline 里轮询。
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                break Ok(None);
            }
            let left = deadline - now;
            match reader.recv_timeout(buf, left.min(Duration::from_millis(200))) {
                Ok(Some(_)) => break Ok(Some(())),
                Ok(None) => continue,
                // 读超时 -> recv_timeout 返回 Ok(None)；EOF 会从 Err 上来，直接透传
                Err(e) => break Err(e),
            }
        }
    };
    match read {
        Ok(Some(())) => Message::decode(buf)
            .map(Some)
            .map_err(|e| HandshakeError::Transient(format!("握手消息解码失败: {e}"))),
        Ok(None) => Ok(None),
        Err(e) => Err(HandshakeError::Transient(format!("读握手消息失败: {e}"))),
    }
}

fn handshake(
    mut writer: LinkWriter,
    mut reader: LinkReader,
    cfg: &Config,
    path: &str,
    deadline: Option<Instant>,
    shared: &Arc<Shared>,
    version: u16,
) -> Result<
    (
        LinkWriter,
        LinkReader,
        lrc_proto::ServerHello,
        Vec<Vec<u8>>,
        Option<v2::V2Setup>,
    ),
    HandshakeError,
> {
    let nonce = || random_id().map_err(|e| HandshakeError::Transient(e.to_string()));
    let hello = ClientHello {
        version,
        client_id: match cfg.session_id {
            Some(id) => id,
            None => nonce()?,
        },
        nonce_c: nonce()?,
    };
    let route = SessionRoute::from_label(path)
        .ok_or_else(|| HandshakeError::Terminal("未知传输路径".into()))?;
    let opening = if cfg.session_id.is_some() {
        let _ = writer.set_write_timeout(Some(Duration::from_secs(1)));
        Message::SessionHello(hello, route)
    } else {
        Message::ClientHello(hello)
    };
    send_link(&mut writer, &opening.encode())?;
    let remaining = || {
        deadline.map_or(HANDSHAKE_TIMEOUT, |end| {
            end.saturating_duration_since(Instant::now())
        })
    };
    let mut buf = Vec::with_capacity(4096);
    let server = match recv_link_msg(&mut reader, &mut buf, remaining()) {
        Ok(Some(Message::ServerHello(hello))) => hello,
        Ok(Some(other)) => {
            return Err(HandshakeError::Transient(format!(
                "期望 ServerHello，收到消息类型 {:#x}",
                other.msg_type()
            )))
        }
        Ok(None) => {
            return Err(HandshakeError::Transient(String::from(
                "对端在 ServerHello 之前关闭连接/超时",
            )))
        }
        Err(e) => return Err(e),
    };
    if server.version < PROTO_VERSION_V1 || server.version > PROTO_VERSION_V2 {
        return Err(HandshakeError::Terminal(format!(
            "协议版本不匹配：对端 v{}，本端支持 v1..v{}",
            server.version, PROTO_VERSION_V2
        )));
    }
    log::info!(
        "ServerHello: {}x{} rotation={} 协议 v{}",
        server.width,
        server.height,
        server.rotation,
        server.version
    );

    let mac = if cfg.session_id.is_some() {
        match recv_link_msg(&mut reader, &mut buf, remaining())? {
            Some(Message::HostProof(tag))
                if account::verify(&cfg.password, Role::Host, hello, server, route, &tag) => {}
            _ => return Err(HandshakeError::Transient("目标设备身份验证失败".into())),
        }
        account::proof(&cfg.password, Role::Controller, hello, server, route)
    } else {
        let mut input = [0; 32];
        input[..16].copy_from_slice(&hello.nonce_c);
        input[16..].copy_from_slice(&server.nonce_s);
        hmac_sha256(cfg.password.as_bytes(), &input).map_err(HandshakeError::Terminal)?
    };
    send_link(
        &mut writer,
        &Message::AuthRequest(lrc_proto::AuthRequest { mac }).encode(),
    )?;

    match recv_link_msg(&mut reader, &mut buf, remaining()) {
        Ok(Some(Message::AuthResult(result))) => {
            if !result.ok {
                return Err(HandshakeError::Terminal(format!(
                    "认证失败：{}",
                    auth_reason_text(result.reason)
                )));
            }
        }
        Ok(Some(other)) => {
            return Err(HandshakeError::Transient(format!(
                "期望 AuthResult，收到消息类型 {:#x}",
                other.msg_type()
            )))
        }
        Ok(None) => {
            return Err(HandshakeError::Transient(String::from(
                "对端在 AuthResult 之前关闭连接",
            )))
        }
        Err(e) => return Err(e),
    }
    if cfg.session_id.is_some() && cfg.p2p == P2pMode::Auto {
        account::enable_reprobe(&reader, &cfg.password, Role::Controller, hello, server, route);
    }
    log::info!("认证通过");

    // ---- v2：鉴权完成后切 v2 framing，再做媒体能力交换（REALTIME-MEDIA.md §5.1）----
    if server.version >= PROTO_VERSION_V2 {
        writer.enter_v2();
        reader.enter_v2();
        let mut pending: Vec<Vec<u8>> = Vec::new();
        let setup = v2::finish_handshake(
            &mut writer,
            &mut reader,
            &mut buf,
            deadline,
            &mut pending,
            shared,
            &server.nonce_s,
        )?;
        return Ok((writer, reader, server, pending, Some(setup)));
    }

    // ---- 能力协商（CAPABILITIES.md §3）----
    // 鉴权成功后客户端先发 ClientCaps；300ms 内没等到 HostCaps 就按 legacy 处理，
    // 窗口内到达的其他消息按原顺序留给会话循环（不能丢，否则首帧同步会晚一拍）。
    let ours = local_caps();
    if let Err(e) = send_link(&mut writer, &Message::ClientCaps(ours).encode()) {
        let why = match e {
            HandshakeError::Terminal(m)
            | HandshakeError::Transient(m)
            | HandshakeError::Downgrade(m) => m,
        };
        log::warn!("发送 ClientCaps 失败（按 legacy 继续）：{why}");
        return Ok((writer, reader, server, Vec::new(), None));
    }
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let host = await_host_caps(&mut reader, &mut buf, remaining(), &mut pending)?;
    let peer = host.unwrap_or_else(legacy_peer_caps);
    let caps = NegotiatedCaps::intersect(ours, peer);
    shared.set_caps(caps);
    log::info!(
        "能力协商：本端 features=0x{:x} 对端 features=0x{:x} → 多屏={} 窗口={} 视频={} 音频={} 仅观看={}",
        ours.features,
        peer.features,
        caps.supports(feature_bits::MULTI_DISPLAY),
        caps.window_mode(),
        caps.preferred_video_codec(),
        caps.audio_opus(),
        caps.view_only()
    );
    Ok((writer, reader, server, pending, None))
}

/// 本端（Linux 桌面主控端）能力声明（CAPABILITIES.md §2）。
///
/// - 块模式永远声明（LOSSLESS + JPEG + RAW 是兜底）；
/// - 视频：Linux 端用 ffmpeg 解码，H.264/HEVC 都能收；
/// - 窗口模式 v1 在主控端 UI 尚未实现，不声明 WINDOW_MODE；
/// - 音频未接，不声明 AUDIO_OPUS。
fn local_caps() -> Caps {
    Caps {
        features: feature_bits::MULTI_DISPLAY
            | feature_bits::KEYBOARD
            | feature_bits::IME
            | feature_bits::FRAME_RATE_HINT
            | feature_bits::WINDOW_MODE
            | feature_bits::VIDEO_H264
            | feature_bits::VIDEO_HEVC,
        max_fps: 120,
        max_block_size: 128,
        codec_mask: codec_bits::BLOCKS | codec_bits::H264 | codec_bits::HEVC,
        audio_mask: 0,
    }
}

/// 能力协商窗口上限（CAPABILITIES.md §3：300ms 内没等到 HostCaps 就回退 legacy）。
const HOST_CAPS_WAIT: Duration = Duration::from_millis(300);

/// 等 HostCaps；窗口内到达的其他消息按原顺序塞进 pending。
fn await_host_caps(
    reader: &mut LinkReader,
    buf: &mut Vec<u8>,
    idle: Duration,
    pending: &mut Vec<Vec<u8>>,
) -> Result<Option<Caps>, HandshakeError> {
    let until = Instant::now() + HOST_CAPS_WAIT.min(idle);
    loop {
        if Instant::now() >= until {
            return Ok(None);
        }
        let left = until.saturating_duration_since(Instant::now());
        match recv_link_msg(reader, buf, left) {
            Ok(Some(Message::HostCaps(caps))) => return Ok(Some(caps)),
            Ok(Some(other)) => {
                log::debug!(
                    "能力协商窗口内收到 type=0x{:02x}，暂存给会话线程",
                    other.msg_type()
                );
                pending.push(buf.clone());
            }
            Ok(None) => return Ok(None),
            Err(e) => {
                let why = match e {
                    HandshakeError::Terminal(m)
                    | HandshakeError::Transient(m)
                    | HandshakeError::Downgrade(m) => m,
                };
                log::debug!("能力协商窗口内读失败（按 legacy 继续）：{why}");
                return Ok(None);
            }
        }
    }
}

fn auth_reason_text(reason: u8) -> &'static str {
    match reason {
        auth_reason::OK => "ok",
        auth_reason::BAD_PASSWORD => "密码错误",
        auth_reason::VERSION_MISMATCH => "协议版本不匹配",
        auth_reason::RATE_LIMITED => "尝试过于频繁，被限流",
        auth_reason::SERVER_UNAVAILABLE => {
            "被控端暂时无法采集画面（锁屏/桌面格式不支持/显示输出不可用），请稍后重试"
        }
        _ => "未知原因",
    }
}

/// 解析视频丢帧阈值（毫秒）：缺省/非法值按默认值；0 = 关闭（None）；其余夹到范围内。
///
/// 单独抽出来是为了把环境变量读取交给 OnceLock 缓存，同时保留可单测的纯函数。
fn parse_video_drop_ms(raw: Option<&str>) -> Option<Duration> {
    let ms = raw
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(VIDEO_DROP_MS_DEFAULT);
    if ms == 0 {
        None
    } else {
        Some(Duration::from_millis(
            ms.clamp(VIDEO_DROP_MS_MIN, VIDEO_DROP_MS_MAX),
        ))
    }
}

/// 视频模式“卡住即丢”策略：`LRC_VIDEO_DROP_MS` 覆盖，默认 250ms，0 = 关闭。
fn video_drop_stalled() -> Option<Duration> {
    static CACHED: OnceLock<Option<Duration>> = OnceLock::new();
    *CACHED.get_or_init(|| parse_video_drop_ms(std::env::var("LRC_VIDEO_DROP_MS").ok().as_deref()))
}

/// 视频模式请求 IDR 的最小间隔（`LRC_KEYFRAME_MIN_MS` 覆盖，下限 100ms）。
fn keyframe_min_interval() -> Duration {
    static CACHED: OnceLock<Duration> = OnceLock::new();
    *CACHED.get_or_init(|| {
        let ms = std::env::var("LRC_KEYFRAME_MIN_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(KEYFRAME_MIN_MS_DEFAULT);
        Duration::from_millis(ms.max(KEYFRAME_MIN_MS_FLOOR))
    })
}

/// 纯函数：距上次 IDR 请求是否已经超过最小间隔（可单测）。
fn keyframe_request_due(last: Option<Instant>, now: Instant, min: Duration) -> bool {
    match last {
        None => true,
        Some(at) => now.saturating_duration_since(at) >= min,
    }
}

/// 限频地请求被控端出 IDR（视频模式下 RequestFull = 请求关键帧）。
fn request_keyframe(tx: &Sender<Outbound>, last: &mut Option<Instant>, reason: &str) {
    let now = Instant::now();
    if !keyframe_request_due(*last, now, keyframe_min_interval()) {
        log::debug!("跳过 IDR 请求（限频）：{reason}");
        return;
    }
    *last = Some(now);
    log::info!("请求 IDR：{reason}");
    let _ = tx.send(Outbound::Control(Message::RequestFull.encode()));
}

/// 帧序号是否出现缺口：期望 `prev + 1`（u32 回绕按连续算）。
///
/// 注意：块模式大帧会被被控端拆成多条消息，同一帧的每条消息 `seq` 相同，
/// 这些重复 seq 不是缺口（真实缺口是下一帧直接跳到 prev+2）。
fn frame_seq_gap(prev: u32, seq: u32) -> bool {
    seq != prev && seq != prev.wrapping_add(1)
}

/// 记录一条帧消息的序号（VideoFrame / VideoAu 共用被控端同一个 seq 计数器，逐条 +1）。
///
/// 缺口意味着中间有消息被丢或被跳过。块模式缺一块像素会一直花/缺，必须请求整帧；
/// 视频模式已有解码失败触发 RequestFull 的路径，这里不再叠加噪声。恢复请求限频。
fn note_frame_seq(
    shared: &Shared,
    tx: &Sender<Outbound>,
    last_seq: &mut Option<u32>,
    last_recover: &mut Option<Instant>,
    seq: u32,
) {
    if let Some(prev) = *last_seq {
        let recent = last_recover.is_some_and(|at| at.elapsed() < GAP_RECOVER_INTERVAL);
        if frame_seq_gap(prev, seq) && !shared.video_mode.load(Ordering::Relaxed) && !recent {
            *last_recover = Some(Instant::now());
            log::debug!("帧序号缺口 {prev}->{seq}，请求整帧重同步");
            let _ = tx.send(Outbound::Control(Message::RequestFull.encode()));
        }
    }
    *last_seq = Some(seq);
}

fn session_loop(
    reader: &mut LinkReader,
    shared: &Arc<Shared>,
    tx: &Sender<Outbound>,
    managed: bool,
    pending: Vec<Vec<u8>>,
) -> SessionEnd {
    let mut buf: Vec<u8> = Vec::with_capacity(128 * 1024);
    // 能力协商窗口里攒下的消息先按原顺序处理（CAPABILITIES.md §3）。
    let mut pending: std::collections::VecDeque<Vec<u8>> = pending.into();
    let mut decoder: Option<(u8, FfmpegDecoder)> = None;
    let mut seen_key = false;
    let mut frame_geometry = display_geometry::FrameGeometry::default();
    let mut displays = Vec::new();
    let udp = matches!(reader, LinkReader::Udp(_));
    let message_timeout = if udp {
        UDP_MESSAGE_TIMEOUT
    } else {
        TCP_MESSAGE_TIMEOUT
    };
    let mut last_message = Instant::now();
    // 当前已下发给 reader 的“卡住即丢”策略；只在变化时调用，避免每轮加锁。
    let mut drop_stalled: Option<Duration> = None;
    // 帧序号跟踪：VideoFrame / VideoAu 共用被控端的 seq 计数器。
    let mut last_frame_seq: Option<u32> = None;
    let mut last_gap_recover: Option<Instant> = None;
    let mut last_key_request: Option<Instant> = None;
    loop {
        if shared.quit.load(Ordering::Relaxed) {
            return SessionEnd::Quit;
        }
        if shared.ended.load(Ordering::Acquire) {
            return SessionEnd::Ended;
        }
        // 视频模式才允许“卡住即丢”：块模式丢一条块消息就缺一块像素，必须保持关闭；
        // TCP 路径由 set_drop_stalled 自行忽略。每次 recv 前同步，模式切换即时生效。
        let want_drop = if udp && shared.video_mode.load(Ordering::Relaxed) {
            video_drop_stalled()
        } else {
            None
        };
        if want_drop != drop_stalled {
            reader.set_drop_stalled(want_drop);
            drop_stalled = want_drop;
        }
        let message = if let Some(raw) = pending.pop_front() {
            shared.recv_bytes.fetch_add(raw.len() as u64, Ordering::Relaxed);
            shared.note_recv(raw.len(), None);
            // 解码结果借用缓冲区，先把待处理消息拷回 buf 再解析。
            buf.clear();
            buf.extend_from_slice(&raw);
            match Message::decode(&buf) {
                Ok(message) => Some(message),
                Err(e) => {
                    log::warn!("消息解码失败，丢弃: {e}");
                    None
                }
            }
        } else {
            // recv_timeout 在 TCP 上报告 EOF，在 UDP 上报告传输层失联。
            let n = match reader.recv_timeout(&mut buf, READ_POLL) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    if shared.quit.load(Ordering::Relaxed) {
                        return SessionEnd::Quit;
                    }
                    return SessionEnd::Disconnected(format!("收包失败: {e}"));
                }
            };
            if let Some(stats) = reader.udp_stats() {
                shared.set_udp_stats(stats);
            }
            if let Some(n) = n {
                shared.recv_bytes.fetch_add(n as u64, Ordering::Relaxed);
                shared.note_recv(n, None);
                match Message::decode(&buf[..n]) {
                    Ok(message) => Some(message),
                    Err(e) => {
                        log::warn!("消息解码失败，丢弃: {e}");
                        None
                    }
                }
            } else {
                None
            }
        };
        let Some(message) = message else {
            if last_message.elapsed() >= message_timeout {
                shared.stalled.store(true, Ordering::Relaxed);
                return SessionEnd::Disconnected(format!(
                    "{} 秒未收到完整会话消息",
                    message_timeout.as_secs()
                ));
            }
            continue;
        };
        last_message = Instant::now();
        match message {
            Message::SessionEnded if managed => return SessionEnd::Ended,
            Message::VideoFrame(frame) => {
                shared.video_mode.store(false, Ordering::Relaxed);
                shared.note_recv(0, Some(frame.seq));
                // 块模式下按序号缺口补整帧：丢一条块消息画面就会一直缺一块。
                note_frame_seq(
                    shared,
                    tx,
                    &mut last_frame_seq,
                    &mut last_gap_recover,
                    frame.seq,
                );
                if let Some(change) = frame_geometry.observe(&frame, shared.remote_size(), &displays)
                {
                    display_geometry::apply(change, shared);
                }
                handle_frame(&frame, shared);
            }
            Message::VideoAu(au) => {
                shared.note_recv(0, Some(au.seq));
                // 视频模式的 seq 缺口不在这里补：解码失败已有 RequestFull 路径。
                note_frame_seq(
                    shared,
                    tx,
                    &mut last_frame_seq,
                    &mut last_gap_recover,
                    au.seq,
                );
                handle_au(
                    &au,
                    shared,
                    tx,
                    &mut decoder,
                    &mut seen_key,
                    &mut last_key_request,
                );
            }
            Message::HostCaps(host) => {
                // 协商窗口外又收到 HostCaps（重连/对端重发）：按最新值覆盖。
                let caps = NegotiatedCaps::intersect(local_caps(), host);
                shared.set_caps(caps);
                log::debug!("收到 HostCaps features=0x{:08x}", host.features);
            }
            Message::Ping(ping) => {
                let _ = tx.send(Outbound::Control(Message::Pong(Pong { ts_ms: ping.ts_ms }).encode()));
            }
            Message::Pong(pong) => shared.note_pong(pong.ts_ms),
            Message::ServerHello(hello) => {
                let changed = {
                    let mut remote = lock(&shared.remote);
                    if *remote != Some((hello.width, hello.height)) {
                        *remote = Some((hello.width, hello.height));
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    log::info!("被控端尺寸变化: {}x{}", hello.width, hello.height);
                    let _ = tx.send(Outbound::Control(Message::RequestFull.encode()));
                }
            }
            Message::WindowList(list) => {
                let summary: Vec<String> = list
                    .iter()
                    .map(|w| format!("{}:{}x{}", w.id, w.width, w.height))
                    .collect();
                log::info!("可用窗口 {} 个：{}", list.len(), summary.join("，"));
                if managed {
                    if let Some(generation) = shared.set_window_list(&list) {
                        let items: String = list
                            .iter()
                            .map(|w| {
                                let title: String = w
                                    .title
                                    .chars()
                                    .map(|c| if c.is_whitespace() { '_' } else { c })
                                    .take(40)
                                    .collect();
                                format!(" {}:{}x{}:{}", w.id, w.width, w.height, title)
                            })
                            .collect();
                        println!("windows {generation}{items}");
                    }
                }
            }
            Message::CaptureRect(rect) => {
                let valid = rect.width > 0
                    && rect.height > 0
                    && rect.width <= 16384
                    && rect.height <= 16384;
                if !valid {
                    log::warn!(
                        "忽略非法 CaptureRect {}x{}+{}+{}",
                        rect.width, rect.height, rect.origin_x, rect.origin_y
                    );
                } else {
                    let changed = {
                        let mut remote = lock(&shared.remote);
                        let size = Some((rect.width, rect.height));
                        if *remote != size {
                            *remote = size;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        frame_geometry = display_geometry::FrameGeometry::default();
                        log::info!(
                            "帧空间变更 → {}x{} origin=({}, {}) reason={}",
                            rect.width, rect.height, rect.origin_x, rect.origin_y, rect.reason
                        );
                        let _ = tx.send(Outbound::Control(Message::RequestFull.encode()));
                    }
                }
            }
            // 本版不自绘光标：X11 窗口有自己的指针，避免画两遍
            Message::CursorPos(_) | Message::CursorShape(_) => {}
            Message::DisplayList(list) => {
                let summary: Vec<String> = list
                    .iter()
                    .map(|d| format!("#{} {}x{}", d.index, d.width, d.height))
                    .collect();
                log::info!("可用显示输出 {} 个：{}", list.len(), summary.join("，"));
                if managed {
                    if let Some(generation) = shared.set_display_list(&list) {
                        let outputs: String = list
                            .iter()
                            .map(|d| format!(" {}:{}x{}", d.index, d.width, d.height))
                            .collect();
                        println!("displays {generation}{outputs}");
                        displays = list;
                    }
                }
            }
            Message::SelectDisplay(_) => {}
            other => log::debug!("忽略消息类型 {:#x}", other.msg_type()),
        }
    }
}

fn codec_name(tag: u8) -> Option<&'static str> {
    match tag {
        codec_tag::H264 => Some("h264"),
        codec_tag::HEVC => Some("hevc"),
        _ => None,
    }
}

/// 视频访问单元 → 解码 → 覆盖画布。
fn handle_au(
    au: &VideoAu<'_>,
    shared: &Arc<Shared>,
    tx: &Sender<Outbound>,
    decoder: &mut Option<(u8, FfmpegDecoder)>,
    seen_key: &mut bool,
    last_key_request: &mut Option<Instant>,
) {
    let Some(name) = codec_name(au.codec) else {
        log::warn!("未知视频码流 codec={}", au.codec);
        return;
    };
    let Some((width, height)) = shared.remote_size() else {
        return;
    };
    let need_decoder = match decoder {
        None => true,
        Some((codec, _)) => *codec != au.codec && au.is_key(),
    };
    if need_decoder {
        let cfg = DecoderConfig {
            width,
            height,
            codec: String::from(name),
            ffmpeg_path: None,
        };
        match FfmpegDecoder::new(&cfg) {
            Ok(dec) => {
                log::info!("视频解码器已建立：{} {}x{}", cfg.codec, width, height);
                *decoder = Some((au.codec, dec));
                *seen_key = false;
            }
            Err(e) => {
                log::error!("视频解码器创建失败: {e}");
                request_keyframe(tx, last_key_request, "解码器创建失败");
                return;
            }
        }
    }
    if !*seen_key && !au.is_key() {
        return;
    }
    let Some((_, dec)) = decoder.as_mut() else {
        return;
    };
    let started = Instant::now();
    match dec.decode(au.data) {
        Ok(Some(bgra)) => {
            let need = width as usize * height as usize * 4;
            if bgra.len() < need {
                log::warn!("解码帧字节数不足: {} < {}", bgra.len(), need);
                return;
            }
            if au.is_key() {
                *seen_key = true;
            }
            shared
                .decode_us
                .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            shared.decode_n.fetch_add(1, Ordering::Relaxed);
            shared.video_frames.fetch_add(1, Ordering::Relaxed);
            shared.video_mode.store(true, Ordering::Relaxed);
            let mut canvas = lock(&shared.canvas);
            if canvas.width != width || canvas.height != height {
                canvas.width = width;
                canvas.height = height;
                canvas.bgra = vec![0u8; need];
            }
            canvas.bgra[..need].copy_from_slice(&bgra[..need]);
            // 视频是整帧覆盖，没法局部推断
            canvas.mark_full();
        }
        Ok(None) => {}
        Err(e) => {
            log::warn!("视频解码失败 seq={} key={}: {e}", au.seq, au.is_key());
            *seen_key = false;
            *decoder = None;
            request_keyframe(tx, last_key_request, "视频解码失败");
        }
    }
}

/// 块帧：逐个解到画布对应位置。
fn handle_frame(frame: &VideoFrame<'_>, shared: &Arc<Shared>) {
    let Some(grid) = frame.grid() else {
        log::warn!("帧几何非法：block_size/blocks 为 0");
        return;
    };
    // 服务端降分辨率时 ServerHello 的宽高不再等于实际帧：FULL 帧网格为准
    if frame.is_full() {
        let grid_w = u32::from(grid.blocks_x) * u32::from(grid.block_size);
        let grid_h = u32::from(grid.blocks_y) * u32::from(grid.block_size);
        if grid_w > 0 && grid_h > 0 {
            if let Some((sw, sh)) = shared.remote_size() {
                if grid_w < sw || grid_h < sh {
                    log::info!(
                        "按 FULL 帧网格校正画布 → {grid_w}x{grid_h}（ServerHello {sw}x{sh}）"
                    );
                    *lock(&shared.remote) = Some((grid_w, grid_h));
                }
            }
        }
    }
    let Some((screen_w, screen_h)) = shared.remote_size() else {
        return;
    };
    if screen_w == 0 || screen_h == 0 {
        return;
    }
    shared.ensure_canvas(screen_w, screen_h);

    let mut canvas = lock(&shared.canvas);
    let stride = canvas.width as usize * 4;
    let mut decoded = 0u64;
    // 本帧的脏区只看"实际解出来的块"：全屏重绘的帧才是整屏，普通差分帧通常只有几十个块
    let mut dirty: Option<DirtyRect> = None;
    for entry in &frame.entries {
        let Some(rect) = block_rect(&grid, entry.idx, screen_w, screen_h) else {
            continue;
        };
        if codec::row_bytes(rect.w).is_none() {
            continue;
        }
        let offset = rect.y as usize * stride + rect.x as usize * 4;
        if offset >= canvas.bgra.len() {
            continue;
        }
        match codec::decode_block(
            entry.codec,
            entry.data,
            rect.w,
            rect.h,
            &mut canvas.bgra[offset..],
            stride,
        ) {
            Ok(()) => {
                decoded = decoded.saturating_add(1);
                let r = DirtyRect {
                    x0: rect.x,
                    y0: rect.y,
                    x1: rect.x + rect.w,
                    y1: rect.y + rect.h,
                };
                dirty = Some(match dirty {
                    Some(prev) => prev.union(r),
                    None => r,
                });
            }
            Err(e) => log::warn!(
                "块解码失败 idx={} codec={} {}x{}: {e}",
                entry.idx,
                entry.codec,
                rect.w,
                rect.h
            ),
        }
    }
    match dirty {
        Some(r) => canvas.mark(r),
        None => canvas.mark_full(),
    }
    drop(canvas);
    shared.decoded_blocks.fetch_add(decoded, Ordering::Relaxed);
    shared.frames.fetch_add(1, Ordering::Relaxed);
    log::trace!(
        "帧 seq={} flags={:#x} 解出 {}/{} 块",
        frame.seq,
        frame.flags,
        decoded,
        frame.entries.len()
    );
}

/// 块矩形（远端像素坐标，底部/右侧自动裁剪）。
fn block_rect(grid: &Grid, idx: u32, screen_w: u32, screen_h: u32) -> Option<Rect> {
    let bx = u32::from(grid.blocks_x);
    let bs = u32::from(grid.block_size);
    if bx == 0 || bs == 0 {
        return None;
    }
    let x = idx % bx;
    let y = idx / bx;
    if y >= u32::from(grid.blocks_y) {
        return None;
    }
    let px = x * bs;
    let py = y * bs;
    if px >= screen_w || py >= screen_h {
        return None;
    }
    Some(Rect {
        x: px,
        y: py,
        w: bs.min(screen_w - px),
        h: bs.min(screen_h - py),
    })
}

struct Rect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn random_id() -> std::io::Result<[u8; 16]> {
    let mut id = [0u8; 16];
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(&mut id)?;
    Ok(id)
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> Result<[u8; 32], String> {
    let mut mac = HmacSha256::new_from_slice(key).map_err(|e| format!("HMAC 初始化失败: {e}"))?;
    mac.update(msg);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&tag[..]);
    Ok(out)
}

// ---------------------------------------------------------------- X11 / UI

/// `LRC_FULL_RENDER=1` 时放弃脏区渲染，每帧重绘整窗（逃生开关）。
fn full_render_forced() -> bool {
    static ONCE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ONCE.get_or_init(|| std::env::var_os("LRC_FULL_RENDER").is_some())
}

/// 缩放坐标映射：`ceil` 向下取整用于左/上边界，向上取整用于右/下边界
/// （否则缩小渲染时最后一列/行会漏，放大时边缘会被裁掉）。
fn map_coord(src_v: u32, src_total: u32, dst_total: u16, ceil: bool) -> u32 {
    if src_total == 0 || dst_total == 0 {
        return 0;
    }
    let n = u64::from(src_v) * u64::from(dst_total);
    let d = u64::from(src_total);
    let v = if ceil { n.div_ceil(d) } else { n / d };
    v.min(u64::from(dst_total)) as u32
}

struct Ui {
    conn: RustConnection,
    window: x11rb::protocol::xproto::Window,
    gc: x11rb::protocol::xproto::Gcontext,
    win_w: u16,
    win_h: u16,
    view: Vec<u8>,
    /// put_image 用的紧凑缓冲（只有脏矩形那么大，X 协议不支持带步长的图）
    sub: Vec<u8>,
    keymap: HashMap<u8, (u16, bool)>,
    /// 当前按下的键（keycode → 发出去的 scancode）。失焦/退出时据此补发抬起，
    /// 否则远端会卡住 Ctrl/Alt/Shift，只能重连。
    pressed: HashMap<u8, (u16, bool)>,
    mapped: (u32, u32, u16, u16),
    xmap: Vec<u32>,
    ymap: Vec<u32>,
    shown_title: String,
    net_wm_name: u32,
    utf8_string: u32,
    wm_protocols: u32,
    wm_delete: u32,
}

impl Ui {
    /// 预计算"窗口坐标 → 画布坐标"的映射（拉伸铺满，与鼠标映射口径一致）。
    fn rebuild_maps(&mut self, canvas_w: u32, canvas_h: u32, win_w: u16, win_h: u16) {
        if win_w == 0 || win_h == 0 || canvas_w == 0 || canvas_h == 0 {
            return;
        }
        let map = |dst_count: u16, src: u32| -> Vec<u32> {
            let mut m = Vec::with_capacity(usize::from(dst_count));
            for d in 0..u32::from(dst_count) {
                let s = (u64::from(d) * u64::from(src) / u64::from(dst_count)) as u32;
                m.push(s.min(src.saturating_sub(1)));
            }
            m
        };
        self.xmap = map(win_w, canvas_w);
        self.ymap = map(win_h, canvas_h);
        self.mapped = (canvas_w, canvas_h, win_w, win_h);
    }

    /// 画布坐标 → 窗口坐标（ceil 用于右/下边界，保证缩放后不留缝）。
    fn map_dst(&self, src_v: u32, src_total: u32, dst_total: u16, ceil: bool) -> u32 {
        map_coord(src_v, src_total, dst_total, ceil)
    }

    /// 脏帧渲染：只处理脏矩形。
    ///
    /// 原来每个脏帧都把整个窗口逐像素重算一遍再整窗 put_image：1080p 源缩到
    /// 1280×720 时是 ~92 万次 4 字节拷贝 + 每帧 3.7MB 的 X 传输，而桌面绝大多数
    /// 帧只变了几十个块。改成按脏矩形缩放 + put 子矩形后，静态桌面几乎不花钱。
    fn render_if_dirty(&mut self, shared: &Arc<Shared>) -> Result<bool, String> {
        let started = Instant::now();
        let (dx0, dy0, dw, dh) = {
            let mut canvas = lock(&shared.canvas);
            if !canvas.dirty || canvas.width == 0 || canvas.height == 0 {
                return Ok(false);
            }
            let (cw, ch) = (canvas.width, canvas.height);
            let win_w = self.win_w;
            let win_h = self.win_h;
            if win_w == 0 || win_h == 0 {
                canvas.take_dirty();
                return Ok(false);
            }
            let need = usize::from(win_w) * usize::from(win_h) * 4;
            if self.view.len() != need {
                self.view = vec![0u8; need];
            }
            if self.mapped != (cw, ch, win_w, win_h)
                || self.xmap.len() != usize::from(win_w)
                || self.ymap.len() != usize::from(win_h)
            {
                self.rebuild_maps(cw, ch, win_w, win_h);
            }

            // LRC_FULL_RENDER=1：退回整窗重绘（脏区渲染出问题时的逃生开关）
            let dirty = canvas.take_dirty();
            let rect = if full_render_forced() {
                None
            } else {
                dirty
                    .map(|r| DirtyRect {
                        x0: r.x0.min(cw),
                        y0: r.y0.min(ch),
                        x1: r.x1.min(cw),
                        y1: r.y1.min(ch),
                    })
                    .filter(|r| !r.is_empty())
            }
            .unwrap_or_else(|| DirtyRect::full(cw, ch));

            // 远端矩形 → 窗口矩形：左/上取 floor、右/下取 ceil，避免缩放后留缝
            let dx0 = self.map_dst(rect.x0, cw, win_w, false);
            let dx1 = self.map_dst(rect.x1, cw, win_w, true).max(dx0 + 1).min(u32::from(win_w));
            let dy0 = self.map_dst(rect.y0, ch, win_h, false);
            let dy1 = self.map_dst(rect.y1, ch, win_h, true).max(dy0 + 1).min(u32::from(win_h));
            let (dw, dh) = (dx1 - dx0, dy1 - dy0);

            let stride = cw as usize * 4;
            let sub_w = dw as usize;
            let sub_len = sub_w * dh as usize * 4;
            if self.sub.len() != sub_len {
                self.sub = vec![0u8; sub_len];
            }
            let view_stride = usize::from(win_w) * 4;
            // 窗口与画布同尺寸时是纯内存拷贝，不用查映射表
            let one_to_one = cw == u32::from(win_w) && ch == u32::from(win_h);

            for row in 0..dh as usize {
                let wy = dy0 as usize + row;
                let sy = self.ymap[wy] as usize;
                let src_row = &canvas.bgra[sy * stride..];
                let start = row * sub_w * 4;
                if one_to_one {
                    let s = dx0 as usize * 4;
                    self.sub[start..start + sub_w * 4]
                        .copy_from_slice(&src_row[s..s + sub_w * 4]);
                } else if cw as usize == usize::from(win_w) {
                    // 只有纵向缩放（窗口与远端同宽、屏幕高度不够时的常见形态）：
                    // xmap 是恒等映射，整行 memcpy 即可，别走逐像素循环。
                    let s = dx0 as usize * 4;
                    self.sub[start..start + sub_w * 4]
                        .copy_from_slice(&src_row[s..s + sub_w * 4]);
                } else {
                    for (i, wx) in (dx0 as usize..dx1 as usize).enumerate() {
                        let s = self.xmap[wx] as usize * 4;
                        let d = start + i * 4;
                        self.sub[d..d + 4].copy_from_slice(&src_row[s..s + 4]);
                    }
                }
                // 同步到整窗缓冲：Expose/截图/快照都靠它
                let vd = wy * view_stride + dx0 as usize * 4;
                let vd_end = vd + sub_w * 4;
                self.view[vd..vd_end].copy_from_slice(&self.sub[start..start + sub_w * 4]);
            }
            if dw == 0 || dh == 0 {
                return Ok(false);
            }
            (dx0, dy0, dw, dh)
        };

        self.put_rect(dx0, dy0, dw, dh)?;
        shared
            .render_us
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        shared.render_n.fetch_add(1, Ordering::Relaxed);
        Ok(true)
    }

    /// 把一个窗口子矩形（数据在 `self.sub`）推到窗口。
    fn put_rect(&mut self, x: u32, y: u32, w: u32, h: u32) -> Result<(), String> {
        if w == 0 || h == 0 || self.win_w == 0 || self.win_h == 0 {
            return Ok(());
        }
        let w16 = u16::try_from(w).map_err(|_| format!("脏区宽度 {w} 超过 u16"))?;
        let h16 = u16::try_from(h).map_err(|_| format!("脏区高度 {h} 超过 u16"))?;
        // X 协议的 dst_x/dst_y 是 i16
        let x16 = i16::try_from(x).map_err(|_| format!("脏区 x={x} 超过 i16"))?;
        let y16 = i16::try_from(y).map_err(|_| format!("脏区 y={y} 超过 i16"))?;
        self.conn
            .put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                w16,
                h16,
                x16,
                y16,
                0,
                24,
                &self.sub,
            )
            .map_err(|e| format!("put_image: {e}"))?;
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(())
    }

    fn put_view(&mut self) -> Result<(), String> {
        if self.win_w == 0 || self.win_h == 0 {
            return Ok(());
        }
        self.conn
            .put_image(
                ImageFormat::Z_PIXMAP,
                self.window,
                self.gc,
                self.win_w,
                self.win_h,
                0,
                0,
                0,
                24,
                &self.view,
            )
            .map_err(|e| format!("put_image: {e}"))?;
        self.conn.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(())
    }

    fn draw_background(&mut self) -> Result<(), String> {
        for b in self.view.iter_mut() {
            *b = 0;
        }
        self.put_view()
    }

    fn set_window_size(&mut self, w: u16, h: u16) {
        if w == 0 || h == 0 {
            return;
        }
        self.win_w = w;
        self.win_h = h;
        self.view = vec![0u8; usize::from(w) * usize::from(h) * 4];
        self.mapped = (0, 0, 0, 0);
    }
}

fn run_ui(cfg: Config, shared: Arc<Shared>) -> Result<(), String> {
    let (conn, screen_num) = RustConnection::connect(None)
        .map_err(|e| format!("X11 连接失败（DISPLAY 设了吗？）: {e}"))?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;
    let depth = screen.root_depth;
    let visual = screen.root_visual;

    let window = conn.generate_id().map_err(|e| format!("generate_id: {e}"))?;
    let event_mask = EventMask::EXPOSURE
        | EventMask::KEY_PRESS
        | EventMask::KEY_RELEASE
        | EventMask::BUTTON_PRESS
        | EventMask::BUTTON_RELEASE
        | EventMask::POINTER_MOTION
        | EventMask::STRUCTURE_NOTIFY
        | EventMask::FOCUS_CHANGE;
    let aux = CreateWindowAux::new()
        .background_pixel(screen.black_pixel)
        .event_mask(event_mask);
    conn.create_window(
        depth,
        window,
        root,
        0,
        0,
        cfg.width as u16,
        cfg.height as u16,
        0,
        WindowClass::INPUT_OUTPUT,
        visual,
        &aux,
    )
    .map_err(|e| format!("create_window: {e}"))?;
    conn.change_property8(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        cfg.title.as_bytes(),
    )
    .map_err(|e| format!("WM_NAME: {e}"))?;
    let wm_protocols = conn
        .intern_atom(false, b"WM_PROTOCOLS")
        .map_err(|e| format!("intern WM_PROTOCOLS: {e}"))?
        .reply()
        .map_err(|e| format!("intern WM_PROTOCOLS reply: {e}"))?
        .atom;
    let wm_delete = conn
        .intern_atom(false, b"WM_DELETE_WINDOW")
        .map_err(|e| format!("intern WM_DELETE_WINDOW: {e}"))?
        .reply()
        .map_err(|e| format!("intern WM_DELETE_WINDOW reply: {e}"))?
        .atom;
    conn.change_property32(
        PropMode::REPLACE,
        window,
        wm_protocols,
        AtomEnum::ATOM,
        &[wm_delete],
    )
    .map_err(|e| format!("WM_PROTOCOLS: {e}"))?;
    conn.map_window(window)
        .map_err(|e| format!("map_window: {e}"))?;
    let gc = conn.generate_id().map_err(|e| format!("gc id: {e}"))?;
    conn.create_gc(gc, window, &CreateGCAux::new())
        .map_err(|e| format!("create_gc: {e}"))?;
    conn.flush().map_err(|e| format!("flush: {e}"))?;

    let keymap = build_keymap(&conn)?;
    log::info!("键盘映射就绪：{} 个 keycode", keymap.len());

    let atom = |name: &[u8]| -> Result<u32, String> {
        Ok(conn.intern_atom(false, name).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?.atom)
    };
    let net_wm_name = atom(b"_NET_WM_NAME")?;
    let utf8_string = atom(b"UTF8_STRING")?;
    let mut ui = Ui {
        conn,
        window,
        gc,
        win_w: cfg.width as u16,
        win_h: cfg.height as u16,
        view: vec![0u8; cfg.width as usize * cfg.height as usize * 4],
        sub: Vec::new(),
        keymap,
        pressed: HashMap::new(),
        mapped: (0, 0, 0, 0),
        xmap: Vec::new(),
        ymap: Vec::new(),
        shown_title: String::new(),
        net_wm_name,
        utf8_string,
        wm_protocols,
        wm_delete,
    };
    ui.draw_background()?;
    run_loop(&mut ui, &cfg, &shared)
}

fn run_loop(ui: &mut Ui, cfg: &Config, shared: &Arc<Shared>) -> Result<(), String> {
    let mut last_stats = Instant::now();
    let mut stat_frames = 0u64;
    let mut stat_blocks = 0u64;
    let mut stat_video = 0u64;
    let mut stat_bytes = 0u64;
    let mut snapshot_done = false;
    let mut first_render: Option<Instant> = None;
    let mut resized = false;
    // 渲染节拍：一条逻辑帧会被拆成多条 VideoFrame，如果来一块就整窗重画一次，
    // 一次全屏刷新就要白干 N 遍。这里把 8ms 内的脏块合并成一次重绘。
    let mut last_render = Instant::now() - RENDER_INTERVAL;

    while !shared.quit.load(Ordering::Relaxed) {
        let mut events = 0usize;
        loop {
            let event = match ui.conn.poll_for_event() {
                Ok(Some(ev)) => ev,
                Ok(None) => break,
                Err(e) => return Err(format!("poll_for_event: {e}")),
            };
            events += 1;
            if handle_event(ui, &event, shared)? {
                shared.quit.store(true, Ordering::Relaxed);
            }
        }

        // 远端尺寸已知后按宽高比调一次窗口
        if !resized {
            if let Some((rw, rh)) = shared.remote_size() {
                if rw > 0 && rh > 0 {
                    let want_h = (u32::from(cfg.width) * rh / rw).max(1) as u16;
                    if want_h != ui.win_h {
                        let aux = ConfigureWindowAux::new()
                            .width(u32::from(cfg.width))
                            .height(u32::from(want_h));
                        let _ = ui.conn.configure_window(ui.window, &aux);
                        let _ = ui.conn.flush();
                        ui.set_window_size(cfg.width as u16, want_h);
                    }
                    resized = true;
                    log::info!("窗口按远端比例调整为 {}x{}", cfg.width, want_h);
                }
            }
        }

        // 脏帧渲染（按节拍，顺带把同一帧的多条分片合并成一次重绘）
        let mut rendered = false;
        if last_render.elapsed() >= RENDER_INTERVAL && ui.render_if_dirty(shared)? {
            last_render = Instant::now();
            rendered = true;
            first_render.get_or_insert_with(Instant::now);
        }

        // 快照放在渲染分支外面：桌面静止时不会再进 render 分支，靠渲染触发会漏写。
        // 整帧是分多条 VideoFrame 发的，第一块到手就截图会只截到一条；等 1.5 秒再写。
        if let Some(path) = cfg.snapshot.as_deref() {
            if !snapshot_done {
                if let Some(first) = first_render {
                    if first.elapsed() >= Duration::from_millis(1500) {
                        snapshot_done = true;
                        match write_ppm(path, &ui.view, ui.win_w, ui.win_h) {
                            Ok(()) => log::info!("窗口内容已写到 {path}"),
                            Err(e) => log::warn!("写快照失败: {e}"),
                        }
                    }
                }
            }
        }

        // 标题里显示当前路径
        let title = lock(&shared.title);
        if *title != ui.shown_title {
            ui.shown_title.clone_from(&title);
            let _ = ui.conn.change_property8(PropMode::REPLACE, ui.window, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes());
            let _ = ui.conn.change_property8(PropMode::REPLACE, ui.window, ui.net_wm_name, ui.utf8_string, title.as_bytes());
            let _ = ui.conn.flush();
        }

        drop(title);

        // 每秒 stats
        if cfg.stats && last_stats.elapsed() >= Duration::from_secs(1) {
            let frames = shared.frames.load(Ordering::Relaxed);
            let blocks = shared.decoded_blocks.load(Ordering::Relaxed);
            let video = shared.video_frames.load(Ordering::Relaxed);
            let bytes = shared.recv_bytes.load(Ordering::Relaxed);
            let dt = last_stats.elapsed().as_secs_f64();
            let dframes = frames.saturating_sub(stat_frames);
            let dblocks = blocks.saturating_sub(stat_blocks);
            let dvideo = video.saturating_sub(stat_video);
            let dbytes = bytes.saturating_sub(stat_bytes);
            let decode_n = shared.decode_n.swap(0, Ordering::Relaxed);
            let decode_us = shared.decode_us.swap(0, Ordering::Relaxed);
            let render_n = shared.render_n.swap(0, Ordering::Relaxed);
            let render_us = shared.render_us.swap(0, Ordering::Relaxed);
            let decode_ms = if decode_n > 0 {
                decode_us as f64 / decode_n as f64 / 1000.0
            } else {
                0.0
            };
            let render_ms = if render_n > 0 {
                render_us as f64 / render_n as f64 / 1000.0
            } else {
                0.0
            };
            let mode = if shared.video_mode.load(Ordering::Relaxed) {
                "video"
            } else {
                "blocks"
            };
            println!(
                "fps={:.0} recv_kbps={:.1} decoded_blocks={} mode={} video_fps={:.1} rtt_ms={:.2} path={} udp_rtt={:.1} udp_loss={} udp_drop={} window={}x{} decode_ms={:.2} render_ms={:.2} reconnects={} acks={} stalled={} render_fps={:.0} proto={} media_id={} v2_patch={} v2_late={} v2_fec={} v2_fb={} v2_kf={}",
                dframes as f64 / dt,
                dbytes as f64 * 8.0 / 1000.0 / dt,
                dblocks,
                mode,
                dvideo as f64 / dt,
                shared.rtt_micros.load(Ordering::Relaxed) as f64 / 1000.0,
                shared.path(),
                shared.udp_rtt_x10.load(Ordering::Relaxed) as f64 / 10.0,
                shared.udp_loss.load(Ordering::Relaxed),
                shared.udp_drop.load(Ordering::Relaxed),
                ui.win_w,
                ui.win_h,
                decode_ms,
                render_ms,
                shared.reconnect_count.load(Ordering::Relaxed),
                shared.acks_sent.load(Ordering::Relaxed),
                shared.stalled.load(Ordering::Relaxed),
                render_n as f64 / dt,
                shared.proto.load(Ordering::Relaxed),
                shared.media_id.load(Ordering::Relaxed),
                shared.v2_patch_frames.load(Ordering::Relaxed),
                shared.v2_late_drop.load(Ordering::Relaxed),
                shared.v2_fec_recovered.load(Ordering::Relaxed),
                shared.v2_feedback_sent.load(Ordering::Relaxed),
                shared.v2_keyframe_requests.load(Ordering::Relaxed)
            );
            let _ = std::io::stdout().flush();
            last_stats = Instant::now();
            stat_frames = frames;
            stat_blocks = blocks;
            stat_video = video;
            stat_bytes = bytes;
        }

        // 空闲降频：桌面不动、没有事件、画布也不脏时没必要 1000Hz 轮询
        let idle = !rendered && events == 0 && !shared.canvas_dirty();
        std::thread::sleep(if idle {
            Duration::from_millis(8)
        } else {
            Duration::from_millis(1)
        });
    }
    // 退出前把按下的键抬起，别把远端留在"按着某个键"的状态
    release_all_keys(ui, shared);
    Ok(())
}

/// 处理一个 X11 事件；返回 true 表示要关窗口。
fn handle_event(ui: &mut Ui, event: &Event, shared: &Arc<Shared>) -> Result<bool, String> {
    match event {
        Event::Expose(ev) => {
            if ev.count == 0 {
                // 暴露区域可能被 WM 擦掉：先按整窗缓冲补一次，再让渲染器重画脏区
                ui.put_view()?;
            }
        }
        Event::ConfigureNotify(ev) => {
            if ev.width != ui.win_w || ev.height != ui.win_h {
                ui.set_window_size(ev.width, ev.height);
                // 窗口尺寸变了必须整窗重画（缩放映射也一起失效了），
                // 交给渲染节拍统一做，避免这里同步 put 一次又立刻被覆盖。
                shared.mark_canvas_full();
            }
        }
        Event::KeyPress(ev) => {
            send_key(ui, shared, ev.detail, true)?;
        }
        Event::KeyRelease(ev) => {
            send_key(ui, shared, ev.detail, false)?;
        }
        Event::ButtonPress(ev) => {
            send_button(ui, shared, ev.detail, ev.event_x, ev.event_y, true)?;
        }
        Event::ButtonRelease(ev) => {
            send_button(ui, shared, ev.detail, ev.event_x, ev.event_y, false)?;
        }
        Event::MotionNotify(ev) => {
            let (rx, ry) = map_pointer(ui, shared, i32::from(ev.event_x), i32::from(ev.event_y));
            shared.send(Message::Input(InputEvent::MouseMove { x: rx, y: ry }).encode());
        }
        Event::FocusOut(_) => {
            // 失焦后 X 不再送 KeyRelease：不补发的话远端会卡住修饰键
            release_all_keys(ui, shared);
        }
        Event::ClientMessage(ev) => {
            if ev.type_ == ui.wm_protocols && ev.data.as_data32()[0] == ui.wm_delete {
                log::info!("窗口关闭请求");
                release_all_keys(ui, shared);
                return Ok(true);
            }
        }
        _ => {}
    }
    Ok(false)
}

/// 窗口坐标 → 被控端像素（等比映射 + clamp）。
fn map_pointer(ui: &Ui, shared: &Arc<Shared>, x: i32, y: i32) -> (i32, i32) {
    let Some((rw, rh)) = shared.remote_size() else {
        return (0, 0);
    };
    let ww = i64::from(ui.win_w.max(1));
    let wh = i64::from(ui.win_h.max(1));
    let rx = (i64::from(x) * i64::from(rw) / ww).clamp(0, i64::from(rw.saturating_sub(1)));
    let ry = (i64::from(y) * i64::from(rh) / wh).clamp(0, i64::from(rh.saturating_sub(1)));
    (rx as i32, ry as i32)
}

fn send_key(ui: &mut Ui, shared: &Arc<Shared>, keycode: u8, down: bool) -> Result<bool, String> {
    let Some((scancode, extended)) = ui.keymap.get(&keycode).copied() else {
        log::debug!("未知 keycode={keycode}，忽略");
        return Ok(false);
    };
    if down {
        ui.pressed.insert(keycode, (scancode, extended));
    } else {
        ui.pressed.remove(&keycode);
    }
    shared.send(
        Message::Input(InputEvent::Key {
            scancode,
            down,
            extended,
        })
        .encode(),
    );
    Ok(false)
}

/// 把当前按下的键全部抬起。
///
/// 窗口失焦（Alt+Tab、点别的窗口）时 X 不会再送 KeyRelease，远端就会一直按着
/// Shift/Ctrl；用户切回来打字时输入全被修饰键污染。退出时同理。
fn release_all_keys(ui: &mut Ui, shared: &Arc<Shared>) {
    if ui.pressed.is_empty() {
        return;
    }
    let held: Vec<(u16, bool)> = ui.pressed.drain().map(|(_, m)| m).collect();
    let n = held.len();
    for (scancode, extended) in held {
        shared.send(
            Message::Input(InputEvent::Key {
                scancode,
                down: false,
                extended,
            })
            .encode(),
        );
    }
    log::debug!("失焦/退出：已释放 {n} 个按下的键");
}

fn send_button(
    ui: &mut Ui,
    shared: &Arc<Shared>,
    button: u8,
    x: i16,
    y: i16,
    down: bool,
) -> Result<bool, String> {
    let (rx, ry) = map_pointer(ui, shared, i32::from(x), i32::from(y));
    match button {
        1 | 2 | 3 => {
            // proto：LEFT=0 / RIGHT=1 / MIDDLE=2
            let proto_button = match button {
                1 => 0,
                3 => 1,
                _ => 2,
            };
            shared.send(
                Message::Input(InputEvent::MouseButton {
                    button: proto_button,
                    down,
                    x: rx,
                    y: ry,
                })
                .encode(),
            );
        }
        4 | 5 => {
            if down {
                let dy = if button == 4 { 1 } else { -1 };
                shared.send(
                    Message::Input(InputEvent::Wheel { dx: 0, dy, x: rx, y: ry }).encode(),
                );
            }
        }
        6 | 7 => {
            if down {
                let dx = if button == 7 { 1 } else { -1 };
                shared.send(
                    Message::Input(InputEvent::Wheel { dx, dy: 0, x: rx, y: ry }).encode(),
                );
            }
        }
        other => log::debug!("忽略鼠标按键 {other}"),
    }
    Ok(false)
}

/// keycode → (scancode, extended)：keysym 查表，查不到退回 keycode-8。
fn build_keymap(conn: &RustConnection) -> Result<HashMap<u8, (u16, bool)>, String> {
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
    let mut map = HashMap::new();
    for (i, chunk) in reply.keysyms.chunks(per).enumerate() {
        let keycode = first.wrapping_add(i as u8);
        let Some(keysym) = chunk.iter().copied().find(|k| *k != 0) else {
            continue;
        };
        if let Some(mapped) = keysym_to_scancode(keysym) {
            map.insert(keycode, mapped);
        } else if (8..=0x58).contains(&keycode) {
            map.insert(keycode, (u16::from(keycode) - 8, false));
        }
    }
    Ok(map)
}

/// X11 keysym → PC（set 1）scancode + 是否 extended。
fn keysym_to_scancode(keysym: u32) -> Option<(u16, bool)> {
    if let Ok(ch) = u8::try_from(keysym) {
        if let Some(sc) = ascii_scancode(ch) {
            return Some((sc, false));
        }
    }
    let mapped = match keysym {
        0xff08 => (0x0E_u16, false),
        0xff09 => (0x0F, false),
        0xff0d => (0x1C, false),
        0xff1b => (0x01, false),
        0xffff => (0x53, true),
        0xff50 => (0x47, true),
        0xff51 => (0x4B, true),
        0xff52 => (0x48, true),
        0xff53 => (0x4D, true),
        0xff54 => (0x50, true),
        0xff55 => (0x49, true),
        0xff56 => (0x51, true),
        0xff57 => (0x4F, true),
        0xff63 => (0x52, true),
        0xffe1 => (0x2A, false),
        0xffe2 => (0x36, false),
        0xffe3 => (0x1D, false),
        0xffe4 => (0x1D, true),
        0xffe5 => (0x3A, false),
        0xffe9 => (0x38, false),
        0xffea => (0x38, true),
        0xffeb => (0x5B, true),
        0xffec => (0x5C, true),
        0xff67 => (0x5D, true),
        0xff7f => (0x45, false),
        0xff14 => (0x46, false),
        0xff8d => (0x1C, true),
        // 小键盘：数字/运算键在 Windows 上是独立扫描码，缺了这些远端按不了小键盘
        0xffb0 => (0x52, false), // KP_0
        0xffb1 => (0x4F, false), // KP_1
        0xffb2 => (0x50, false), // KP_2
        0xffb3 => (0x51, false), // KP_3
        0xffb4 => (0x4B, false), // KP_4
        0xffb5 => (0x4C, false), // KP_5
        0xffb6 => (0x4D, false), // KP_6
        0xffb7 => (0x47, false), // KP_7
        0xffb8 => (0x48, false), // KP_8
        0xffb9 => (0x49, false), // KP_9
        0xffae => (0x53, false), // KP_Decimal
        0xffaf => (0x35, true),  // KP_Divide
        0xffaa => (0x37, true),  // KP_Multiply
        0xffad => (0x4A, false), // KP_Subtract
        0xffab => (0x4E, false), // KP_Add
        0xff61 => (0x37, true),  // Print
        _ => {
            // F1..F12：0x3B..0x44 连续，但 F11/F12 在 set 1 里跳到 0x57/0x58。
            // 旧写法用 0x3B+idx 一律外推，F11/F12 会变成 NumLock/ScrollLock。
            if (0xffbe..=0xffc9).contains(&keysym) {
                let idx = (keysym - 0xffbe) as u16;
                return Some((if idx < 10 { 0x3B + idx } else { 0x57 + (idx - 10) }, false));
            }
            return None;
        }
    };
    Some(mapped)
}

/// 可打印 ASCII → PC scancode（shifted 字符落到同一物理键）。
fn ascii_scancode(ch: u8) -> Option<u16> {
    let c = ch.to_ascii_uppercase();
    let sc = match c {
        b'Q' => 0x10,
        b'W' => 0x11,
        b'E' => 0x12,
        b'R' => 0x13,
        b'T' => 0x14,
        b'Y' => 0x15,
        b'U' => 0x16,
        b'I' => 0x17,
        b'O' => 0x18,
        b'P' => 0x19,
        b'A' => 0x1E,
        b'S' => 0x1F,
        b'D' => 0x20,
        b'F' => 0x21,
        b'G' => 0x22,
        b'H' => 0x23,
        b'J' => 0x24,
        b'K' => 0x25,
        b'L' => 0x26,
        b'Z' => 0x2C,
        b'X' => 0x2D,
        b'C' => 0x2E,
        b'V' => 0x2F,
        b'B' => 0x30,
        b'N' => 0x31,
        b'M' => 0x32,
        b'1' | b'!' => 0x02,
        b'2' | b'@' => 0x03,
        b'3' | b'#' => 0x04,
        b'4' | b'$' => 0x05,
        b'5' | b'%' => 0x06,
        b'6' | b'^' => 0x07,
        b'7' | b'&' => 0x08,
        b'8' | b'*' => 0x09,
        b'9' | b'(' => 0x0A,
        b'0' | b')' => 0x0B,
        b'-' | b'_' => 0x0C,
        b'=' | b'+' => 0x0D,
        b'[' | b'{' => 0x1A,
        b']' | b'}' => 0x1B,
        b';' | b':' => 0x27,
        0x27 | 0x22 => 0x28,
        0x60 | 0x7E => 0x29,
        0x5C | 0x7C => 0x2B,
        b',' | b'<' => 0x33,
        b'.' | b'>' => 0x34,
        b'/' | b'?' => 0x35,
        b' ' => 0x39,
        0x09 => 0x0F,
        0x0A | 0x0D => 0x1C,

        _ => return None,
    };
    Some(sc)
}

/// 把窗口缓冲（BGRA）写成 PPM(P6)，方便验收时拉回来看。
fn write_ppm(path: &str, view: &[u8], w: u16, h: u16) -> Result<(), String> {
    let mut out = Vec::with_capacity(usize::from(w) * usize::from(h) * 3 + 32);
    out.extend_from_slice(b"P6\n");
    out.extend_from_slice(format!("{w} {h}\n255\n").as_bytes());
    for px in view.chunks_exact(4) {
        out.push(px[2]);
        out.push(px[1]);
        out.push(px[0]);
    }
    let mut f = std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?;
    f.write_all(&out).map_err(|e| format!("写 {path} 失败: {e}"))
}

// ---------------------------------------------------------------- main

fn handle_managed_control(shared: &Shared, title: &str, line: &str) {
    if line == "ended" {
        shared.ended.store(true, Ordering::Release);
        *lock(&shared.out) = None;
        *lock(&shared.title) = format!("{title} — 对方已结束会话");
        return;
    }

    let mut fields = line.split_ascii_whitespace();
    if let (Some("select-display"), Some(generation), Some(index), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    {
        if let (Ok(generation), Ok(index)) = (generation.parse(), index.parse()) {
            shared.select_display(generation, index);
        }
        return;
    }

    let mut fields = line.split_ascii_whitespace();
    if let (Some("select-window"), Some(generation), Some(id), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    {
        if let (Ok(generation), Ok(id)) = (generation.parse(), id.parse()) {
            shared.select_window(generation, id);
        }
    }
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cfg = match parse_args() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("lrc-client-linux: {e}");
            print!("{USAGE}");
            std::process::exit(2);
        }
    };
    log::info!(
        "启动：connect={:?} signal={:?} room={} p2p={:?} stats={}",
        cfg.connect,
        cfg.signal,
        cfg.room,
        cfg.p2p,
        cfg.stats
    );
    let shared = Arc::new(Shared::new(cfg.title.clone()));

    let managed = cfg.session_id.is_some();
    if managed {
        let shared = shared.clone();
        let title = cfg.title.clone();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                handle_managed_control(&shared, &title, &line);
            }
            // A closed control pipe means the owning panel has exited.
            shared.quit.store(true, Ordering::Release);
        });
    }
    let net_cfg = cfg.clone();
    let net_shared = shared.clone();
    let spawned = std::thread::Builder::new()
        .name(String::from("lrc-client-net"))
        .spawn(move || supervise(net_cfg, net_shared));
    if let Err(e) = spawned {
        eprintln!("lrc-client-linux: 网络线程启动失败: {e}");
        std::process::exit(1);
    }

    if let Err(e) = run_ui(cfg, shared.clone()) {
        log::error!("界面退出：{e}");
        shared.quit.store(true, Ordering::Relaxed);
        std::process::exit(1);
    }
    shared.quit.store(true, Ordering::Relaxed);
    if managed {
        println!("closed");
    }
    log::info!("窗口已关闭，退出");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn select_window_only_accepts_advertised_ids() {
        let shared = Shared::new("test".into());
        let (tx, rx) = channel();
        assert!(shared.open_session(tx, 1));
        let list = vec![WindowInfo {
            id: 7,
            x: 10,
            y: 20,
            width: 800,
            height: 600,
            flags: 0,
            title: "编辑器".into(),
        }];
        assert_eq!(shared.set_window_list(&list), Some(1));
        assert!(!shared.select_window(1, 8), "列表里没有的 id 必须拒绝");
        assert!(!shared.select_window(2, 7), "generation 不匹配必须拒绝");
        assert!(shared.select_window(1, 7));
        assert!(matches!(
            Message::decode(&rx.try_recv().unwrap().into_bytes()),
            Ok(Message::SelectWindow(_))
        ));
        // 回桌面与刷新哨兵总是允许
        assert!(shared.select_window(1, WINDOW_DESKTOP));
        assert!(shared.select_window(1, WINDOW_REFRESH));
    }

    #[test]
    fn view_only_drops_input_at_the_send_choke_point() {
        let shared = Shared::new("test".into());
        let (tx, _rx) = channel();
        assert!(shared.open_session(tx, 1));

        let host = Caps {
            features: feature_bits::VIEW_ONLY,
            ..Caps::default()
        };
        shared.set_caps(NegotiatedCaps::intersect(local_caps(), host));
        assert!(!shared.send(vec![MSG_INPUT_EVENT, 0]), "VIEW_ONLY 必须丢弃输入");
        assert!(shared.send(Message::RequestFull.encode()), "非输入消息照常发送");

        // 没有 VIEW_ONLY 时输入正常放行。
        let plain = Shared::new("test".into());
        let (tx, _rx) = channel();
        assert!(plain.open_session(tx, 1));
        plain.set_caps(NegotiatedCaps::intersect(local_caps(), Caps::default()));
        assert!(plain.send(vec![MSG_INPUT_EVENT, 0]));
    }

    #[test]
    fn client_declares_h264_and_hevc_but_not_window_or_audio() {
        let caps = local_caps();
        assert_eq!(caps.codec_mask & codec_bits::H264, codec_bits::H264);
        assert_eq!(caps.codec_mask & codec_bits::HEVC, codec_bits::HEVC);
        assert!(caps.supports(feature_bits::WINDOW_MODE));
        assert!(!caps.supports(feature_bits::AUDIO_OPUS));
    }

    #[test]
    fn managed_display_selection_requires_current_advertisement() {
        let shared = Shared::new("test".into());
        let display = DisplayInfo {
            index: 3,
            width: 1920,
            height: 1080,
            origin_x: 0,
            origin_y: 0,
            primary: false,
        };
        let (tx, rx) = channel();
        assert!(shared.open_session(tx, 1));
        handle_managed_control(&shared, "test", "select-display 1 3");
        assert!(rx.try_recv().is_err());
        assert_eq!(shared.set_display_list(&[display]), Some(1));
        for invalid in [
            "select-display 1 0",
            "select-display 1 256",
            "select-display 1 3 extra",
        ] {
            handle_managed_control(&shared, "test", invalid);
        }
        assert!(rx.try_recv().is_err());
        handle_managed_control(&shared, "test", "select-display 1 3");
        assert!(matches!(
            Message::decode(&rx.try_recv().unwrap().into_bytes()),
            Ok(Message::SelectDisplay(SelectDisplay { index: 3 }))
        ));

        assert_eq!(shared.set_display_list(&[]), Some(1));
        handle_managed_control(&shared, "test", "select-display 1 3");
        assert!(rx.try_recv().is_err());

        *lock(&shared.out) = None;
        let (tx, rx) = channel();
        assert!(shared.open_session(tx, 2));
        assert_eq!(shared.set_display_list(&[display]), Some(2));
        handle_managed_control(&shared, "test", "select-display 1 3");
        assert!(rx.try_recv().is_err());
        handle_managed_control(&shared, "test", "select-display 2 3");
        assert!(matches!(
            Message::decode(&rx.try_recv().unwrap().into_bytes()),
            Ok(Message::SelectDisplay(SelectDisplay { index: 3 }))
        ));

        handle_managed_control(&shared, "test", "ended");
        assert!(!shared.is_connected());
        assert!(shared.ended.load(Ordering::Acquire));
        assert!(!shared.open_session(channel().0, 3));
    }

    #[test]
    fn p2p_mode_parsing_is_shared_and_strict() {
        assert_eq!(parse_p2p_mode("auto"), Some(P2pMode::Auto));
        assert_eq!(parse_p2p_mode(" DIRECT "), Some(P2pMode::Direct));
        assert_eq!(parse_p2p_mode("relay"), Some(P2pMode::Relay));
        assert_eq!(parse_p2p_mode("off"), Some(P2pMode::Off));
        assert_eq!(parse_p2p_mode("maybe"), None);
    }

    #[test]
    fn attempt_order_prefers_previous_path() {
        assert_eq!(attempt_order(false, PathKind::Udp), vec![PathKind::Tcp]);
        assert_eq!(
            attempt_order(true, PathKind::Udp),
            vec![PathKind::Udp, PathKind::Tcp]
        );
        assert_eq!(
            attempt_order(true, PathKind::Tcp),
            vec![PathKind::Tcp, PathKind::Udp]
        );
    }

    #[test]
    fn live_udp_transport_survives_delayed_application_pongs() {
        use lrc_udp::{PeerMode, UdpConn};
        use std::net::UdpSocket;

        let local = UdpSocket::bind("127.0.0.1:0").unwrap();
        let remote = UdpSocket::bind("127.0.0.1:0").unwrap();
        let local_addr = local.local_addr().unwrap();
        let remote_addr = remote.local_addr().unwrap();
        let (writer, mut reader) =
            link::from_udp(UdpConn::new(local, remote_addr, PeerMode::Direct).unwrap());
        let host = UdpConn::new(remote, local_addr, PeerMode::Direct).unwrap();
        let (tx, rx) = channel();
        let shared = Arc::new(Shared::new("test".into()));
        assert!(shared.open_session(tx.clone(), 1));
        spawn_writer(writer, rx);
        spawn_control(shared.clone());
        let viewer = std::thread::spawn(move || {
            let result = session_loop(&mut reader, &shared, &tx, true, Vec::new());
            *lock(&shared.out) = None;
            result
        });

        // Drive raw UDP keepalives but withhold app Pongs beyond the old deadline.
        let mut input = Vec::new();
        let mut pings = 0;
        let until = Instant::now() + Duration::from_secs(7);
        while Instant::now() < until {
            if host
                .recv_timeout(&mut input, Duration::from_millis(50))
                .unwrap()
                .is_some()
                && matches!(Message::decode(&input), Ok(Message::Ping(_)))
            {
                pings += 1;
            }
        }
        host.send(&Message::SessionEnded.encode()).unwrap();
        assert!(matches!(viewer.join().unwrap(), SessionEnd::Ended));
        assert!(pings >= 3, "only {pings} application pings were sent");
    }

    #[test]
    fn keymap_maps_common_keys() {
        assert_eq!(ascii_scancode(b'q'), Some(0x10));
        assert_eq!(ascii_scancode(b'A'), Some(0x1E));
        assert_eq!(ascii_scancode(b'1'), Some(0x02));
        assert_eq!(ascii_scancode(b' '), Some(0x39));
        assert_eq!(keysym_to_scancode(u32::from(b'z')), Some((0x2C, false)));
        assert_eq!(keysym_to_scancode(0xff51), Some((0x4B, true)));
        assert_eq!(keysym_to_scancode(0xffbe), Some((0x3B, false)));
        assert_eq!(keysym_to_scancode(0xffe3), Some((0x1D, false)));
        assert!(keysym_to_scancode(0x1234_5678).is_none());
    }

    #[test]
    fn function_keys_do_not_collide_with_numlock() {
        // F1..F10 连续；F11/F12 在 set 1 里是 0x57/0x58
        assert_eq!(keysym_to_scancode(0xffc2), Some((0x3B + 4, false))); // F5
        assert_eq!(keysym_to_scancode(0xffc7), Some((0x44, false))); // F10
        assert_eq!(keysym_to_scancode(0xffc8), Some((0x57, false))); // F11
        assert_eq!(keysym_to_scancode(0xffc9), Some((0x58, false))); // F12
        // 这两个不能是 NumLock(0x45)/ScrollLock(0x46)
        assert_ne!(keysym_to_scancode(0xffc8), Some((0x45, false)));
        assert_ne!(keysym_to_scancode(0xffc9), Some((0x46, false)));
    }

    #[test]
    fn dirty_rect_union_covers_changed_blocks() {
        let a = DirtyRect {
            x0: 64,
            y0: 64,
            x1: 128,
            y1: 128,
        };
        let b = DirtyRect {
            x0: 1920 - 64,
            y0: 0,
            x1: 1920,
            y1: 64,
        };
        let u = a.union(b);
        assert_eq!((u.x0, u.y0, u.x1, u.y1), (64, 0, 1920, 128));
        assert!(!u.is_empty());
        // 整屏矩形吞掉任何子矩形
        let small = DirtyRect {
            x0: 1,
            y0: 1,
            x1: 3,
            y1: 3,
        };
        assert_eq!(DirtyRect::full(4, 4).union(small), DirtyRect::full(4, 4));
    }

    #[test]
    fn canvas_marks_full_after_size_change() {
        let mut c = Canvas {
            width: 1920,
            height: 1080,
            bgra: vec![0; 16],
            dirty: false,
            dirty_rect: None,
            dirty_full: false,
        };
        c.mark(DirtyRect {
            x0: 0,
            y0: 0,
            x1: 64,
            y1: 64,
        });
        assert_eq!(
            c.take_dirty(),
            Some(DirtyRect {
                x0: 0,
                y0: 0,
                x1: 64,
                y1: 64
            })
        );
        assert!(!c.dirty);

        // 整屏脏之后再局部脏，仍然按整屏算（不能被缩回局部）
        c.mark_full();
        c.mark(DirtyRect {
            x0: 0,
            y0: 0,
            x1: 64,
            y1: 64,
        });
        assert_eq!(c.take_dirty(), None);
    }

    #[test]
    fn dirty_rect_maps_to_window_without_seams() {
        // 缩小：1920 → 1280
        let dx0 = map_coord(0, 1920, 1280, false);
        let dx1 = map_coord(1920, 1920, 1280, true);
        assert_eq!((dx0, dx1), (0, 1280));
        // 最后一块（1856..1920）必须贴到窗口右边界，不能空一列
        let last = map_coord(1856, 1920, 1280, false);
        let last_end = map_coord(1920, 1920, 1280, true);
        assert_eq!(last_end, 1280);
        assert!(last < last_end);

        // 放大：1920 → 2560，右边界不越界
        assert_eq!(map_coord(1920, 1920, 2560, true), 2560);
        // 1:1
        assert_eq!(map_coord(1080, 1080, 1080, true), 1080);
        // 退化输入
        assert_eq!(map_coord(10, 0, 1280, false), 0);
        assert_eq!(map_coord(10, 1920, 0, false), 0);
    }

    #[test]
    fn keypad_keys_are_mapped() {
        assert_eq!(keysym_to_scancode(0xffb0), Some((0x52, false))); // KP_0
        assert_eq!(keysym_to_scancode(0xffb5), Some((0x4C, false))); // KP_5
        assert_eq!(keysym_to_scancode(0xffb9), Some((0x49, false))); // KP_9
        assert_eq!(keysym_to_scancode(0xffab), Some((0x4E, false))); // KP_Add
        assert_eq!(keysym_to_scancode(0xffad), Some((0x4A, false))); // KP_Subtract
        assert_eq!(keysym_to_scancode(0xffaa), Some((0x37, true))); // KP_Multiply(ext)
        // 小键盘回车 vs 主键盘回车
        assert_eq!(keysym_to_scancode(0xff8d), Some((0x1C, true)));
        assert_eq!(keysym_to_scancode(0xff0d), Some((0x1C, false)));
    }

    #[test]
    fn block_rect_clips_edges() {
        let grid = Grid {
            block_size: 64,
            blocks_x: 30,
            blocks_y: 17,
        };
        let r = block_rect(&grid, 0, 1920, 1080).expect("rect");
        assert_eq!((r.x, r.y, r.w, r.h), (0, 0, 64, 64));
        let idx = 16 * 30 + 29;
        let r = block_rect(&grid, idx, 1920, 1080).expect("rect");
        assert_eq!((r.x, r.y, r.w, r.h), (1856, 1024, 64, 56));
        assert!(block_rect(&grid, 17 * 30, 1920, 1080).is_none());
    }

    #[test]
    fn frame_seq_gap_detects_missing_and_wraps() {
        assert!(!frame_seq_gap(0, 1));
        assert!(!frame_seq_gap(41, 42));
        // 同一帧拆成多条消息（块模式大帧分片）seq 相同，不是缺口。
        assert!(!frame_seq_gap(41, 41));
        assert!(frame_seq_gap(41, 43));
        assert!(frame_seq_gap(42, 41));
        // u32 回绕：MAX -> 0 算连续，MAX -> 1 才是缺口
        assert!(!frame_seq_gap(u32::MAX, 0));
        assert!(!frame_seq_gap(u32::MAX - 1, u32::MAX));
        assert!(frame_seq_gap(u32::MAX, 1));
    }

    #[test]
    fn keyframe_requests_are_rate_limited() {
        let now = Instant::now();
        let min = Duration::from_millis(500);
        assert!(keyframe_request_due(None, now, min), "首帧必须放行");
        assert!(
            !keyframe_request_due(Some(now - Duration::from_millis(200)), now, min),
            "500ms 内应丢弃重复请求"
        );
        assert!(
            keyframe_request_due(Some(now - Duration::from_millis(600)), now, min),
            "超过间隔后应允许再次请求"
        );
    }

    #[test]
    fn video_drop_ms_parsing_clamps_and_disables() {
        assert_eq!(parse_video_drop_ms(None), Some(Duration::from_millis(250)));
        assert_eq!(
            parse_video_drop_ms(Some("abc")),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            parse_video_drop_ms(Some("")),
            Some(Duration::from_millis(250))
        );
        // 0 = 关闭
        assert_eq!(parse_video_drop_ms(Some("0")), None);
        // 合法值带空白也能解析
        assert_eq!(
            parse_video_drop_ms(Some(" 120 ")),
            Some(Duration::from_millis(120))
        );
        // 越界夹到 50..=2000
        assert_eq!(
            parse_video_drop_ms(Some("10")),
            Some(Duration::from_millis(50))
        );
        assert_eq!(
            parse_video_drop_ms(Some("999999")),
            Some(Duration::from_millis(2000))
        );
    }

    #[test]
    fn gap_recovery_requests_full_only_in_block_mode_and_rate_limits() {
        let shared = Shared::new("test".into());
        let (tx, rx) = channel();
        let mut last = None;
        let mut recover = None;
        // 第一条只记录序号，不请求
        note_frame_seq(&shared, &tx, &mut last, &mut recover, 7);
        assert!(rx.try_recv().is_err());
        // 连续序号不请求
        note_frame_seq(&shared, &tx, &mut last, &mut recover, 8);
        assert!(rx.try_recv().is_err());
        // 块模式缺口：请求整帧
        note_frame_seq(&shared, &tx, &mut last, &mut recover, 10);
        assert!(matches!(
            Message::decode(&rx.try_recv().unwrap().into_bytes()),
            Ok(Message::RequestFull)
        ));
        // 500ms 内再出现缺口：限频，不再请求
        note_frame_seq(&shared, &tx, &mut last, &mut recover, 12);
        assert!(rx.try_recv().is_err());
        // 视频模式缺口：不在本路径请求（解码失败路径负责）
        recover = None;
        shared.video_mode.store(true, Ordering::Relaxed);
        note_frame_seq(&shared, &tx, &mut last, &mut recover, 14);
        assert!(rx.try_recv().is_err());
    }
}
