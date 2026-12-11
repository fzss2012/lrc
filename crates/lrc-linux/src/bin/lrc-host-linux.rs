//! Linux 被控端：X11 采集 → 64×64 块哈希差分 → 编码 → 传输；输入回放。
//!
//! 用法（与 Windows 版一致）：
//!   lrc-host-linux --password 1234 [--display :1] [--listen 0.0.0.0:7800]
//!                  [--signal <vps>:7801 --room 1 --p2p auto|relay|direct|off]
//!                  [--monitor DP-1 | --region 1920x1080+0+0]
//!
//! 与 Windows 版 crates/lrc-host 的差别（平台相关部分）：
//! - 采集：lrc_linux::X11Capturer 每次抓整屏，没有脏区通知，靠块哈希自己算增量
//! - 输入：通过 XKB 物理键名将 Windows 扫描码对应到 XTEST keycode，字符输入按 keysym 回放
//! - 多显示器：Windows 版按 DXGI 输出逐屏推；Linux 版是**单个 X root**，
//!   双屏会被合成一张（例如 3840x1080）。只想推一台屏时用 --monitor / --region
//!   裁出那块矩形，ServerHello 报的是这块的尺寸，输入坐标也按这块换算。
//! - 不做：视频通道、音频、光标形状、显示器切换（SelectDisplay 忽略）、自适应控制器

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use lrc_codec::frame::{pixel_offset, BlockEncoder, BlockFrame};
use lrc_proto::{
    auth_reason, clipboard_kind, codec_bits, feature_bits, frame_flags, legacy_peer_caps,
    AuthResult, BlockEntry, Caps, ClientHello, Clipboard, DisplayInfo as ProtoDisplay, Grid,
    InputEvent, Message, NegotiatedCaps, Pong, ServerHello, SessionRoute, VideoFrame,
    PROTO_VERSION_V1,
};
use lrc_transport::link::{self, LinkReader, LinkWriter};
use lrc_window::{RectI, WindowHost};
use lrc_transport::account::{self, Role};
use lrc_transport::managed::{self, Managed};
use lrc_video::{FfmpegEncoder, VideoEncoder};
use lrc_udp::UdpConn;
use sha2::{Digest, Sha256};


// ─────────────────────────── 常量 ───────────────────────────

const BLOCK_SIZE: u16 = 64;
/// 握手阶段单条消息的读超时
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// 写超时：对端不读时不能永久阻塞
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
/// 未确认字节上限（流控）
const MAX_INFLIGHT_BYTES: u64 = 8 * 1024 * 1024;
/// 读线程轮询粒度（TCP/UDP 统一）
const READ_POLL: Duration = Duration::from_millis(200);
/// 节流时单次睡眠上限
const MAX_THROTTLE_SLEEP: Duration = Duration::from_millis(20);
/// 采集连续失败多少次后放弃会话
const MAX_CAPTURE_FAILURES: u32 = 20;
/// 单条 VideoFrame 的 payload 预算（UDP 一个分片约 1.2 KB，32 KB ≈ 26 个分片）
const VIDEO_FRAME_CHUNK_BYTES: usize = 32 * 1024;
/// VideoFrame 固定头：type(1)+seq(4)+flags(1)+base_seq(4)+block_size(2)+blocks_x(2)+blocks_y(2)+count(2)
const VIDEO_FRAME_HEAD_BYTES: usize = 18;
/// 每个块条目的固定开销：idx(4)+codec(1)+len(4)
const BLOCK_ENTRY_BYTES: usize = 9;
/// nonce 长度
const NONCE_LEN: usize = 16;
/// P2P 等对端时间上限
const PEER_WAIT: Duration = Duration::from_secs(60);
/// 打洞超时
const PUNCH_TIMEOUT: Duration = Duration::from_secs(2);

// ─────────────────────────── CLI ───────────────────────────

/// P2P 路径选择（与 Windows 版 path.rs 完全一致的语义）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum P2pMode {
    Auto,
    Off,
    Direct,
    Relay,
}

impl P2pMode {
    fn label(self) -> &'static str {
        match self {
            P2pMode::Auto => "auto",
            P2pMode::Off => "off",
            P2pMode::Direct => "direct",
            P2pMode::Relay => "relay",
        }
    }
}

/// 输入法守卫（docs/LINUX.md 已知问题：IBus 拼音引擎吃掉注入按键）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ImeGuardMode {
    /// 会话期间切到 ASCII 引擎，断开时还原
    Auto,
    /// 完全不碰输入法
    Off,
}

#[derive(Debug, Clone)]
struct Args {
    managed: bool,
    password: String,
    listen: String,
    /// X11 display 名（例如 ":1"）；None = 用环境变量 DISPLAY
    display: Option<String>,
    /// 只推 root 上的一块区域（例如单台 1920x1080 显示器）
    region: Option<lrc_linux::Region>,
    /// 按 RandR 输出名选一台显示器（例如 DP-1）；与 --region 二选一
    monitor: Option<String>,
    /// 视频通道：off 只用块模式；auto 优先 hevc_nvenc；h264 指定 H.264
    video: VidChoice,
    /// 视频目标码率（bit/s）
    video_bitrate: u32,
    /// 视频模式帧率上限
    video_max_fps: u32,
    fps: u32,
    quality: u8,
    stats: bool,
    signal: Option<SocketAddr>,
    room: u32,
    p2p: P2pMode,
    /// 输入法守卫：auto = 会话期间把 IBus 中文引擎切成 ASCII（断开还原）；off = 不碰
    ime_guard: ImeGuardMode,
    /// P2P 模式下等客户端来登记的秒数。
    ///
    /// host 是串行的（一次只服务一条链路）：等 peer 期间 TCP 监听**不 accept**，
    /// 所以同时开了 TCP 兜底时会拖慢 TCP 客户端。要兼顾两种接入就调小这个值。
    peer_wait: u32,
    /// 即使 --p2p direct/relay（正常不监听 TCP）也保留 TCP 监听。
    /// 面板的 SSH 隧道需要转发到本机一个真实监听端口。
    tcp_listen: bool,
}

fn usage() -> &'static str {
    "用法: lrc-host-linux --password <PWD> [--listen IP:PORT] [--display :1] [--fps N] [--quality N]\n                         [--stats] [--signal IP:PORT] [--room N] [--p2p auto|off|direct|relay]\n                         [--peer-wait SECS]\n                         [--monitor <输出名> | --region WxH+X+Y] [--ime-guard auto|off]\n                         [--video off|auto|h264] [--video-bitrate N] [--video-max-fps N]\n                         [--tcp-listen]   # 即使 --p2p direct 也保留 TCP 监听（供面板 SSH 隧道转发）"
}

/// 取一个参数值：支持 --flag value 与 --flag=value 两种写法。
fn take_value(
    it: &mut std::vec::IntoIter<String>,
    inline: Option<String>,
    name: &str,
) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v);
    }
    it.next().ok_or_else(|| format!("{name} 需要一个值"))
}

fn parse_args(argv: Vec<String>) -> Result<Args, String> {
    let mut managed = false;
    let mut password: Option<String> = None;
    let mut listen = String::from("0.0.0.0:7800");
    let mut display: Option<String> = None;
    let mut region: Option<lrc_linux::Region> = None;
    let mut monitor: Option<String> = None;
    let mut video = VidChoice::Auto;
    let mut video_bitrate: u32 = 4_000_000;
    let mut video_max_fps: u32 = 30;
    let mut fps: u32 = 30;
    let mut quality: u8 = 85;
    let mut stats = false;
    let mut signal: Option<SocketAddr> = None;
    let mut room: u32 = 1;
    let mut p2p = P2pMode::Auto;
    let mut peer_wait: u32 = PEER_WAIT.as_secs() as u32;
    let mut tcp_listen = false;
    let mut ime_guard = ImeGuardMode::Auto;

    let mut it = argv.into_iter();
    while let Some(arg) = it.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (arg, None),
        };
        let inline_val = inline.clone();
        match name.as_str() {
            "-h" | "--help" => return Err(String::new()),
            "--stats" => stats = !matches!(inline.as_deref(), Some("0") | Some("false") | Some("no")),
            "--tcp-listen" => {
                tcp_listen = !matches!(inline.as_deref(), Some("0") | Some("false") | Some("no"))
            }
            "--managed" if inline.is_none() => managed = true,
            "--no-stats" => stats = false,
            "--password" => password = Some(take_value(&mut it, inline_val.clone(), &name)?),
            "--listen" => listen = take_value(&mut it, inline_val.clone(), &name)?,
            "--display" => display = Some(normalize_display(&take_value(&mut it, inline_val.clone(), &name)?)),
            "--region" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                region = Some(lrc_linux::Region::parse(&v)?);
            }
            "--monitor" => monitor = Some(take_value(&mut it, inline_val.clone(), &name)?),
            "--video" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                video = match v.as_str() {
                    "off" | "none" | "0" => VidChoice::Off,
                    "auto" => VidChoice::Auto,
                    "h264" => VidChoice::H264,
                    other => {
                        return Err(format!("--video 只支持 off|auto|h264，收到 {other}"))
                    }
                };
            }
            "--video-bitrate" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                let n = v
                    .parse::<u32>()
                    .map_err(|_| format!("--video-bitrate 需要整数（bit/s），收到 {v}"))?;
                if n < 100_000 || n > 100_000_000 {
                    return Err(format!("--video-bitrate 应在 100k..=100M，收到 {n}"));
                }
                video_bitrate = n;
            }
            "--video-max-fps" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                let n = v
                    .parse::<u32>()
                    .map_err(|_| format!("--video-max-fps 需要整数，收到 {v}"))?;
                if n == 0 || n > 240 {
                    return Err(format!("--video-max-fps 应在 1..=240，收到 {n}"));
                }
                video_max_fps = n;
            }
            "--fps" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                fps = v.parse::<u32>().map_err(|_| format!("--fps 需要整数，收到 {v}"))?;
                if fps == 0 || fps > 240 {
                    return Err(format!("--fps 应在 1..=240，收到 {fps}"));
                }
            }
            "--quality" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                let q = v.parse::<u32>().map_err(|_| format!("--quality 需要整数，收到 {v}"))?;
                if q == 0 || q > 100 {
                    return Err(format!("--quality 应在 1..=100，收到 {q}"));
                }
                quality = q as u8;
            }
            "--signal" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                signal = Some(
                    v.parse::<SocketAddr>()
                        .map_err(|_| format!("--signal 需要 IP:PORT，收到 {v}"))?,
                );
            }
            "--room" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                room = v.parse::<u32>().map_err(|_| format!("--room 需要整数，收到 {v}"))?;
            }
            "--peer-wait" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                let n = v
                    .parse::<u32>()
                    .map_err(|_| format!("--peer-wait 需要整数（秒），收到 {v}"))?;
                if n == 0 || n > 3600 {
                    return Err(format!("--peer-wait 应在 1..=3600，收到 {n}"));
                }
                peer_wait = n;
            }
            "--ime-guard" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                ime_guard = match v.as_str() {
                    "auto" | "on" => ImeGuardMode::Auto,
                    "off" | "none" | "0" => ImeGuardMode::Off,
                    other => return Err(format!("--ime-guard 只支持 auto|off，收到 {other}")),
                };
            }
            "--p2p" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                p2p = match v.as_str() {
                    "auto" => P2pMode::Auto,
                    "off" | "none" | "0" => P2pMode::Off,
                    "direct" => P2pMode::Direct,
                    "relay" => P2pMode::Relay,
                    other => return Err(format!("--p2p 只支持 auto|off|direct|relay，收到 {other}")),
                };
            }
            other => return Err(format!("未知参数 {other}")),
        }
    }
    let password = match (managed, password) {
        (true, None) => String::new(),
        (true, Some(_)) => return Err("账号模式不接受设备密码".into()),
        (false, value) => value.filter(|value| !value.is_empty()).ok_or("独立模式需要设备密码")?,
    };
    if region.is_some() && monitor.is_some() {
        return Err("--region 与 --monitor 只能给一个".to_string());
    }
    Ok(Args {
        managed,
        password,
        listen,
        display,
        region,
        monitor,
        video,
        video_bitrate,
        video_max_fps,
        fps,
        quality,
        stats,
        signal,
        room,
        p2p,
        peer_wait,
        tcp_listen,
        ime_guard,
    })
}

/// ":1" / "1" / ":1.0" → 统一成 X11 能用的名字。
fn normalize_display(raw: &str) -> String {
    let s = raw.trim();
    if s.starts_with(':') {
        s.to_string()
    } else if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.') {
        format!(":{s}")
    } else {
        s.to_string()
    }
}

// ─────────────────────────── 入口 ───────────────────────────

fn main() -> std::process::ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let args = match parse_args(std::env::args().skip(1).collect()) {
        Ok(a) => a,
        Err(e) if e.is_empty() => {
            println!("{}", usage());
            return std::process::ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("lrc-host-linux: {e}");
            eprintln!("{}", usage());
            return std::process::ExitCode::from(2);
        }
    };
    if let Some(d) = args.display.as_ref() {
        std::env::set_var("DISPLAY", d);
    }
    match serve(&args) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            log::error!("lrc-host-linux: {e}");
            std::process::ExitCode::from(1)
        }
    }
}

// ─────────────────────────── 链路接入（P2P → TCP） ───────────────────────────

