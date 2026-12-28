//! Linux 被控端：X11 采集 → 64×64 块哈希差分 → 编码 → 传输；输入回放。
//!
//! 用法（与 Windows 版一致）：
//!   lrc-host-linux --password 1234 [--display :1] [--listen 0.0.0.0:7800]
//!                  [--signal <vps>:7801 --room 1 --p2p auto|relay|direct|off]
//!                  [--monitor DP-1 | --region 1920x1080+0+0]
//!
//! 与 Windows 版 crates/lrc-host 的差别（平台相关部分）：
//! - 采集：XDamage 跳过静止帧，读回后靠块哈希计算增量
//! - 输入：通过 XKB 物理键名将 Windows 扫描码对应到 XTEST keycode，字符输入按 keysym 回放
//! - 多显示器：Windows 版按 DXGI 输出逐屏推；Linux 版是**单个 X root**，
//!   双屏会被合成一张（例如 3840x1080）。只想推一台屏时用 --monitor / --region
//!   裁出那块矩形，ServerHello 报的是这块的尺寸，输入坐标也按这块换算。
//! - 媒体：v1 块/视频通道保持原样；v2 会话支持 MediaCaps 协商、视频 MediaPacket+FEC、
//!   块模式补丁层（ANCHOR 基底）、feedback/CC 与 ClockSync（spec/REALTIME-MEDIA.md）。
//! - v2 运行中切显示输出 / 采集尺寸变化：重建编码器 + 重置补丁基底 + CaptureRect，会话不断
//! - 不做：音频、自适应控制器、窗口模式 v2（v2 下仍不声明 WINDOW_MODE）

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, Mac};
use lrc_codec::frame::{pixel_offset, BlockEncoder, BlockFrame, EncodedBlock};
use lrc_linux::input::scancode_to_keysym;
use lrc_media::patch::{DirtyTracker, PatchResendGate};
use lrc_media::sender::FrameSender;
use lrc_proto::media::{
    clock_sync_kind, datagram, encode_patch_blob, frame_id_cmp, keyframe_reason,
    media_id_from_nonce, ClockSync, ContentHint, MediaCaps, MediaFeedback, NegotiatedMedia,
    PatchTile, VideoCodec, DEFAULT_FEC_PCT, MAX_MEDIA_FRAME,
};
use lrc_proto::{
    auth_reason, capture_reason, clipboard_kind, codec_bits, feature_bits, frame_flags,
    legacy_peer_caps, negotiate_version, text_status, AuthResult, BlockEntry, Caps, CaptureRect,
    ClientHello, Clipboard, DisplayInfo as ProtoDisplay, Grid, InputEvent, Message, NegotiatedCaps,
    Pong, ServerHello, SessionRoute, TextCommit, TextResult, VideoFrame, WindowKey,
    PROTO_VERSION_V2,
};
use lrc_transport::account::{self, Role};
use lrc_transport::link::{self, LinkPacket, LinkReader, LinkWriter};
use lrc_transport::managed::{self, Managed};
use lrc_udp::media::{Cc, CcConfig, CcDecision, FeedbackInbox, Pacer};
use lrc_udp::UdpConn;
use lrc_video::{FfmpegEncoder, VideoEncoder};
use lrc_window::{RectI, ViewportTarget, WindowHost};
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

/// v2 会话：等客户端 MediaCaps（500ms）与 ContentHint（300ms）的上限（spec §5.1）。
// 与客户端同口径：弱网下控制包重传可能超过 500ms，等 1.5s 才不会误判。
const V2_MEDIA_CAPS_WAIT: Duration = Duration::from_millis(1500);
const V2_CONTENT_HINT_WAIT: Duration = Duration::from_millis(300);
/// ANCHOR 确认窗口下限（§6.4：500ms 未确认视为丢包，必须重发锚点，不得提前开补丁）。
const V2_ANCHOR_CONFIRM_MIN_US: u64 = 500_000;
/// ANCHOR 确认窗口在 pacing 传输时间之外的余量（客户端重组/解码/feedback 周期 + RTT）。
const V2_ANCHOR_CONFIRM_MARGIN_US: u64 = 400_000;
/// 单轮 ANCHOR 最多发送次数（含首发）；仍未确认则结束会话（客户端回退 v1）。
const V2_ANCHOR_MAX_ATTEMPTS: u32 = 4;
/// ANCHOR 确认后等 100ms 再发补丁：给客户端留出锚点解码/基底切换时间。
const V2_PATCH_START_DELAY: Duration = Duration::from_millis(100);
/// 等编码器产出 ANCHOR 的上限；超时结束会话（客户端会回退 v1）。
const V2_ANCHOR_PRODUCE_TIMEOUT: Duration = Duration::from_secs(6);
/// ANCHOR 迟迟不确认（丢包）时的重发次数上限。
/// v2 CC 的 QP 边界（与 Windows host 一致；本轮不做动态码率/分辨率）。
const V2_BASE_QP: u8 = 26;
/// CC 码率落地的最小间隔：改码率要重启 ffmpeg，太频繁会持续掉帧。
const V2_CC_BITRATE_MIN_INTERVAL: Duration = Duration::from_secs(2);

/// CC 目标码率是否值得落地（§6.6）：<20% 变化且距上次不足 2s 就不重启编码器。
fn should_apply_bitrate(applied_bps: u32, target_bps: u32, since_last: Duration) -> bool {
    if target_bps == 0 || target_bps == applied_bps {
        return false;
    }
    if since_last >= V2_CC_BITRATE_MIN_INTERVAL {
        return true;
    }
    let delta = target_bps.abs_diff(applied_bps);
    let pct = if applied_bps == 0 {
        100
    } else {
        delta.saturating_mul(100) / applied_bps
    };
    pct >= 20
}
const V2_MAX_QP: u8 = 40;
/// v2 端点在 v1 Caps 里报的真实帧率下限（§5.1：≥60，除非硬件上限更低）。
const V2_ADVERTISED_MIN_FPS: u32 = 60;

/// v2 补丁 / ANCHOR keyframe 的 pacing 预算（§6.5；与 Windows host 一致默认 8Mbps）。
/// 可用环境变量 `LRC_V2_PACE_MBPS`（8–20）覆盖；调高只影响大帧的首包延迟，不影响普通视频帧。
const V2_MEDIA_PACE_BPS: u64 = lrc_media::patch::MIN_PACE_BPS;
/// pacing 速率可配置区间（Mbps）：低于 8 会让 700KB 帧超过客户端补丁 deadline 预算。
const V2_PACE_MBPS_MIN: u64 = V2_MEDIA_PACE_BPS / 1_000_000;
const V2_PACE_MBPS_MAX: u64 = 20;
/// 整批媒体超过该字节数才摊开发送：小补丁不值得引入额外延迟（与 Windows host 一致）。
const V2_PACE_THRESHOLD_BYTES: usize = 64 * 1024;
/// pacing 单次 sleep 上限（微秒）：逐包检查 stop，不长时间占住发送线程。
const V2_PACE_MAX_SLEEP_US: u64 = 5_000;
/// PATCH 态 FEC 控制器节拍（§6.6/LRC-002）：只调 FEC，不动 target/step/编码器。
const V2_PATCH_FEC_TICK_MS: u64 = 200;
/// PATCH 态 FEC 下限（%）。
const V2_PATCH_FEC_FLOOR_PCT: u16 = 5;
/// 高丢包档每拍增加（%）。
const V2_PATCH_FEC_UP_HIGH_PCT: u16 = 5;
/// 中丢包档每拍增加（%）。
const V2_PATCH_FEC_UP_MID_PCT: u16 = 2;
/// 安静窗口每拍回落（%）。
const V2_PATCH_FEC_DECAY_PCT: u16 = 1;
/// loss ≥ 该值（‰）走 +5% 档（20‰ = 2%）。
const V2_PATCH_FEC_LOSS_HIGH: u16 = 20;
/// loss ≥ 该值（‰）走 +2% 档；低于该值视为安静窗口（10‰ = 1%）。
const V2_PATCH_FEC_LOSS_MID: u16 = 10;
/// 连续安静窗口达到该时长后开始回落（§6.6「无丢包约 3s」）。
const V2_PATCH_FEC_QUIET_MS: u64 = 3_000;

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
            "--display" => {
                display = Some(normalize_display(&take_value(
                    &mut it,
                    inline_val.clone(),
                    &name,
                )?))
            }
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
                    other => return Err(format!("--video 只支持 off|auto|h264，收到 {other}")),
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
                fps = v
                    .parse::<u32>()
                    .map_err(|_| format!("--fps 需要整数，收到 {v}"))?;
                if fps == 0 || fps > 240 {
                    return Err(format!("--fps 应在 1..=240，收到 {fps}"));
                }
            }
            "--quality" => {
                let v = take_value(&mut it, inline_val.clone(), &name)?;
                let q = v
                    .parse::<u32>()
                    .map_err(|_| format!("--quality 需要整数，收到 {v}"))?;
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
                room = v
                    .parse::<u32>()
                    .map_err(|_| format!("--room 需要整数，收到 {v}"))?;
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
                    other => {
                        return Err(format!("--p2p 只支持 auto|off|direct|relay，收到 {other}"))
                    }
                };
            }
            other => return Err(format!("未知参数 {other}")),
        }
    }
    // 与 Windows 版一致：允许用环境变量 LRC_PASSWORD 提供共享密码，
    // 避免密码出现在进程命令行里；账号模式（--managed）忽略该变量。
    if !managed && password.is_none() {
        password = std::env::var("LRC_PASSWORD")
            .ok()
            .filter(|value| !value.is_empty());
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
    // 线上问题追溯：commit/构建时间由 crates/lrc-linux/build.rs 在编译期注入（LRC-011）。
    log::info!("{}", lrc_linux::build_info::startup_line("lrc-host-linux"));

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
    let Some(relay) = args
        .signal
        .filter(|_| should_try_p2p(args.p2p, args.signal))
    else {
        return accept_tcp(listener);
    };
    // 只开了 P2P、没有 TCP 兜底：直接在当前线程等（没有别的事可做）
    if listener.is_none() {
        return establish_udp(relay, args.room, args.p2p, args.peer_wait, None)
            .map_err(|e| format!("P2P/relay 不可用（{e}），--p2p {} 不降级", args.p2p.label()));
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
                log::info!(
                    "TCP 链路就绪：path={} peer={peer}（已取消 P2P 等待）",
                    link::PATH_TCP
                );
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
    /// 客户端最近确认的 seq / 已收字节 / ACK 有效期（会话单调毫秒，0 表示未收到）。
    ack_seq: AtomicU32,
    ack_bytes: AtomicU64,
    ack_valid_until_ms: AtomicU64,
    /// 与 VideoAck.recv_bytes 同口径，只计消息 payload，不含 TCP 长度前缀。
    sent_bytes: AtomicU64,
    /// 客户端请求整帧
    request_full: AtomicBool,
    /// v1 客户端的帧率上限。未收到提示时沿用本机设置。
    frame_rate_hint: AtomicU16,
    /// 客户端请求切换显示输出（-1 = 无请求）；采集线程取走后清回 -1
    select_display: AtomicI32,
    /// UDP 链路的 RTT（毫秒 ×10）与丢包（千分比），由读线程发布
    path_status: lrc_transport::managed::PathStatus,
    udp_rtt_x10: AtomicU32,
    udp_loss_permille: AtomicU32,
    /// 本次会话是否协商开启窗口模式（决定读线程是否接受 SelectWindow）
    window_mode: AtomicBool,
    /// 客户端请求选择的窗口 id（0=桌面，0xFFFFFFFF=刷新）；采集线程取走后清空
    select_window: Mutex<Option<u32>>,
    /// 客户端请求刷新窗口列表
    window_refresh: AtomicBool,
    /// 当前生效的 (协议窗口 id, X11 窗口号)，(0, 0) 为桌面，切换中/最小化为 None。
    input_target: Mutex<Option<(u32, u32)>>,
    /// 只接受首次协商的交集，不能用重复 ClientCaps 在会话中途打开剪贴板。
    input_caps: OnceLock<NegotiatedCaps>,
    last_input_request: AtomicU32,
    clipboard: OnceLock<lrc_linux::clipboard::Handle>,
    /// 会话起点（v2 媒体 capture/send 时间戳、ClockSync t1/t2 共用同一单调时钟域）。
    session_start: Instant,
    /// 协商后的协议版本（stats 用；v1 会话为 1）。
    proto_version: AtomicU16,
    /// v2 媒体上下文；OnceLock 未设置 = v1 会话，所有 v2 分支都不进入。
    v2: OnceLock<Arc<V2Media>>,
    /// 本端 v1 Caps（v2 会话收到 ClientCaps 时回 HostCaps 用）。
    host_caps: OnceLock<Caps>,
    /// 客户端 ContentHint（v2 握手后保存，供诊断/后续 CC 使用）。
    content_hint: Mutex<Option<ContentHint>>,
    /// 客户端 MediaCaps（v2 握手时保存，供诊断/迟到消息比对）。
    client_media_caps: Mutex<Option<MediaCaps>>,
}

impl Shared {
    fn new(writer: LinkWriter) -> Self {
        Self {
            writer: Mutex::new(writer),
            stop: AtomicBool::new(false),
            peer_gone: AtomicBool::new(false),
            ack_seq: AtomicU32::new(0),
            ack_bytes: AtomicU64::new(0),
            ack_valid_until_ms: AtomicU64::new(0),
            sent_bytes: AtomicU64::new(0),
            request_full: AtomicBool::new(false),
            frame_rate_hint: AtomicU16::new(u16::MAX),
            select_display: AtomicI32::new(-1),
            path_status: Default::default(),
            udp_rtt_x10: AtomicU32::new(0),
            udp_loss_permille: AtomicU32::new(0),
            window_mode: AtomicBool::new(false),
            select_window: Mutex::new(None),
            window_refresh: AtomicBool::new(false),
            input_target: Mutex::new(Some((0, 0))),
            input_caps: OnceLock::new(),
            last_input_request: AtomicU32::new(0),
            clipboard: OnceLock::new(),
            session_start: Instant::now(),
            proto_version: AtomicU16::new(1),
            v2: OnceLock::new(),
            host_caps: OnceLock::new(),
            content_hint: Mutex::new(None),
            client_media_caps: Mutex::new(None),
        }
    }

    fn stop(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn capture_intervals(&self, block_fps: u32, video_fps: u32) -> (Duration, Duration) {
        let hint = u32::from(self.frame_rate_hint.load(Ordering::Relaxed));
        let interval = |cap: u32| Duration::from_secs_f64(1.0 / f64::from(cap.min(hint).max(1)));
        (interval(block_fps), interval(video_fps))
    }

    fn input_enabled(&self, feature: u32) -> bool {
        self.input_caps
            .get()
            .is_some_and(|caps| !caps.view_only() && caps.supports(feature))
    }

    fn start_clipboard(self: &Arc<Self>) {
        let sync = self.input_enabled(feature_bits::CLIPBOARD);
        if !sync && !self.input_enabled(feature_bits::TEXT_COMMIT) {
            return;
        }
        // 剪贴板线程不能反过来持有会话；最后一个会话句柄释放后必须停止监听。
        let session = Arc::downgrade(self);
        let handle = lrc_linux::clipboard::spawn_with_sync(sync, move |text| {
            let Some(shared) = session.upgrade() else {
                return;
            };
            if shared.stop() || !shared.input_enabled(feature_bits::CLIPBOARD) {
                return;
            }
            let msg = Message::Clipboard(Clipboard {
                kind: clipboard_kind::SET,
                text: &text,
            })
            .encode();
            if let Err(e) = shared.send(&msg) {
                log::debug!("发送剪贴板失败：{e}");
            }
        });
        if let Some(handle) = handle {
            let _ = self.clipboard.set(handle);
            log::info!(
                "剪贴板同步={sync}，整段输入={}",
                self.input_enabled(feature_bits::TEXT_COMMIT)
            );
        } else {
            log::warn!("剪贴板不可用：连不上 X11 显示");
        }
    }

    fn window_key_enabled(&self) -> bool {
        const REQUIRED: u32 = feature_bits::WINDOW_KEY
            | feature_bits::WINDOW_MODE
            | feature_bits::KEYBOARD
            | feature_bits::TEXT_COMMIT;
        self.input_caps
            .get()
            .is_some_and(|caps| !caps.view_only() && caps.features & REQUIRED == REQUIRED)
    }

    fn input_target(&self) -> Option<(u32, u32)> {
        *self.input_target.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn allow_input_event(&self, ev: &InputEvent) -> bool {
        if self.stop() || self.input_caps.get().is_some_and(NegotiatedCaps::view_only) {
            return false;
        }
        // 单窗按键必须带目标。切换中尚无有效目标，不允许裸按键绕过焦点校验。
        !matches!(ev, InputEvent::Key { .. } | InputEvent::KeyUnicode { .. })
            || !self.window_key_enabled()
            || self.input_target() == Some((0, 0))
    }

    /// 两种带回执的输入共用序号。先占用序号，失败或丢回执也不能重放。
    fn begin_input(&self, request_id: u32, window_id: u32) -> Result<u32, u8> {
        if self.stop() || !self.input_enabled(feature_bits::TEXT_COMMIT) {
            return Err(text_status::UNAVAILABLE);
        }
        if request_id
            <= self
                .last_input_request
                .fetch_max(request_id, Ordering::Relaxed)
        {
            return Err(text_status::UNCERTAIN);
        }
        let (id, xid) = self.input_target().ok_or(text_status::FOCUS_CHANGED)?;
        if id != window_id || (id != 0 && (!self.window_mode() || xid == 0)) {
            return Err(text_status::FOCUS_CHANGED);
        }
        Ok(xid)
    }

    fn window_key(&self, req: WindowKey) -> u8 {
        if !self.window_key_enabled() || self.stop() {
            return text_status::UNAVAILABLE;
        }
        if !req.is_valid() {
            return text_status::INVALID;
        }
        let xid = match self.begin_input(req.request_id, req.window_id) {
            Ok(xid) => xid,
            Err(status) => return status,
        };
        lrc_linux::input::send_window_key(xid, req, || {
            !self.stop() && self.input_target() == Some((req.window_id, xid))
        })
    }

    fn text_commit(self: &Arc<Self>, req: TextCommit<'_>) -> u8 {
        if !req.is_valid() {
            return text_status::INVALID;
        }
        let id = req.window_id;
        let xid = match self.begin_input(req.request_id, id) {
            Ok(xid) => xid,
            Err(status) => return status,
        };
        let Some(clipboard) = self.clipboard.get() else {
            return text_status::UNAVAILABLE;
        };
        // 排队期间采集线程可能发现窗口关闭或最小化，回车前也要重查。
        let session = Arc::downgrade(self);
        clipboard.paste(req.text, (id != 0).then_some(xid), req.submit, move || {
            session
                .upgrade()
                .is_some_and(|s| !s.stop() && s.input_target() == Some((id, xid)))
        })
    }

    fn send_input_result(&self, request_id: u32, status: u8) {
        let result = Message::TextResult(TextResult { request_id, status });
        if let Err(e) = self.send(&result.encode()) {
            log::warn!("发送输入结果失败：{e}");
        }
    }

    fn set_input_target(&self, target: Option<(u32, u32)>) {
        let mut active = self.input_target.lock().unwrap_or_else(|e| e.into_inner());
        // 抓屏线程发布确认结果时，下一次切换可能已抵达读线程。
        *active = if self.select_display.load(Ordering::Relaxed) >= 0
            || self
                .select_window
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
        {
            None
        } else {
            target
        };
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
            .fetch_add(payload.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    /// 连续发多条消息（一次持锁，中间不会插进别的消息）。
    fn send_batch(&self, payloads: &[Vec<u8>]) -> std::io::Result<()> {
        let mut w = self.writer_guard();
        let mut total = 0u64;
        for p in payloads {
            w.send(p)?;
            total = total.saturating_add(p.len() as u64);
        }
        self.sent_bytes.fetch_add(total, Ordering::Relaxed);
        Ok(())
    }

    fn ack_seq(&self) -> u32 {
        self.ack_seq.load(Ordering::Relaxed)
    }

    fn ack_fresh(&self) -> bool {
        // 与 Windows host 保持一致。旧 ACK 失效后靠传输层背压，避免永久丢帧。
        self.elapsed_ms() < self.ack_valid_until_ms.load(Ordering::Acquire)
    }

    fn inflight_bytes(&self) -> u64 {
        self.sent_bytes
            .load(Ordering::Relaxed)
            .saturating_sub(self.ack_bytes.load(Ordering::Relaxed))
    }

    // 切窗切屏时将拒绝裸键，先释放桌面上本会话按住的键。
    fn release_desktop_keys(&self) {
        if self.window_key_enabled() && self.input_target() == Some((0, 0)) {
            lrc_linux::input::release_session_keys();
        }
    }

    /// 接收线程登记"客户端要切显示输出"。
    fn request_display(&self, index: u8) {
        self.release_desktop_keys();
        self.select_display
            .store(i32::from(index), Ordering::Relaxed);
        self.set_input_target(None);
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
        self.release_desktop_keys();
        let mut slot = self
            .select_window
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        *slot = Some(id);
        drop(slot);
        self.set_input_target(None);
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
        self.ack_valid_until_ms
            .store(self.elapsed_ms().saturating_add(2_000), Ordering::Release);
    }

    fn set_udp_stats(&self, st: lrc_udp::UdpStats) {
        self.path_status.observe(&st);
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

    // ------------------------------------------------------------ v2 媒体

    fn set_proto_version(&self, version: u16) {
        self.proto_version.store(version, Ordering::Relaxed);
    }

    fn proto_version(&self) -> u16 {
        self.proto_version.load(Ordering::Relaxed)
    }

    /// 鉴权成功且双方版本为 2 后调用：控制消息切 v2 framing。
    fn enter_v2(&self) {
        self.writer_guard().enter_v2();
    }

    /// 会话单调微秒（MediaPacket.capture/send_ts_us、ClockSync t1/t2 用）。
    fn elapsed_us(&self) -> u64 {
        u64::try_from(self.session_start.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    /// 会话单调毫秒（CC/补丁状态机用）。
    fn elapsed_ms(&self) -> u64 {
        u64::try_from(self.session_start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn v2_media(&self) -> Option<&Arc<V2Media>> {
        self.v2.get()
    }

    /// 登记 v2 媒体上下文（只允许设置一次）。
    fn set_v2_media(&self, media: Arc<V2Media>) {
        if self.v2.set(media).is_err() {
            log::warn!("v2 媒体上下文重复设置（忽略）");
        }
    }

    fn set_host_caps(&self, caps: Caps) {
        let _ = self.host_caps.set(caps);
    }

    fn host_caps(&self) -> Option<&Caps> {
        self.host_caps.get()
    }

    fn set_content_hint(&self, hint: Option<ContentHint>) {
        *lock_mutex(&self.content_hint) = hint;
    }

    fn set_client_media_caps(&self, caps: MediaCaps) {
        *lock_mutex(&self.client_media_caps) = Some(caps);
    }

    /// 校验 v2 媒体数据报长度（外层 kind 起总长 ≤1200B，§5.3）。
    fn check_media_datagram(datagram: &[u8]) -> std::io::Result<()> {
        if datagram.len() > lrc_proto::media::MEDIA_DATAGRAM_MAX {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "v2 媒体数据报 {}B 超过 {}B",
                    datagram.len(),
                    lrc_proto::media::MEDIA_DATAGRAM_MAX
                ),
            ));
        }
        Ok(())
    }

    /// 发送一批 v2 媒体数据报（≤1200B；不可靠、不重连）。
    ///
    /// 每包单独取写锁：分片之间允许控制消息/光标插入，不会把写端锁一占到底。
    fn send_media_batch(&self, datagrams: &[Vec<u8>]) -> std::io::Result<()> {
        let mut total = 0u64;
        for datagram in datagrams {
            Self::check_media_datagram(datagram)?;
            self.writer_guard().send_media(datagram)?;
            total = total.saturating_add(datagram.len() as u64);
        }
        self.sent_bytes.fetch_add(total, Ordering::Relaxed);
        Ok(())
    }

    /// 补丁 / ANCHOR 的批量发送：整批超过 `V2_PACE_THRESHOLD_BYTES` 时按 `pace_bps` 摊开（§6.5）。
    ///
    /// - 逐包取令牌，sleep 时不持写锁（控制消息/光标可在包间隙发送）；
    /// - 单次 sleep ≤5ms，期间检查 stop，会话结束不会卡在 pacing 里；
    /// - 发包前把 `send_ts_us` 改写成真实的 pacing 后时刻（§5.4：send_ts 必须是发送时刻）。
    fn send_media_batch_paced(
        &self,
        datagrams: &mut [Vec<u8>],
        pace_bps: u64,
        key: bool,
    ) -> std::io::Result<()> {
        let total: usize = datagrams.iter().map(Vec::len).sum();
        if !should_pace_media(total, pace_bps) {
            return self.send_media_batch(datagrams);
        }
        let Some(v2) = self.v2.get() else {
            return self.send_media_batch(datagrams);
        };
        let mut sent = 0u64;
        for datagram in datagrams.iter_mut() {
            Self::check_media_datagram(datagram)?;
            loop {
                if self.stop() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::Interrupted,
                        "会话已停止，取消 pacing 发送",
                    ));
                }
                let now_us = self.elapsed_us();
                let wait_us = {
                    let mut pacer = lock_mutex(&v2.pacer);
                    pace_media_try(&mut pacer, now_us, datagram.len(), key).err()
                };
                match wait_us {
                    None => break,
                    Some(wait_us) => {
                        std::thread::sleep(Duration::from_micros(wait_us.max(1)));
                    }
                }
            }
            rewrite_send_ts(datagram, self.elapsed_us());
            self.writer_guard().send_media(datagram)?;
            sent = sent.saturating_add(datagram.len() as u64);
        }
        self.sent_bytes.fetch_add(sent, Ordering::Relaxed);
        Ok(())
    }

    /// 把一个编码 AU 打包成 v2 MediaPacket/FEC 数据报并发送；返回 frame_id。
    fn v2_send_video_au(
        &self,
        au: &[u8],
        key: bool,
        anchor: bool,
        capture_ts_us: u64,
        capture_frame: &Arc<lrc_linux::Frame>,
    ) -> Result<u32, String> {
        let Some(v2) = self.v2.get() else {
            return Err("v2 媒体上下文未初始化".to_string());
        };
        let send_ts_us = self.elapsed_us();
        let mut frame = {
            let mut sender = lock_mutex(&v2.sender);
            let fec_pct = sender.fec_pct();
            let fps = v2.negotiated.max_fps.max(1);
            sender
                .build_video_frame(au, key, anchor, capture_ts_us, send_ts_us, fec_pct, fps)
                .map_err(|e| e.to_string())?
        };
        if anchor {
            // ANCHOR 关键帧也过 pacer（§6.5）：大关键帧不瞬时打满链路。
            self.send_media_batch_paced(&mut frame.packets, v2.pace_bps, true)
                .map_err(|e| format!("发送媒体包失败：{e}"))?;
        } else {
            // 普通视频帧不 pacing：避免给实时画面加固定延迟。
            self.send_media_batch(&frame.packets)
                .map_err(|e| format!("发送媒体包失败：{e}"))?;
        }
        lock_mutex(&v2.sender).mark_sent(&frame);
        v2.video_frames.fetch_add(1, Ordering::Relaxed);
        v2.media_bytes
            .fetch_add(frame.bytes as u64, Ordering::Relaxed);
        v2.last_frame_id.store(frame.frame_id, Ordering::Relaxed);
        v2.last_frame_bits
            .store((au.len() as u64).saturating_mul(8), Ordering::Relaxed);
        v2.last_frame_key.store(key, Ordering::Relaxed);
        if anchor {
            // 先存锚点画面（采集线程据此刷新“客户端已知哈希”），最后才发布 base。
            *lock_mutex(&v2.anchor_frame) = Some((frame.frame_id, Arc::clone(capture_frame)));
            // 先记帧大小再发布 base：采集线程按它算 ANCHOR 确认窗口（pacing 传输预算）。
            v2.anchor_bytes
                .store(u32::try_from(frame.bytes).unwrap_or(u32::MAX), Ordering::Relaxed);
            v2.base.store(frame.frame_id, Ordering::Release);
            v2.anchors.fetch_add(1, Ordering::Relaxed);
            log::info!(
                "v2: 发出 ANCHOR keyframe frame_id={}（{}B，{} 包）→ 补丁基底",
                frame.frame_id,
                frame.bytes,
                frame.packets.len()
            );
        }
        Ok(frame.frame_id)
    }

    /// 发送一帧补丁（base 必须非 0）；返回补丁 frame_id。
    fn v2_send_patch(
        &self,
        blob: &[u8],
        base_frame_id: u32,
        capture_ts_us: u64,
    ) -> Result<u32, String> {
        let Some(v2) = self.v2.get() else {
            return Err("v2 媒体上下文未初始化".to_string());
        };
        let send_ts_us = self.elapsed_us();
        let mut frame = {
            let mut sender = lock_mutex(&v2.sender);
            sender
                .build_patch_frame(blob, base_frame_id, capture_ts_us, send_ts_us)
                .map_err(|e| e.to_string())?
        };
        // 补丁是突发大帧：按 8Mbps 预算摊开（§6.5），不瞬时打满链路。
        self.send_media_batch_paced(&mut frame.packets, v2.pace_bps, false)
            .map_err(|e| format!("发送补丁包失败：{e}"))?;
        lock_mutex(&v2.sender).mark_sent(&frame);
        v2.patches.fetch_add(1, Ordering::Relaxed);
        v2.media_bytes
            .fetch_add(frame.bytes as u64, Ordering::Relaxed);
        Ok(frame.frame_id)
    }

    /// 收到客户端 MediaFeedback：去重 + 更新 applied/highest + 喂 CC（补丁模式不喂）。
    fn v2_on_feedback(&self, feedback: &MediaFeedback) {
        let Some(v2) = self.v2.get() else {
            return;
        };
        if feedback.media_id != v2.media_id {
            log::debug!(
                "v2: 丢弃 media_id 不匹配的 feedback（{} != {:#x}）",
                feedback.media_id,
                v2.media_id
            );
            return;
        }
        if !lock_mutex(&v2.feedback).push(*feedback) {
            return; // 乱序/重复 feedback
        }
        v2.applied.store(feedback.frame_id, Ordering::Relaxed);
        v2.highest.store(feedback.highest_seen, Ordering::Relaxed);
        let now_ms = self.elapsed_ms() as i64;
        // PATCH 模式不喂视频 CC：补丁是几十 KB 的突发，到达间隔抖动不代表视频编码过载
        // （Windows 侧修正过：补丁突发会把 target 打崩）。applied 已在上面更新（锚点确认要用）。
        if v2.patching.load(Ordering::Acquire) {
            log::trace!(
                "v2: PATCH 模式 feedback 不喂 CC（loss={}‰ late={} grad={}us recv={}kbps）",
                feedback.loss_permille,
                feedback.late_drop,
                feedback.delay_gradient_us,
                feedback.recv_bitrate_bps / 1000
            );
            return;
        }
        let _ = lock_mutex(&v2.cc).on_feedback(feedback, now_ms);
        log::trace!(
            "v2 feedback: seq={} frame_id={} highest={} loss={}‰ grad={}us late={}",
            feedback.feedback_seq,
            feedback.frame_id,
            feedback.highest_seen,
            feedback.loss_permille,
            feedback.delay_gradient_us,
            feedback.late_drop
        );
    }

    /// CC 200ms 决策节拍（内部按时间节流；只在 UDP + 视频模式由采集线程调用）。
    fn v2_cc_tick(&self, now_ms: i64, rtt_ms: u32) -> Option<CcDecision> {
        let v2 = self.v2.get()?;
        let mut cc = lock_mutex(&v2.cc);
        cc.set_rtt_ms(rtt_ms);
        let frame_id = v2.last_frame_id.load(Ordering::Relaxed);
        if frame_id != 0 {
            cc.note_frame(
                frame_id,
                v2.last_frame_bits.load(Ordering::Relaxed),
                v2.last_frame_key.load(Ordering::Relaxed),
            );
        }
        Some(cc.tick(now_ms))
    }

    fn v2_set_fec_pct(&self, pct: u16) {
        if let Some(v2) = self.v2.get() {
            v2.fec_pct.store(pct, Ordering::Relaxed);
            lock_mutex(&v2.sender).set_fec_pct(pct);
        }
    }

    /// 标记当前是否处于补丁模式：补丁态编码线程只允许发出 ANCHOR keyframe。
    fn v2_set_patching(&self, patching: bool) {
        if let Some(v2) = self.v2.get() {
            v2.patching.store(patching, Ordering::Release);
        }
    }

    fn v2_patching(&self) -> bool {
        self.v2
            .get()
            .map(|v| v.patching.load(Ordering::Acquire))
            .unwrap_or(false)
    }

    fn v2_base_frame_id(&self) -> u32 {
        self.v2
            .get()
            .map(|v| v.base.load(Ordering::Acquire))
            .unwrap_or(0)
    }

    fn v2_applied_frame_id(&self) -> u32 {
        self.v2
            .get()
            .map(|v| v.applied.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// 最新一条 MediaFeedback 的丢包率（‰）；PATCH 态 FEC 控制器用（LRC-002）。
    fn v2_latest_loss_permille(&self) -> Option<u16> {
        let v2 = self.v2.get()?;
        lock_mutex(&v2.feedback).latest().map(|f| f.loss_permille)
    }

    /// 接收线程登记客户端的 KeyframeRequest：普通 IDR；无基底/补丁态再请求 ANCHOR。
    fn v2_request_keyframe(&self, reason: u8, base_frame_id: u32) {
        let Some(v2) = self.v2.get() else {
            return;
        };
        v2.keyframe_req.store(true, Ordering::Relaxed);
        // 补丁态下普通 keyframe 会被编码线程丢弃，必须转成 ANCHOR；
        // 从未有过基底（首个关键帧）时也需要 ANCHOR。
        if self.v2_base_frame_id() == 0 || v2.patching.load(Ordering::Acquire) {
            v2.anchor_req.store(true, Ordering::Relaxed);
        }
        log::debug!("v2 KeyframeRequest reason={reason} base={base_frame_id}");
    }

    /// 请求一帧 KEY|ANCHOR（首次会话/视频→补丁切换/补丁失败时用）。
    fn v2_request_anchor(&self) {
        if let Some(v2) = self.v2.get() {
            v2.keyframe_req.store(true, Ordering::Relaxed);
            v2.anchor_req.store(true, Ordering::Relaxed);
        }
    }

    /// v2：清掉当前补丁基底（切屏/换尺寸后旧 ANCHOR 与新画面不再对应）。
    fn v2_reset_base(&self) {
        if let Some(v2) = self.v2.get() {
            v2.base.store(0, Ordering::Release);
        }
    }

    fn v2_anchor_requested(&self) -> bool {
        self.v2
            .get()
            .map(|v| v.anchor_req.load(Ordering::Acquire))
            .unwrap_or(false)
    }

    fn v2_clear_anchor_request(&self) {
        if let Some(v2) = self.v2.get() {
            v2.anchor_req.store(false, Ordering::Release);
        }
    }

    /// 编码线程消费一次关键帧请求；返回是否请求过。
    fn v2_take_keyframe_request(&self) -> bool {
        self.v2
            .get()
            .map(|v| v.keyframe_req.swap(false, Ordering::Relaxed))
            .unwrap_or(false)
    }

    /// 取走编码线程刚发出的 ANCHOR 画面（用来精确刷新块哈希）。
    fn v2_take_anchor_frame(&self) -> Option<(u32, Arc<lrc_linux::Frame>)> {
        let v2 = self.v2.get()?;
        lock_mutex(&v2.anchor_frame).take()
    }

    /// 最近一次 ANCHOR 的线上字节数（确认窗口按 pacing 传输时间加预算，LRC-009）。
    fn v2_anchor_bytes(&self) -> u32 {
        self.v2
            .get()
            .map(|v| v.anchor_bytes.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    /// 当前会话的 pacing 速率（bps；LRC_V2_PACE_MBPS 8–20，默认 8Mbps）。
    fn v2_pace_bps(&self) -> u64 {
        self.v2
            .get()
            .map(|v| v.pace_bps)
            .unwrap_or(V2_MEDIA_PACE_BPS)
    }

    /// v2 会话统计摘要（会话结束日志）。
    fn v2_summary(&self) -> Option<String> {
        let v2 = self.v2.get()?;
        let stats = lock_mutex(&v2.sender).stats().clone();
        Some(format!(
            "media_id={:#010x} 视频帧={} 补丁={} ANCHOR={} 媒体字节={} 分片帧={} FEC parity={} 丢弃={} 最高已见={}",
            v2.media_id,
            v2.video_frames.load(Ordering::Relaxed),
            v2.patches.load(Ordering::Relaxed),
            v2.anchors.load(Ordering::Relaxed),
            v2.media_bytes.load(Ordering::Relaxed),
            stats.frames_sent,
            stats.fec_parity_sent,
            stats.dropped_frames,
            v2.highest.load(Ordering::Relaxed),
        ))
    }
}

/// 通用 Mutex 取值：毒化时照样用内部值（媒体线程 panic 不该让整条会话卡死）。
fn lock_mutex<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match m.lock() {
        Ok(g) => g,
        Err(poison) => poison.into_inner(),
    }
}

/// 解析 `LRC_V2_PACE_MBPS`：只接受 8–20，其它值回退默认 8Mbps（便于复现验收的 10Mbps 档）。
fn parse_pace_mbps(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|v| (V2_PACE_MBPS_MIN..=V2_PACE_MBPS_MAX).contains(v))
        .map(|v| v.saturating_mul(1_000_000))
        .unwrap_or(V2_MEDIA_PACE_BPS)
}

fn v2_pace_bps() -> u64 {
    let raw = std::env::var("LRC_V2_PACE_MBPS").ok();
    parse_pace_mbps(raw.as_deref())
}

/// ANCHOR 确认窗口（微秒）：max(500ms, 帧字节*8/pace_bps + 余量)（§6.4/LRC-009）。
///
/// pacing 后大锚点的传输时间必须计入确认窗口，否则 700KB 锚点在 8Mbps 下还没发完
/// 就会被当成「未确认」而重发。keyframe 走 2× 突发只会更早发完，这里按标称速率保守估算；
/// `pace_bps=0` 时只保留最小窗口。
fn anchor_confirm_window_us(frame_bytes: u64, pace_bps: u64) -> u64 {
    let tx_us = if pace_bps == 0 {
        0
    } else {
        frame_bytes
            .saturating_mul(8)
            .saturating_mul(1_000_000)
            / pace_bps
    };
    tx_us
        .saturating_add(V2_ANCHOR_CONFIRM_MARGIN_US)
        .max(V2_ANCHOR_CONFIRM_MIN_US)
}

/// 超时未确认时是否还能再发一次 ANCHOR（最多 `V2_ANCHOR_MAX_ATTEMPTS` 次，含首发）。
fn anchor_retry_allowed(attempts: u32) -> bool {
    attempts < V2_ANCHOR_MAX_ATTEMPTS
}

/// 媒体批量是否值得 pacing：小批直接发，避免给普通小补丁增加固定延迟。
fn should_pace_media(total_bytes: usize, pace_bps: u64) -> bool {
    pace_bps > 0 && total_bytes > V2_PACE_THRESHOLD_BYTES
}

/// 从令牌桶尝试为 `bytes` 取令牌；不足时返回下一次 sleep 的微秒数（≤5ms，方便检查 stop）。
fn pace_media_try(pacer: &mut Pacer, now_us: u64, bytes: usize, key: bool) -> Result<(), u64> {
    if pacer.can_send(now_us, bytes, key) {
        Ok(())
    } else {
        // delay_us 只会返回正数（rate>0 时）；clamp 兜底到 1..=5ms。
        Err(pacer
            .delay_us(now_us, bytes, key)
            .clamp(1, V2_PACE_MAX_SLEEP_US))
    }
}

/// MediaPacket/FEC 数据报里 `send_ts_us` 的字节偏移（§5.4/§5.5）。
fn send_ts_offset(kind: u8) -> Option<usize> {
    match kind {
        datagram::MEDIA_VIDEO | datagram::MEDIA_PATCH => Some(30),
        datagram::MEDIA_FEC => Some(20),
        _ => None,
    }
}

/// pacing 后、发送前改写 `send_ts_us`：客户端按它算延迟梯度，必须是真实发送时刻（§5.4）。
fn rewrite_send_ts(datagram: &mut [u8], send_ts_us: u64) -> bool {
    let Some(offset) = datagram.first().copied().and_then(send_ts_offset) else {
        return false;
    };
    let Some(slot) = datagram.get_mut(offset..offset + 8) else {
        return false;
    };
    slot.copy_from_slice(&send_ts_us.to_le_bytes());
    true
}

/// v2 会话的媒体发送/接收状态（写端仍由 Shared 持有）。
struct V2Media {
    media_id: u32,
    negotiated: NegotiatedMedia,
    /// 视频 AU / 补丁共享的 frame_id 序列 + FEC 生成。
    sender: Mutex<FrameSender>,
    /// 最近一条有效 MediaFeedback（按 feedback_seq 去重）。
    feedback: Mutex<FeedbackInbox>,
    /// 延迟梯度拥塞控制（PATCH 模式不 tick）。
    cc: Mutex<Cc>,
    /// 补丁 / ANCHOR 大帧的令牌桶（§6.5）；普通视频帧不走它。
    pacer: Mutex<Pacer>,
    /// pacing 速率（bps；`LRC_V2_PACE_MBPS` 8–20，默认 8Mbps）。
    pace_bps: u64,
    /// 当前 FEC 百分比（CC 决策落地，stats/诊断用）。
    fec_pct: AtomicU16,
    /// feedback 确认的最新已应用媒体帧（补丁基底确认用）。
    applied: AtomicU32,
    /// 客户端已见最高 frame_id。
    highest: AtomicU32,
    /// 当前补丁基底（ANCHOR frame_id；0 = 还没有）。
    base: AtomicU32,
    /// 当前是否补丁模式（编码线程据此丢弃普通 KEY/P 帧，只放 ANCHOR）。
    patching: AtomicBool,
    /// 客户端/CC 请求的关键帧（编码线程消费）。
    keyframe_req: AtomicBool,
    /// 下一次关键帧必须是 ANCHOR（编码线程消费）。
    anchor_req: AtomicBool,
    video_frames: AtomicU64,
    patches: AtomicU64,
    anchors: AtomicU64,
    media_bytes: AtomicU64,
    /// 最近发出的媒体帧（CC 帧预算判定用）。
    last_frame_id: AtomicU32,
    last_frame_bits: AtomicU64,
    last_frame_key: AtomicBool,
    /// ANCHOR 对应的采集画面（采集线程取走刷新块哈希）。
    anchor_frame: Mutex<Option<(u32, Arc<lrc_linux::Frame>)>>,
    /// 最近一次 ANCHOR 的线上字节数（确认窗口按 pacing 传输时间加预算，LRC-009）。
    anchor_bytes: AtomicU32,
}

impl V2Media {
    fn new(negotiated: NegotiatedMedia, media_id: u32, display_size: (u32, u32)) -> Self {
        let fec_max_pct = negotiated.fec_max_pct.min(50);
        let fec_pct = DEFAULT_FEC_PCT.min(fec_max_pct);
        let cc = Cc::new_at(CcConfig::from_media(&negotiated, V2_BASE_QP, V2_MAX_QP), 0);
        let pace_bps = v2_pace_bps();
        log::info!(
            "v2 媒体上下文：media_id={:#010x} {}x{} 视频={} fps≤{} fec≤{}% cc_target={}kbps pace={}Mbps",
            media_id,
            display_size.0,
            display_size.1,
            negotiated
                .preferred_video_codec()
                .map(VideoCodec::label)
                .unwrap_or("none"),
            negotiated.max_fps,
            negotiated.fec_max_pct,
            cc.target_bps() / 1000,
            pace_bps / 1_000_000,
        );
        Self {
            media_id,
            negotiated,
            sender: Mutex::new(FrameSender::new(media_id, fec_pct, fec_max_pct)),
            feedback: Mutex::new(FeedbackInbox::new()),
            cc: Mutex::new(cc),
            pacer: Mutex::new(Pacer::new(pace_bps)),
            pace_bps,
            fec_pct: AtomicU16::new(fec_pct),
            applied: AtomicU32::new(0),
            highest: AtomicU32::new(0),
            base: AtomicU32::new(0),
            patching: AtomicBool::new(false),
            keyframe_req: AtomicBool::new(false),
            anchor_req: AtomicBool::new(false),
            video_frames: AtomicU64::new(0),
            patches: AtomicU64::new(0),
            anchors: AtomicU64::new(0),
            media_bytes: AtomicU64::new(0),
            last_frame_id: AtomicU32::new(0),
            last_frame_bits: AtomicU64::new(0),
            last_frame_key: AtomicBool::new(false),
            anchor_frame: Mutex::new(None),
            anchor_bytes: AtomicU32::new(0),
        }
    }
}

// ─────────────────────────── v2 能力交换 ───────────────────────────

/// 本端（Linux 被控端）能力声明。
///
/// v1：窗口模式已实现（WindowList/CaptureRect），视频按 `--video` 与客户端交集，音频没接；
/// 剪贴板与整段输入各自协商，老端不会启用新增能力。
/// v2：v2 媒体不支持窗口模式，本轮只声明 H.264；max_fps 至少报 60（spec §5.1）。
fn local_caps(args: &Args, v2: bool) -> Caps {
    if v2 {
        let mut features = feature_bits::MULTI_DISPLAY
            | feature_bits::KEYBOARD
            | feature_bits::IME
            | feature_bits::CLIPBOARD;
        let mut codec_mask = codec_bits::BLOCKS;
        if args.video != VidChoice::Off {
            features |= feature_bits::VIDEO_H264;
            codec_mask |= codec_bits::H264;
        }
        return Caps {
            features,
            max_fps: u16::try_from(args.fps.max(V2_ADVERTISED_MIN_FPS)).unwrap_or(u16::MAX),
            max_block_size: BLOCK_SIZE,
            codec_mask,
            audio_mask: 0,
        };
    }
    let mut features = feature_bits::WINDOW_MODE
        | feature_bits::MULTI_DISPLAY
        | feature_bits::KEYBOARD
        | feature_bits::IME
        | feature_bits::CLIPBOARD
        | feature_bits::TEXT_COMMIT
        | feature_bits::WINDOW_KEY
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

/// v2 会话的 Host MediaCaps：尺寸/帧率/码率来自 CLI（§5.2）。
fn host_media_caps(width: u32, height: u32, args: &Args) -> MediaCaps {
    let mut caps = MediaCaps::v2_host_default(width, height);
    caps.max_fps = u16::try_from(args.video_max_fps.clamp(1, 240)).unwrap_or(60);
    caps.max_bitrate_kbps = args.video_bitrate / 1000;
    caps.fec_max_pct = 30;
    caps.max_refresh_hz = 60;
    caps
}

/// v2 媒体启动判定（§5.1/§5.2）：本轮只接 H.264/HEVC 视频 + 补丁层；
/// 否则记录原因并关闭会话，让客户端回退 v1。
fn check_v2_negotiated(media: &NegotiatedMedia) -> Result<(), String> {
    if !media.patch_layer() {
        return Err("未协商到补丁层（PATCH_LAYER + 块编码至少一种）".to_string());
    }
    match media.preferred_video_codec() {
        Some(VideoCodec::H264) | Some(VideoCodec::Hevc) => Ok(()),
        other => Err(format!(
            "协商视频编码 {other:?} 不是 H.264/HEVC（v2 本轮只支持这两种）"
        )),
    }
}

/// 回一条 ClockSync response：t1=收到请求时刻，t2=发出响应时刻（同一会话单调微秒）。
fn respond_clock_sync(shared: &Shared, clock: &ClockSync) {
    if clock.kind != clock_sync_kind::REQUEST {
        log::debug!(
            "忽略 ClockSync response（host 只回 request）seq={}",
            clock.seq
        );
        return;
    }
    let t1_us = shared.elapsed_us();
    let t2_us = shared.elapsed_us();
    match shared.send(&Message::ClockSync(clock.response(t1_us, t2_us)).encode()) {
        Ok(()) => log::debug!("ClockSync seq={} 已回（t1={t1_us} t2={t2_us}）", clock.seq),
        Err(e) => log::warn!("回 ClockSync 失败：{e}"),
    }
}

/// v2 握手窗口内收集到的能力消息。
#[derive(Default)]
struct V2Handshake {
    client_media: Option<MediaCaps>,
    hint: Option<ContentHint>,
    host_caps_sent: bool,
}

/// 处理 v2 握手窗口内的一条控制消息；返回 true 表示已消费（不再留给读线程）。
fn take_v2_handshake_message(msg: Message<'_>, shared: &Shared, state: &mut V2Handshake) -> bool {
    match msg {
        Message::MediaCaps(caps) => {
            if state.client_media.is_none() {
                state.client_media = Some(caps);
            } else {
                log::debug!("v2 握手窗口内收到重复 MediaCaps（忽略）");
            }
            true
        }
        Message::ContentHint(hint) => {
            if state.hint.is_none() {
                log::info!(
                    "v2 ContentHint：display={}Hz preferred_fps={} max_decode_fps={} flags=0x{:02x}",
                    hint.display_hz,
                    hint.preferred_fps,
                    hint.max_decode_fps,
                    hint.flags
                );
                state.hint = Some(hint);
            } else {
                log::debug!("v2 握手窗口内收到重复 ContentHint（忽略）");
            }
            true
        }
        Message::ClientCaps(caps) => {
            log::info!(
                "v2 ClientCaps：features=0x{:08x} max_fps={} codec=0x{:02x}",
                caps.features,
                caps.max_fps,
                caps.codec_mask
            );
            if !state.host_caps_sent {
                if let Some(host) = shared.host_caps().copied() {
                    let _ = shared.input_caps.set(NegotiatedCaps::intersect(host, caps));
                    match shared.send(&Message::HostCaps(host).encode()) {
                        Ok(()) => state.host_caps_sent = true,
                        Err(e) => log::warn!("回 HostCaps 失败：{e}"),
                    }
                }
            }
            true
        }
        Message::ClockSync(clock) => {
            respond_clock_sync(shared, &clock);
            true
        }
        Message::KeyframeRequest(req) => {
            log::info!(
                "v2 握手窗口内收到 KeyframeRequest reason={} base_frame_id={}（媒体尚未启动，忽略）",
                req.reason,
                req.base_frame_id
            );
            true
        }
        Message::MediaControl(control) => {
            log::info!(
                "v2 MediaControl kind={} value={}（本轮记录但不应用）",
                control.kind,
                control.value
            );
            true
        }
        _ => false,
    }
}

/// 在 deadline 前读 v2 能力交换消息；不属于能力交换的消息按原顺序暂存给读线程。
fn read_v2_handshake_messages(
    reader: &mut LinkReader,
    shared: &Shared,
    state: &mut V2Handshake,
    pending: &mut Vec<Vec<u8>>,
    deadline: Instant,
    done: impl Fn(&V2Handshake) -> bool,
) -> Result<(), String> {
    let mut buf: Vec<u8> = Vec::with_capacity(16 * 1024);
    while !done(state) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match reader.recv_event(&mut buf, left) {
            Ok(Some(LinkPacket::Control)) => match Message::decode(&buf) {
                Ok(msg) => {
                    if !take_v2_handshake_message(msg, shared, state) {
                        pending.push(buf.clone());
                    }
                }
                Err(e) => log::warn!("v2 能力交换窗口内消息解码失败（丢弃）：{e}"),
            },
            // 握手期客户端还不会发媒体；有就丢弃（feedback 需要 V2Media 上下文，尚未建立）。
            Ok(Some(LinkPacket::Media(kind))) => {
                log::trace!("v2 握手窗口内忽略媒体 kind=0x{kind:02x}");
            }
            Ok(None) => {}
            Err(e) => return Err(format!("v2 能力交换读取失败：{e}")),
        }
    }
    Ok(())
}

/// 发送 Host MediaCaps → 等 Client MediaCaps（500ms）→ 等 ContentHint（300ms）→ 协商。
fn exchange_v2_media_caps(
    reader: &mut LinkReader,
    shared: &Shared,
    pending: &mut Vec<Vec<u8>>,
    width: u32,
    height: u32,
    args: &Args,
) -> Result<NegotiatedMedia, String> {
    let host_caps = host_media_caps(width, height, args);
    shared
        .send(&Message::MediaCaps(host_caps).encode())
        .map_err(|e| format!("发送 MediaCaps 失败：{e}"))?;
    log::info!(
        "v2 Host MediaCaps 已发：features=0x{:08x} codec=0x{:04x} {}x{} fps≤{} bitrate≤{}kbps fec≤{}%",
        host_caps.features_ext,
        host_caps.codec_mask_ext,
        host_caps.max_width,
        host_caps.max_height,
        host_caps.max_fps,
        host_caps.max_bitrate_kbps,
        host_caps.fec_max_pct
    );

    let mut state = V2Handshake::default();
    read_v2_handshake_messages(
        reader,
        shared,
        &mut state,
        pending,
        Instant::now() + V2_MEDIA_CAPS_WAIT,
        |s| s.client_media.is_some(),
    )?;
    let Some(client_media) = state.client_media else {
        return Err(format!(
            "{}ms 内未收到客户端 MediaCaps",
            V2_MEDIA_CAPS_WAIT.as_millis()
        ));
    };
    shared.set_client_media_caps(client_media);
    log::info!(
        "v2 Client MediaCaps：features=0x{:08x} codec=0x{:04x} {}x{} fps≤{} fec≤{}%",
        client_media.features_ext,
        client_media.codec_mask_ext,
        client_media.max_width,
        client_media.max_height,
        client_media.fps_cap(),
        client_media.fec_max_pct
    );

    if state.hint.is_none() {
        read_v2_handshake_messages(
            reader,
            shared,
            &mut state,
            pending,
            Instant::now() + V2_CONTENT_HINT_WAIT,
            |s| s.hint.is_some(),
        )?;
    }
    if state.hint.is_none() {
        log::info!(
            "v2：{}ms 内未收到 ContentHint，按 60Hz/60fps/补丁启用处理（§5.1）",
            V2_CONTENT_HINT_WAIT.as_millis()
        );
    }
    shared.set_content_hint(state.hint);

    let negotiated = NegotiatedMedia::negotiate(&host_caps, &client_media, 0, state.hint.as_ref())
        .ok_or_else(|| "MediaCaps 交集为空（必要位/视频编码/块编码/FEC 任一不满足）".to_string())?;
    check_v2_negotiated(&negotiated)?;
    log::info!(
        "v2 媒体协商：features=0x{:08x} codec=0x{:04x} 尺寸上限={}x{} fps={} refresh={}Hz fec_max={}% flags=0x{:02x}",
        negotiated.features,
        negotiated.codec_mask,
        negotiated.max_width,
        negotiated.max_height,
        negotiated.max_fps,
        negotiated.max_refresh_hz,
        negotiated.fec_max_pct,
        negotiated.flags
    );
    Ok(negotiated)
}

/// 解码 MediaFeedback：UDP 数据报带首字节 kind（50B），TCP v2 framing 已剥掉 kind（49B）。
///
/// Windows host 只按 50B 解，TCP 下永远解不出 feedback，导致锚点永远不确认、补丁发不出去；
/// Linux 这里两种都接受。
fn decode_media_feedback(kind: u8, buf: &[u8]) -> Result<MediaFeedback, String> {
    if buf.len() == MediaFeedback::WIRE_LEN {
        return MediaFeedback::decode(buf).map_err(|e| e.to_string());
    }
    if buf.len() + 1 == MediaFeedback::WIRE_LEN {
        let mut full = Vec::with_capacity(MediaFeedback::WIRE_LEN);
        full.push(kind);
        full.extend_from_slice(buf);
        return MediaFeedback::decode(&full).map_err(|e| e.to_string());
    }
    Err(format!(
        "MediaFeedback 长度 {} 非法（应为 {} 或 {}）",
        buf.len(),
        MediaFeedback::WIRE_LEN,
        MediaFeedback::WIRE_LEN - 1
    ))
}

/// PATCH 态 FEC 控制器（§6.6/LRC-002）：只按 feedback 丢包率调 FEC，不动 target/step/编码器。
///
/// - 进入 PATCH 重置为 `min(DEFAULT_FEC_PCT, fec_max)`（默认 10%）；
/// - 每 200ms 看最新 feedback：loss≥20‰ → +5%，10–20‰ → +2%；
/// - loss<10‰ 连续 3s 后每 200ms -1%，下限 5%；
/// - 上限 min(fec_max, 50%)。
struct PatchFecController {
    fec_pct: u16,
    floor_pct: u16,
    max_pct: u16,
    last_tick_ms: u64,
    quiet_since_ms: Option<u64>,
}

impl PatchFecController {
    fn new(fec_max_pct: u16) -> Self {
        let max_pct = fec_max_pct.min(50);
        Self {
            fec_pct: DEFAULT_FEC_PCT.min(max_pct),
            floor_pct: V2_PATCH_FEC_FLOOR_PCT.min(max_pct),
            max_pct,
            last_tick_ms: 0,
            quiet_since_ms: None,
        }
    }

    fn fec_pct(&self) -> u16 {
        self.fec_pct
    }

    /// 进入 PATCH：FEC 重置 10%（按 fec_max 截断），清空安静窗口计时。
    fn reset(&mut self, now_ms: u64) {
        self.fec_pct = DEFAULT_FEC_PCT.min(self.max_pct);
        self.last_tick_ms = now_ms;
        self.quiet_since_ms = None;
    }

    /// 200ms 节拍；有变化时返回新 FEC 百分比。`loss_permille` 来自最新 MediaFeedback。
    fn tick(&mut self, now_ms: u64, loss_permille: u16) -> Option<u16> {
        if now_ms.saturating_sub(self.last_tick_ms) < V2_PATCH_FEC_TICK_MS {
            return None;
        }
        self.last_tick_ms = now_ms;
        let before = self.fec_pct;
        if loss_permille >= V2_PATCH_FEC_LOSS_HIGH {
            self.quiet_since_ms = None;
            self.fec_pct = self
                .fec_pct
                .saturating_add(V2_PATCH_FEC_UP_HIGH_PCT)
                .min(self.max_pct);
        } else if loss_permille >= V2_PATCH_FEC_LOSS_MID {
            self.quiet_since_ms = None;
            self.fec_pct = self
                .fec_pct
                .saturating_add(V2_PATCH_FEC_UP_MID_PCT)
                .min(self.max_pct);
        } else {
            let quiet_since = *self.quiet_since_ms.get_or_insert(now_ms);
            if now_ms.saturating_sub(quiet_since) >= V2_PATCH_FEC_QUIET_MS {
                self.fec_pct = self
                    .fec_pct
                    .saturating_sub(V2_PATCH_FEC_DECAY_PCT)
                    .max(self.floor_pct);
            }
        }
        (self.fec_pct != before).then_some(self.fec_pct)
    }
}

/// v2 补丁模式在采集线程里的状态机（ANCHOR 门控 + 确认 + dirty_pending + CC/FEC 落地记录）。
struct V2CaptureState {
    /// 客户端已知的补丁基底（ANCHOR frame_id；0 = 还没有）。
    base_seen: u32,
    /// 已请求 ANCHOR、等待编码线程产出。
    anchor_wait: bool,
    /// ANCHOR 已发出、等待 feedback 确认后才能开始补丁。
    anchor_confirm: Option<u32>,
    anchor_wait_start: Option<Instant>,
    anchor_sent_at: Option<Instant>,
    /// 本轮 ANCHOR 已发送次数（含首发；上限 V2_ANCHOR_MAX_ATTEMPTS）。
    anchor_attempts: u32,
    /// ANCHOR 确认后 100ms 内不发补丁（等客户端完成基底切换）。
    patch_start_at: Instant,
    last_applied: u32,
    last_fec: u16,
    last_target_bps: u32,
    last_step: u8,
    /// 编码器当前实际码率（CC 落地后再更新，避免重复重启 ffmpeg）。
    applied_bps: u32,
    /// 上次真正改码率的时刻（<20% 变化且 <2s 不重启编码器）。
    last_bitrate_at: Instant,
    /// 仅 UDP 路径启用 CC（TCP 按 §5.3 关闭）。
    cc_enabled: bool,
    /// 等 ANCHOR 时驱动编码器的节拍（避免按采集帧率猛塞单槽邮箱）。
    next_drive: Instant,
    /// 自锚点基底以来尚未被 feedback 确认的脏 tile（§6.4，LRC-009）。
    tracker: DirtyTracker,
    /// 未确认补丁的重发节拍（§6.4：100ms）。
    resend: PatchResendGate,
    /// PATCH 态 FEC 控制器（LRC-002）。
    fec: PatchFecController,
}

impl V2CaptureState {
    fn new(cc_enabled: bool, grid: Grid, width: u32, height: u32, fec_max_pct: u16) -> Self {
        Self {
            base_seen: 0,
            anchor_wait: false,
            anchor_confirm: None,
            anchor_wait_start: None,
            anchor_sent_at: None,
            anchor_attempts: 0,
            patch_start_at: Instant::now(),
            last_applied: 0,
            last_fec: u16::MAX,
            last_target_bps: 0,
            last_step: u8::MAX,
            applied_bps: 0,
            last_bitrate_at: Instant::now() - Duration::from_secs(10),
            cc_enabled,
            next_drive: Instant::now(),
            tracker: DirtyTracker::new(grid, width, height),
            resend: PatchResendGate::default(),
            fec: PatchFecController::new(fec_max_pct),
        }
    }

    /// 进入 PATCH：FEC 重置（LRC-002）、清空旧脏集合（LRC-009）、请求新 ANCHOR。
    fn enter_patch(&mut self, shared: &Shared) {
        shared.v2_set_patching(true);
        self.fec.reset(shared.elapsed_ms());
        let pct = self.fec.fec_pct();
        self.last_fec = pct;
        shared.v2_set_fec_pct(pct);
        self.tracker.clear_pending();
        self.resend.reset();
        self.begin_anchor(shared, true);
        log::info!(
            "v2 PATCH: 进入补丁态（FEC 重置为 {pct}%，dirty_pending 清空，请求 ANCHOR 基底）"
        );
    }

    /// 请求一帧新 ANCHOR，并进入“等编码器产出”状态。
    ///
    /// `new_cycle=true` 时清零本轮重发计数（进入补丁态/客户端请求新锚点）；
    /// 确认超时后的重试传 false，让计数累计到 V2_ANCHOR_MAX_ATTEMPTS。
    fn begin_anchor(&mut self, shared: &Shared, new_cycle: bool) {
        if new_cycle {
            self.anchor_attempts = 0;
        }
        self.base_seen = shared.v2_base_frame_id();
        self.anchor_wait = true;
        self.anchor_confirm = None;
        self.anchor_wait_start = Some(Instant::now());
        self.anchor_sent_at = None;
        shared.v2_request_anchor();
    }
}

/// 用 ANCHOR 的实际画面刷新“客户端已知状态”的块哈希（之后只看锚点之后的变化）。
fn refresh_hashes(
    hashes: &mut [u64],
    bgra: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    grid: &Grid,
) {
    for idx in 0..grid.count() {
        let Some(rect) = grid.block_rect(idx, width, height) else {
            continue;
        };
        let Some(offset) = pixel_offset(&rect, stride) else {
            continue;
        };
        if offset >= bgra.len() {
            continue;
        }
        if let Some(slot) = hashes.get_mut(idx as usize) {
            *slot = hash_block(&bgra[offset..], stride, rect.w, rect.h);
        }
    }
}

/// 补丁 ACK 是累积的。BlockEncoder 会跳过失败块，必须核对完整快照才能发送。
fn patch_tiles_from_blocks<'a>(
    pending: &[u32],
    blocks: &'a [EncodedBlock],
    grid: &Grid,
    frame_size: (u32, u32),
) -> Option<Vec<PatchTile<'a>>> {
    if pending.is_empty() || pending.len() != blocks.len() {
        return None;
    }
    let mut tiles = Vec::with_capacity(blocks.len());
    for (&idx, block) in pending.iter().zip(blocks) {
        if idx != block.idx {
            return None;
        }
        let rect = grid.block_rect(idx, frame_size.0, frame_size.1)?;
        tiles.push(PatchTile {
            idx,
            codec: block.codec,
            w: u16::try_from(rect.w).ok()?,
            h: u16::try_from(rect.h).ok()?,
            data: &block.data,
        });
    }
    Some(tiles)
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
    // host 同时接受 v1/v2（§5.1）：ServerHello.version = min(client, host_max)。
    let negotiated = match negotiate_version(hello.version) {
        Some(v) => v,
        None => {
            log::warn!(
                "拒绝：客户端协议 {}（本机支持 1..=2，见 spec/REALTIME-MEDIA.md §5.1）",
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
    };
    log::debug!(
        "ClientHello version={} → negotiated={negotiated}",
        hello.version
    );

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
        // §5.1：host 同时接受 v1/v2，ServerHello.version = min(client_version, 2)。
        version: negotiated,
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
    let result = stream_authenticated(
        args,
        info,
        region,
        route.label(),
        negotiated,
        nonce_s,
        reader,
        shared,
    );
    if let Some(control) = control {
        control.disconnected(&id);
    }
    result
}

/// 能力协商窗口（CAPABILITIES.md §3：300ms 内没收到 ClientCaps 就按 legacy 处理）。
const CAPS_WAIT: Duration = Duration::from_millis(300);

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
    negotiated: u16,
    nonce_s: [u8; NONCE_LEN],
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

    let is_v2 = negotiated >= PROTO_VERSION_V2;
    shared.set_proto_version(negotiated);
    // HostCaps 用本端声明：v2 会话里读线程收到迟到/重复 ClientCaps 时还要重发一次。
    let outbound = local_caps(args, is_v2);
    shared.set_host_caps(outbound);
    let (out_w, out_h) = match region {
        Some(r) => (r.width, r.height),
        None => (info.width, info.height),
    };
    // 握手窗口里攒下的控制消息（Input/Ping/Clipboard 等）按原顺序交给读线程，不能丢。
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let (caps, window_host) = if is_v2 {
        shared.enter_v2();
        reader.enter_v2();
        log::info!("协议协商：v2（ServerHello.version={negotiated}），已切换 v2 framing");
        if args.video == VidChoice::Off {
            log::warn!(
                "v2 会话需要视频通道（--video off 无法建立补丁基底），关闭会话（客户端会回退 v1）"
            );
            shared.shutdown();
            return Ok(());
        }
        // AuthResult 之后双方同时切 v2 framing：host 立刻发 MediaCaps，并在
        // 500ms/300ms 窗口里读完 ClientCaps（回 HostCaps）/MediaCaps/ContentHint。
        let media =
            match exchange_v2_media_caps(&mut reader, &shared, &mut pending, out_w, out_h, args) {
                Ok(media) => media,
                Err(e) => {
                    log::warn!("v2 媒体初始化失败：{e}；关闭会话（客户端会回退 v1）");
                    shared.shutdown();
                    return Ok(());
                }
            };
        let media_id = media_id_from_nonce(&nonce_s);
        shared.set_v2_media(Arc::new(V2Media::new(media, media_id, (out_w, out_h))));
        log::info!(
            "v2 媒体协商结果：{}x{} 视频={} fps≤{} fec≤{}% 补丁=on media_id={:#010x}",
            out_w,
            out_h,
            media
                .preferred_video_codec()
                .map(VideoCodec::label)
                .unwrap_or("none"),
            media.max_fps,
            media.fec_max_pct,
            media_id
        );
        log::info!(
            "客户端已鉴权，开始推流（v2 媒体，--fps {}，q{}）",
            args.fps,
            args.quality
        );
        // v2 不使用 v1 的窗口模式/Caps 门控；capture_loop 的 caps 参数只服务 v1 视频门控。
        (
            NegotiatedCaps::intersect(outbound, legacy_peer_caps()),
            None,
        )
    } else {
        log::info!("协议协商：v1（ServerHello.version={negotiated}），保持 v1 行为不变");
        // ---- 能力协商（CAPABILITIES.md §3）----
        // AuthResult 之后客户端才发 ClientCaps；300ms 内没收到按 legacy 处理。
        let (client_caps, v1_pending) = await_client_caps(&mut reader, CAPS_WAIT);
        pending = v1_pending;
        let caps =
            NegotiatedCaps::intersect(outbound, client_caps.unwrap_or_else(legacy_peer_caps));
        let _ = shared.input_caps.set(caps);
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
        log::info!(
            "客户端已鉴权，开始推流（块模式，--fps {}，q{}）",
            args.fps,
            args.quality
        );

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
        (caps, window_host)
    };

    // 3.2) 显示输出列表：客户端据此出"切屏"菜单（之后回 SelectDisplay）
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

    shared.start_clipboard();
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
    if let Some(key) = secret {
        account::enable_reprobe(reader, key, Role::Host, hello, server, route);
    }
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
        // v2：recv_event 同时交付控制消息与媒体数据报（0x84 feedback）；
        // v1 保持 recv_timeout 原路径，字节级行为不变。
        if reader.is_v2() {
            match reader.recv_event(&mut buf, READ_POLL) {
                Ok(Some(LinkPacket::Control)) => {
                    if let Some(st) = reader.udp_stats() {
                        shared.set_udp_stats(st);
                    }
                    if shared.stop() {
                        break;
                    }
                    handle_incoming(&buf, &shared);
                }
                Ok(Some(LinkPacket::Media(kind))) => {
                    if let Some(st) = reader.udp_stats() {
                        shared.set_udp_stats(st);
                    }
                    if kind == datagram::MEDIA_FEEDBACK {
                        match decode_media_feedback(kind, &buf) {
                            Ok(feedback) => shared.v2_on_feedback(&feedback),
                            Err(e) => log::debug!("v2: 非法 MediaFeedback 丢弃：{e}"),
                        }
                    } else {
                        // 主机侧不消费 0x81/0x82/0x83：v2 客户端只发 MediaFeedback。
                        log::trace!("v2: 忽略入站媒体 kind=0x{kind:02x}");
                    }
                }
                Ok(None) => {
                    if let Some(st) = reader.udp_stats() {
                        shared.set_udp_stats(st);
                    }
                    continue;
                }
                Err(e) => {
                    let kind = e.kind();
                    let peer_closed = matches!(
                        kind,
                        std::io::ErrorKind::UnexpectedEof
                            | std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::BrokenPipe
                    );
                    if peer_closed || shared.stop() {
                        log::info!("客户端连接结束（{e}）");
                    } else {
                        log::warn!("v2 读取失败：{e}");
                    }
                    break;
                }
            }
            continue;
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

fn handle_incoming(payload: &[u8], shared: &Arc<Shared>) {
    let msg = match Message::decode(payload) {
        Ok(m) => m,
        Err(e) => {
            log::warn!("丢弃无法解析的消息：{e}");
            return;
        }
    };
    match msg {
        Message::Input(ev) => {
            if shared.allow_input_event(&ev) {
                apply_input(ev);
            }
        }
        Message::TextCommit(req) => {
            shared.send_input_result(req.request_id, shared.text_commit(req));
        }
        Message::WindowKey(req) => {
            shared.send_input_result(req.request_id, shared.window_key(req));
        }
        Message::Clipboard(c) => {
            if shared.input_enabled(feature_bits::CLIPBOARD)
                && c.kind == clipboard_kind::SET
                && !c.text.is_empty()
            {
                if let Some(handle) = shared.clipboard.get() {
                    handle.set_text(c.text);
                }
            }
        }
        Message::VideoAck(ack) => {
            shared.note_ack(ack.seq, ack.recv_bytes);
            log::trace!("ack seq={} recv_bytes={}", ack.seq, ack.recv_bytes);
        }
        Message::FrameRate(fr) if shared.proto_version() == 1 => {
            // PROTOCOL §5.4。允许在中继降档或恢复直连时更新，v2 仍按媒体协商节拍。
            shared.frame_rate_hint.store(fr.fps.clamp(1, 120), Ordering::Relaxed);
        }
        Message::RequestFull => {
            shared.request_full.store(true, Ordering::Relaxed);
            log::info!("客户端请求整帧");
            // v2 没有 v1 的整帧块消息：等价语义是让编码器立刻出一个关键帧。
            if shared.v2_media().is_some() {
                shared.v2_request_keyframe(keyframe_reason::MANUAL, 0);
            }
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
        Message::ClientCaps(caps) => {
            // v2 会话必须回 HostCaps；v1 会话保持原行为（忽略，不发任何字节）。
            if shared.v2_media().is_some() {
                if let Some(host) = shared.host_caps().copied() {
                    if shared
                        .input_caps
                        .set(NegotiatedCaps::intersect(host, caps))
                        .is_ok()
                    {
                        shared.start_clipboard();
                    }
                    match shared.send(&Message::HostCaps(host).encode()) {
                        Ok(()) => log::debug!(
                            "v2 迟到/重复 ClientCaps features=0x{:08x} → 重发 HostCaps",
                            caps.features
                        ),
                        Err(e) => log::warn!("回 HostCaps 失败：{e}"),
                    }
                }
            } else {
                log::debug!("忽略 v1 会话的 ClientCaps features=0x{:08x}", caps.features);
            }
        }
        Message::MediaCaps(caps) => {
            // 正常协商已在 run() 完成；迟到/重复的声明只记日志。
            shared.set_client_media_caps(caps);
            log::debug!(
                "v2: 忽略迟到的 MediaCaps features=0x{:08x} codec=0x{:04x}",
                caps.features_ext,
                caps.codec_mask_ext
            );
        }
        Message::ContentHint(hint) => {
            log::info!(
                "v2 ContentHint：display={}Hz preferred_fps={} max_decode_fps={} flags=0x{:02x}",
                hint.display_hz,
                hint.preferred_fps,
                hint.max_decode_fps,
                hint.flags
            );
            shared.set_content_hint(Some(hint));
        }
        Message::KeyframeRequest(req) => {
            if shared.v2_media().is_some() {
                log::info!(
                    "v2 客户端请求关键帧 reason={} base_frame_id={}",
                    req.reason,
                    req.base_frame_id
                );
                shared.v2_request_keyframe(req.reason, req.base_frame_id);
            } else {
                log::debug!("忽略 v1 会话的 KeyframeRequest");
            }
        }
        Message::ClockSync(clock) => {
            if shared.v2_media().is_some() {
                respond_clock_sync(shared, &clock);
            }
        }
        Message::MediaControl(control) => {
            if shared.v2_media().is_some() {
                log::info!(
                    "v2 MediaControl kind={} value={}（本轮记录但不应用）",
                    control.kind,
                    control.value
                );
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
        InputEvent::MouseButton { button, down, x, y } => {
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
fn region_of(monitors: &[lrc_linux::MonitorInfo], index: u8) -> Result<lrc_linux::Region, String> {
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
    /// v2 MediaPacket.capture_ts_us（会话单调微秒）。
    capture_us: u64,
}

struct VidPipe {
    slot: Mutex<Option<VidJob>>,
    cv: Condvar,
    stop: AtomicBool,
    generation: AtomicU32,
    keyframe_req: AtomicBool,
    /// CC 要求的新码率（0 = 无请求）；由编码线程在下一帧前应用。
    bitrate_req: AtomicU32,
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

    /// 请求改视频码率（编码线程下一帧前用 set_bitrate 应用；重启 ffmpeg ~120ms，首帧为 IDR）。
    fn request_bitrate(&self, bps: u32) {
        self.pipe.bitrate_req.store(bps.max(1), Ordering::Relaxed);
    }

    /// 把整帧交给编码线程（Arc 复用，不拷贝像素）。邮箱里已有的旧帧会被丢掉。
    fn submit(&self, frame: Arc<lrc_linux::Frame>, seq: u32, generation: u32, capture_us: u64) {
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
                capture_us,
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
    // v2：编码配置必须与 MediaCaps 协商结果一致（本轮 Host MediaCaps 只声明 H.264）；
    // v1：auto 优先 hevc_nvenc（同画质码率更低），不可用再试 h264_nvenc；同时受能力
    // 协商门控（CAPABILITIES.md §3）：客户端没声明可解码就不启动编码器。
    let candidates: &[&str] = match shared
        .v2_media()
        .and_then(|m| m.negotiated.preferred_video_codec())
    {
        Some(VideoCodec::Hevc) => &["hevc_nvenc"],
        Some(_) => &["h264_nvenc"],
        None => {
            let hevc = caps.supports_codec(codec_bits::HEVC);
            let h264 = caps.supports_codec(codec_bits::H264);
            match args.video {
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
            }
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
        bitrate_req: AtomicU32::new(0),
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
    let v2 = shared.v2_media().cloned();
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
        // CC：码率调整（set_bitrate 会重启编码进程，新进程首帧必为 IDR）。
        let want_bitrate = pipe.bitrate_req.swap(0, Ordering::Relaxed);
        if want_bitrate != 0 && want_bitrate != encoder.bitrate() {
            match encoder.set_bitrate(want_bitrate) {
                Ok(()) => log::info!(
                    "视频：码率切到 {}kbps（重启 {}us，新首帧为 IDR）",
                    want_bitrate / 1000,
                    encoder.restart_cost_us()
                ),
                Err(e) => log::warn!("视频：切换码率失败：{e}"),
            }
        }
        // v1：模式切换请求的 IDR；v2：另有读线程/CC 写入 shared 的 keyframe_req。
        let mut want_key = pipe.keyframe_req.swap(false, Ordering::Relaxed);
        if v2.is_some() {
            want_key |= shared.v2_take_keyframe_request();
        }
        if want_key {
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
        // 请求了关键帧但编码器这一帧没给（罕见）：把请求放回去，下一帧再试。
        if want_key && !key && v2.is_some() {
            shared.v2_request_keyframe(keyframe_reason::MANUAL, 0);
        }
        let mut anchor_sent = false;
        for au in aus {
            if job.generation != pipe.generation.load(Ordering::Relaxed) {
                break;
            }
            if let Some(media) = v2.as_ref() {
                // v2：AU 不再走 Message::VideoAu，而是编码成 1155B 分片的 MediaPacket 数据报。
                if au.len() > MAX_MEDIA_FRAME as usize {
                    log::warn!(
                        "v2: 视频 AU 过大 {} > {}，丢弃并请求 IDR",
                        au.len(),
                        MAX_MEDIA_FRAME
                    );
                    shared.v2_request_keyframe(keyframe_reason::LOSS, 0);
                    continue;
                }
                // ANCHOR 只在 anchor_req 被消费且本 AU 确实是关键帧时置真（§5.4/§6.4）。
                let anchor = media.patching.load(Ordering::Acquire)
                    && key
                    && media.anchor_req.load(Ordering::Acquire)
                    && !anchor_sent;
                if media.patching.load(Ordering::Acquire) && !anchor {
                    // 补丁模式下只允许 ANCHOR keyframe：普通 KEY/P 帧会把客户端基底推走，
                    // 后续补丁的 base_frame_id 就对不上了（Windows 侧实测踩过）。
                    log::debug!("v2: 补丁模式丢弃非 ANCHOR 视频 AU key={key}");
                    continue;
                }
                match shared.v2_send_video_au(&au, key, anchor, job.capture_us, &job.frame) {
                    Ok(frame_id) => {
                        anchor_sent |= anchor;
                        if anchor {
                            media.anchor_req.store(false, Ordering::Release);
                        }
                        pipe.aus.fetch_add(1, Ordering::Relaxed);
                        pipe.bytes.fetch_add(au.len() as u64, Ordering::Relaxed);
                        log::debug!(
                            "v2: 视频 AU frame_id={frame_id} key={key} anchor={anchor} {}B",
                            au.len()
                        );
                    }
                    Err(e) => {
                        // 媒体发送失败只记日志，不 panic；锚点没发出去就把请求留着。
                        log::warn!("v2: 发送视频媒体包失败：{e}");
                        if anchor {
                            media.anchor_req.store(true, Ordering::Release);
                            media.keyframe_req.store(true, Ordering::Relaxed);
                        }
                    }
                }
                continue;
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

/// v2：运行中切屏 / 采集尺寸变化后，编码器与补丁基底都绑定旧尺寸 —— 重建编码器、
/// 清掉旧基底并重新请求 ANCHOR；客户端收到 CaptureRect 后按新尺寸重建解码器。
///
/// 返回 None 表示编码器重建失败：v2 没有视频就建不出补丁基底，调用方应结束会话。
fn v2_restart_encoder(
    args: &Args,
    shared: &Arc<Shared>,
    caps: &NegotiatedCaps,
    st: Option<&mut V2CaptureState>,
    width: u32,
    height: u32,
    reason: u8,
    origin: (i32, i32),
) -> Option<VideoPipe> {
    // 先让客户端知道帧空间变了（v2 客户端据此重建解码器并主动要关键帧）。
    let rect = CaptureRect {
        origin_x: origin.0,
        origin_y: origin.1,
        width,
        height,
        reason,
    };
    if let Err(e) = shared.send(&Message::CaptureRect(rect).encode()) {
        log::warn!("v2: 发送 CaptureRect 失败：{e}");
    }
    // 旧基底作废：确认前不再发补丁，编码线程只放行新的 ANCHOR。
    shared.v2_set_patching(true);
    shared.v2_reset_base();
    match st {
        Some(st) => st.begin_anchor(shared, true),
        None => shared.v2_request_anchor(),
    }
    start_video(args, width, height, Arc::clone(shared), caps)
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
    let mut viewport_ready = true;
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
    // v2 媒体上下文（None = v1 会话；所有 v2 分支都不进入）。
    let v2 = shared.v2_media().cloned();
    if v2.is_some() && video.is_none() {
        return Err("v2 会话需要可用的视频编码器（无法建立补丁基底），结束会话".to_string());
    }
    // 视频节拍：v1 用 --video-max-fps；v2 用协商帧率（≤ --video-max-fps）。
    let video_fps = match v2.as_ref() {
        Some(media) => u32::from(media.negotiated.max_fps.max(1)).min(args.video_max_fps.max(1)),
        None => args.video_max_fps.max(1),
    };
    let mut mode_switch = ModeSwitch::new(video.is_some());
    let mut total_video_dropped: u64 = 0;
    match video.as_ref() {
        Some(v) => log::info!(
            "视频通道就绪：{}（块模式仍是默认，运动度高才切；--video {}）",
            v.codec_name(),
            args.video.label()
        ),
        None => log::info!(
            "视频通道：不可用，只用块模式（--video {}）",
            args.video.label()
        ),
    }
    let mut video_gen: u32 = 0;
    let mut last_video_counters = (0u64, 0u64);
    let mut block_traffic = lrc_adapt::BlockTraffic::default();
    let mut next_grab_at = Instant::now();
    let session_start = Instant::now();

    // ---- v2 补丁/锚点/CC 状态（None = v1 会话） ----
    let mut v2_state = v2.as_ref().map(|media| {
        let cc_enabled = path != link::PATH_TCP;
        if cc_enabled {
            log::info!("v2: CC 启用（UDP 路径；target 落地为编码码率，step 暂不调分辨率）");
        } else {
            log::info!(
                "v2: TCP 路径按 §5.3 不启用拥塞控制（编码码率固定 {}kbps）",
                args.video_bitrate / 1000
            );
        }
        let mut st = V2CaptureState::new(
            cc_enabled,
            grid,
            out_w,
            out_h,
            media.negotiated.fec_max_pct,
        );
        st.applied_bps = args.video_bitrate;
        st.enter_patch(&shared);
        log::info!("v2: 以补丁模式启动（首帧 KEY|ANCHOR keyframe 建立补丁基底；运动后切视频）");
        st
    });

    let mut seq: u32 = 0;
    let mut block_encoder = BlockEncoder::new();
    let mut changed: Vec<(u32, u64)> = Vec::new();
    // 本帧所有 tile 的当前哈希（v2 dirty_pending 编码时给每 tile 取当前内容）。
    let mut current_hashes: Vec<u64> = Vec::new();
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

        // ---------- v2：CC 200ms 决策（UDP + 视频模式）/ PATCH 态只看 loss 调 FEC ----------
        if let (Some(media), Some(st)) = (v2.as_ref(), v2_state.as_mut()) {
            let patching = media.patching.load(Ordering::Acquire);
            if st.cc_enabled && patching {
                // PATCH 态不喂视频 CC（补丁突发不代表编码过载），只按最新 feedback 丢包率调 FEC
                // （§6.6/LRC-002：只动 FEC，不动 target/step/编码器）。TCP 路径无 CC，FEC 保持重置值。
                if let Some(loss_permille) = shared.v2_latest_loss_permille() {
                    if let Some(fec_pct) = st.fec.tick(shared.elapsed_ms(), loss_permille) {
                        st.last_fec = fec_pct;
                        shared.v2_set_fec_pct(fec_pct);
                        log::info!(
                            "v2 PATCH FEC: loss={loss_permille}‰ → {fec_pct}%（只调 FEC，不动 target/step）"
                        );
                    }
                }
            } else if st.cc_enabled {
                let now_ms = shared.elapsed_ms() as i64;
                if let Some(decision) = shared.v2_cc_tick(now_ms, shared.udp_rtt_ms()) {
                    if decision.fec_pct != st.last_fec {
                        st.last_fec = decision.fec_pct;
                        shared.v2_set_fec_pct(decision.fec_pct);
                        log::info!(
                            "v2 CC: FEC 调整到 {}%（state={}）",
                            decision.fec_pct,
                            decision.state.label()
                        );
                    }
                    if decision.target_bps != st.last_target_bps {
                        st.last_target_bps = decision.target_bps;
                        // 落地门槛（§6.6）：<20% 变化且距上次 <2s 不重启编码器（重启 ~120ms）。
                        if should_apply_bitrate(
                            st.applied_bps,
                            decision.target_bps,
                            st.last_bitrate_at.elapsed(),
                        ) {
                            if let Some(v) = video.as_ref() {
                                v.request_bitrate(decision.target_bps);
                                st.applied_bps = decision.target_bps;
                                st.last_bitrate_at = Instant::now();
                                log::info!(
                                    "v2 CC: state={} 编码码率 → {}kbps（重启编码器，首帧 IDR）",
                                    decision.state.label(),
                                    decision.target_bps / 1000
                                );
                            }
                        } else {
                            log::info!(
                                "v2 CC: state={} target={}kbps（未达去抖门槛，暂不重启编码器）",
                                decision.state.label(),
                                decision.target_bps / 1000
                            );
                        }
                    }
                    if decision.step != st.last_step {
                        st.last_step = decision.step;
                        log::info!(
                            "v2 CC: step={}（目标 {}x{}@{}；本轮不调编码分辨率）",
                            decision.step,
                            decision.width,
                            decision.height,
                            decision.fps
                        );
                    }
                    if decision.request_idr {
                        shared.v2_request_keyframe(keyframe_reason::MANUAL, 0);
                    }
                }
            }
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
                        log::info!(
                            "已切换到显示输出 #{index}：{w}x{h}+{ox}+{oy}，下一帧整帧重同步"
                        );
                        if v2.is_some() {
                            // v2：编码器/补丁基底绑定旧尺寸 → 重建编码器并重新锚定，会话继续。
                            drop(video.take());
                            video_gen = 0;
                            // 切屏后的网格/哈希一次到位，避免下一帧再走一遍尺寸变化分支。
                            match Grid::new(BLOCK_SIZE, w, h) {
                                Some(g) => {
                                    hashes = vec![0; g.count() as usize];
                                    grid = g;
                                    cur_size = (w, h);
                                }
                                None => log::warn!(
                                    "v2: 新显示尺寸非法 {w}x{h}，保持旧网格（下一帧再校正）"
                                ),
                            }
                            video = v2_restart_encoder(
                                args,
                                &shared,
                                &caps,
                                v2_state.as_mut(),
                                w,
                                h,
                                capture_reason::SWITCH,
                                (ox, oy),
                            );
                            if video.is_none() {
                                return Err(format!(
                                    "v2 切屏 #{index} 后重建编码器失败（{w}x{h}），结束会话（客户端会回退 v1）"
                                ));
                            }
                            mode_switch.force_blocks();
                        } else if let Some(v) = video.as_ref() {
                            // 视频编码器按旧尺寸建的：尺寸不一致就本会话禁用（与 Windows 版一致）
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
                viewport_ready = false;
                match lrc_linux::Region::new(vp.x, vp.y, vp.w, vp.h) {
                    Some(region) => {
                        match lrc_linux::X11Capturer::new_with_region(info, Some(region)) {
                            Ok(fresh) => {
                                capturer = fresh;
                                viewport_ready = true;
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
            if shared.input_enabled(feature_bits::TEXT_COMMIT) {
                let target = match (host.viewport().target(), host.selected_handle()) {
                    _ if !viewport_ready || !host.input_ready() => None,
                    (ViewportTarget::Desktop, None) => Some((0, 0)),
                    (ViewportTarget::Window(id), Some(handle)) => {
                        u32::try_from(handle).ok().map(|xid| (id, xid))
                    }
                    _ => None,
                };
                shared.set_input_target(target);
            }
            if tick.paused {
                // C5：选中窗口最小化 → 暂停发帧，恢复后自动续播。
                std::thread::sleep(Duration::from_millis(100));
                next_grab_at = Instant::now();
                continue;
            }
            window_active = host.is_window();
        } else if shared.input_enabled(feature_bits::TEXT_COMMIT) {
            shared.set_input_target(Some((0, 0)));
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
                let (vaus, vbytes) = video.as_ref().map(|v| v.counters()).unwrap_or((0, 0));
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
                if v2.is_none() && mode_switch.mode() == VidMode::Video {
                    block_traffic.finish_video_interval(d, args.video_bitrate);
                } else if v2.is_none()
                    && mode_switch.available()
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
                let (v2_patches, v2_anchors, v2_fec) = match shared.v2_media() {
                    Some(m) => (
                        m.patches.load(Ordering::Relaxed),
                        m.anchors.load(Ordering::Relaxed),
                        m.fec_pct.load(Ordering::Relaxed),
                    ),
                    None => (0, 0, 0),
                };
                if args.stats {
                    println!(
                    "t={:.1} fps={:.1} blocks={} sent_frames={} bytes={} kbps={:.1} idle_frames={} dropped={} sec_bytes={} cursor_msgs={} full_resends={} mode={} video_kbps={:.1} video_fps={:.1} video_drop={} video_avail={} level=0 stage=原生 scale=1.00 path={} udp_rtt={} udp_loss={} enc_us_max={} proto={} v2_patch={} anchors={} fec={}",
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
                    shared.path_status.current(path),
                    shared.udp_rtt_ms(),
                    shared.udp_loss_permille(),
                    sec.encode_us_max,
                    shared.proto_version(),
                    v2_patches,
                    v2_anchors,
                    v2_fec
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

        // 块模式和视频模式分别受 --fps 和 --video-max-fps 限制，提示只能降低上限。
        let (frame_interval, video_interval) = shared.capture_intervals(args.fps, video_fps);
        let scheduled_grab = next_grab_at;
        next_grab_at = next_capture_at(scheduled_grab, now, frame_interval);

        // 只在块模式已同步、无补发任务时允许跳过。光标、切屏、统计在上方独立推进。
        let can_skip = mode_switch.mode() == VidMode::Blocks
            && have_prev
            && !force_full
            && !shared.request_full.load(Ordering::Relaxed)
            && v2_state.as_ref().is_none_or(|st| {
                !st.anchor_wait
                    && st.anchor_confirm.is_none()
                    && now >= st.patch_start_at
                    && !shared.v2_anchor_requested()
                    && st.tracker.is_empty()
            });
        let capture = if can_skip {
            capturer.capture_if_changed()
        } else {
            capturer.capture().map(Some)
        };
        let frame = match capture {
            Ok(None) => {
                sec.idle += 1;
                mode_switch.reset_streaks();
                continue;
            }
            Ok(Some(f)) => {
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
        let grab_done = Instant::now();
        let capture_ts_us = shared.elapsed_us();

        // 尺寸变化（分辨率/旋转）：重建网格；v2 编码器/补丁基底绑定旧尺寸，直接结束会话。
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
            if v2.is_some() {
                // v2：编码器/补丁基底绑定旧尺寸 → 重建编码器并重新锚定，会话继续。
                let (ox, oy) = (origin_x, origin_y);
                drop(video.take());
                video_gen = 0;
                video = v2_restart_encoder(
                    args,
                    &shared,
                    &caps,
                    v2_state.as_mut(),
                    frame.width,
                    frame.height,
                    capture_reason::RESIZE,
                    (ox, oy),
                );
                if video.is_none() {
                    return Err(format!(
                        "v2 尺寸变化后重建编码器失败（{}x{}），结束会话（客户端会回退 v1）",
                        frame.width,
                        frame.height
                    ));
                }
                mode_switch.force_blocks();
                out_w = frame.width;
                out_h = frame.height;
            }
        }

        // 流控：未确认字节太多就丢这一帧（v2 媒体不走 v1 可靠窗口，不做这条流控）
        if v2.is_none() && shared.ack_fresh() && shared.inflight_bytes() > MAX_INFLIGHT_BYTES {
            sec.dropped += 1;
            force_full = true;
            next_grab_at = Instant::now() + frame_interval;
            log::debug!("流控丢帧：未确认字节 {}", shared.inflight_bytes());
            continue;
        }

        let request_full = shared.request_full.swap(false, Ordering::Relaxed);
        if request_full && v2.is_some() {
            shared.v2_request_keyframe(keyframe_reason::MANUAL, 0);
        }
        // v2 补丁层不做 v1 的“整帧重发”：客户端已有锚点基底，只发变化 tile。
        let send_full = v2.is_none() && (force_full || !have_prev || request_full);

        // v2 补丁模式：ANCHOR 产出/确认门控。确认前只驱动编码器产 ANCHOR，绝不发补丁。
        if let Some(st) = v2_state.as_mut() {
            let applied = shared.v2_applied_frame_id();
            if applied != st.last_applied {
                st.last_applied = applied;
                log::debug!("v2: feedback 应用进度 frame_id={applied}");
                let confirmed_tiles = st.tracker.confirmed(applied);
                if confirmed_tiles > 0 {
                    log::debug!(
                        "v2: dirty_pending 确认 applied={applied}，清除 {confirmed_tiles} 个 tile（剩 {}）",
                        st.tracker.pending_len()
                    );
                }
            }
            // 补丁态收到客户端关键帧请求：普通 keyframe 会被编码线程丢弃，必须转成新 ANCHOR。
            if shared.v2_patching()
                && !st.anchor_wait
                && st.anchor_confirm.is_none()
                && shared.v2_anchor_requested()
            {
                st.begin_anchor(&shared, true);
                log::info!("v2: 补丁模式收到关键帧请求 → 请求新 ANCHOR");
            }
            if st.anchor_wait {
                // 编码器已把 ANCHOR 发出来（base 前进）：用锚点画面刷新已知哈希，等确认。
                let base = shared.v2_base_frame_id();
                if base != 0 && base != st.base_seen {
                    let mut refreshed = false;
                    if let Some((fid, anchor_frame)) = shared.v2_take_anchor_frame() {
                        if fid == base {
                            refresh_hashes(
                                &mut hashes,
                                &anchor_frame.bgra,
                                anchor_frame.stride,
                                anchor_frame.width,
                                anchor_frame.height,
                                &grid,
                            );
                            refreshed = true;
                        }
                    }
                    if !refreshed {
                        // 极端情况：锚点画面没取到，用当前帧近似刷新基线（宁可漏一帧变化，
                        // 也不要退化成整屏补丁/反复锚点）。
                        refresh_hashes(
                            &mut hashes,
                            &frame.bgra,
                            frame.stride,
                            frame.width,
                            frame.height,
                            &grid,
                        );
                        log::debug!("v2: ANCHOR 画面缺失，用当前帧刷新基线哈希");
                    }
                    st.base_seen = base;
                    st.anchor_wait = false;
                    st.anchor_wait_start = None;
                    st.anchor_sent_at = Some(Instant::now());
                    st.anchor_confirm = Some(base);
                    st.anchor_attempts = st.anchor_attempts.saturating_add(1);
                    // 丢掉编码器邮箱里剩下的旧世代帧，避免 P 帧推进客户端基底。
                    if let Some(v) = video.as_ref() {
                        video_gen = v.new_generation();
                    }
                    have_prev = true;
                    force_full = false;
                    log::info!(
                        "v2: ANCHOR frame_id={base} 已发出（{}B，第 {}/{} 次尝试），等待 feedback 确认后开始补丁",
                        shared.v2_anchor_bytes(),
                        st.anchor_attempts,
                        V2_ANCHOR_MAX_ATTEMPTS
                    );
                    next_grab_at = grab_done + frame_interval;
                    continue;
                }
                // 编码器还没产出 ANCHOR：持续提交整帧驱动它（单槽邮箱，不排队）。
                if let Some(v) = video.as_ref() {
                    if v.is_broken() || v.send_failed() {
                        log::warn!(
                            "v2: 视频编码器失效，无法建立 ANCHOR，结束会话（客户端会回退 v1）"
                        );
                        return Ok(());
                    }
                    if Instant::now() >= st.next_drive {
                        v.submit(Arc::new(frame), seq, video_gen, capture_ts_us);
                        seq = seq.wrapping_add(1);
                        sec.frames += 1;
                        st.next_drive = Instant::now() + video_interval;
                    }
                }
                let too_long = st
                    .anchor_wait_start
                    .map(|start| start.elapsed() >= V2_ANCHOR_PRODUCE_TIMEOUT)
                    .unwrap_or(false);
                if too_long {
                    log::warn!(
                        "v2: ANCHOR {}s 未产出（编码器未响应关键帧请求），结束会话（客户端会回退 v1）",
                        V2_ANCHOR_PRODUCE_TIMEOUT.as_secs()
                    );
                    return Ok(());
                }
                next_grab_at = grab_done + video_interval;
                continue;
            }
            if let Some(fid) = st.anchor_confirm {
                let confirmed =
                    applied != 0 && frame_id_cmp(applied, fid) != std::cmp::Ordering::Less;
                if confirmed {
                    let attempts = st.anchor_attempts;
                    st.anchor_confirm = None;
                    st.anchor_sent_at = None;
                    st.anchor_attempts = 0;
                    st.patch_start_at = Instant::now() + V2_PATCH_START_DELAY;
                    // 锚点确认后才切基底并清空 dirty_pending（§6.4：确认前不清）。
                    st.tracker.set_base(fid);
                    st.resend.reset();
                    log::info!(
                        "v2: ANCHOR frame_id={fid} 已确认（第 {attempts} 次尝试），{}ms 后开始补丁",
                        V2_PATCH_START_DELAY.as_millis()
                    );
                } else {
                    // 确认窗口 = max(500ms, pacing 传输时间 + 余量)：大锚点不能还没发完就判丢。
                    let window_us = anchor_confirm_window_us(
                        u64::from(shared.v2_anchor_bytes()),
                        shared.v2_pace_bps(),
                    );
                    let timed_out = st
                        .anchor_sent_at
                        .map(|sent| sent.elapsed() >= Duration::from_micros(window_us))
                        .unwrap_or(false);
                    if timed_out {
                        // 不切 base、不开补丁：清 dirty_pending 后重发新 ANCHOR（§6.4）。
                        st.tracker.clear_pending();
                        st.resend.reset();
                        if !anchor_retry_allowed(st.anchor_attempts) {
                            log::warn!(
                                "v2: ANCHOR frame_id={fid} 未确认（{}B，窗口 {}ms），已连续发送 {} 次（上限 {}），结束会话（客户端会回退 v1）",
                                shared.v2_anchor_bytes(),
                                window_us / 1000,
                                st.anchor_attempts,
                                V2_ANCHOR_MAX_ATTEMPTS
                            );
                            return Ok(());
                        }
                        let next_attempt = st.anchor_attempts.saturating_add(1);
                        log::warn!(
                            "v2: ANCHOR frame_id={fid} 未确认（{}B，窗口 {}ms），清 dirty_pending 后重发新 ANCHOR（第 {next_attempt}/{} 次尝试）",
                            shared.v2_anchor_bytes(),
                            window_us / 1000,
                            V2_ANCHOR_MAX_ATTEMPTS
                        );
                        st.anchor_confirm = None;
                        st.anchor_sent_at = None;
                        st.begin_anchor(&shared, false);
                    }
                }
                next_grab_at = grab_done + frame_interval;
                continue;
            }
            if Instant::now() < st.patch_start_at {
                next_grab_at = grab_done + frame_interval;
                continue;
            }
        }

        // 全网格哈希 + 差分（Linux 只能全扫）
        changed.clear();
        current_hashes.clear();
        current_hashes.resize(grid.count() as usize, 0);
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
            current_hashes[idx as usize] = h;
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
                        if let Some(st) = v2_state.as_mut() {
                            // v2：普通 keyframe（非 ANCHOR）让客户端进入 VIDEO；补丁门控作废。
                            shared.v2_set_patching(false);
                            shared.v2_clear_anchor_request();
                            shared.v2_request_keyframe(keyframe_reason::MODE_SWITCH, 0);
                            st.anchor_wait = false;
                            st.anchor_confirm = None;
                            st.anchor_sent_at = None;
                            st.anchor_wait_start = None;
                            st.patch_start_at = Instant::now();
                            // 回到 VIDEO：客户端基底将换成视频 keyframe，旧补丁脏集合作废。
                            st.tracker.clear_pending();
                            st.resend.reset();
                            log::info!("v2: 进入视频模式（补丁层暂停，普通 keyframe 驱动）");
                        } else {
                            // 新世代第一帧必须是 IDR，客户端才能立刻接上
                            v.request_keyframe();
                        }
                        // 视频模式不发块帧，这个标志会一直挂着并让判定器误判"整帧重发"，
                        // 必须在切进来的这一刻清掉，否则永远切不回块模式。
                        force_full = false;
                    }
                }
                VidMode::Blocks => {
                    if let Some(st) = v2_state.as_mut() {
                        log::info!("v2: 切回块模式（运动消退）→ 请求 ANCHOR keyframe 作为补丁基底");
                        if let Some(v) = video.as_ref() {
                            video_gen = v.new_generation();
                        }
                        // 重新进入 PATCH：FEC 重置 10%、清空旧脏集合、请求 ANCHOR 基底（LRC-002/009）。
                        st.enter_patch(&shared);
                        have_prev = false;
                        force_full = true;
                    } else {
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
        }

        // 视频模式：整帧交给编码线程（单槽邮箱，不排队），块模式不再逐块编码
        if mode_switch.mode() == VidMode::Video {
            match video.as_mut() {
                Some(v) if !v.is_broken() && !v.send_failed() => {
                    if frame.width != v.frame_size().0 || frame.height != v.frame_size().1 {
                        if v2.is_some() {
                            log::warn!(
                                "v2: 画面尺寸变了（{}x{} != 编码器 {}x{}），编码器/补丁基底失效，结束会话（客户端会回退 v1）",
                                frame.width,
                                frame.height,
                                v.frame_size().0,
                                v.frame_size().1
                            );
                            return Ok(());
                        }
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
                    v.submit(Arc::new(frame), seq, video_gen, capture_ts_us);
                    sec.frames += 1;
                    next_grab_at = next_capture_at(scheduled_grab, now, video_interval);
                    continue;
                }
                _ => {
                    if v2.is_some() {
                        log::warn!(
                            "v2: 视频编码器失效，无法继续视频/锚点，结束会话（客户端会回退 v1）"
                        );
                        return Ok(());
                    }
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

        // ---------- v2 dirty_pending（§6.4/LRC-009） ----------
        // 本帧有新变化立即发；否则 100ms 重发同一份待确认快照；集合空则完全不发。
        let mut v2_pending: Option<Vec<u32>> = None;
        if let Some(st) = v2_state.as_mut() {
            if st.anchor_wait || st.anchor_confirm.is_some() {
                // 本帧刚切回 PATCH（或正在等 ANCHOR）：锚点门控在下一轮处理，
                // 不能把“整帧重同步”误标成脏 tile 再编码（会白编一次全屏补丁）。
                next_grab_at = grab_done + frame_interval;
                continue;
            }
            let now_ms = shared.elapsed_ms();
            let new_dirty = !changed.is_empty();
            if new_dirty {
                let dirty: Vec<u32> = changed.iter().map(|(idx, _)| *idx).collect();
                st.tracker.mark_dirty(&dirty, now_ms);
            }
            if !st.tracker.is_empty() && st.resend.due(now_ms, new_dirty) {
                v2_pending = Some(st.tracker.pending_snapshot());
            }
        }
        if v2_pending.is_none() {
            if v2_state.is_some() {
                // v2：待确认集合为空，或还没到 100ms 重发节拍，本帧不发包。
                sec.idle += 1;
                continue;
            }
            if changed.is_empty() {
                // v1：零变化零发送。
                sec.idle += 1;
                continue;
            }
        }

        // 编码：v2 编码“自基底以来尚未确认的完整快照”（不是只发本帧变化），
        // 每 tile 用当前哈希推进 hashes；v1 仍只编码本帧变化块。
        let mut v2_encode_changes: Vec<(u32, u64)> = Vec::new();
        let encode_changes: &[(u32, u64)] = match v2_pending.as_ref() {
            Some(pending) => {
                v2_encode_changes.extend(pending.iter().filter_map(|&idx| {
                    current_hashes
                        .get(idx as usize)
                        .copied()
                        .map(|hash| (idx, hash))
                }));
                &v2_encode_changes
            }
            None => &changed,
        };
        let encode_started = Instant::now();
        let blocks = block_encoder.encode(
            BlockFrame {
                grid,
                width: frame.width,
                height: frame.height,
                bgra: &frame.bgra,
                stride: frame.stride,
            },
            encode_changes,
            &opts,
        );
        let used = blocks.len();
        let encode_us = encode_started.elapsed().as_micros() as u64;
        sec.encode_us_max = sec.encode_us_max.max(encode_us);
        sec.encode_us_sum = sec.encode_us_sum.saturating_add(encode_us);
        if used == 0 && v2_state.is_none() {
            log::warn!("本帧变化块全部编码失败，跳过");
            continue;
        }

        // v2：块模式 = 补丁层。把待确认快照的已编码数据打成补丁 blob（0x82），不发 v1 VideoFrame。
        if let (Some(st), Some(pending)) = (v2_state.as_mut(), v2_pending.as_deref()) {
            let base = shared.v2_base_frame_id();
            if base == 0 {
                log::warn!("v2: 补丁基底 base_frame_id=0，先请求 ANCHOR");
                st.begin_anchor(&shared, true);
                next_grab_at = grab_done + video_interval;
                continue;
            }
            if st.anchor_wait || st.anchor_confirm.is_some() {
                // 上面的 ANCHOR 门控已经 continue；这里保底，确认前不发补丁。
                next_grab_at = grab_done + frame_interval;
                continue;
            }
            let Some(tiles) =
                patch_tiles_from_blocks(pending, blocks, &grid, (frame.width, frame.height))
            else {
                log::warn!("v2: 补丁快照不完整，放弃本轮并请求 ANCHOR");
                st.begin_anchor(&shared, true);
                next_grab_at = grab_done + video_interval;
                continue;
            };
            let blob = match encode_patch_blob(&tiles) {
                Ok(blob) => blob,
                Err(e) => {
                    log::warn!("v2: 补丁 blob 编码失败（{e}），放弃本轮并请求 ANCHOR");
                    st.begin_anchor(&shared, true);
                    next_grab_at = grab_done + video_interval;
                    continue;
                }
            };
            if blob.len() > MAX_MEDIA_FRAME as usize {
                log::warn!(
                    "v2: 补丁 {}B > {}B（单帧上限），放弃本轮并请求 ANCHOR",
                    blob.len(),
                    MAX_MEDIA_FRAME
                );
                st.begin_anchor(&shared, true);
                next_grab_at = grab_done + video_interval;
                continue;
            }
            match shared.v2_send_patch(&blob, base, capture_ts_us) {
                Ok(frame_id) => {
                    // 只有真正发出去，才把“客户端已知状态”推进到当前（零变化零发送）。
                    for block in blocks {
                        if let Some(h) = hashes.get_mut(block.idx as usize) {
                            *h = block.hash;
                        }
                    }
                    // 记录本快照携带的 tile：feedback 确认 frame_id 后才从 pending 移除（§6.4）。
                    st.tracker.note_patch_sent(frame_id, pending);
                    st.resend.note_sent(shared.elapsed_ms());
                    have_prev = true;
                    force_full = false;
                    sec.frames += 1;
                    sec.blocks += used as u64;
                    sec.bytes += blob.len() as u64;
                    log::debug!(
                        "v2 补丁 frame_id={frame_id} base={base} tiles={used}/{} blob={}B",
                        st.tracker.pending_len(),
                        blob.len()
                    );
                }
                Err(e) => {
                    // 发送失败只记日志：不推进 hashes / 不改 tracker，下一帧重试同一份快照。
                    log::warn!("v2: 发送补丁失败：{e}");
                }
            }
            next_grab_at = grab_done + frame_interval;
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
        shared.path_status.current(path)
    );
    if let Some(summary) = shared.v2_summary() {
        log::info!("v2 媒体统计：{summary}");
    }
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
        let caps = local_caps(&auto, false);
        assert!(caps.supports(feature_bits::VIDEO_H264));
        assert!(caps.supports(feature_bits::VIDEO_HEVC));
        // 窗口模式已实现；音频仍未接。
        assert!(caps.supports(feature_bits::WINDOW_MODE));
        assert!(!caps.supports(feature_bits::AUDIO_OPUS));

        let off = parse_args(argv(&["--password", "1", "--video", "off"])).expect("parse");
        assert_eq!(local_caps(&off, false).codec_mask & codec_bits::H264, 0);

        // 客户端只声明 H.264：交集里没有 HEVC，编码器回落到 H.264。
        let peer = Caps {
            features: feature_bits::VIDEO_H264,
            codec_mask: codec_bits::H264,
            ..Caps::default()
        };
        let n = NegotiatedCaps::intersect(local_caps(&auto, false), peer);
        assert!(n.supports_codec(codec_bits::H264));
        assert!(!n.supports_codec(codec_bits::HEVC));

        // 老客户端不发 ClientCaps：按 legacy 交集，视频必须关闭。
        let legacy = NegotiatedCaps::intersect(local_caps(&auto, false), legacy_peer_caps());
        assert_eq!(legacy.preferred_video_codec(), 0);
    }

    /// v1 单独协商整段输入；v2 保留原能力声明。
    #[test]
    fn local_caps_negotiates_v1_text_and_keeps_v2_compatible() {
        let args = parse_args(argv(&["--password", "1"])).expect("parse");
        // v1：窗口模式 + HEVC + --fps 原值（30）。
        let v1 = local_caps(&args, false);
        assert!(v1.supports(feature_bits::WINDOW_MODE));
        assert!(v1.supports(feature_bits::CLIPBOARD));
        assert!(v1.supports(feature_bits::TEXT_COMMIT));
        assert!(v1.supports(feature_bits::WINDOW_KEY));
        assert!(v1.supports(feature_bits::VIDEO_HEVC));
        assert_eq!(v1.max_fps, 30);
        // v2：H.264 + 补丁层/剪贴板，不声明窗口模式与 HEVC，max_fps≥60（spec §5.1）。
        let v2 = local_caps(&args, true);
        assert!(!v2.supports(feature_bits::WINDOW_MODE));
        assert!(!v2.supports(feature_bits::TEXT_COMMIT));
        assert!(!v2.supports(feature_bits::WINDOW_KEY));
        assert!(!v2.supports(feature_bits::VIDEO_HEVC));
        assert!(v2.supports(feature_bits::VIDEO_H264));
        assert!(v2.supports(feature_bits::CLIPBOARD));
        assert_eq!(v2.max_fps, 60);
    }

    fn text_test_session() -> (Arc<Shared>, LinkReader) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.accept().unwrap();
        let (writer, _reader) =
            link::from_tcp(lrc_transport::Conn::from_tcp(stream).unwrap()).unwrap();
        let (_client, reader) =
            link::from_tcp(lrc_transport::Conn::from_tcp(client).unwrap()).unwrap();
        (Arc::new(Shared::new(writer)), reader)
    }

    #[test]
    fn frame_rate_hints_update_v1_capture_without_exceeding_local_caps() {
        let (shared, _reader) = text_test_session();
        let hint = |fps| {
            handle_incoming(&Message::FrameRate(lrc_proto::FrameRate { fps }).encode(), &shared);
        };
        let interval = |fps: u32| Duration::from_secs_f64(1.0 / f64::from(fps));
        assert_eq!(shared.capture_intervals(30, 60), (interval(30), interval(60)));
        for fps in [20, 8, 16] {
            hint(fps);
            let dt = interval(u32::from(fps));
            assert_eq!(shared.capture_intervals(30, 60), (dt, dt));
        }
        hint(60);
        assert_eq!(shared.capture_intervals(30, 48), (interval(30), interval(48)));
        hint(0);
        assert_eq!(shared.capture_intervals(30, 60), (interval(1), interval(1)));
        hint(999);
        assert_eq!(shared.capture_intervals(240, 60), (interval(120), interval(60)));
    }

    #[test]
    fn v1_frame_rate_hint_does_not_change_v2_cadence() {
        let (shared, _reader) = text_test_session();
        shared.set_proto_version(PROTO_VERSION_V2);
        let baseline = shared.capture_intervals(60, 144);
        let msg = Message::FrameRate(lrc_proto::FrameRate { fps: 8 });
        handle_incoming(&msg.encode(), &shared);
        assert_eq!(shared.capture_intervals(60, 144), baseline);
    }

    #[test]
    fn flow_control_counts_payloads_and_expires_stale_acks() {
        let (shared, mut reader) = text_test_session();
        assert!(!shared.ack_fresh());
        shared.send(&[1, 2]).unwrap();
        shared.send_batch(&[vec![3; 8], vec![4; 64]]).unwrap();
        let mut buf = Vec::new();
        let mut received = 0;
        for len in [2, 8, 64] {
            let n = reader
                .recv_timeout(&mut buf, Duration::from_secs(1))
                .unwrap()
                .unwrap();
            assert_eq!(n, len);
            received += n as u64;
            shared.note_ack(1, received);
            assert!(shared.ack_fresh());
            assert_eq!(shared.inflight_bytes(), 74 - received);
        }
        // 无需睡眠即可模拟有效期已到，后续 ACK 恢复流控。
        shared
            .ack_valid_until_ms
            .store(shared.elapsed_ms(), Ordering::Relaxed);
        assert!(!shared.ack_fresh());
        shared.note_ack(2, received);
        assert!(shared.ack_fresh());
    }

    fn check_input_result(
        shared: &Arc<Shared>,
        reader: &mut LinkReader,
        msg: Message<'_>,
        request_id: u32,
        status: u8,
    ) {
        handle_incoming(&msg.encode(), shared);
        let mut buf = Vec::new();
        let len = reader
            .recv_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .unwrap();
        let Message::TextResult(result) = Message::decode(&buf[..len]).unwrap() else {
            panic!("expected TEXT_RESULT")
        };
        assert_eq!(result, TextResult { request_id, status });
    }

    const WINDOW_ENTER: WindowKey = WindowKey {
        request_id: 1,
        window_id: 42,
        scancode: 0x1c,
        extended: false,
        ctrl: false,
    };
    const BARE_ENTER: InputEvent = InputEvent::Key {
        scancode: 0x1c,
        extended: false,
        down: true,
    };
    const UNICODE: InputEvent = InputEvent::KeyUnicode {
        codepoint: 0x41,
        down: true,
    };
    const MOUSE: InputEvent = InputEvent::MouseMove { x: 1, y: 1 };

    #[test]
    fn window_key_requires_all_caps_and_preserves_legacy_keyboard() {
        let caps = local_caps(&parse_args(argv(&["--password", "1"])).unwrap(), false);
        for missing in [
            feature_bits::WINDOW_KEY,
            feature_bits::TEXT_COMMIT,
            feature_bits::WINDOW_MODE,
            feature_bits::KEYBOARD,
        ] {
            let (shared, _) = text_test_session();
            let peer = Caps {
                features: caps.features & !missing,
                ..caps
            };
            shared
                .input_caps
                .set(NegotiatedCaps::intersect(caps, peer))
                .unwrap();
            shared.set_window_mode(true);
            shared.set_input_target(Some((42, 123)));
            assert_eq!(shared.window_key(WINDOW_ENTER), text_status::UNAVAILABLE);
            if missing == feature_bits::WINDOW_KEY {
                assert!(shared.allow_input_event(&BARE_ENTER));
                assert!(shared.allow_input_event(&UNICODE));
            }
        }
    }

    #[test]
    fn window_key_shares_request_ids_and_blocks_bare_keys_outside_desktop() {
        let (shared, mut reader) = text_test_session();
        let mut key = |request_id, window_id, status| {
            let req = WindowKey {
                request_id,
                window_id,
                ..WINDOW_ENTER
            };
            check_input_result(
                &shared,
                &mut reader,
                Message::WindowKey(req),
                request_id,
                status,
            );
        };
        key(1, 42, text_status::UNAVAILABLE);
        let caps = local_caps(&parse_args(argv(&["--password", "1"])).unwrap(), false);
        shared
            .input_caps
            .set(NegotiatedCaps::intersect(caps, caps))
            .unwrap();
        shared.set_window_mode(true);
        assert!(shared.allow_input_event(&BARE_ENTER));
        assert!(shared.allow_input_event(&UNICODE));
        key(1, 0, text_status::INVALID);
        key(2, 42, text_status::FOCUS_CHANGED);
        shared.request_window(42);
        assert!(!shared.allow_input_event(&BARE_ENTER));
        assert!(!shared.allow_input_event(&UNICODE));
        assert!(shared.allow_input_event(&MOUSE));
        key(3, 42, text_status::FOCUS_CHANGED);
        assert_eq!(shared.take_window_request(), Some(42));
        shared.set_input_target(Some((42, 123)));
        assert!(!shared.allow_input_event(&BARE_ENTER));
        assert!(!shared.allow_input_event(&UNICODE));
        assert!(shared.allow_input_event(&MOUSE));
        key(4, 123, text_status::FOCUS_CHANGED);
        let text = TextCommit {
            request_id: 4,
            window_id: 42,
            submit: false,
            text: "中文",
        };
        assert_eq!(shared.text_commit(text), text_status::UNCERTAIN);
        assert_eq!(
            shared.text_commit(TextCommit {
                request_id: 5,
                ..text
            }),
            text_status::UNAVAILABLE
        );
        key(5, 42, text_status::UNCERTAIN);
        key(4, 42, text_status::UNCERTAIN);
        shared.set_input_target(Some((0, 0)));
        assert!(shared.allow_input_event(&BARE_ENTER));
        shared.stop_now();
        assert!(!shared.allow_input_event(&BARE_ENTER));
        key(6, 42, text_status::UNAVAILABLE);
    }

    #[test]
    fn text_commit_requires_negotiation_current_window_and_fresh_id() {
        let (shared, mut reader) = text_test_session();
        let mut check = |request_id, window_id, submit, expected| {
            let req = TextCommit {
                request_id,
                window_id,
                submit,
                text: "中文",
            };
            check_input_result(
                &shared,
                &mut reader,
                Message::TextCommit(req),
                request_id,
                expected,
            );
        };
        check(1, 0, false, text_status::UNAVAILABLE);
        let args = parse_args(argv(&["--password", "1"])).unwrap();
        let caps = local_caps(&args, false);
        let peer = Caps {
            features: feature_bits::TEXT_COMMIT | feature_bits::WINDOW_MODE,
            ..caps
        };
        shared
            .input_caps
            .set(NegotiatedCaps::intersect(caps, peer))
            .unwrap();
        assert!(!shared.input_enabled(feature_bits::CLIPBOARD));
        shared.set_window_mode(true);
        check(2, 0, true, text_status::INVALID);
        check(3, 42, false, text_status::FOCUS_CHANGED);
        shared.request_window(42);
        shared.set_input_target(Some((42, 123)));
        check(4, 42, true, text_status::FOCUS_CHANGED);
        assert_eq!(shared.take_window_request(), Some(42));
        shared.set_input_target(Some((42, 123)));
        check(5, 0, false, text_status::FOCUS_CHANGED);
        check(6, 123, false, text_status::FOCUS_CHANGED); // XID 不是协议 id。
        check(7, 42, true, text_status::UNAVAILABLE); // 无 X11 句柄。
        check(7, 42, true, text_status::UNCERTAIN);
        check(6, 42, true, text_status::UNCERTAIN);
        shared.request_display(1);
        check(8, 42, false, text_status::FOCUS_CHANGED);
    }

    #[test]
    fn view_only_disables_text_and_clipboard() {
        let (shared, _reader) = text_test_session();
        let args = parse_args(argv(&["--password", "1"])).unwrap();
        let caps = local_caps(&args, false);
        let peer = Caps {
            features: caps.features | feature_bits::VIEW_ONLY,
            ..caps
        };
        shared
            .input_caps
            .set(NegotiatedCaps::intersect(caps, peer))
            .unwrap();
        assert!(!shared.input_enabled(feature_bits::TEXT_COMMIT));
        assert!(!shared.input_enabled(feature_bits::CLIPBOARD));
        assert_eq!(shared.window_key(WINDOW_ENTER), text_status::UNAVAILABLE);
        assert!(!shared.allow_input_event(&BARE_ENTER));
        assert!(!shared.allow_input_event(&UNICODE));
        assert!(!shared.allow_input_event(&MOUSE));
        shared.start_clipboard();
        assert!(shared.clipboard.get().is_none());
    }

    #[test]
    fn legacy_peer_still_gets_blocks_and_keyboard() {
        let args = parse_args(argv(&["--password", "1"])).expect("parse");
        let n = NegotiatedCaps::intersect(local_caps(&args, false), legacy_peer_caps());
        assert!(n.block_mode());
        assert!(n.supports(feature_bits::KEYBOARD));
        assert!(!n.supports(feature_bits::TEXT_COMMIT));
        assert!(!n.supports(feature_bits::WINDOW_KEY));
        assert!(!n.supports(feature_bits::CLIPBOARD));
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

    // ---------------------------------------------------------- v2 媒体纯函数

    #[test]
    fn v2_host_media_caps_follows_cli() {
        let a = parse_args(argv(&[
            "--password",
            "1",
            "--video-max-fps",
            "60",
            "--video-bitrate",
            "4000000",
        ]))
        .expect("parse");
        let caps = host_media_caps(1920, 1080, &a);
        assert_eq!((caps.max_width, caps.max_height), (1920, 1080));
        assert_eq!(caps.max_fps, 60);
        assert_eq!(caps.max_bitrate_kbps, 4000);
        assert_eq!(caps.fec_max_pct, 30);
        assert_eq!(caps.max_refresh_hz, 60);
        assert!(caps.patch_layer_ok(), "host 必须声明补丁层 + 块编码");
        // 低帧率配置原样上报（协商阶段会 min 客户端/ContentHint）。
        let slow = parse_args(argv(&["--password", "1", "--video-max-fps", "30"])).expect("parse");
        assert_eq!(host_media_caps(640, 480, &slow).max_fps, 30);
    }

    #[test]
    fn v2_negotiation_requires_video_and_patch_layer() {
        let host = MediaCaps::v2_host_default(1920, 1080);
        let client = MediaCaps::v2_client_default();
        let hint = ContentHint::v2_default(60, 60);
        let media = NegotiatedMedia::negotiate(&host, &client, 0, Some(&hint))
            .expect("v2 默认能力应可协商");
        check_v2_negotiated(&media).expect("H.264 + 补丁层应通过启动判定");
        assert_eq!(media.preferred_video_codec(), Some(VideoCodec::H264));
        assert_eq!(media.max_fps, 60);

        // 客户端没声明 PATCH_LAYER → 不能启动 v2 媒体。
        let mut no_patch = client;
        no_patch.features_ext &= !lrc_proto::media::media_feature::PATCH_LAYER;
        assert!(NegotiatedMedia::negotiate(&host, &no_patch, 0, None).is_none());

        // ContentHint 的 max_decode_fps 参与帧率上限。
        let hint30 = ContentHint::v2_default(60, 30);
        let media30 = NegotiatedMedia::negotiate(&host, &client, 0, Some(&hint30)).expect("hint30");
        assert_eq!(media30.max_fps, 30);
    }

    #[test]
    fn v2_feedback_decode_accepts_udp_and_tcp_framing() {
        let feedback = MediaFeedback {
            flags: 0,
            feedback_seq: 7,
            media_id: 0x0102_0304,
            frame_id: 42,
            highest_seen: 44,
            recv_bytes: 1234,
            recv_bitrate_bps: 4_000_000,
            delay_gradient_us: -500,
            loss_permille: 3,
            fec_recovered: 0,
            decode_ms: 4,
            present_ms: 1,
            display_hz: 60,
            target_fps: 60,
            fec_observed_pct: 10,
            late_drop: 0,
        };
        let wire = feedback.encode().expect("encode");
        assert_eq!(wire.len(), MediaFeedback::WIRE_LEN);
        // UDP：recv_event 交出的数据报含首字节 kind。
        assert_eq!(
            decode_media_feedback(wire[0], &wire).expect("udp"),
            feedback
        );
        // TCP：v2 framing 的 peel 已剥掉 kind，只剩 49B payload。
        assert_eq!(
            decode_media_feedback(wire[0], &wire[1..]).expect("tcp"),
            feedback
        );
        assert!(decode_media_feedback(wire[0], &wire[..10]).is_err());
    }

    #[test]
    fn v2_patch_tiles_reuse_block_encoding() {
        // 2x2 网格，最后一块是 64x56 的边缘块：验证 grid.block_rect 的尺寸被正确带进 blob。
        let grid = Grid::new(BLOCK_SIZE, 128, 120).expect("grid");
        let stride = 128 * 4;
        let bgra = vec![7u8; stride * 120];
        let opts = lrc_codec::Options::default();
        let mut blocks = Vec::new();
        for idx in [0u32, 3u32] {
            let rect = grid.block_rect(idx, 128, 120).expect("rect");
            let offset = pixel_offset(&rect, stride).expect("offset");
            let mut data = Vec::new();
            let codec =
                lrc_codec::encode_block(&bgra[offset..], stride, rect.w, rect.h, &opts, &mut data)
                    .expect("encode block");
            blocks.push(EncodedBlock {
                idx,
                codec,
                hash: u64::from(idx) + 1,
                data,
            });
        }
        let tiles = patch_tiles_from_blocks(&[0, 3], &blocks, &grid, (128, 120)).expect("快照完整");
        assert_eq!(tiles.len(), 2);
        assert_eq!(
            (tiles[0].idx, u32::from(tiles[0].w), u32::from(tiles[0].h)),
            (0, 64, 64)
        );
        assert_eq!(
            (tiles[1].idx, u32::from(tiles[1].w), u32::from(tiles[1].h)),
            (3, 64, 56)
        );
        let blob = encode_patch_blob(&tiles).expect("patch blob");
        assert!(blob.len() > 2);
        // 空快照、跳过失败块或 tile 编号不一致时都不能发送。
        assert!(patch_tiles_from_blocks(&[], &[], &grid, (128, 120)).is_none());
        assert!(patch_tiles_from_blocks(&[0, 3], &blocks[..1], &grid, (128, 120)).is_none());
        assert!(patch_tiles_from_blocks(&[0, 2], &blocks, &grid, (128, 120)).is_none());
    }

    #[test]
    fn v2_anchor_hash_refresh_matches_full_scan() {
        let grid = Grid::new(BLOCK_SIZE, 128, 64).expect("grid");
        let stride = 128 * 4;
        let bgra = vec![0u8; stride * 64];
        let mut hashes = vec![0u64; grid.count() as usize];
        refresh_hashes(&mut hashes, &bgra, stride, 128, 64, &grid);
        for idx in 0..grid.count() {
            let rect = grid.block_rect(idx, 128, 64).expect("rect");
            let offset = pixel_offset(&rect, stride).expect("offset");
            assert_eq!(
                hashes[idx as usize],
                hash_block(&bgra[offset..], stride, rect.w, rect.h)
            );
        }
    }

    // ---------------------------------------------------------- v2 pacing（LRC-003）

    #[test]
    fn v2_pace_mbps_parsing_is_bounded() {
        assert_eq!(parse_pace_mbps(None), V2_MEDIA_PACE_BPS);
        assert_eq!(parse_pace_mbps(Some("10")), 10_000_000);
        assert_eq!(parse_pace_mbps(Some(" 20 ")), 20_000_000);
        assert_eq!(parse_pace_mbps(Some("8")), 8_000_000);
        assert_eq!(parse_pace_mbps(Some("7")), V2_MEDIA_PACE_BPS, "低于 8Mbps 不接受");
        assert_eq!(parse_pace_mbps(Some("21")), V2_MEDIA_PACE_BPS, "高于 20Mbps 不接受");
        assert_eq!(parse_pace_mbps(Some("abc")), V2_MEDIA_PACE_BPS);
    }

    // ---------------------------------------------------------- v2 ANCHOR 确认/重发（LRC-009 补齐）

    #[test]
    fn anchor_confirm_window_covers_paced_transmission() {
        // 小 ANCHOR：最小 500ms。
        assert_eq!(anchor_confirm_window_us(0, V2_MEDIA_PACE_BPS), 500_000);
        assert_eq!(
            anchor_confirm_window_us(50 * 1024, V2_MEDIA_PACE_BPS),
            V2_ANCHOR_CONFIRM_MIN_US,
            "小 ANCHOR 用 500ms 下限"
        );
        // 64KiB@8Mbps ≈ 66ms 传输 + 400ms 余量 < 500ms → 仍取 500ms。
        assert_eq!(
            anchor_confirm_window_us(64 * 1024, V2_MEDIA_PACE_BPS),
            V2_ANCHOR_CONFIRM_MIN_US
        );
        // 700KiB@8Mbps ≈ 717ms + 400ms ≈ 1.12s：必须 >1s 且 ≤1.3s。
        let window = anchor_confirm_window_us(700 * 1024, V2_MEDIA_PACE_BPS);
        assert!(
            (1_000_000..=1_300_000).contains(&window),
            "700KiB@8Mbps 确认窗口应约 1.1s，实际 {window}us"
        );
        // LRC_V2_PACE_MBPS=10 档：573ms + 400ms ≈ 0.97s，比 8Mbps 窗口短。
        let fast = anchor_confirm_window_us(700 * 1024, 10_000_000);
        assert!(
            (900_000..window).contains(&fast),
            "10Mbps 窗口应约 0.97s，实际 {fast}us"
        );
        // pace_bps=0 防御：只保留最小窗口。
        assert_eq!(
            anchor_confirm_window_us(700 * 1024, 0),
            V2_ANCHOR_CONFIRM_MIN_US
        );
    }

    #[test]
    fn anchor_retry_count_is_capped_at_four() {
        assert_eq!(V2_ANCHOR_MAX_ATTEMPTS, 4);
        let mut attempts = 0u32;
        let mut sends = 0u32;
        // 模拟「发出 ANCHOR → 超时未确认」循环：最多 4 次发送，之后必须放弃。
        while anchor_retry_allowed(attempts) {
            attempts += 1;
            sends += 1;
        }
        assert_eq!(sends, 4, "最多发 4 个 ANCHOR（含首发）");
        assert!(!anchor_retry_allowed(4));
        assert!(!anchor_retry_allowed(5));
    }

    #[test]
    fn v2_pacing_spreads_700kb_patch_under_10mbps_budget() {
        let total = 700 * 1024usize;
        let pace_bps = 10_000_000u64;
        assert!(should_pace_media(total, pace_bps));
        assert!(!should_pace_media(total, 0), "0 预算不能进 pacing 循环");
        assert!(!should_pace_media(V2_PACE_THRESHOLD_BYTES, pace_bps));

        let mut pacer = Pacer::new(pace_bps);
        let mut now_us = 0u64;
        let mut sent = 0usize;
        let mut max_wait = 0u64;
        while sent < total {
            let bytes = 1200.min(total - sent);
            loop {
                match pace_media_try(&mut pacer, now_us, bytes, false) {
                    Ok(()) => break,
                    Err(wait_us) => {
                        assert!(
                            (1..=V2_PACE_MAX_SLEEP_US).contains(&wait_us),
                            "单次等待必须 ≤5ms 且 >0：{wait_us}us"
                        );
                        max_wait = max_wait.max(wait_us);
                        now_us += wait_us;
                    }
                }
            }
            sent += bytes;
        }
        let pace_ms = now_us as f64 / 1000.0;
        // 700KiB / 10Mbps ≈ 573ms（8Mbps 约 717ms）；验收要求约 600ms 平滑发完。
        assert!(
            (550.0..=600.0).contains(&pace_ms),
            "700KiB@10Mbps 应约 573ms，实际 {pace_ms:.1}ms"
        );
        assert!(max_wait <= V2_PACE_MAX_SLEEP_US);
    }

    #[test]
    fn v2_pacing_rewrites_real_send_ts() {
        let payload = [0u8; 8];
        let media = lrc_proto::media::MediaPacket {
            kind: datagram::MEDIA_PATCH,
            flags: 0,
            media_id: 7,
            frame_id: 10,
            base_frame_id: 5,
            frag_index: 0,
            frag_count: 1,
            frame_bytes: 8,
            capture_ts_us: 1,
            send_ts_us: 1_000,
            fec_m: 0,
            payload: &payload,
        }
        .encode()
        .expect("encode media");
        let mut media = media;
        assert_eq!(send_ts_offset(datagram::MEDIA_PATCH), Some(30));
        assert!(rewrite_send_ts(&mut media, 123_456));
        let decoded = lrc_proto::media::MediaPacket::decode(&media).expect("decode media");
        assert_eq!(decoded.send_ts_us, 123_456);

        let fec = lrc_proto::media::FecPacket {
            kind: datagram::MEDIA_FEC,
            media_kind: datagram::MEDIA_PATCH,
            media_id: 7,
            frame_id: 10,
            block_start: 0,
            block_count: 1,
            parity_index: 0,
            fec_m: 1,
            send_ts_us: 1_000,
            payload: &payload,
        }
        .encode()
        .expect("encode fec");
        let mut fec = fec;
        assert_eq!(send_ts_offset(datagram::MEDIA_FEC), Some(20));
        assert!(rewrite_send_ts(&mut fec, 654_321));
        let decoded = lrc_proto::media::FecPacket::decode(&fec).expect("decode fec");
        assert_eq!(decoded.send_ts_us, 654_321);

        assert_eq!(send_ts_offset(datagram::CONTROL), None);
        assert!(!rewrite_send_ts(&mut [datagram::MEDIA_FEC; 10], 1));
    }

    // ---------------------------------------------------------- v2 PATCH FEC（LRC-002）

    #[test]
    fn patch_fec_resets_to_ten_and_rises_on_loss() {
        let mut ctl = PatchFecController::new(30);
        ctl.reset(0);
        assert_eq!(ctl.fec_pct(), 10, "进入 PATCH 必须重置为 10%");
        // 200ms 节拍之前不动
        assert_eq!(ctl.tick(100, 25), None);
        assert_eq!(ctl.fec_pct(), 10);
        // 2% 丢包 → 每 200ms +5%（≥20‰ 档）
        assert_eq!(ctl.tick(200, 20), Some(15));
        assert_eq!(ctl.tick(400, 20), Some(20));
        assert_eq!(ctl.tick(600, 20), Some(25));
        // 1–2% 丢包 → +2%
        assert_eq!(ctl.tick(800, 12), Some(27));
        // 上限 min(fec_max=30, 50)
        assert_eq!(ctl.tick(1_000, 500), Some(30));
        assert_eq!(ctl.tick(1_200, 500), None);
    }

    #[test]
    fn patch_fec_decays_after_three_seconds_quiet() {
        let mut ctl = PatchFecController::new(30);
        ctl.reset(0);
        // 先抬到 30%
        for tick in 1..=6u64 {
            ctl.tick(tick * 200, 100);
        }
        assert_eq!(ctl.fec_pct(), 30);
        // loss<10‰ 连续 3s 之前不降（安静窗口从第一次安静 tick 起算）
        for tick in 7..=15u64 {
            ctl.tick(tick * 200, 0);
        }
        assert_eq!(ctl.fec_pct(), 30, "安静窗口未满 3s 不应回落");
        // 满 3s 后每 200ms -1%，下限 5%
        let mut now = 3_200u64;
        while ctl.fec_pct() > V2_PATCH_FEC_FLOOR_PCT {
            ctl.tick(now, 0);
            now += 200;
        }
        assert_eq!(ctl.fec_pct(), 5);
        // 静止 30s 后仍 ≤10（验收：静止/轻运动 30s 后 fec≤10）
        for _ in 0..150 {
            ctl.tick(now, 0);
            now += 200;
        }
        assert_eq!(ctl.fec_pct(), 5);
    }

    #[test]
    fn patch_fec_respects_small_max_and_floor() {
        let mut ctl = PatchFecController::new(8);
        ctl.reset(0);
        assert_eq!(ctl.fec_pct(), 8, "重置值 = min(10, fec_max)");
        assert_eq!(ctl.tick(200, 1_000), None, "已在上限不应再涨");

        let mut ctl = PatchFecController::new(50);
        ctl.reset(0);
        for tick in 1..=20u64 {
            ctl.tick(tick * 200, 100);
        }
        assert_eq!(ctl.fec_pct(), 50);
        let mut now = 4_200u64;
        for _ in 0..200 {
            ctl.tick(now, 0);
            now += 200;
        }
        assert_eq!(ctl.fec_pct(), V2_PATCH_FEC_FLOOR_PCT);
    }

    // ---------------------------------------------------------- v2 dirty_pending（LRC-009）

    #[test]
    fn patch_resend_gate_waits_100ms_for_same_snapshot() {
        let mut gate = PatchResendGate::default();
        assert!(gate.due(0, false), "还没发过时第一帧就发");
        gate.note_sent(1_000);
        assert!(!gate.due(1_050, false), "100ms 内不重发同一快照");
        assert!(!gate.due(1_099, false), "未满 100ms 不重发");
        assert!(gate.due(1_100, false), "100ms 未确认必须重发");
        assert!(gate.due(1_050, true), "有新脏 tile 立即发");
        gate.reset();
        assert!(gate.due(1_050, false));
    }

    /// 验收原文：发 1..3、确认 1..2 → pending 只剩 3（§6.4 的 prefix 确认语义）。
    #[test]
    fn dirty_pending_confirm_prefix_leaves_later_patch_tiles() {
        let grid = Grid::new(BLOCK_SIZE, 256, 128).expect("grid");
        let mut tracker = DirtyTracker::new(grid, 256, 128);
        tracker.mark_dirty(&[1, 2, 3], 0);
        tracker.note_patch_sent(1, &[1]);
        tracker.note_patch_sent(2, &[2]);
        tracker.note_patch_sent(3, &[3]);
        assert_eq!(tracker.confirmed(2), 2);
        assert_eq!(tracker.pending_snapshot(), vec![3]);
    }

    #[test]
    fn dirty_pending_resends_full_snapshot_until_confirmed() {
        let grid = Grid::new(BLOCK_SIZE, 256, 128).expect("grid");
        let mut tracker = DirtyTracker::new(grid, 256, 128);
        let mut gate = PatchResendGate::default();

        // 第 1 帧：tile 1/2 变化 → 标脏、立即发完整快照（frame_id=5）。
        tracker.mark_dirty(&[1, 2], 0);
        assert!(gate.due(0, true));
        let snapshot = tracker.pending_snapshot();
        assert_eq!(snapshot, vec![1, 2]);
        tracker.note_patch_sent(5, &snapshot);
        gate.note_sent(0);

        // 第 2 帧：没有新变化，100ms 内不重发；丢包未确认（feedback 只到 4）时 100ms 后重发。
        assert!(!gate.due(50, false));
        assert_eq!(tracker.confirmed(4), 0);
        assert!(gate.due(100, false));
        let snapshot = tracker.pending_snapshot();
        assert_eq!(snapshot, vec![1, 2], "重发的是完整待确认快照");
        tracker.note_patch_sent(6, &snapshot);
        gate.note_sent(100);

        // 第 3 帧：tile 3 也变了 → 立即发包含 1/2/3 的完整快照（不是只发 3）。
        tracker.mark_dirty(&[3], 120);
        assert!(gate.due(120, true));
        assert_eq!(tracker.pending_snapshot(), vec![1, 2, 3]);
        tracker.note_patch_sent(7, &[1, 2, 3]);
        gate.note_sent(120);

        // 旧 ACK 仍覆盖 1/2 的当前内容。仅 3 需要等待 patch 7。
        assert_eq!(tracker.confirmed(5), 2);
        assert_eq!(tracker.pending_snapshot(), vec![3]);
        assert_eq!(tracker.confirmed(6), 0);
        assert_eq!(tracker.confirmed(7), 1);
        assert!(tracker.is_empty());

        // 锚点确认后 set_base 清空 pending（确认前不清由采集线程门控保证）。
        tracker.mark_dirty(&[0], 200);
        tracker.set_base(99);
        assert!(tracker.is_empty());
    }

    /// 端到端（无采集/编码器）：Shared → TCP v2 framing → 对端 LinkReader 能读出
    /// MediaPacket（0x81 视频 / 0x82 补丁），且 frame_id/base_frame_id 正确。
    #[test]
    fn v2_video_and_patch_datagrams_roundtrip_over_tcp_link() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(addr).expect("connect");
        let (stream, _) = listener.accept().expect("accept");
        let conn = lrc_transport::Conn::from_tcp(stream).expect("conn");
        let (mut host_writer, _host_reader) = link::from_tcp(conn).expect("split host");
        host_writer.enter_v2();
        let conn = lrc_transport::Conn::from_tcp(client).expect("conn client");
        let (_client_writer, mut client_reader) = link::from_tcp(conn).expect("split client");
        client_reader.enter_v2();

        let shared = Shared::new(host_writer);
        shared.set_proto_version(2);
        let media = NegotiatedMedia::negotiate(
            &MediaCaps::v2_host_default(320, 240),
            &MediaCaps::v2_client_default(),
            0,
            None,
        )
        .expect("media");
        shared.set_v2_media(Arc::new(V2Media::new(media, 0x0102_0304, (320, 240))));
        shared.v2_set_patching(false);

        let frame = Arc::new(lrc_linux::Frame {
            width: 320,
            height: 240,
            stride: 320 * 4,
            bgra: vec![0u8; 320 * 4 * 240],
            ts_ms: 0,
        });
        let video_id = shared
            .v2_send_video_au(&[0u8; 32], true, false, 111, &frame)
            .expect("send video au");
        assert!(video_id > 0);

        let mut buf = Vec::new();
        let mut video_packet = None;
        for _ in 0..8 {
            match client_reader
                .recv_event(&mut buf, Duration::from_secs(2))
                .expect("recv video")
            {
                Some(LinkPacket::Media(kind)) => {
                    assert_eq!(kind, datagram::MEDIA_VIDEO);
                    let packet =
                        lrc_proto::media::MediaPacket::decode(&buf).expect("decode media packet");
                    assert_eq!(packet.media_id, 0x0102_0304);
                    assert_eq!(packet.frame_id, video_id);
                    assert!(packet.is_key());
                    video_packet = Some(());
                    break;
                }
                Some(LinkPacket::Control) => continue,
                None => break,
            }
        }
        assert!(video_packet.is_some(), "应能读出视频 MediaPacket");

        let blob = lrc_proto::media::encode_patch_blob(&[]).expect("patch blob");
        let patch_id = shared
            .v2_send_patch(&blob, video_id, 222)
            .expect("send patch");
        assert!(patch_id > video_id);
        let mut got_patch = false;
        for _ in 0..8 {
            match client_reader
                .recv_event(&mut buf, Duration::from_secs(2))
                .expect("recv patch")
            {
                Some(LinkPacket::Media(kind)) => {
                    assert_eq!(kind, datagram::MEDIA_PATCH);
                    let packet =
                        lrc_proto::media::MediaPacket::decode(&buf).expect("decode patch packet");
                    assert_eq!(packet.base_frame_id, video_id);
                    assert_eq!(packet.frame_id, patch_id);
                    assert!(!packet.is_key());
                    got_patch = true;
                    break;
                }
                Some(LinkPacket::Control) => continue,
                None => break,
            }
        }
        assert!(got_patch, "应能读出补丁 MediaPacket");
    }

    /// 真实发送路径（TCP v2）：超过 64KB 的补丁必须按 8Mbps pacer 摊开，不能一次性 burst；
    /// 且每包 send_ts_us 被改写成 pacing 后的真实时刻（§5.4/§6.5，LRC-003）。
    #[test]
    fn v2_paced_patch_send_is_spread_out() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let client = std::net::TcpStream::connect(addr).expect("connect");
        let (stream, _) = listener.accept().expect("accept");
        let conn = lrc_transport::Conn::from_tcp(stream).expect("conn");
        let (mut host_writer, _host_reader) = link::from_tcp(conn).expect("split host");
        host_writer.enter_v2();
        let conn = lrc_transport::Conn::from_tcp(client).expect("conn client");
        let (_client_writer, mut client_reader) = link::from_tcp(conn).expect("split client");
        client_reader.enter_v2();

        let shared = Shared::new(host_writer);
        shared.set_proto_version(2);
        let media = NegotiatedMedia::negotiate(
            &MediaCaps::v2_host_default(320, 240),
            &MediaCaps::v2_client_default(),
            0,
            None,
        )
        .expect("media");
        shared.set_v2_media(Arc::new(V2Media::new(media, 0x0102_0304, (320, 240))));

        // 并发读端：避免 70KB 写满 TCP 缓冲导致发送端阻塞（发送/接收都按真实顺序跑）。
        let reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut packets = 0usize;
            let mut first_ts = None;
            let mut last_ts = 0u64;
            while packets < 60 {
                match client_reader
                    .recv_event(&mut buf, Duration::from_secs(2))
                    .expect("recv paced")
                {
                    Some(LinkPacket::Media(kind)) => {
                        assert!(
                            kind == datagram::MEDIA_PATCH || kind == datagram::MEDIA_FEC,
                            "paced 补丁只能发 MEDIA_PATCH/MEDIA_FEC，实际 {kind:#x}"
                        );
                        if kind == datagram::MEDIA_PATCH {
                            let packet =
                                lrc_proto::media::MediaPacket::decode(&buf).expect("decode patch");
                            first_ts.get_or_insert(packet.send_ts_us);
                            assert!(
                                packet.send_ts_us >= last_ts,
                                "send_ts 必须随 pacing 单调递增"
                            );
                            last_ts = packet.send_ts_us;
                        }
                        packets += 1;
                    }
                    Some(LinkPacket::Control) => continue,
                    None => break,
                }
            }
            (packets, first_ts, last_ts)
        });

        // >64KB（阈值）→ 必须走 pacer；8Mbps 下 ~66KB 约 66ms。
        let blob = vec![0u8; 66 * 1024];
        let started = Instant::now();
        let patch_id = shared.v2_send_patch(&blob, 1, 222).expect("send paced patch");
        let elapsed = started.elapsed();
        let (packets, first_ts, last_ts) = reader.join().expect("paced reader");

        assert!(patch_id > 0);
        assert_eq!(packets, 60, "应能连续读出分片（含 FEC）");
        assert!(
            elapsed >= Duration::from_millis(40),
            ">64KB 补丁必须被 pacing 摊开，实际耗时 {elapsed:?}"
        );
        let first = first_ts.expect("至少有一个数据分片");
        assert!(
            last_ts.saturating_sub(first) >= 20_000,
            "send_ts_us 应覆盖 pacing 时间（first={first} last={last_ts}）"
        );
    }

    /// v2 握手顺序（与真实 lrc-client 一致）：客户端切 v2 后连发
    /// ClientCaps → MediaCaps → ContentHint；host 立刻回 Host MediaCaps、
    /// 收到 ClientCaps 后回 HostCaps，并最终协商出 H.264 + 补丁层。
    #[test]
    fn v2_caps_exchange_matches_client_order() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        let args = parse_args(argv(&["--password", "1"])).expect("parse");

        let client = std::thread::spawn(move || {
            let stream = std::net::TcpStream::connect(addr).expect("connect");
            let conn = lrc_transport::Conn::from_tcp(stream).expect("conn");
            let (mut writer, mut reader) = link::from_tcp(conn).expect("split");
            writer.enter_v2();
            reader.enter_v2();
            let our_caps = Caps {
                features: feature_bits::MULTI_DISPLAY | feature_bits::KEYBOARD,
                max_fps: 60,
                max_block_size: BLOCK_SIZE,
                codec_mask: codec_bits::BLOCKS | codec_bits::H264,
                audio_mask: 0,
            };
            writer
                .send(&Message::ClientCaps(our_caps).encode())
                .expect("send ClientCaps");
            writer
                .send(&Message::MediaCaps(MediaCaps::v2_client_default()).encode())
                .expect("send MediaCaps");
            writer
                .send(&Message::ContentHint(ContentHint::v2_default(60, 60)).encode())
                .expect("send ContentHint");

            let mut buf = Vec::new();
            let mut got_host_caps = false;
            let mut got_host_media = false;
            while !(got_host_caps && got_host_media) {
                match reader
                    .recv_event(&mut buf, Duration::from_secs(2))
                    .expect("client recv")
                {
                    Some(LinkPacket::Control) => match Message::decode(&buf).expect("decode") {
                        Message::HostCaps(caps) => {
                            assert_eq!(caps.max_fps, 60, "v2 的 v1 Caps 必须报 ≥60fps");
                            got_host_caps = true;
                        }
                        Message::MediaCaps(caps) => {
                            assert_eq!(caps.max_width, 320);
                            assert_eq!(caps.max_height, 240);
                            got_host_media = true;
                        }
                        other => panic!("握手窗口收到意外消息 {other:?}"),
                    },
                    other => panic!("握手窗口收到意外事件 {other:?}"),
                }
            }
        });

        let (stream, _) = listener.accept().expect("accept");
        let conn = lrc_transport::Conn::from_tcp(stream).expect("conn");
        let (mut writer, mut reader) = link::from_tcp(conn).expect("split");
        writer.enter_v2();
        reader.enter_v2();
        let shared = Shared::new(writer);
        shared.set_host_caps(local_caps(&args, true));
        let mut pending: Vec<Vec<u8>> = Vec::new();
        let media = exchange_v2_media_caps(&mut reader, &shared, &mut pending, 320, 240, &args)
            .expect("v2 能力交换");
        assert_eq!(media.preferred_video_codec(), Some(VideoCodec::H264));
        assert!(media.patch_layer());
        assert!(pending.is_empty(), "握手消息都应被消费");
        client.join().expect("client thread");
    }

    #[test]
    fn cc_bitrate_debounces_small_early_changes() {
        let interval = V2_CC_BITRATE_MIN_INTERVAL;
        // 距上次够久：任何变化都落地
        assert!(should_apply_bitrate(4000, 2000, interval));
        // 刚改过：<20% 的变化不落地（避免反复重启 ffmpeg）
        assert!(!should_apply_bitrate(4000, 4300, Duration::from_millis(200)));
        // 刚改过但降幅很大：仍然落地
        assert!(should_apply_bitrate(4000, 2000, Duration::from_millis(200)));
        // 没变化 / 目标为 0：不落地
        assert!(!should_apply_bitrate(4000, 4000, interval));
        assert!(!should_apply_bitrate(4000, 0, interval));
    }

}