struct AcquiredLink {
    writer: LinkWriter,
    reader: LinkReader,
    path: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fallback {
    Tcp,
    Fatal,
}

fn should_try_p2p(mode: P2pMode, signal: Option<SocketAddr>) -> bool {
    signal.is_some() && mode != P2pMode::Off
}

fn fallback_on_failure(mode: P2pMode) -> Fallback {
    match mode {
        P2pMode::Auto | P2pMode::Off => Fallback::Tcp,
        P2pMode::Direct | P2pMode::Relay => Fallback::Fatal,
    }
}

fn punch_timeout(mode: P2pMode) -> Duration {
    match mode {
        P2pMode::Relay => Duration::ZERO,
        _ => PUNCH_TIMEOUT,
    }
}

fn need_tcp_listener(mode: P2pMode, signal: Option<SocketAddr>) -> bool {
    if !should_try_p2p(mode, signal) {
        return true;
    }
    fallback_on_failure(mode) == Fallback::Tcp
}

fn can_retry(mode: P2pMode) -> bool {
    fallback_on_failure(mode) == Fallback::Tcp
}

/// 接入一条链路。
///
/// 同时开 P2P 和 TCP 兜底时，P2P 的"登记 + 等 peer + 打洞"跑在独立线程里，
/// 主线程阻塞在 TCP accept 上；先到的那条赢，另一条被取消。
/// 这样两种接入方式真正并存，而不是"等 P2P 60 秒期间 TCP 客户端干等"。
fn acquire_link(listener: Option<&TcpListener>, args: &Args) -> Result<AcquiredLink, String> {
    let Some(relay) = args.signal.filter(|_| should_try_p2p(args.p2p, args.signal)) else {
        return accept_tcp(listener);
    };
    // 只开了 P2P、没有 TCP 兜底：直接在当前线程等（没有别的事可做）
    if listener.is_none() {
        return establish_udp(relay, args.room, args.p2p, args.peer_wait, None).map_err(|e| {
            format!("P2P/relay 不可用（{e}），--p2p {} 不降级", args.p2p.label())
        });
    }

    // P2P 与 TCP 并存：P2P 线程 + 主线程 accept，先到的赢
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel::<Result<AcquiredLink, String>>();
    {
        let cancel = Arc::clone(&cancel);
        let p2p = args.p2p;
        let room = args.room;
        let peer_wait = args.peer_wait;
        std::thread::Builder::new()
            .name("lrc-host-linux-p2p".to_string())
            .spawn(move || {
                let r = establish_udp(relay, room, p2p, peer_wait, Some(&cancel));
                let _ = tx.send(r);
            })
            .map_err(|e| format!("启动 P2P 线程失败：{e}"))?;
    }

    // 主线程轮询两条路：P2P 先成功就用它；TCP 先连上就取消 P2P
    let Some(listener) = listener else {
        return Err("内部错误：需要 TCP 监听但没有".to_string());
    };
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("listener set_nonblocking 失败：{e}"))?;
    // P2P 线程发出结果后就退出、通道随之断开：这条告警只打一次。
    // 否则 20ms 一轮的等待会以 50 条/秒写日志（实测 4 天 760 万条、681 MB）。
    let mut p2p_gone = false;
    loop {
        // 1) P2P 有结果了？
        match rx.try_recv() {
            Ok(Ok(l)) => return Ok(l),
            Ok(Err(e)) => match fallback_on_failure(args.p2p) {
                // auto：P2P 挂了还能靠 TCP，继续等
                Fallback::Tcp => log::warn!("P2P/relay 不可用（{e}），继续等 TCP"),
                Fallback::Fatal => {
                    return Err(format!("--p2p {} 要求 P2P 成功：{e}", args.p2p.label()))
                }
            },
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                if !p2p_gone {
                    p2p_gone = true;
                    log::warn!("P2P 线程已退出（不会再有心跳），继续等 TCP");
                }
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => {}
        }
        // 2) TCP 有人连进来？
        match listener.accept() {
            Ok((stream, peer)) => {
                cancel.store(true, Ordering::Relaxed);
                let conn = lrc_transport::Conn::from_tcp(stream)
                    .map_err(|e| format!("from_tcp 失败：{e}"))?;
                let (writer, reader) =
                    link::from_tcp(conn).map_err(|e| format!("拆分流失败：{e}"))?;
                log::info!("TCP 链路就绪：path={} peer={peer}（已取消 P2P 等待）", link::PATH_TCP);
                return Ok(AcquiredLink {
                    writer,
                    reader,
                    path: link::PATH_TCP,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(e) => return Err(format!("accept 失败：{e}")),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn establish_udp(
    relay: SocketAddr,
    room: u32,
    p2p: P2pMode,
    peer_wait: u32,
    cancel: Option<&AtomicBool>,
) -> Result<AcquiredLink, String> {
    log::info!(
        "P2P：向 relay {relay} 登记房间 {room}（--p2p {}，等客户端 {peer_wait}s，打洞超时 {}ms）",
        p2p.label(),
        punch_timeout(p2p).as_millis()
    );
    static NEVER: AtomicBool = AtomicBool::new(false);
    let stop = cancel.unwrap_or(&NEVER);
    let mut waiting_logged = false;
    // 没客户端来的时候 relay 也会返回一个“保活用”的 relay 模式 Established；
    // 直接拿它开会话会白等 6s 握手超时，把单流 host 卡在半死会话里。
    // 所以这里要一直登记/等 peer，直到真的配对成功或 TCP 先到（cancel）。
    loop {
        let established = lrc_relay::establish_cancellable(
            true,
            relay,
            room,
            None,
            Duration::from_secs(u64::from(peer_wait)),
            punch_timeout(p2p),
            stop,
        )
        .map_err(|e| format!("relay 建立失败：{e}"))?;
        if !established.peer_seen() {
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(String::from("TCP 先到，取消 P2P 等待"));
            }
            if !waiting_logged {
                log::info!("P2P：等客户端登记（每 {peer_wait}s 重新登记一次，TCP 兜底仍在监听）");
                waiting_logged = true;
            }
            std::thread::sleep(Duration::from_millis(150));
            continue;
        }
        let peer = established.conn_peer();
        let lrc_relay::Established { socket, mode, .. } = established;
        let path = mode.kind();
        let conn =
            UdpConn::new(socket, peer, mode).map_err(|e| format!("UdpConn::new 失败：{e}"))?;
        log::info!("P2P 链路就绪：path={path} peer={peer}");
        let udp = Arc::new(conn);
        return Ok(AcquiredLink {
            writer: LinkWriter::Udp(Arc::clone(&udp)),
            reader: LinkReader::Udp(udp),
            path,
        });
    }
}

fn accept_tcp(listener: Option<&TcpListener>) -> Result<AcquiredLink, String> {
    let Some(listener) = listener else {
        return Err("需要 TCP 兜底，但本次进程没有绑定监听套接字".to_string());
    };
    log::info!("等待 TCP 客户端连接……");
    let conn = lrc_transport::Conn::accept(listener).map_err(|e| format!("accept 失败：{e}"))?;
    let (writer, reader) = link::from_tcp(conn).map_err(|e| format!("拆分流失败：{e}"))?;
    log::info!("TCP 链路就绪：path={}", link::PATH_TCP);
    Ok(AcquiredLink {
        writer,
        reader,
        path: link::PATH_TCP,
    })
}

fn serve(args: &Args) -> Result<(), String> {
    let need_tcp = need_tcp_listener(args.p2p, args.signal) || args.tcp_listen;
    let listener = if need_tcp {
        Some(
            TcpListener::bind(args.listen.as_str())
                .map_err(|e| format!("绑定 {} 失败：{e}", args.listen))?,
        )
    } else {
        None
    };
    match listener.as_ref() {
        Some(l) => {
            let local = l
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_else(|_| args.listen.clone());
            log::info!(
                "lrc-host-linux 监听 TCP {local}（fps={} quality={} stats={}）",
                args.fps,
                args.quality,
                args.stats
            );
        }
        None => log::info!("lrc-host-linux 不监听 TCP（--p2p {}）", args.p2p.label()),
    }
    match args.signal {
        Some(sig) => log::info!(
            "P2P 打开：信令 {sig}，房间 {}，模式 {}",
            args.room,
            args.p2p.label()
        ),
        None => log::info!("未配置 --signal：只走 TCP"),
    }

    let control = args.managed.then(Managed::start);
    let incoming = if args.managed {
        // Announce readiness only once the configured desktop and capture region exist.
        lrc_linux::display::query().map_err(|e| e.to_string())?;
        resolve_region(args)?;
        Some(managed::managed_links(
            listener.as_ref(),
            args.signal.filter(|_| args.p2p != P2pMode::Off),
            args.room,
            Duration::from_secs(args.peer_wait.into()),
            punch_timeout(args.p2p),
            args.p2p == P2pMode::Direct,
        )?)
    } else {
        None
    };
    let mut served: u64 = 0;
    loop {
        let next = match &incoming {
            Some(rx) => rx
                .recv()
                .map(|(link, slot)| {
                    (
                        AcquiredLink {
                            writer: link.writer,
                            reader: link.reader,
                            path: link.path,
                        },
                        slot,
                    )
                })
                .map_err(|_| "接入线程已退出".to_string()),
            None => acquire_link(listener.as_ref(), args).map(|link| (link, None)),
        };
        let (link, _slot) = match next {
            Ok(l) => l,
            Err(e) => {
                if can_retry(args.p2p) && listener.is_some() {
                    log::warn!("接入失败（{e}），200ms 后重试");
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                return Err(e);
            }
        };
        served += 1;
        let path = link.path;
        log::info!("第 {served} 条链路接入：path={path}");
        if let Err(e) = run(link, args, control.as_deref()) {
            log::error!("会话异常结束：{e}");
        }
        log::info!("第 {served} 条链路结束（path={path}），继续接入");
    }
}

// ─────────────────────────── 鉴权 ───────────────────────────

type HmacSha256 = Hmac<Sha256>;

fn compute_mac(password: &str, nonce_c: &[u8; NONCE_LEN], nonce_s: &[u8; NONCE_LEN]) -> [u8; 32] {
    let mut mac = match HmacSha256::new_from_slice(password.as_bytes()) {
        Ok(m) => m,
        // HMAC 接受任意长度 key；这里不会失败，兜底成零 MAC（必然鉴权失败）
        Err(_) => return [0u8; 32],
    };
    mac.update(nonce_c);
    mac.update(nonce_s);
    let out = mac.finalize().into_bytes();
    let mut mac_bytes = [0u8; 32];
    mac_bytes.copy_from_slice(&out[..32]);
    mac_bytes
}

/// 定时安全比较（避免按字节提前返回泄露信息）。
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 生成 server nonce：进程 pid + 纳秒时间 + 随机化哈希种子 + 计数器，混进 SHA-256。
fn make_nonce(seq: u64) -> [u8; NONCE_LEN] {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id();
    let seed = {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(seq);
        h.write_u128(nanos);
        h.finish()
    };
    let mut buf = [0u8; NONCE_LEN];
    let mut hasher = Sha256::new();
    hasher.update(pid.to_le_bytes());
    hasher.update(nanos.to_le_bytes());
    hasher.update(seq.to_le_bytes());
    hasher.update(seed.to_le_bytes());
    let digest = hasher.finalize();
    buf.copy_from_slice(&digest[..NONCE_LEN]);
    buf
}

// ─────────────────────────── 会话共享状态 ───────────────────────────

struct Shared {
    writer: Mutex<LinkWriter>,
    stop: AtomicBool,
    peer_gone: AtomicBool,
    /// 客户端最近确认的 seq / 已收字节 / 是否有过 ack
    ack_seq: AtomicU32,
    ack_bytes: AtomicU64,
    ack_seen: AtomicBool,
    /// 累计发出的线上字节（含 4 字节长度前缀）
    sent_bytes: AtomicU64,
    /// 客户端请求整帧
    request_full: AtomicBool,
    /// 客户端请求切换显示输出（-1 = 无请求）；采集线程取走后清回 -1
    select_display: AtomicI32,
    /// UDP 链路的 RTT（毫秒 ×10）与丢包（千分比），由读线程发布
    udp_rtt_x10: AtomicU32,
    udp_loss_permille: AtomicU32,
    /// 本次会话是否协商开启窗口模式（决定读线程是否接受 SelectWindow）
    window_mode: AtomicBool,
    /// 客户端请求选择的窗口 id（0=桌面，0xFFFFFFFF=刷新）；采集线程取走后清空
    select_window: Mutex<Option<u32>>,
    /// 客户端请求刷新窗口列表
    window_refresh: AtomicBool,
    /// 剪贴板句柄（会话级；对端推来的文本写它）
    clipboard: Mutex<Option<lrc_linux::clipboard::Handle>>,
}

impl Shared {
    fn new(writer: LinkWriter) -> Self {
        Self {
            writer: Mutex::new(writer),
            stop: AtomicBool::new(false),
            peer_gone: AtomicBool::new(false),
            ack_seq: AtomicU32::new(0),
            ack_bytes: AtomicU64::new(0),
            ack_seen: AtomicBool::new(false),
            sent_bytes: AtomicU64::new(0),
            request_full: AtomicBool::new(false),
            select_display: AtomicI32::new(-1),
            udp_rtt_x10: AtomicU32::new(0),
            udp_loss_permille: AtomicU32::new(0),
            window_mode: AtomicBool::new(false),
            select_window: Mutex::new(None),
            window_refresh: AtomicBool::new(false),
            clipboard: Mutex::new(None),
        }
    }

    fn stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn set_clipboard(&self, handle: lrc_linux::clipboard::Handle) {
        match self.clipboard.lock() {
            Ok(mut g) => *g = Some(handle),
            Err(p) => *p.into_inner() = Some(handle),
        }
    }

    fn apply_remote_clipboard(&self, text: &str) {
        let g = match self.clipboard.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(h) = g.as_ref() {
            h.set_text(text);
        }
    }

    fn stop_now(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    fn shutdown(&self) {
        match self.writer.lock() {
            Ok(w) => w.shutdown(),
            Err(p) => p.into_inner().shutdown(),
        }
    }

    fn writer_guard(&self) -> std::sync::MutexGuard<'_, LinkWriter> {
        match self.writer.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn send(&self, payload: &[u8]) -> std::io::Result<()> {
        self.writer_guard().send(payload)?;
        self.sent_bytes
            .fetch_add(payload.len() as u64 + 4, Ordering::Relaxed);
        Ok(())
    }

    /// 连续发多条消息（一次持锁，中间不会插进别的消息）。
    fn send_batch(&self, payloads: &[Vec<u8>]) -> std::io::Result<()> {
        let mut w = self.writer_guard();
        let mut total = 0u64;
        for p in payloads {
            w.send(p)?;
            total = total.saturating_add(p.len() as u64 + 4);
        }
        self.sent_bytes.fetch_add(total, Ordering::Relaxed);
        Ok(())
    }

    fn ack_seq(&self) -> u32 {
        self.ack_seq.load(Ordering::Relaxed)
    }

    fn ack_fresh(&self) -> bool {
        self.ack_seen.load(Ordering::Relaxed)
    }

    fn inflight_bytes(&self) -> u64 {
        self.sent_bytes
            .load(Ordering::Relaxed)
            .saturating_sub(self.ack_bytes.load(Ordering::Relaxed))
    }

    /// 接收线程登记"客户端要切显示输出"。
    fn request_display(&self, index: u8) {
        self.select_display.store(i32::from(index), Ordering::Relaxed);
    }

    /// 采集线程取走切换请求（-1 = 无）。
    fn take_display_request(&self) -> Option<u8> {
        let v = self.select_display.swap(-1, Ordering::Relaxed);
        if v < 0 {
            None
        } else {
            u8::try_from(v).ok()
        }
    }

    fn set_window_mode(&self, enabled: bool) {
        self.window_mode.store(enabled, Ordering::Relaxed);
    }

    fn window_mode(&self) -> bool {
        self.window_mode.load(Ordering::Relaxed)
    }

    fn request_window(&self, id: u32) {
        let mut slot = self
            .select_window
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = Some(id);
    }

    /// 采集线程取走窗口选择请求。
    fn take_window_request(&self) -> Option<u32> {
        self.select_window
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
    }

    fn request_window_refresh(&self) {
        self.window_refresh.store(true, Ordering::Relaxed);
    }

    fn take_window_refresh(&self) -> bool {
        self.window_refresh.swap(false, Ordering::Relaxed)
    }

    fn note_ack(&self, seq: u32, recv_bytes: u64) {
        self.ack_seq.store(seq, Ordering::Relaxed);
        self.ack_bytes.store(recv_bytes, Ordering::Relaxed);
        self.ack_seen.store(true, Ordering::Relaxed);
    }

    fn set_udp_stats(&self, st: lrc_udp::UdpStats) {
        let rtt = if st.rtt_ms.is_finite() && st.rtt_ms > 0.0 {
            (st.rtt_ms * 10.0).min(60_000.0) as u32
        } else {
            0
        };
        self.udp_rtt_x10.store(rtt, Ordering::Relaxed);
        self.udp_loss_permille
            .store(u32::from(st.loss_permille), Ordering::Relaxed);
    }

    fn udp_rtt_ms(&self) -> u32 {
        self.udp_rtt_x10.load(Ordering::Relaxed) / 10
    }

    fn udp_loss_permille(&self) -> u16 {
        u16::try_from(self.udp_loss_permille.load(Ordering::Relaxed)).unwrap_or(u16::MAX)
    }
}

// ─────────────────────────── 会话 ───────────────────────────

impl managed::ManagedSession for Shared {
    fn end_by_user(&self) {
        self.stop_now();
        let _ = self.send(&Message::SessionEnded.encode());
        self.shutdown();
    }
}

fn run(link: AcquiredLink, args: &Args, control: Option<&Managed>) -> Result<(), String> {
    let AcquiredLink {
        writer,
        reader,
        path,
    } = link;
    let (mut writer, mut reader) = (writer, reader);
    log::info!("会话建立：path={path}");
    if let Err(e) = writer.set_write_timeout(Some(HANDSHAKE_TIMEOUT)) {
        log::warn!("设置握手写超时失败：{e}");
    }

    // 1) ClientHello
    let (hello, route) = match recv_client_hello(&mut reader, control.is_some()) {
        Ok(h) => h,
        Err(e) => {
            log::warn!("握手失败：{e}");
            writer.shutdown();
            return Ok(());
        }
    };
    if hello.version != PROTO_VERSION_V1 {
        log::warn!(
            "拒绝：客户端协议 {}，本机只支持 {PROTO_VERSION_V1}",
            hello.version
        );
        let msg = Message::AuthResult(AuthResult {
            ok: false,
            reason: auth_reason::VERSION_MISMATCH,
        })
        .encode();
        let _ = writer.send(&msg);
        writer.shutdown();
        return Ok(());
    }

    if !route.matches_link(path) {
        return Err("传输路径与授权不符".into());
    }
    let id = format!("{:032x}", u128::from_be_bytes(hello.client_id));
    let secret = match control {
        Some(control) => Some(control.lookup(&id).ok_or("本次连接未获授权")?),
        None => None,
    };

    // 2) 显示尺寸（ServerHello 必须来自真实屏幕）
    let info = match lrc_linux::display::query() {
        Ok(i) => i,
        Err(e) => {
            log::error!(
                "查询 X11 屏幕失败：{e}（DISPLAY={:?}）",
                std::env::var("DISPLAY").ok()
            );
            writer.shutdown();
            return Ok(());
        }
    };
    log::info!("采集屏幕：{info}");

    // 2.1) 只推一台显示器时的采集区域（--region / --monitor）
    let region = match resolve_region(args) {
        Ok(r) => r,
        Err(e) => {
            log::error!("采集区域解析失败：{e}");
            writer.shutdown();
            return Ok(());
        }
    };
    let (out_w, out_h) = match region {
        Some(r) => {
            log::info!("只推显示器区域：{r}（整屏 root 是 {info}）");
            (r.width, r.height)
        }
        None => (info.width, info.height),
    };

    let nonce_s = if control.is_some() {
        let mut nonce = [0; NONCE_LEN];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut nonce))
            .map_err(|e| e.to_string())?;
        nonce
    } else {
        make_nonce(args.room as u64)
    };
    let server = ServerHello {
        // lrc-linux 被控端只有块模式/窗口模式，没有 v2 媒体管线：只报 v1。
        version: PROTO_VERSION_V1,
        width: out_w,
        height: out_h,
        rotation: 0,
        nonce_s,
    };
    if let Err(e) = writer.send(&Message::ServerHello(server).encode()) {
        log::warn!("发送 ServerHello 失败：{e}");
        writer.shutdown();
        return Ok(());
    }

    // 3) 鉴权
    if let Some(key) = secret.as_deref() {
        let proof = account::proof(key, Role::Host, hello, server, route);
        writer
            .send(&Message::HostProof(proof).encode())
            .map_err(|e| e.to_string())?;
    }
    if let Err(e) = await_auth(
        &mut reader,
        &mut writer,
        &args.password,
        secret.as_deref(),
        hello,
        server,
        route,
    ) {
        log::warn!("鉴权失败：{e}");
        writer.shutdown();
        return Ok(());
    }
    log::info!(
        "客户端已鉴权，开始推流（块模式，--fps {}，q{}）",
        args.fps,
        args.quality
    );

    if let Err(e) = writer.set_write_timeout(Some(SEND_TIMEOUT)) {
        log::warn!("设置写超时失败：{e}");
    }

    // 输入法守卫：IBus 中文引擎会把注入的按键当成拼音组合吃掉（docs/LINUX.md 已验证）。
    // 会话期间切到 ASCII 引擎，run() 退出时 Drop 还原。
    let _ime_guard = match args.ime_guard {
        ImeGuardMode::Auto => lrc_linux::ime::engage(),
        ImeGuardMode::Off => None,
    };

    let shared = Arc::new(Shared::new(writer));
    if let Some(control) = control {
        if !control.activate(&id, route.label(), &shared) {
            return Ok(());
        }
    }
    let result = stream_authenticated(args, info, region, route.label(), reader, shared);
    if let Some(control) = control {
        control.disconnected(&id);
    }
    result
}

/// 能力协商窗口（CAPABILITIES.md §3：300ms 内没收到 ClientCaps 就按 legacy 处理）。
const CAPS_WAIT: Duration = Duration::from_millis(300);

/// 本端（Linux 被控端）能力声明。
///
/// 窗口模式 v1 在 Linux 端尚未实现（没有 WindowList / CaptureRect），所以不声明
/// WINDOW_MODE；音频也没接。视频按 `--video` 与 ffmpeg 可用编码声明，最终还要与
/// 客户端交集。
fn local_caps(args: &Args) -> Caps {
    let mut features = feature_bits::WINDOW_MODE
        | feature_bits::MULTI_DISPLAY
        | feature_bits::KEYBOARD
        | feature_bits::IME
        | feature_bits::FRAME_RATE_HINT;
    let mut codec_mask = codec_bits::BLOCKS;
    match args.video {
        VidChoice::Off => {}
        VidChoice::H264 => {
            features |= feature_bits::VIDEO_H264;
            codec_mask |= codec_bits::H264;
        }
        VidChoice::Auto => {
            features |= feature_bits::VIDEO_H264 | feature_bits::VIDEO_HEVC;
            codec_mask |= codec_bits::H264 | codec_bits::HEVC;
        }
    }
    Caps {
        features,
        max_fps: u16::try_from(args.fps.min(120)).unwrap_or(120),
        max_block_size: BLOCK_SIZE,
        codec_mask,
        audio_mask: 0,
    }
}

/// 等 ClientCaps；窗口内到达的其他消息（老客户端的 RequestFull 等）按原顺序交给读线程。
fn await_client_caps(reader: &mut LinkReader, wait: Duration) -> (Option<Caps>, Vec<Vec<u8>>) {
    let until = Instant::now() + wait;
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return (None, pending);
        }
        match reader.recv_timeout(&mut buf, left) {
            Ok(Some(n)) => match Message::decode(&buf[..n]) {
                Ok(Message::ClientCaps(caps)) => return (Some(caps), pending),
                Ok(other) => {
                    log::debug!(
                        "能力协商窗口内收到 type=0x{:02x}，暂存给读线程",
                        other.msg_type()
                    );
                    pending.push(buf[..n].to_vec());
                }
                Err(e) => log::warn!("能力协商窗口内消息解码失败（丢弃）：{e}"),
            },
            Ok(None) => {}
            Err(e) => {
                log::debug!("能力协商窗口内读失败（按 legacy 继续）：{e}");
                return (None, pending);
            }
        }
    }
}

/// 协商结果摘要（一行，进日志方便排障）。
fn caps_summary(local: Caps, peer: Option<Caps>, n: NegotiatedCaps) -> String {
    let peer = peer.unwrap_or_else(legacy_peer_caps);
    format!(
        "能力协商：features=0x{:x}/0x{:x}→0x{:x}（多屏={} 视频={} 音频={} VIEW_ONLY={}）\
         fps上限={} 块边长={} codec=0x{:x} audio=0x{:x}",
        local.features,
        peer.features,
        n.features,
        n.supports(feature_bits::MULTI_DISPLAY),
        n.preferred_video_codec(),
        n.audio_opus(),
        n.view_only(),
        n.max_fps,
        n.max_block_size,
        n.codec_mask,
        n.audio_mask
    )
}

fn stream_authenticated(
    args: &Args,
    info: lrc_linux::DisplayInfo,
    region: Option<lrc_linux::Region>,
    path: &'static str,
    mut reader: LinkReader,
    shared: Arc<Shared>,
) -> Result<(), String> {
    if shared.stop() {
        return Ok(());
    }
    shared
        .send(
            &Message::AuthResult(AuthResult {
                ok: true,
                reason: auth_reason::OK,
            })
            .encode(),
        )
        .map_err(|e| e.to_string())?;

    // ---- 能力协商（CAPABILITIES.md §3）----
    // AuthResult 之后客户端才发 ClientCaps；300ms 内没收到按 legacy 处理。
    let outbound = local_caps(args);
    let (client_caps, pending) = await_client_caps(&mut reader, CAPS_WAIT);
    let caps = NegotiatedCaps::intersect(outbound, client_caps.unwrap_or_else(legacy_peer_caps));
    if client_caps.is_some() {
        if shared.stop() {
            return Ok(());
        }
        if let Err(e) = shared.send(&Message::HostCaps(outbound).encode()) {
            log::warn!("发送 HostCaps 失败：{e}");
            return Ok(());
        }
    }
    log::info!("{}", caps_summary(outbound, client_caps, caps));

    // C1：鉴权 + 协商后 1 秒内先下发一次 WindowList（客户端据此打开窗口入口）。
    let window_host = if caps.window_mode() {
        match lrc_linux::X11Source::connect() {
            Ok(source) => {
                let mut host = WindowHost::new(display_rect(&info), source);
                let tick = host.tick(Instant::now());
                if let Some(list) = tick.list {
                    let n = list.len();
                    match shared.send(&Message::WindowList(list).encode()) {
                        Ok(()) => log::info!("已下发 WindowList（{n} 个窗口）"),
                        Err(e) => log::warn!("发送 WindowList 失败：{e}"),
                    }
                }
                shared.set_window_mode(true);
                Some(host)
            }
            Err(e) => {
                log::warn!("窗口模式不可用（X11 枚举失败）：{e}");
                None
            }
        }
    } else {
        None
    };

    // 3.1) 显示输出列表：鉴权与协商之后下发，客户端据此出"切屏"菜单（回 SelectDisplay）
    let displays = display_list(&info);
    let summary = displays
        .iter()
        .map(|d| {
            format!(
                "#{} {}x{}+{}+{}{}",
                d.index,
                d.width,
                d.height,
                d.origin_x,
                d.origin_y,
                if d.primary { "(primary)" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join("，");
    log::info!("显示输出 {} 路：{summary}", displays.len());
    if let Err(e) = shared.send(&Message::DisplayList(displays).encode()) {
        log::warn!("发送显示输出列表失败：{e}");
    }

    // 剪贴板同步：本机剪贴板变化 → CLIPBOARD 消息；对端推来的文本写回本机。
    // 老客户端不认识这条消息会忽略（协议里是能力位 CLIPBOARD 门控的追加消息）。
    {
        let sink_shared = Arc::clone(&shared);
        match lrc_linux::clipboard::spawn(move |text: String| {
            let msg = Message::Clipboard(Clipboard {
                kind: clipboard_kind::SET,
                text: &text,
            })
            .encode();
            if let Err(e) = sink_shared.send(&msg) {
                log::debug!("发送剪贴板失败：{e}");
            }
        }) {
            Some(handle) => {
                shared.set_clipboard(handle);
                log::info!("剪贴板同步：已启用");
            }
            None => log::warn!("剪贴板不可用：连不上 X11 显示"),
        }
    }
    let reader_shared = Arc::clone(&shared);
    let reader_handle = match std::thread::Builder::new()
        .name("lrc-host-linux-reader".to_string())
        .spawn(move || reader_loop(reader, reader_shared, pending))
    {
        Ok(h) => h,
        Err(e) => {
            shared.shutdown();
            return Err(format!("启动读线程失败：{e}"));
        }
    };

    let result = capture_loop(args, info, region, Arc::clone(&shared), path, caps, window_host);

    shared.stop_now();
    shared.shutdown();
    let _ = reader_handle.join();
    if shared.peer_gone.load(Ordering::Relaxed) {
        log::info!("会话结束：客户端已断开");
    }
    result
}

/// 握手阶段带超时的读。
fn recv_msg_timeout(
    reader: &mut LinkReader,
    buf: &mut Vec<u8>,
    timeout: Duration,
) -> Result<usize, String> {
    match reader.recv_timeout(buf, timeout) {
        Ok(Some(n)) => Ok(n),
        Ok(None) => Err("握手超时/对端未发消息".to_string()),
        Err(e) => Err(format!("读失败：{e}")),
    }
}

fn recv_client_hello(
    reader: &mut LinkReader,
    managed: bool,
) -> Result<(ClientHello, SessionRoute), String> {
    let mut buf = Vec::with_capacity(256);
    recv_msg_timeout(reader, &mut buf, HANDSHAKE_TIMEOUT)?;
    match Message::decode(&buf) {
        Ok(Message::ClientHello(h)) if !managed => {
            Ok((h, SessionRoute::from_label(reader.path()).unwrap()))
        }
        Ok(Message::SessionHello(h, route)) if managed => Ok((h, route)),
        Ok(_) => Err("接入模式不匹配".into()),
        Err(e) => Err(format!("ClientHello 解析失败：{e}")),
    }
}

fn await_auth(
    reader: &mut LinkReader,
    writer: &mut LinkWriter,
    password: &str,
    secret: Option<&str>,
    hello: ClientHello,
    server: ServerHello,
    route: SessionRoute,
) -> Result<(), String> {
    let mut buf = Vec::with_capacity(128);
    recv_msg_timeout(reader, &mut buf, HANDSHAKE_TIMEOUT)?;
    let req = match Message::decode(&buf) {
        Ok(Message::AuthRequest(r)) => r,
        Ok(other) => {
            let _ = writer.send(
                &Message::AuthResult(AuthResult {
                    ok: false,
                    reason: auth_reason::BAD_PASSWORD,
                })
                .encode(),
            );
            return Err(format!("握手顺序错误：收到 {other:?}"));
        }
        Err(e) => return Err(format!("AuthRequest 解析失败：{e}")),
    };
    let ok = match secret {
        Some(key) => account::verify(key, Role::Controller, hello, server, route, &req.mac),
        None => ct_eq(
            &req.mac,
            &compute_mac(password, &hello.nonce_c, &server.nonce_s),
        ),
    };
    if !ok {
        let _ = writer.send(
            &Message::AuthResult(AuthResult {
                ok: false,
                reason: auth_reason::BAD_PASSWORD,
            })
            .encode(),
        );
        return Err("连接鉴权失败".into());
    }
    reader.confirm_udp_peer();
    Ok(())
}

fn reader_loop(mut reader: LinkReader, shared: Arc<Shared>, pending: Vec<Vec<u8>>) {
    let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);
    // 能力协商窗口里攒下的消息（老客户端的 RequestFull 等）按原顺序先处理。
    for payload in pending {
        handle_incoming(&payload, &shared);
    }
    loop {
        if shared.stop() {
            break;
        }
        match reader.recv_timeout(&mut buf, READ_POLL) {
            Ok(Some(n)) => {
                if let Some(st) = reader.udp_stats() {
                    shared.set_udp_stats(st);
                }
                handle_incoming(&buf[..n], &shared);
            }
            Ok(None) => {
                if let Some(st) = reader.udp_stats() {
                    shared.set_udp_stats(st);
                }
                continue;
            }
            Err(e) => {
                if !shared.stop() {
                    log::info!("客户端连接结束（{e}）");
                }
                break;
            }
        }
    }
    // 对端掉线时可能还有按着没抬起的键（Ctrl/Shift）：补发抬起，
    // 否则本地输入会被一个"幽灵修饰键"锁住，直到有人在本机再按一次。
    lrc_linux::input::release_session_keys();
    shared.peer_gone.store(true, Ordering::Relaxed);
    shared.stop_now();
    shared.shutdown();
}

fn handle_incoming(payload: &[u8], shared: &Shared) {
    let msg = match Message::decode(payload) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("丢弃无法解析的消息：{e}");
            return;
        }
    };
    match msg {
        Message::Input(ev) => apply_input(ev),
        Message::Clipboard(c) => {
            if c.kind == clipboard_kind::SET && !c.text.is_empty() {
                log::info!("收到剪贴板 {} 字，写入本机", c.text.chars().count());
                shared.apply_remote_clipboard(c.text);
            }
        }
        Message::VideoAck(ack) => {
            shared.note_ack(ack.seq, ack.recv_bytes);
            log::trace!("ack seq={} recv_bytes={}", ack.seq, ack.recv_bytes);
        }
        Message::RequestFull => {
            shared.request_full.store(true, Ordering::Relaxed);
            log::info!("客户端请求整帧");
        }
        Message::Ping(p) => {
            let pong = Message::Pong(Pong { ts_ms: p.ts_ms }).encode();
            if let Err(e) = shared.send(&pong) {
                log::warn!("回 Pong 失败：{e}");
            }
        }
        Message::SelectDisplay(sel) => {
            log::info!("客户端请求切换显示输出 → #{}", sel.index);
            shared.request_display(sel.index);
        }
        Message::SelectWindow(sel) => {
            if shared.window_mode() {
                log::info!(
                    "客户端请求选择窗口 id={}（0=整桌面，0xFFFFFFFF=刷新列表）",
                    sel.id
                );
                if sel.id == lrc_proto::WINDOW_REFRESH {
                    shared.request_window_refresh();
                } else {
                    shared.request_window(sel.id);
                }
            } else {
                log::debug!("忽略 SelectWindow（本次会话未协商窗口模式）");
            }
        }
        other => log::debug!("忽略消息 {other:?}"),
    }
}

// ─────────────────────────── 输入回放 ───────────────────────────

/// 鼠标按键：协议编号 → X11 按钮号。
fn x11_button(button: u8) -> u8 {
    match button {
        lrc_proto::input::mouse_button::LEFT => 1,
        lrc_proto::input::mouse_button::MIDDLE => 2,
        lrc_proto::input::mouse_button::RIGHT => 3,
        // X1/X2：X11 里是 8/9
        lrc_proto::input::mouse_button::X1 => 8,
        lrc_proto::input::mouse_button::X2 => 9,
        other => other.saturating_add(1),
    }
}

fn apply_input(ev: InputEvent) {
    log::debug!("输入注入 {ev:?}");
    match ev {
        InputEvent::MouseMove { x, y } => lrc_linux::send_mouse_move(x, y),
        InputEvent::MouseButton {
            button,
            down,
            x,
            y,
        } => {
            lrc_linux::send_mouse_move(x, y);
            lrc_linux::send_mouse_button(x11_button(button), down);
        }
        InputEvent::Wheel { dx, dy, x, y } => {
            lrc_linux::send_mouse_move(x, y);
            if dy != 0 {
                lrc_linux::send_wheel(wheel_dy_to_x11(dy));
            }
            if dx != 0 {
                log::debug!("忽略水平滚轮 dx={dx}（X11 侧只注入垂直滚轮）");
            }
        }
        InputEvent::Key {
            scancode,
            down,
            extended,
        } => {
            if !lrc_linux::send_scancode(scancode, extended, down) {
                match scancode_to_keysym(scancode, extended) {
                    Some(keysym) => lrc_linux::send_key(keysym, down),
                    None => log::debug!("未映射的 scancode=0x{scancode:02x} extended={extended}"),
                }
            }
        }
        InputEvent::KeyUnicode { codepoint, down } => {
            lrc_linux::send_key(unicode_keysym(codepoint), down)
        }
    }
}

/// 协议里的滚轮 dy **已经是"格"**（客户端把 WHEEL_DELTA=120 除过，正数=向上）；
/// lrc-linux 的 send_wheel 约定"正数向下、负数向上"，所以取反。
fn wheel_dy_to_x11(dy: i16) -> i32 {
    -i32::from(dy)
}

/// Unicode 码点 → X11 keysym（ASCII 直接用码点，其余用 0x01000000 | cp）。
fn unicode_keysym(codepoint: u32) -> u32 {
    if (0x20..=0x7e).contains(&codepoint) {
        codepoint
    } else {
        0x0100_0000 | (codepoint & 0x001f_ffff)
    }
}

/// XKB 未提供对应的物理键名时，沿用 keysym 映射。
fn scancode_to_keysym(scancode: u16, extended: bool) -> Option<u32> {
    const XK_BACKSPACE: u32 = 0xff08;
    const XK_TAB: u32 = 0xff09;
    const XK_RETURN: u32 = 0xff0d;
    const XK_ESCAPE: u32 = 0xff1b;
    const XK_HOME: u32 = 0xff50;
    const XK_LEFT: u32 = 0xff51;
    const XK_UP: u32 = 0xff52;
    const XK_RIGHT: u32 = 0xff53;
    const XK_DOWN: u32 = 0xff54;
    const XK_PAGE_UP: u32 = 0xff55;
    const XK_PAGE_DOWN: u32 = 0xff56;
    const XK_END: u32 = 0xff57;
    const XK_INSERT: u32 = 0xff63;
    const XK_DELETE: u32 = 0xffff;
    const XK_SHIFT_L: u32 = 0xffe1;
    const XK_SHIFT_R: u32 = 0xffe2;
    const XK_CONTROL_L: u32 = 0xffe3;
    const XK_CONTROL_R: u32 = 0xffe4;
    const XK_CAPS_LOCK: u32 = 0xffe5;
    const XK_META_L: u32 = 0xffe7;
    const XK_ALT_L: u32 = 0xffe9;
    const XK_ALT_R: u32 = 0xffea;
    const XK_SUPER_L: u32 = 0xffeb;
    const XK_SUPER_R: u32 = 0xffec;
    const XK_MENU: u32 = 0xff67;
    const XK_PRINT: u32 = 0xff61;
    const XK_NUM_LOCK: u32 = 0xff7f;
    const XK_SCROLL_LOCK: u32 = 0xff14;
    const XK_KP_ENTER: u32 = 0xff8d;
    const XK_KP_MULTIPLY: u32 = 0xffaa;
    const XK_KP_ADD: u32 = 0xffab;
    const XK_KP_SUBTRACT: u32 = 0xffad;
    const XK_KP_DIVIDE: u32 = 0xffaf;
    const XK_KP_DECIMAL: u32 = 0xffae;
    const XK_KP_0: u32 = 0xffb0;
    /// 反引号/波浪号键（0x60）
    const ASCII_GRAVE: u32 = 0x60;

    if extended {
        return Some(match scancode {
            0x1c => XK_KP_ENTER,
            0x1d => XK_CONTROL_R,
            0x35 => XK_KP_DIVIDE,
            0x37 => XK_PRINT,
            0x38 => XK_ALT_R,
            0x45 => XK_NUM_LOCK,
            0x47 => XK_HOME,
            0x48 => XK_UP,
            0x49 => XK_PAGE_UP,
            0x4b => XK_LEFT,
            0x4d => XK_RIGHT,
            0x4f => XK_END,
            0x50 => XK_DOWN,
            0x51 => XK_PAGE_DOWN,
            0x52 => XK_INSERT,
            0x53 => XK_DELETE,
            0x5b => XK_SUPER_L,
            0x5c => XK_SUPER_R,
            0x5d => XK_MENU,
            _ => return None,
        });
    }

    Some(match scancode {
        0x01 => XK_ESCAPE,
        0x0e => XK_BACKSPACE,
        0x0f => XK_TAB,
        0x1c => XK_RETURN,
        0x1d => XK_CONTROL_L,
        0x2a => XK_SHIFT_L,
        0x36 => XK_SHIFT_R,
        0x37 => XK_KP_MULTIPLY,
        0x38 => XK_ALT_L,
        0x39 => 0x20,
        0x3a => XK_CAPS_LOCK,
        0x3b..=0x44 => 0xffbe + u32::from(scancode - 0x3b),
        0x45 => XK_NUM_LOCK,
        0x46 => XK_SCROLL_LOCK,
        0x47 => XK_KP_0 + 7,
        0x48 => XK_KP_0 + 8,
        0x49 => XK_KP_0 + 9,
        0x4a => XK_KP_SUBTRACT,
        0x4b => XK_KP_0 + 4,
        0x4c => XK_KP_0 + 5,
        0x4d => XK_KP_0 + 6,
        0x4e => XK_KP_ADD,
        0x4f => XK_KP_0 + 1,
        0x50 => XK_KP_0 + 2,
        0x51 => XK_KP_0 + 3,
        0x52 => XK_KP_0,
        0x53 => XK_KP_DECIMAL,
        0x57 => 0xffc8,
        0x58 => 0xffc9,
        0x5b => XK_META_L,
        0x02..=0x0b => u32::from(b"1234567890"[usize::from(scancode - 0x02)]),
        0x0c => u32::from(b'-'),
        0x0d => u32::from(b'='),
        0x10 => u32::from(b'q'),
        0x11 => u32::from(b'w'),
        0x12 => u32::from(b'e'),
        0x13 => u32::from(b'r'),
        0x14 => u32::from(b't'),
        0x15 => u32::from(b'y'),
        0x16 => u32::from(b'u'),
        0x17 => u32::from(b'i'),
        0x18 => u32::from(b'o'),
        0x19 => u32::from(b'p'),
        0x1a => u32::from(b'['),
        0x1b => u32::from(b']'),
        0x1e => u32::from(b'a'),
        0x1f => u32::from(b's'),
        0x20 => u32::from(b'd'),
        0x21 => u32::from(b'f'),
        0x22 => u32::from(b'g'),
        0x23 => u32::from(b'h'),
        0x24 => u32::from(b'j'),
        0x25 => u32::from(b'k'),
        0x26 => u32::from(b'l'),
        0x27 => u32::from(b';'),
        0x28 => u32::from(b'\''),
        0x29 => ASCII_GRAVE,
        0x2b => u32::from(b'\\'),
        0x2c => u32::from(b'z'),
        0x2d => u32::from(b'x'),
        0x2e => u32::from(b'c'),
        0x2f => u32::from(b'v'),
        0x30 => u32::from(b'b'),
        0x31 => u32::from(b'n'),
        0x32 => u32::from(b'm'),
        0x33 => u32::from(b','),
        0x34 => u32::from(b'.'),
        0x35 => u32::from(b'/'),
        _ => return None,
    })
}

// ─────────────────────────── 光标位置 ───────────────────────────

/// CursorShape 消息的边长上限：lrc-proto 的 MAX_CURSOR_BYTES = 256*256*4。
const MAX_CURSOR_DIM: u32 = 256;

/// 组 CursorShape 消息。proto 字段名叫 rgba，但内容就是采集给的 BGRA，**不转换**（与 Windows 版一致）。
fn encode_cursor_shape(shape: &lrc_linux::CursorShape) -> Option<Vec<u8>> {
    if shape.width == 0 || shape.height == 0 {
        return None;
    }
    if shape.width > MAX_CURSOR_DIM || shape.height > MAX_CURSOR_DIM {
        log::debug!(
            "光标位图 {}x{} 超过协议上限 {}，本次不上报形状",
            shape.width,
            shape.height,
            MAX_CURSOR_DIM
        );
        return None;
    }
    let need = 4usize
        .checked_mul(shape.width as usize)?
        .checked_mul(shape.height as usize)?;
    if shape.bgra.len() < need {
        return None;
    }
    let msg = Message::CursorShape(lrc_proto::CursorShape {
        width: u16::try_from(shape.width).ok()?,
        height: u16::try_from(shape.height).ok()?,
        hotspot_x: clamp_i16(shape.hotspot_x),
        hotspot_y: clamp_i16(shape.hotspot_y),
        rgba: &shape.bgra[..need],
    });
    Some(msg.encode())
}

// ─────────────────────────── 采集/编码/发送 ───────────────────────────

#[derive(Default, Clone, Copy)]
struct Stats {
    frames: u64,
    blocks: u64,
    bytes: u64,
    idle: u64,
    dropped: u64,
    full_resends: u64,
    cursor: u64,
    /// 本帧编码耗时累计（微秒），用来判断是不是编码卡住了
    encode_us_sum: u64,
    /// 单帧编码耗时峰值（微秒）
    encode_us_max: u64,
}

/// 光标坐标是 i16（协议限制）：超出范围就夹到边界。
fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// 块内容哈希。算法只在本机用（客户端不需要），要求快且碰撞足够少。
fn hash_block(src: &[u8], stride: usize, w: u32, h: u32) -> u64 {
    const SEED: u64 = 0x517c_c1b7_2722_0a95;
    const MUL: u64 = 0x9E37_79B9_7F4A_7C15;
    let row_bytes = match usize::try_from(w).ok().and_then(|v| v.checked_mul(4)) {
        Some(v) => v,
        None => return 0,
    };
    let mut hash = SEED;
    let height = match usize::try_from(h) {
        Ok(v) => v,
        Err(_) => return 0,
    };
    for y in 0..height {
        let start = y.saturating_mul(stride);
        let end = start.saturating_add(row_bytes);
        if end > src.len() {
            break;
        }
        let row = &src[start..end];
        let mut chunks = row.chunks_exact(8);
        for c in &mut chunks {
            let mut word = [0u8; 8];
            word.copy_from_slice(c);
            hash = (hash ^ u64::from_le_bytes(word))
                .wrapping_mul(MUL)
                .rotate_left(29);
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            hash = (hash ^ u64::from_le_bytes(word)).wrapping_mul(MUL);
        }
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^ (hash >> 33)
}

/// 把已编码块按"单条消息 payload ≤ budget"切成若干组（返回 blocks 的下标区间）。
fn split_block_ranges(block_lens: &[usize], budget: usize) -> Vec<std::ops::Range<usize>> {
    let budget = budget.max(VIDEO_FRAME_HEAD_BYTES + BLOCK_ENTRY_BYTES + 1);
    let mut out = Vec::new();
    if block_lens.is_empty() {
        return out;
    }
    let mut start = 0usize;
    let mut used = VIDEO_FRAME_HEAD_BYTES;
    for (i, len) in block_lens.iter().enumerate() {
        let need = BLOCK_ENTRY_BYTES.saturating_add(*len);
        if i > start && used.saturating_add(need) > budget {
            out.push(start..i);
            start = i;
            used = VIDEO_FRAME_HEAD_BYTES;
        }
        used = used.saturating_add(need);
    }
    out.push(start..block_lens.len());
    out
}

/// 只有第一条分片消息带 FULL|KEY（否则客户端会反复整屏重建）。
fn chunk_flags(index: usize, send_full: bool) -> u8 {
    if index == 0 && send_full {
        frame_flags::FULL | frame_flags::KEY
    } else {
        0
    }
}

/// 解析 --region / --monitor：都没有就是整屏（None）。
fn resolve_region(args: &Args) -> Result<Option<lrc_linux::Region>, String> {
    if let Some(r) = args.region {
        return Ok(Some(r));
    }
    let Some(want) = args.monitor.as_deref() else {
        return Ok(None);
    };
    let monitors = lrc_linux::monitors().map_err(|e| format!("枚举显示器失败：{e}"))?;
    if monitors.is_empty() {
        return Err("--monitor：RandR 没报告任何已连接的显示器".to_string());
    }
    let listed = monitors
        .iter()
        .map(|m| m.to_string())
        .collect::<Vec<_>>()
        .join("，");
    match lrc_linux::pick_monitor(&monitors, Some(want)) {
        Some(m) => {
            log::info!("--monitor {want} → {m}（共 {list:?}）", list = listed);
            Ok(Some(m.region()))
        }
        None => Err(format!("--monitor {want} 没找到；已连接：{listed}")),
    }
}

/// RandR 显示器按"左上角 → 名字"排序：会话内序号必须稳定，客户端菜单才不会跳。
fn sorted_monitors() -> Result<Vec<lrc_linux::MonitorInfo>, String> {
    let mut monitors = lrc_linux::monitors().map_err(|e| format!("枚举显示器失败：{e}"))?;
    monitors.sort_by(|a, b| (a.x, a.y, &a.name).cmp(&(b.x, b.y, &b.name)));
    Ok(monitors)
}

/// 会话里可切换的显示输出：0 = 整屏（X root），1.. = 每台 RandR 显示器。
///
/// X11 双屏被合成一张 root 时"整屏"本身也是一路有意义的输出（默认就是它），
/// 所以固定排 0；单台显示器序号从 1 开始，随时可以切回整屏。
/// 桌面在虚拟桌面里的矩形。X11 的 root 原点就是 (0, 0)。
fn display_rect(info: &lrc_linux::DisplayInfo) -> RectI {
    RectI::new(0, 0, info.width, info.height)
}

fn display_list(info: &lrc_linux::DisplayInfo) -> Vec<ProtoDisplay> {
    match sorted_monitors() {
        Ok(monitors) => display_list_from(info, &monitors),
        Err(e) => {
            log::warn!("{e}（只提供整屏）");
            display_list_from(info, &[])
        }
    }
}

/// 纯函数版本：给定已经排好序的显示器列表，拼出下发列表（便于单测）。
fn display_list_from(
    info: &lrc_linux::DisplayInfo,
    monitors: &[lrc_linux::MonitorInfo],
) -> Vec<ProtoDisplay> {
    let mut list = vec![ProtoDisplay {
        index: 0,
        width: info.width,
        height: info.height,
        origin_x: 0,
        origin_y: 0,
        primary: true,
    }];
    for (slot, m) in monitors.iter().enumerate() {
        let Some(index) = u8::try_from(slot + 1).ok().filter(|i| *i < 16) else {
            log::warn!("显示器超过 15 台，多余的不下发");
            break;
        };
        list.push(ProtoDisplay {
            index,
            width: m.width,
            height: m.height,
            origin_x: m.x,
            origin_y: m.y,
            primary: m.primary,
        });
    }
    list
}

/// 显示输出序号 → 采集区域（0 = 整屏 → None）。
fn display_region(index: u8) -> Result<Option<lrc_linux::Region>, String> {
    if index == 0 {
        return Ok(None);
    }
    let monitors = sorted_monitors()?;
    region_of(&monitors, index).map(Some)
}

/// 纯函数版本：序号 → 显示器区域。
fn region_of(
    monitors: &[lrc_linux::MonitorInfo],
    index: u8,
) -> Result<lrc_linux::Region, String> {
    let slot = usize::from(index)
        .checked_sub(1)
        .ok_or_else(|| "0 是整屏，不是显示器".to_string())?;
    monitors
        .get(slot)
        .map(|m| m.region())
        .ok_or_else(|| format!("显示器 #{index} 不存在（当前 {} 台）", monitors.len()))
}

// ─────────────────────────── 视频通道（NVENC） ───────────────────────────
//
// 背景：块模式是 intra-only（每块独立 JPEG）。全屏视频一帧有 3000+ 变化块，
// 实测要 27–30 Mbps，而这条链路（家用宽带上行 → VPS 出口）只有 ~5 Mbps，
// 于是 host 每帧都发不完、客户端只能收到几 fps。
//
// 视频通道把整帧交给 NVENC（HEVC/H.264）做帧间压缩，同样画面只要 ~4 Mbps，
// 链路吃得消就能稳定 30 fps。与 Windows 版 crates/lrc-host/src/video.rs 同构：
// - 编码器在会话建立时创建并探测一次，失败就永久留在块模式；
// - 编码跑独立线程，采集线程只往单槽邮箱丢最新帧（满了覆盖 = 丢旧帧，不排队）；
// - 切模式用世代号，切走后旧世代在途帧直接丢。

/// 进视频模式（判据①）：变化块比例 > ENTER_RATIO 连续 ENTER_FRAMES 帧
const VID_ENTER_RATIO: f32 = 0.45;
const VID_ENTER_FRAMES: u32 = 3;
/// 回块模式：变化块比例 < EXIT_RATIO 连续 EXIT_FRAMES 帧
const VID_EXIT_RATIO: f32 = 0.10;
const VID_EXIT_FRAMES: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VidMode {
    Blocks,
    Video,
}

/// 块/视频模式判定（纯逻辑，便于单测）。
struct ModeSwitch {
    available: bool,
    mode: VidMode,
    high: u32,
    low: u32,
}

impl ModeSwitch {
    fn new(available: bool) -> Self {
        Self {
            available,
            mode: VidMode::Blocks,
            high: 0,
            low: 0,
        }
    }

    fn mode(&self) -> VidMode {
        self.mode
    }

    fn available(&self) -> bool {
        self.available
    }

    /// 观察一帧的 (变化块数, 总块数)，返回本帧是否刚切换模式。
    fn observe(&mut self, changed: usize, total: usize) -> Option<VidMode> {
        if !self.available || total == 0 {
            return None;
        }
        let ratio = changed as f32 / total as f32;
        match self.mode {
            VidMode::Blocks => {
                if ratio >= VID_ENTER_RATIO {
                    self.high = self.high.saturating_add(1);
                    if self.high >= VID_ENTER_FRAMES {
                        self.high = 0;
                        self.low = 0;
                        self.mode = VidMode::Video;
                        return Some(VidMode::Video);
                    }
                } else {
                    self.high = 0;
                }
                None
            }
            VidMode::Video => {
                if ratio <= VID_EXIT_RATIO {
                    self.low = self.low.saturating_add(1);
                    if self.low >= VID_EXIT_FRAMES {
                        self.high = 0;
                        self.low = 0;
                        self.mode = VidMode::Blocks;
                        return Some(VidMode::Blocks);
                    }
                } else {
                    self.low = 0;
                }
                None
            }
        }
    }

    /// 清空连续计数（整帧重发/尺寸变化等"非运动"帧到来时用）。
    fn reset_streaks(&mut self) {
        self.high = 0;
        self.low = 0;
    }

    /// 强制进视频模式（码率判据触发时用）。
    fn force_video(&mut self) {
        if !self.available {
            return;
        }
        self.mode = VidMode::Video;
        self.high = 0;
        self.low = 0;
    }

    /// 强制回块模式（窗口模式 v1 不支持视频通道）。
    fn force_blocks(&mut self) {
        self.mode = VidMode::Blocks;
        self.high = 0;
        self.low = 0;
    }

    /// 编码器挂了：永久回块模式。
    fn disable(&mut self) {
        self.available = false;
        self.mode = VidMode::Blocks;
    }
}

/// 系统开机毫秒（u32 截断）。作为 VideoAu.ts_ms 的时间基准：
/// 同机 host/client 共享系统时钟时是真延迟，跨机只能当参考（与 Windows 版口径一致）。
fn uptime_ms() -> u32 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u32)
        .unwrap_or(0)
}

/// 编码线程的一帧任务。
struct VidJob {
    frame: Arc<lrc_linux::Frame>,
    seq: u32,
    generation: u32,
    ts_ms: u32,
}

struct VidPipe {
    slot: Mutex<Option<VidJob>>,
    cv: Condvar,
    stop: AtomicBool,
    generation: AtomicU32,
    keyframe_req: AtomicBool,
    broken: AtomicBool,
    send_failed: AtomicBool,
    aus: AtomicU64,
    bytes: AtomicU64,
    dropped: AtomicU64,
}

impl VidPipe {
    fn lock_slot(&self) -> std::sync::MutexGuard<'_, Option<VidJob>> {
        match self.slot.lock() {
            Ok(g) => g,
            Err(poison) => poison.into_inner(),
        }
    }
}

struct VideoPipe {
    pipe: Arc<VidPipe>,
    handle: Option<std::thread::JoinHandle<()>>,
    codec_name: String,
    frame_size: (u32, u32),
}

impl VideoPipe {
    fn codec_name(&self) -> &str {
        &self.codec_name
    }

    fn frame_size(&self) -> (u32, u32) {
        self.frame_size
    }

    fn new_generation(&self) -> u32 {
        self.pipe
            .generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// 把整帧交给编码线程（Arc 复用，不拷贝像素）。邮箱里已有的旧帧会被丢掉。
    fn submit(&self, frame: Arc<lrc_linux::Frame>, seq: u32, generation: u32) {
        {
            let mut slot = self.pipe.lock_slot();
            if slot.is_some() {
                self.pipe.dropped.fetch_add(1, Ordering::Relaxed);
            }
            *slot = Some(VidJob {
                frame,
                seq,
                generation,
                ts_ms: uptime_ms(),
            });
        }
        self.pipe.cv.notify_one();
    }

    fn is_broken(&self) -> bool {
        self.pipe.broken.load(Ordering::Relaxed)
    }

    fn send_failed(&self) -> bool {
        self.pipe.send_failed.load(Ordering::Relaxed)
    }

    fn dropped(&self) -> u64 {
        self.pipe.dropped.load(Ordering::Relaxed)
    }

    /// 请求下一个编码帧为 IDR（切进视频模式时用）。
    fn request_keyframe(&self) {
        self.pipe.keyframe_req.store(true, Ordering::Relaxed);
    }

    fn counters(&self) -> (u64, u64) {
        (
            self.pipe.aus.load(Ordering::Relaxed),
            self.pipe.bytes.load(Ordering::Relaxed),
        )
    }

    fn stop(&mut self) {
        self.pipe.stop.store(true, Ordering::Relaxed);
        self.pipe.cv.notify_all();
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                log::warn!("视频编码线程 panic");
            }
        }
    }
}

impl Drop for VideoPipe {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 视频编码器选择。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VidChoice {
    Off,
    Auto,
    H264,
}

impl VidChoice {
    fn label(self) -> &'static str {
        match self {
            VidChoice::Off => "off",
            VidChoice::Auto => "auto",
            VidChoice::H264 => "h264",
        }
    }
}

/// 建编码器 + 起编码线程。返回 None = 视频通道不可用（永久留在块模式）。
fn start_video(
    args: &Args,
    width: u32,
    height: u32,
    shared: Arc<Shared>,
    caps: &NegotiatedCaps,
) -> Option<VideoPipe> {
    if args.video == VidChoice::Off {
        log::info!("视频通道：--video off，只用块模式");
        return None;
    }
    // 视频通道同样受能力协商门控（CAPABILITIES.md §3）：客户端没声明可解码就不启动编码器。
    // auto：优先 hevc_nvenc（同画质码率更低），不可用再试 h264_nvenc。
    let hevc = caps.supports_codec(codec_bits::HEVC);
    let h264 = caps.supports_codec(codec_bits::H264);
    let candidates: &[&str] = match args.video {
        VidChoice::H264 if h264 => &["h264_nvenc"],
        VidChoice::Auto if hevc && h264 => &["hevc_nvenc", "h264_nvenc"],
        VidChoice::Auto if hevc => &["hevc_nvenc"],
        VidChoice::Auto if h264 => &["h264_nvenc"],
        _ => {
            log::info!(
                "视频通道按能力协商关闭（--video {}，客户端可解码 h264={h264} hevc={hevc}），块模式兜底",
                args.video.label()
            );
            return None;
        }
    };
    let fps = args.video_max_fps.max(1);
    let mut created: Option<(FfmpegEncoder, String, u8)> = None;
    for codec in candidates {
        let Some(tag) = lrc_video::codec_tag_of(codec) else {
            continue;
        };
        let cfg = lrc_video::EncoderConfig {
            width,
            height,
            bitrate_bps: args.video_bitrate,
            // 2 秒一个 IDR：既保证可恢复，又不吃太多码率
            gop: fps.saturating_mul(2).max(1),
            fps,
            codec: (*codec).to_string(),
            ffmpeg_path: None,
        };
        let t = Instant::now();
        match lrc_video::FfmpegEncoder::new(cfg) {
            Ok(enc) => {
                log::info!(
                    "视频通道就绪：{} {}x{} @{}fps {}kbps（探测 {} ms）",
                    codec,
                    width,
                    height,
                    fps,
                    args.video_bitrate / 1000,
                    t.elapsed().as_millis()
                );
                created = Some((enc, (*codec).to_string(), tag));
                break;
            }
            Err(e) => log::warn!("视频编码器 {codec} 不可用：{e}"),
        }
    }
    let (encoder, codec_name, tag) = created?;

    let pipe = Arc::new(VidPipe {
        slot: Mutex::new(None),
        cv: Condvar::new(),
        stop: AtomicBool::new(false),
        generation: AtomicU32::new(0),
        keyframe_req: AtomicBool::new(false),
        broken: AtomicBool::new(false),
        send_failed: AtomicBool::new(false),
        aus: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
        dropped: AtomicU64::new(0),
    });
    let spawned = {
        let pipe = Arc::clone(&pipe);
        let shared = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("lrc-host-linux-video".to_string())
            .spawn(move || video_encode_loop(encoder, pipe, shared, tag))
    };
    let handle = match spawned {
        Ok(h) => h,
        Err(e) => {
            log::warn!("视频通道不可用（启动编码线程失败）：{e}");
            return None;
        }
    };
    Some(VideoPipe {
        pipe,
        handle: Some(handle),
        codec_name,
        frame_size: (width, height),
    })
}

fn video_encode_loop(
    mut encoder: FfmpegEncoder,
    pipe: Arc<VidPipe>,
    shared: Arc<Shared>,
    codec: u8,
) {
    loop {
        let job = {
            let mut slot = pipe.lock_slot();
            loop {
                if pipe.stop.load(Ordering::Relaxed) {
                    encoder.shutdown();
                    return;
                }
                if let Some(job) = slot.take() {
                    break job;
                }
                slot = match pipe.cv.wait(slot) {
                    Ok(g) => g,
                    Err(poison) => poison.into_inner(),
                };
            }
        };

        // 切模式之后剩下的旧帧直接丢
        if job.generation != pipe.generation.load(Ordering::Relaxed) {
            continue;
        }
        if pipe.keyframe_req.swap(false, Ordering::Relaxed) {
            if let Err(e) = encoder.request_keyframe() {
                log::warn!("视频：请求 IDR 失败：{e}");
            }
        }

        let aus: Vec<Vec<u8>> = match encoder.encode(&job.frame.bgra, job.frame.stride) {
            Ok(a) => a,
            Err(e) => {
                log::warn!("视频编码失败，永久回退块模式：{e}");
                pipe.broken.store(true, Ordering::Relaxed);
                encoder.shutdown();
                return;
            }
        };
        let key = encoder.last_au_was_keyframe();
        for au in aus {
            if job.generation != pipe.generation.load(Ordering::Relaxed) {
                break;
            }
            if au.len() > lrc_proto::message::MAX_VIDEO_AU {
                log::warn!(
                    "视频 AU 过大 {} > {}，丢弃",
                    au.len(),
                    lrc_proto::message::MAX_VIDEO_AU
                );
                continue;
            }
            let msg = Message::VideoAu(lrc_proto::VideoAu {
                ts_ms: job.ts_ms,
                seq: job.seq,
                codec,
                flags: if key { 1 } else { 0 },
                data: &au,
            });
            let payload = msg.encode();
            if let Err(e) = shared.send(&payload) {
                log::warn!("视频：发送码流失败：{e}");
                pipe.send_failed.store(true, Ordering::Relaxed);
                encoder.shutdown();
                return;
            }
            pipe.aus.fetch_add(1, Ordering::Relaxed);
            pipe.bytes
                .fetch_add(payload.len() as u64 + 4, Ordering::Relaxed);
        }
    }
}

/// Keep capture cadence independent of how long the X11 readback takes.
fn next_capture_at(scheduled: Instant, started: Instant, interval: Duration) -> Instant {
    let deadline = scheduled + interval;
    if deadline > started {
        deadline
    } else {
        // Skip missed slots after a stall to avoid a burst of catch-up frames.
        started + interval
    }
}

fn capture_loop(
    args: &Args,
    info: lrc_linux::DisplayInfo,
    region: Option<lrc_linux::Region>,
    shared: Arc<Shared>,
    path: &'static str,
    caps: NegotiatedCaps,
    mut window: Option<WindowHost<lrc_linux::X11Source>>,
) -> Result<(), String> {
    let mut capturer = lrc_linux::X11Capturer::new_with_region(info, region)
        .map_err(|e| format!("创建 X11 采集器失败：{e}"))?;
    // 鼠标注入要加采集区域原点，否则单屏模式下点击整体偏移
    let (mut origin_x, mut origin_y) = capturer.origin();
    lrc_linux::set_pointer_origin(origin_x, origin_y);
    let mut grid = Grid::new(BLOCK_SIZE, capturer.size().0, capturer.size().1)
        .ok_or_else(|| format!("网格非法 {}x{}", capturer.size().0, capturer.size().1))?;
    // 当前推流尺寸：运行中切屏后由新采集器覆盖，光标换算也用它
    let (mut out_w, mut out_h) = capturer.size();
    log::info!("采集路径：{}", capturer.path_name());
    let mut hashes: Vec<u64> = vec![0; grid.count() as usize];
    let mut have_prev = false;
    let mut force_full = true;

    let opts = lrc_codec::Options {
        jpeg_quality: args.quality,
        ..lrc_codec::Options::default()
    };
    // 视频通道（NVENC）：全屏运动内容走它，否则块模式 intra-only 会把链路打爆
    let mut video = start_video(args, out_w, out_h, Arc::clone(&shared), &caps);
    let mut mode_switch = ModeSwitch::new(video.is_some());
    let mut total_video_dropped: u64 = 0;
    match video.as_ref() {
        Some(v) => log::info!(
            "视频通道就绪：{}（块模式仍是默认，运动度高才切；--video {}）",
            v.codec_name(),
            args.video.label()
        ),
        None => log::info!("视频通道：不可用，只用块模式（--video {}）", args.video.label()),
    }
    let video_interval = Duration::from_secs_f64(1.0 / f64::from(args.video_max_fps.max(1)));
    let mut video_gen: u32 = 0;
    let mut last_video_counters = (0u64, 0u64);
    let mut block_traffic = lrc_adapt::BlockTraffic::default();
    let frame_interval = Duration::from_secs_f64(1.0 / f64::from(args.fps.max(1)));
    let mut next_grab_at = Instant::now();
    let session_start = Instant::now();

    let mut seq: u32 = 0;
    let mut block_encoder = BlockEncoder::new();
    let mut changed: Vec<(u32, u64)> = Vec::new();
    let mut frame_chunks: Vec<Vec<u8>> = Vec::new();
    let mut total = Stats::default();
    let mut sec = Stats::default();
    let mut last_report = Instant::now();
    let mut capture_failures: u32 = 0;
    let mut cur_size = (out_w, out_h);
    // 光标：X11 的 GetImage 不含光标，必须走 XFixes 单独抓（位置 + 位图）
    let mut cursor_watcher = match lrc_linux::CursorWatcher::new(None) {
        Ok(w) => Some(w),
        Err(e) => {
            log::warn!("光标采集不可用（客户端将看不到鼠标）：{e}");
            None
        }
    };
    let mut last_cursor_poll = Instant::now() - Duration::from_millis(100);
    let cursor_poll_interval = Duration::from_millis(16);

    log::info!(
        "推流 {}x{}（整屏 {}x{}） = {}x{} 块（{}px），上限 {}fps，JPEG q{}，视频 {}kbps@{}fps",
        out_w,
        out_h,
        info.width,
        info.height,
        grid.blocks_x,
        grid.blocks_y,
        BLOCK_SIZE,
        args.fps,
        args.quality,
        args.video_bitrate / 1000,
        args.video_max_fps
    );

    loop {
        if shared.stop() {
            break;
        }

        // 客户端请求切换显示输出：重建采集器 → 更新区域原点 → 下一帧整帧重同步。
        // 状态更新顺序与 Windows 版一致：采集器、原点、尺寸、整帧标志，最后立刻取帧。
        if let Some(index) = shared.take_display_request() {
            match display_region(index) {
                Ok(region) => match lrc_linux::X11Capturer::new_with_region(info, region) {
                    Ok(fresh) => {
                        capturer = fresh;
                        let (ox, oy) = capturer.origin();
                        origin_x = ox;
                        origin_y = oy;
                        lrc_linux::set_pointer_origin(ox, oy);
                        let (w, h) = capturer.size();
                        log::info!("已切换到显示输出 #{index}：{w}x{h}+{ox}+{oy}，下一帧整帧重同步");
                        // 视频编码器按旧尺寸建的：尺寸不一致就本会话禁用（与 Windows 版一致）
                        if let Some(v) = video.as_ref() {
                            let (vw, vh) = v.frame_size();
                            if (vw, vh) != (w, h) {
                                log::warn!(
                                    "新显示 {w}x{h} 与视频编码器 {vw}x{vh} 尺寸不一致 → 本会话禁用视频通道"
                                );
                                mode_switch.disable();
                                video = None;
                            }
                        }
                        out_w = w;
                        out_h = h;
                        force_full = true;
                        have_prev = false;
                        mode_switch.reset_streaks();
                        next_grab_at = Instant::now();
                        if let Some(host) = window.as_mut() {
                            // 切屏后窗口坐标仍以 root 为基准，视口先回整桌面重新枚举。
                            host.announce_desktop();
                        }
                    }
                    Err(e) => log::warn!("切换显示输出 #{index} 失败，保持当前画面：{e}"),
                },
                Err(e) => log::warn!("忽略显示输出切换请求 #{index}：{e}"),
            }
        }

        // ---------- 窗口模式：列表/视口推进（C1/C2/C5/C6/C7）----------
        let mut window_active = false;
        if let Some(host) = window.as_mut() {
            if let Some(id) = shared.take_window_request() {
                host.request(id);
            }
            if shared.take_window_refresh() {
                host.request(lrc_proto::WINDOW_REFRESH);
            }
            let tick = host.tick(Instant::now());
            if let Some(list) = tick.list {
                let n = list.len();
                if let Err(e) = shared.send(&Message::WindowList(list).encode()) {
                    log::warn!("发送 WindowList 失败：{e}");
                    break;
                }
                log::info!("已下发 WindowList（{n} 个窗口）");
            }
            if let Some(rect) = tick.rect {
                // C2：先发 CaptureRect，紧跟着的下一帧必须是 FULL（下面 force_full）。
                if let Err(e) = shared.send(&Message::CaptureRect(rect).encode()) {
                    log::warn!("发送 CaptureRect 失败：{e}");
                    break;
                }
                let vp = host.capture_rect();
                match lrc_linux::Region::new(vp.x, vp.y, vp.w, vp.h) {
                    Some(region) => {
                        match lrc_linux::X11Capturer::new_with_region(info, Some(region)) {
                            Ok(fresh) => {
                                capturer = fresh;
                                let (ox, oy) = capturer.origin();
                                origin_x = ox;
                                origin_y = oy;
                                lrc_linux::set_pointer_origin(ox, oy);
                                let (w, h) = capturer.size();
                                out_w = w;
                                out_h = h;
                                force_full = true;
                                have_prev = false;
                                // 窗口模式 v1 只用块模式（VideoAu 是整帧语义，没有 viewport）。
                                mode_switch.disable();
                                video = None;
                                log::info!(
                                    "视口变更 → {w}x{h}+{ox}+{oy} reason={}；CaptureRect 已发，紧跟 FULL",
                                    rect.reason
                                );
                            }
                            Err(e) => log::warn!("切换窗口视口失败，保持当前画面：{e}"),
                        }
                    }
                    None => log::warn!(
                        "窗口视口非法 {}x{}+{}+{}，保持当前画面",
                        vp.w, vp.h, vp.x, vp.y
                    ),
                }
                next_grab_at = Instant::now();
            }
            if tick.paused {
                // C5：选中窗口最小化 → 暂停发帧，恢复后自动续播。
                std::thread::sleep(Duration::from_millis(100));
                next_grab_at = Instant::now();
                continue;
            }
            window_active = host.is_window();
        }
        if window_active && mode_switch.mode() == VidMode::Video {
            mode_switch.force_blocks();
            force_full = true;
        }

        // 统计行（每秒一行）。注意：判定/统计都必须跑，--stats 只控制打印，
        // 否则不开 --stats 时判据②永远不生效。
        {
            let elapsed = last_report.elapsed();
            if elapsed >= Duration::from_secs(1) {
                let d = elapsed.as_secs_f64().max(0.001);
                // 视频通道累计（这一秒的增量）
                let (vaus, vbytes) = video
                    .as_ref()
                    .map(|v| v.counters())
                    .unwrap_or((0, 0));
                let dvaus = vaus.saturating_sub(last_video_counters.0);
                let dvbytes = vbytes.saturating_sub(last_video_counters.1);
                last_video_counters = (vaus, vbytes);
                let mode_label = match mode_switch.mode() {
                    VidMode::Video => "video",
                    VidMode::Blocks => "blocks",
                };
                // 视频邮箱丢弃（编码跟不上采集时才会涨）
                if let Some(v) = video.as_ref() {
                    let d = v.dropped();
                    if d > total_video_dropped {
                        total_video_dropped = d;
                    }
                }
                if mode_switch.mode() == VidMode::Video {
                    block_traffic.finish_video_interval(d, args.video_bitrate);
                } else if mode_switch.available()
                    && block_traffic.should_enter_video(d, args.video_bitrate)
                {
                    log::info!("分块增量持续超过视频码率阈值，切到视频模式并请求 IDR");
                    if let Some(v) = video.as_ref() {
                        video_gen = v.new_generation();
                        v.request_keyframe();
                    }
                    mode_switch.force_video();
                    force_full = false;
                }
                if args.stats {
                println!(
                    "t={:.1} fps={:.1} blocks={} sent_frames={} bytes={} kbps={:.1} idle_frames={} dropped={} sec_bytes={} cursor_msgs={} full_resends={} mode={} video_kbps={:.1} video_fps={:.1} video_drop={} video_avail={} level=0 stage=原生 scale=1.00 path={} udp_rtt={} udp_loss={} enc_us_max={}",
                    session_start.elapsed().as_secs_f64(),
                    sec.frames as f64 / d,
                    sec.blocks,
                    total.frames,
                    total.bytes,
                    (sec.bytes as f64 * 8.0 / 1000.0) / d,
                    sec.idle,
                    sec.dropped,
                    sec.bytes,
                    sec.cursor,
                    sec.full_resends,
                    mode_label,
                    (dvbytes as f64 * 8.0 / 1000.0) / d,
                    dvaus as f64 / d,
                    total_video_dropped,
                    mode_switch.available(),
                    path,
                    shared.udp_rtt_ms(),
                    shared.udp_loss_permille(),
                    sec.encode_us_max
                );
                let _ = std::io::stdout().flush();
                }
                total.frames = total.frames.saturating_add(sec.frames);
                total.blocks = total.blocks.saturating_add(sec.blocks);
                total.bytes = total.bytes.saturating_add(sec.bytes);
                total.idle = total.idle.saturating_add(sec.idle);
                total.dropped = total.dropped.saturating_add(sec.dropped);
                total.full_resends = total.full_resends.saturating_add(sec.full_resends);
                total.cursor = total.cursor.saturating_add(sec.cursor);
                total.encode_us_sum = total.encode_us_sum.saturating_add(sec.encode_us_sum);
                total.encode_us_max = total.encode_us_max.max(sec.encode_us_max);
                sec = Stats::default();
                last_report = Instant::now();
            }
        }

        // 光标：位置变了发 CursorPos，形状变了再补一条 CursorShape（客户端缓存位图）
        if last_cursor_poll.elapsed() >= cursor_poll_interval {
            last_cursor_poll = Instant::now();
            if let Some(cw) = cursor_watcher.as_mut() {
                if let Some(st) = cw.poll() {
                    if let Some(shape) = st.shape.as_ref() {
                        if let Some(payload) = encode_cursor_shape(shape) {
                            if let Err(e) = shared.send(&payload) {
                                log::warn!("发送光标形状失败：{e}");
                                break;
                            }
                            sec.cursor += 1;
                        }
                    }
                    // 单屏模式下光标坐标要换算成采集区域内的相对坐标，
                    // 跑到区域外就当作不可见（客户端不该在别的屏上画光标）。
                    let rel_x = st.x - origin_x;
                    let rel_y = st.y - origin_y;
                    let inside = rel_x >= 0
                        && rel_y >= 0
                        && u32::try_from(rel_x).map_or(false, |v| v < out_w)
                        && u32::try_from(rel_y).map_or(false, |v| v < out_h);
                    let pos = Message::CursorPos(lrc_proto::CursorPos {
                        x: clamp_i16(rel_x.clamp(0, i32::from(i16::MAX))),
                        y: clamp_i16(rel_y.clamp(0, i32::from(i16::MAX))),
                        visible: st.visible && inside,
                    })
                    .encode();
                    if let Err(e) = shared.send(&pos) {
                        log::warn!("发送光标位置失败：{e}");
                        break;
                    }
                    sec.cursor += 1;
                }
            }
        }

        // 帧率节流
        let now = Instant::now();
        if now < next_grab_at {
            let wait = next_grab_at
                .saturating_duration_since(now)
                .min(MAX_THROTTLE_SLEEP);
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            continue;
        }

        let scheduled_grab = next_grab_at;
        next_grab_at = next_capture_at(scheduled_grab, now, frame_interval);

        // 抓整帧（X11 没有脏区通知）
        let frame = match capturer.capture() {
            Ok(f) => {
                capture_failures = 0;
                f
            }
            Err(e) => {
                capture_failures = capture_failures.saturating_add(1);
                log::warn!("采集失败（第 {capture_failures} 次）：{e}");
                if capture_failures > MAX_CAPTURE_FAILURES {
                    return Err(format!("采集连续失败 {capture_failures} 次，放弃会话"));
                }
                std::thread::sleep(Duration::from_millis(50));
                next_grab_at = Instant::now();
                continue;
            }
        };
        // 尺寸变化（分辨率/旋转）：重建网格
        if (frame.width, frame.height) != cur_size {
            match Grid::new(BLOCK_SIZE, frame.width, frame.height) {
                Some(g) => {
                    log::info!(
                        "屏幕尺寸变化 {}x{}，重建块网格 {}x{}",
                        frame.width,
                        frame.height,
                        g.blocks_x,
                        g.blocks_y
                    );
                    hashes = vec![0; g.count() as usize];
                    grid = g;
                    cur_size = (frame.width, frame.height);
                    have_prev = false;
                    force_full = true;
                }
                None => {
                    log::warn!("帧尺寸非法 {}x{}，跳过", frame.width, frame.height);
                    continue;
                }
            }
        }

        // 流控：未确认字节太多就丢这一帧
        if shared.ack_fresh() && shared.inflight_bytes() > MAX_INFLIGHT_BYTES {
            sec.dropped += 1;
            force_full = true;
            next_grab_at = Instant::now() + frame_interval;
            log::debug!("流控丢帧：未确认字节 {}", shared.inflight_bytes());
            continue;
        }

        let request_full = shared.request_full.swap(false, Ordering::Relaxed);
        let send_full = force_full || !have_prev || request_full;

        // 全网格哈希 + 差分（Linux 只能全扫）
        changed.clear();
        for idx in 0..grid.count() {
            let Some(rect) = grid.block_rect(idx, frame.width, frame.height) else {
                continue;
            };
            let Some(offset) = pixel_offset(&rect, frame.stride) else {
                continue;
            };
            if offset >= frame.bgra.len() {
                continue;
            }
            let h = hash_block(&frame.bgra[offset..], frame.stride, rect.w, rect.h);
            let known = hashes.get(idx as usize).copied().unwrap_or(0);
            if send_full || !have_prev || known != h {
                changed.push((idx, h));
            }
        }

        // 模式判定：运动度高就切视频通道（块模式 intra-only 撑不住全屏视频）。
        // ⚠ 整帧重发（force_full / 首帧）时 changed 必然是 100%，那是"补帧"不是"运动"，
        // 喂给判定器会造成"刚切回块模式、下一帧又被判成高运动"的来回抖动。
        if mode_switch.mode() == VidMode::Video && !send_full {
            block_traffic.record_video_changes(changed.len());
        }
        if send_full || block_traffic.keep_video() {
            mode_switch.reset_streaks();
        } else if let Some(new_mode) = mode_switch.observe(changed.len(), grid.count() as usize) {
            block_traffic = lrc_adapt::BlockTraffic::default();
            match new_mode {
                VidMode::Video => {
                    if let Some(v) = video.as_ref() {
                        log::info!(
                            "切视频模式：本帧 {} / {} 块变化（阈值 {:.2}）",
                            changed.len(),
                            grid.count(),
                            VID_ENTER_RATIO
                        );
                        video_gen = v.new_generation();
                        // 新世代第一帧必须是 IDR，客户端才能立刻接上
                        v.request_keyframe();
                        // 视频模式不发块帧，这个标志会一直挂着并让判定器误判"整帧重发"，
                        // 必须在切进来的这一刻清掉，否则永远切不回块模式。
                        force_full = false;
                    }
                }
                VidMode::Blocks => {
                    log::info!("切回块模式（运动消退），发一整帧干净画面");
                    if let Some(v) = video.as_ref() {
                        video_gen = v.new_generation();
                    }
                    // 回块模式：客户端需要一张完整底图
                    force_full = true;
                    have_prev = false;
                }
            }
        }

        // 视频模式：整帧交给编码线程（单槽邮箱，不排队），块模式不再逐块编码
        if mode_switch.mode() == VidMode::Video {
            match video.as_mut() {
                Some(v) if !v.is_broken() && !v.send_failed() => {
                    if frame.width != v.frame_size().0 || frame.height != v.frame_size().1 {
                        log::warn!(
                            "画面尺寸变了（{}x{} != 编码器 {}x{}），回块模式",
                            frame.width,
                            frame.height,
                            v.frame_size().0,
                            v.frame_size().1
                        );
                        mode_switch.disable();
                        block_traffic = lrc_adapt::BlockTraffic::default();
                        video = None;
                        force_full = true;
                        have_prev = false;
                        continue;
                    }
                    // 视频模式下也要把本帧哈希记为"已知"，否则下一帧的差分
                    // 永远和进视频模式前那一帧比，changed_ratio 降不下来、切不回块模式。
                    for &(idx, h) in &changed {
                        if let Some(slot) = hashes.get_mut(idx as usize) {
                            *slot = h;
                        }
                    }
                    have_prev = true;
                    v.submit(Arc::new(frame), seq, video_gen);
                    sec.frames += 1;
                    next_grab_at = next_capture_at(scheduled_grab, now, video_interval);
                    continue;
                }
                _ => {
                    // 编码器挂了：永久回块模式
                    log::warn!("视频通道不可用，永久回块模式");
                    mode_switch.disable();
                    block_traffic = lrc_adapt::BlockTraffic::default();
                    video = None;
                    force_full = true;
                    have_prev = false;
                    continue;
                }
            }
        }

        if changed.is_empty() {
            // 零变化零发送
            sec.idle += 1;
            continue;
        }

        let encode_started = Instant::now();
        let blocks = block_encoder.encode(
            BlockFrame {
                grid,
                width: frame.width,
                height: frame.height,
                bgra: &frame.bgra,
                stride: frame.stride,
            },
            &changed,
            &opts,
        );
        let used = blocks.len();
        let encode_us = encode_started.elapsed().as_micros() as u64;
        sec.encode_us_max = sec.encode_us_max.max(encode_us);
        sec.encode_us_sum = sec.encode_us_sum.saturating_add(encode_us);
        if used == 0 {
            log::warn!("本帧变化块全部编码失败，跳过");
            continue;
        }

        // 大帧分片：UDP 有序交付下，一条大消息丢一个分片就要等整条补齐
        let lens: Vec<usize> = blocks.iter().map(|s| s.data.len()).collect();
        let ranges = split_block_ranges(&lens, VIDEO_FRAME_CHUNK_BYTES);
        frame_chunks.clear();
        let mut frame_ok = true;
        for (ci, range) in ranges.iter().enumerate() {
            if range.is_empty() {
                continue;
            }
            let entries: Vec<BlockEntry<'_>> = blocks[range.clone()]
                .iter()
                .map(|s| BlockEntry {
                    idx: s.idx,
                    codec: s.codec,
                    data: s.data.as_slice(),
                })
                .collect();
            let msg = Message::VideoFrame(VideoFrame {
                seq,
                flags: chunk_flags(ci, send_full),
                base_seq: shared.ack_seq(),
                block_size: BLOCK_SIZE,
                blocks_x: grid.blocks_x,
                blocks_y: grid.blocks_y,
                entries,
            });
            let payload = msg.encode();
            if payload.len() > lrc_proto::MAX_PAYLOAD {
                log::warn!(
                    "分片过大 {} > {}，本帧丢弃",
                    payload.len(),
                    lrc_proto::MAX_PAYLOAD
                );
                frame_ok = false;
                break;
            }
            frame_chunks.push(payload);
        }
        let chunks_sent = frame_chunks.len();
        let payload_total: usize = frame_chunks.iter().map(|p| p.len()).sum();
        if chunks_sent == 0 {
            frame_ok = false;
        }
        if frame_ok {
            if let Err(e) = shared.send_batch(&frame_chunks) {
                log::warn!("发送帧失败：{e}");
                break;
            }
        }
        if !frame_ok {
            force_full = true;
            continue;
        }

        // 只有真正发出去，才把"客户端已知状态"推进到当前
        for slot in blocks {
            if let Some(h) = hashes.get_mut(slot.idx as usize) {
                *h = slot.hash;
            }
        }
        have_prev = true;
        force_full = false;
        seq = seq.wrapping_add(1);
        sec.frames += 1;
        sec.blocks += used as u64;
        let wire_bytes = payload_total + 4 * chunks_sent;
        sec.bytes += wire_bytes as u64;
        if !send_full && mode_switch.available() {
            block_traffic.record_delta(used, wire_bytes);
        }
        if request_full {
            sec.full_resends += 1;
        }
        if chunks_sent > 1 {
            log::debug!("大帧拆成 {chunks_sent} 条发（{used} 块 / {payload_total} 字节）");
        }
    }

    let session_secs = session_start.elapsed().as_secs_f64().max(0.001);
    log::info!(
        "会话结束，总计 t={:.1} fps={:.1} sent_frames={} blocks={} bytes={} kbps={:.1} idle_frames={} dropped={} full_resends={} path={}",
        session_secs,
        total.frames as f64 / session_secs,
        total.frames,
        total.blocks,
        total.bytes,
        (total.bytes as f64 * 8.0 / 1000.0) / session_secs,
        total.idle,
        total.dropped,
        total.full_resends,
        path
    );
    Ok(())
}

// ─────────────────────────── 测试 ───────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_schedule_stays_on_cadence_and_skips_missed_deadlines() {
        let scheduled = Instant::now();
        let interval = Duration::from_secs_f64(1.0 / 60.0);
        let slightly_late = scheduled + Duration::from_millis(2);
        assert_eq!(
            next_capture_at(scheduled, slightly_late, interval),
            scheduled + interval
        );

        let stalled = scheduled + interval * 3;
        assert_eq!(next_capture_at(scheduled, stalled, interval), stalled + interval);
    }

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn local_caps_gate_video_and_never_claim_window_mode() {
        let auto = parse_args(argv(&["--password", "1"])).expect("parse");
        let caps = local_caps(&auto);
        assert!(caps.supports(feature_bits::VIDEO_H264));
        assert!(caps.supports(feature_bits::VIDEO_HEVC));
        // 窗口模式已实现；音频仍未接。
        assert!(caps.supports(feature_bits::WINDOW_MODE));
        assert!(!caps.supports(feature_bits::AUDIO_OPUS));

        let off = parse_args(argv(&["--password", "1", "--video", "off"])).expect("parse");
        assert_eq!(local_caps(&off).codec_mask & codec_bits::H264, 0);

        // 客户端只声明 H.264：交集里没有 HEVC，编码器回落到 H.264。
        let peer = Caps {
            features: feature_bits::VIDEO_H264,
            codec_mask: codec_bits::H264,
            ..Caps::default()
        };
        let n = NegotiatedCaps::intersect(local_caps(&auto), peer);
        assert!(n.supports_codec(codec_bits::H264));
        assert!(!n.supports_codec(codec_bits::HEVC));

        // 老客户端不发 ClientCaps：按 legacy 交集，视频必须关闭。
        let legacy = NegotiatedCaps::intersect(local_caps(&auto), legacy_peer_caps());
        assert_eq!(legacy.preferred_video_codec(), 0);
    }

    #[test]
    fn legacy_peer_still_gets_blocks_and_keyboard() {
        let args = parse_args(argv(&["--password", "1"])).expect("parse");
        let n = NegotiatedCaps::intersect(local_caps(&args), legacy_peer_caps());
        assert!(n.block_mode());
        assert!(n.supports(feature_bits::KEYBOARD));
        assert!(!n.window_mode());
    }

    #[test]
    fn cli_defaults() {
        let a = parse_args(argv(&["--password", "1234"])).expect("parse");
        assert_eq!(a.password, "1234");
        assert_eq!(a.listen, "0.0.0.0:7800");
        assert_eq!(a.display, None);
        assert_eq!(a.region, None);
        assert_eq!(a.monitor, None);
        assert_eq!(a.fps, 30);
        assert_eq!(a.quality, 85);
        assert!(!a.stats);
        assert_eq!(a.signal, None);
        assert_eq!(a.room, 1);
        assert_eq!(a.p2p, P2pMode::Auto);
        assert_eq!(a.peer_wait, 60);
    }

    #[test]
    fn managed_mode_requires_session_auth_only() {
        let args = parse_args(argv(&["--managed"])).unwrap();
        assert!(args.managed && args.password.is_empty());
        assert!(parse_args(argv(&["--managed", "--password", "old-password"])).is_err());
    }

    #[test]
    fn cli_all_flags() {
        let a = parse_args(argv(&[
            "--password=secret",
            "--listen",
            "127.0.0.1:9000",
            "--display",
            ":1",
            "--fps",
            "24",
            "--quality",
            "70",
            "--stats",
            "--signal",
            "1.2.3.4:7801",
            "--room",
            "9",
            "--p2p",
            "relay",
            "--region",
            "1920x1080+1920+0",
        ]))
        .expect("parse");
        assert_eq!(a.password, "secret");
        assert_eq!(a.listen, "127.0.0.1:9000");
        assert_eq!(a.display.as_deref(), Some(":1"));
        assert_eq!(
            a.region,
            Some(lrc_linux::Region {
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080
            })
        );
        assert_eq!(a.fps, 24);
        assert_eq!(a.quality, 70);
        assert!(a.stats);
        assert_eq!(a.signal, Some("1.2.3.4:7801".parse().expect("addr")));
        assert_eq!(a.room, 9);
        assert_eq!(a.p2p, P2pMode::Relay);
    }

    #[test]
    fn cli_rejects_bad_values() {
        assert!(parse_args(argv(&[])).is_err(), "缺 --password");
        assert!(parse_args(argv(&["--password", ""])).is_err(), "空密码");
        assert!(parse_args(argv(&["--password", "1", "--fps", "0"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--fps", "999"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--quality", "0"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--p2p", "hole"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--peer-wait", "0"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--peer-wait", "99999"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--signal", "nope"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--bogus"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--region", "1920"])).is_err());
    }

    #[test]
    fn peer_wait_custom() {
        let a = parse_args(argv(&["--password", "1", "--peer-wait", "8"])).expect("parse");
        assert_eq!(a.peer_wait, 8);
    }

    #[test]
    fn video_cli_flags() {
        let a = parse_args(argv(&["--password", "1"])).expect("parse");
        assert_eq!(a.video, VidChoice::Auto);
        assert_eq!(a.video_bitrate, 4_000_000);
        assert_eq!(a.video_max_fps, 30);

        let b = parse_args(argv(&[
            "--password",
            "1",
            "--video",
            "h264",
            "--video-bitrate",
            "2500000",
            "--video-max-fps",
            "20",
        ]))
        .expect("parse");
        assert_eq!(b.video, VidChoice::H264);
        assert_eq!(b.video_bitrate, 2_500_000);
        assert_eq!(b.video_max_fps, 20);

        let off = parse_args(argv(&["--password", "1", "--video", "off"])).expect("parse");
        assert_eq!(off.video, VidChoice::Off);

        assert!(parse_args(argv(&["--password", "1", "--video", "vp9"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--video-bitrate", "1"])).is_err());
        assert!(parse_args(argv(&["--password", "1", "--video-max-fps", "0"])).is_err());
    }

    #[test]
    fn video_mode_needs_sustained_motion() {
        let total = 510;
        let mut sw = ModeSwitch::new(true);
        assert_eq!(sw.mode(), VidMode::Blocks);
        // 单帧高运动不够（要连续 3 帧）
        assert_eq!(sw.observe(400, total), None);
        assert_eq!(sw.observe(400, total), None);
        assert_eq!(sw.observe(400, total), Some(VidMode::Video));
        assert_eq!(sw.mode(), VidMode::Video);
        // 回到块模式要连续 30 帧低运动
        for _ in 0..(VID_EXIT_FRAMES - 1) {
            assert_eq!(sw.observe(10, total), None);
        }
        assert_eq!(sw.observe(10, total), Some(VidMode::Blocks));
        assert_eq!(sw.mode(), VidMode::Blocks);
    }

    #[test]
    fn video_mode_requires_encoder() {
        let mut sw = ModeSwitch::new(false);
        for _ in 0..100 {
            assert_eq!(sw.observe(400, 510), None);
        }
        assert_eq!(sw.mode(), VidMode::Blocks);
        // 编码器挂掉后永久禁用
        sw.disable();
        assert!(!sw.available());
        assert_eq!(sw.observe(400, 510), None);
    }

    fn monitor(name: &str, x: i32, w: u32, primary: bool) -> lrc_linux::MonitorInfo {
        lrc_linux::MonitorInfo {
            name: name.to_string(),
            x,
            y: 0,
            width: w,
            height: 1080,
            primary,
        }
    }

    #[test]
    fn display_list_starts_with_whole_desktop() {
        let info = lrc_linux::DisplayInfo {
            width: 3840,
            height: 1080,
            screen: 0,
        };
        let monitors = [
            monitor("DP-1", 0, 1920, true),
            monitor("HDMI-0", 1920, 1920, false),
        ];
        let list = display_list_from(&info, &monitors);
        assert_eq!(list.len(), 3);
        // 0 = 整屏，原点固定 0,0
        assert_eq!(list[0].index, 0);
        assert_eq!((list[0].width, list[0].height), (3840, 1080));
        assert_eq!((list[0].origin_x, list[0].origin_y), (0, 0));
        // 1..= 每台显示器，原点就是它的 root 坐标
        assert_eq!(list[1].index, 1);
        assert_eq!((list[1].origin_x, list[1].height), (0, 1080));
        assert!(list[1].primary);
        assert_eq!(list[2].index, 2);
        assert_eq!(list[2].origin_x, 1920);
        assert!(!list[2].primary);
    }

    #[test]
    fn display_list_caps_at_proto_limit() {
        let info = lrc_linux::DisplayInfo {
            width: 1920,
            height: 1080,
            screen: 0,
        };
        let many: Vec<_> = (0..20)
            .map(|i| monitor(&format!("M{i}"), i as i32 * 1920, 1920, i == 0))
            .collect();
        let list = display_list_from(&info, &many);
        // 0 是整屏，加上最多 15 台显示器
        assert_eq!(list.len(), 16);
        assert!(list.iter().all(|d| d.index < 16));
    }

    #[test]
    fn region_of_maps_one_based_index() {
        let monitors = [
            monitor("DP-1", 0, 1920, true),
            monitor("HDMI-0", 1920, 1920, false),
        ];
        let r = region_of(&monitors, 1).expect("first monitor");
        assert_eq!((r.x, r.width, r.height), (0, 1920, 1080));
        let r = region_of(&monitors, 2).expect("second monitor");
        assert_eq!((r.x, r.width), (1920, 1920));
        // 越界/0 不是"显示器"，0 由 display_region 当作整屏（None）
        assert!(region_of(&monitors, 0).is_err());
        assert!(region_of(&monitors, 3).is_err());
    }

    #[test]
    fn monitor_and_region_are_exclusive() {
        let a = parse_args(argv(&["--password", "1", "--monitor", "DP-1"])).expect("parse");
        assert_eq!(a.monitor.as_deref(), Some("DP-1"));
        assert_eq!(a.region, None);
        assert!(parse_args(argv(&[
            "--password",
            "1",
            "--monitor",
            "DP-1",
            "--region",
            "1920x1080"
        ]))
        .is_err());
    }

    #[test]
    fn display_normalization() {
        assert_eq!(normalize_display(":1"), ":1");
        assert_eq!(normalize_display("1"), ":1");
        assert_eq!(normalize_display(":1.0"), ":1.0");
        assert_eq!(normalize_display("host:1"), "host:1");
    }

    #[test]
    fn p2p_path_selection() {
        let sig = Some("127.0.0.1:7801".parse().expect("addr"));
        assert!(!should_try_p2p(P2pMode::Off, sig));
        assert!(!should_try_p2p(P2pMode::Auto, None));
        assert!(need_tcp_listener(P2pMode::Off, sig));
        assert!(should_try_p2p(P2pMode::Auto, sig));
        assert_eq!(fallback_on_failure(P2pMode::Auto), Fallback::Tcp);
        assert!(need_tcp_listener(P2pMode::Auto, sig));
        assert!(can_retry(P2pMode::Auto));
        assert_eq!(fallback_on_failure(P2pMode::Direct), Fallback::Fatal);
        assert!(!need_tcp_listener(P2pMode::Direct, sig));
        assert!(!can_retry(P2pMode::Direct));
        assert_eq!(punch_timeout(P2pMode::Relay), Duration::ZERO);
        assert_eq!(punch_timeout(P2pMode::Auto), PUNCH_TIMEOUT);
        assert!(!need_tcp_listener(P2pMode::Relay, sig));
    }

    #[test]
    fn block_geometry_1080p() {
        let g = Grid::new(BLOCK_SIZE, 1920, 1080).expect("grid");
        assert_eq!((g.blocks_x, g.blocks_y), (30, 17));
        let r0 = g.block_rect(0, 1920, 1080).expect("rect");
        assert_eq!(pixel_offset(&r0, 1920 * 4), Some(0));
        let r1 = g.block_rect(1, 1920, 1080).expect("rect");
        assert_eq!(pixel_offset(&r1, 1920 * 4), Some(64 * 4));
    }

    #[test]
    fn hash_detects_change() {
        let stride = 64 * 4;
        let mut block = vec![0u8; stride * 64];
        let h1 = hash_block(&block, stride, 64, 64);
        assert_eq!(h1, hash_block(&block, stride, 64, 64));
        block[100] = 1;
        let h2 = hash_block(&block, stride, 64, 64);
        assert_ne!(h1, h2, "改一个字节必须改变哈希");
        let big_stride = 64 * 4 + 16;
        let big = vec![0u8; big_stride * 64];
        let _ = hash_block(&big, big_stride, 64, 64);
    }

    #[test]
    fn chunking_covers_all_blocks() {
        let lens = vec![8 * 1024usize; 500];
        let ranges = split_block_ranges(&lens, VIDEO_FRAME_CHUNK_BYTES);
        assert!(ranges.len() > 50, "4MB 应拆成多条");
        assert_eq!(ranges[0].start, 0);
        assert_eq!(ranges[ranges.len() - 1].end, lens.len());
        for w in ranges.windows(2) {
            assert_eq!(w[0].end, w[1].start);
        }
        for r in &ranges {
            let bytes = VIDEO_FRAME_HEAD_BYTES
                + lens[r.clone()]
                    .iter()
                    .map(|l| BLOCK_ENTRY_BYTES + l)
                    .sum::<usize>();
            assert!(bytes <= VIDEO_FRAME_CHUNK_BYTES);
        }
        assert_eq!(
            split_block_ranges(&[100usize, 200], VIDEO_FRAME_CHUNK_BYTES).len(),
            1
        );
        assert_eq!(chunk_flags(0, true), frame_flags::FULL | frame_flags::KEY);
        assert_eq!(chunk_flags(1, true), 0);
        assert_eq!(chunk_flags(0, false), 0);
    }

    #[test]
    fn scancode_mapping() {
        assert_eq!(scancode_to_keysym(0x1e, false), Some(0x61));
        assert_eq!(scancode_to_keysym(0x02, false), Some(0x31));
        assert_eq!(scancode_to_keysym(0x1c, false), Some(0xff0d));
        assert_eq!(scancode_to_keysym(0x1c, true), Some(0xff8d));
        assert_eq!(scancode_to_keysym(0x2a, false), Some(0xffe1));
        assert_eq!(scancode_to_keysym(0x3b, false), Some(0xffbe));
        assert_eq!(scancode_to_keysym(0x44, false), Some(0xffc7));
        assert_eq!(scancode_to_keysym(0x47, true), Some(0xff50));
        assert_eq!(scancode_to_keysym(0x48, false), Some(0xffb8));
        assert_eq!(scancode_to_keysym(0x37, false), Some(0xffaa));
        assert_eq!(scancode_to_keysym(0x37, true), Some(0xff61));
        assert_eq!(scancode_to_keysym(0x45, true), Some(0xff7f));
        assert_eq!(scancode_to_keysym(0x29, false), Some(0x60));
        assert_eq!(scancode_to_keysym(0x0200, false), None);
        assert_eq!(x11_button(lrc_proto::input::mouse_button::LEFT), 1);
        assert_eq!(x11_button(lrc_proto::input::mouse_button::RIGHT), 3);
        assert_eq!(x11_button(lrc_proto::input::mouse_button::MIDDLE), 2);
        // 滚轮：dy 已经是格数，正=向上 → X11 负数=向上
        assert_eq!(wheel_dy_to_x11(1), -1);
        assert_eq!(wheel_dy_to_x11(-1), 1);
        assert_eq!(wheel_dy_to_x11(3), -3);
        assert_eq!(unicode_keysym(0x41), 0x41);
        assert_eq!(unicode_keysym(0x4e2d), 0x0100_4e2d);
    }

    #[test]
    fn auth_mac_is_stable() {
        let nc = [7u8; NONCE_LEN];
        let ns = [9u8; NONCE_LEN];
        let m1 = compute_mac("1234", &nc, &ns);
        let m2 = compute_mac("1234", &nc, &ns);
        assert_eq!(m1, m2);
        assert_ne!(m1, compute_mac("12345", &nc, &ns));
        assert_ne!(m1, compute_mac("1234", &ns, &nc));
        assert!(ct_eq(&m1, &m2));
        assert!(!ct_eq(&m1, &[0u8; 32]));
        assert!(!ct_eq(&m1, &[0u8; 31]));
    }

    #[test]
    fn nonce_is_not_constant() {
        let a = make_nonce(1);
        let b = make_nonce(2);
        assert_ne!(a, b);
        assert_eq!(a.len(), NONCE_LEN);
    }
}
