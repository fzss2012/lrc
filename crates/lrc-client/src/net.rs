//! 接收线程：TCP 连接 + HMAC 握手 + 收消息 → 逐块解码成脏块。
//!
//! 线程分工：
//! - 接收线程（本模块）只读 socket，解块后把像素塞进共享队列；
//! - 发送线程持有写半边，主线程/接收线程通过 mpsc 投递已编码 payload；
//! - 呈现只在窗口线程做（D3D11 设备非线程安全）。

use std::io;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use lrc_codec as codec;
use lrc_proto::media::{
    datagram, decode_patch_blob, keyframe_reason, media_id_from_nonce, MediaPacket,
};
use lrc_proto::{
    audio_bits, auth_reason, clipboard_kind, codec_bits, codec_tag, feature_bits, legacy_peer_caps,
    Caps, ClientHello, Clipboard, ClockSync, ContentHint, DisplayInfo, KeyframeRequest, MediaCaps,
    Message, NegotiatedCaps, NegotiatedMedia, Pong, VideoAu, VideoCodec, VideoFrame,
    PROTO_VERSION_V1, PROTO_VERSION_V2,
};
use lrc_transport::link::{self, LinkPacket, LinkReader, LinkWriter};
use lrc_transport::Conn;
use lrc_video::{DecoderConfig, FfmpegDecoder, VideoDecoder};
use sha2::Sha256;
use std::net::SocketAddr;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

use crate::audio::AudioSink;
use crate::cli::{Config, Grant, P2pMode};
use crate::media::clock::SessionClock;
use crate::media::feedback::FeedbackBuilder;
use crate::media::recv::{MediaReceiver, ReceiverEvent};
use crate::state::{
    backoff_delay, host_clock_ms, BlockUpdate, ConnStatus, CursorShapeOwned, Outbound, Shared,
    VideoFrameUpdate,
};
use lrc_transport::account::{self, Role};

type HmacSha256 = Hmac<Sha256>;

/// 会话结束原因（供重连逻辑判断）。
enum SessionEnd {
    Ended,
    /// 窗口关闭，接收线程直接退出
    Quit,
    /// 连接断了（可以重连）
    Disconnected(String),
}

/// 握手失败分类（决定重连/降级策略，LRC-001）。
#[derive(Debug)]
enum HandshakeError {
    /// 认证失败等：再试也没用
    Terminal(String),
    /// 网络/IO/超时/解码类问题：不降级，同路径重试一次后仍以 v2 退避重连
    Transient(String),
    /// 对端明确不支持 v2（ServerHello.version != 2 或 AuthResult VERSION_MISMATCH），
    /// 或 v2 媒体协商不可用：本次"连接建立"内改用 v1，下一次重连重新协商
    Downgrade(String),
}

/// 一条路径握手失败后的处置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathFailureAction {
    /// 瞬时失败：同一路径再以 v2 重试一次（每次路径尝试最多一次，避免无限重试）
    RetryV2,
    /// 对端明确不支持 v2：本次连接建立内改用 v1，同一路径重拨一次
    DowngradeV1,
    /// 其它：交给上层换路径/退避重连
    Continue,
}

/// 分类一次路径尝试的结果：只有明确不支持 v2 才降级；瞬时失败每路径最多重试 v2 一次。
fn path_failure_action(
    result: &Result<HandshakeOk, HandshakeError>,
    want_v2: bool,
    v2_retried: bool,
) -> PathFailureAction {
    match result {
        Ok(_) => PathFailureAction::Continue,
        Err(HandshakeError::Transient(_)) if want_v2 && !v2_retried => PathFailureAction::RetryV2,
        Err(HandshakeError::Downgrade(_)) if want_v2 => PathFailureAction::DowngradeV1,
        Err(_) => PathFailureAction::Continue,
    }
}

/// 握手成功后的会话参数（v1 时 media 为 None）。
struct HandshakeOk {
    writer: LinkWriter,
    reader: LinkReader,
    pending: Vec<Vec<u8>>,
    path: &'static str,
    version: u16,
    media_id: u32,
    host_media: Option<MediaCaps>,
    media: Option<NegotiatedMedia>,
}

/// 会话循环需要的 v2 参数；v1 用 SessionSetup::v1()。
#[derive(Clone, Copy, Debug)]
struct SessionSetup {
    version: u16,
    media_id: u32,
    media: Option<NegotiatedMedia>,
}

impl SessionSetup {
    #[cfg(test)]
    fn v1() -> Self {
        Self {
            version: PROTO_VERSION_V1,
            media_id: 0,
            media: None,
        }
    }
}

/// 建连参数：TCP 兜底地址 + P2P 信令。
struct ConnParams {
    grant: Option<Grant>,
    target_name: String,
    /// TCP 直连地址（--connect；没给时 P2P 失败就没有兜底）
    tcp_addr: Option<String>,
    /// relay 信令地址（--signal；None = 不启用 P2P）
    signal: Option<String>,
    /// 房间号（--room）
    room: u32,
    /// P2P 模式（--p2p）
    p2p: P2pMode,
    /// 认证密码
    password: String,
    /// 音频通道开关；决定 ClientCaps 是否声明 AUDIO_OPUS（CAPABILITIES.md §2）
    audio: bool,
    /// 本机显示刷新率（ContentHint / MediaFeedback）
    display_hz: u16,
    /// 期望/最大解码帧率（ContentHint）
    target_fps: u16,
}

/// 连接路径类型（决定尝试顺序）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum P2pPath {
    /// P2P / relay（lrc-udp 可靠 UDP）
    Udp,
    /// TCP 直连（最终兜底）
    Tcp,
    Tunnel,
}

fn path_label(kind: P2pPath) -> &'static str {
    match kind {
        P2pPath::Udp => "p2p/udp",
        P2pPath::Tcp => "tcp",
        P2pPath::Tunnel => "ssh_tunnel",
    }
}

/// 本次连接的尝试顺序：优先上次成功的路径，失败再换另一条。
fn attempt_order(p2p_enabled: bool, preferred: P2pPath) -> Vec<P2pPath> {
    if !p2p_enabled {
        return vec![P2pPath::Tcp];
    }
    match preferred {
        P2pPath::Udp => vec![P2pPath::Udp, P2pPath::Tcp],
        P2pPath::Tcp | P2pPath::Tunnel => vec![P2pPath::Tcp, P2pPath::Udp],
    }
}

/// 启动接收线程：连接 → 握手 → 收流；断线自动退避重连，直到窗口关闭。
pub fn spawn(cfg: &Config, shared: Arc<Shared>) -> io::Result<()> {
    let params = ConnParams {
        grant: cfg.grant.clone(),
        target_name: cfg.title.clone(),
        tcp_addr: cfg.connect.clone(),
        signal: cfg.signal.clone(),
        room: cfg.room,
        p2p: cfg.p2p,
        password: cfg.password.clone(),
        audio: cfg.audio,
        display_hz: cfg.display_hz,
        target_fps: cfg.fps,
    };
    let audio_on = cfg.audio;
    let audio_dump = cfg.audio_dump.clone();
    std::thread::Builder::new()
        .name(String::from("lrc-client-net"))
        .spawn(move || supervise(params, audio_on, audio_dump, &shared))?;
    Ok(())
}

/// 用 lrc-relay 建立 UDP 链路：打洞成功 = direct_udp，失败自动 relay_udp。
fn open_udp(
    signal: &str,
    room: u32,
    mode: P2pMode,
    deadline: Option<Instant>,
) -> Result<(LinkWriter, LinkReader), String> {
    let relay: SocketAddr = signal.parse().map_err(|e| format!("信令地址无效：{e}"))?;
    let punch = if mode == P2pMode::Relay {
        Duration::ZERO
    } else {
        Duration::from_secs(2)
    };
    link::connect_udp(relay, room, punch, mode == P2pMode::Direct, deadline)
}

/// 连接监管循环：断线不退出，指数退避重连；认证失败才终止（窗口保留）。
///
/// 路径优先级：上次成功的路径先试（P2P 成功过就继续 P2P），失败再降级；
/// `--signal` 没给或 `--p2p off` 时只有 TCP。
fn supervise(params: ConnParams, audio_on: bool, audio_dump: Option<String>, shared: &Arc<Shared>) {
    let p2p_enabled = params.signal.is_some() && params.p2p.enabled();
    let managed = params.grant.is_some();
    let new_deadline = || managed.then(|| Instant::now() + Duration::from_secs(30));
    let mut deadline = new_deadline();
    let mut attempt: u32 = 0;
    let mut ever_connected = false;
    let mut preferred = if p2p_enabled {
        P2pPath::Udp
    } else {
        P2pPath::Tcp
    };
    let mut audio = AudioSink::start(audio_on, shared.clone(), audio_dump);
    loop {
        if shared.is_quit() {
            return;
        }
        // 每次连接建立都重新以 v2 协商（LRC-001）：降级只在本次建立内生效，
        // 断线/失败后的下一次重连不继承上一连接/进程的降级状态。
        let mut force_v1 = false;
        if deadline.is_some_and(|end| Instant::now() >= end) {
            let message = format!("暂时连不上{}", params.target_name);
            println!("failed {message}");
            shared.set_status(ConnStatus::Terminal { message });
            return;
        }
        let mut order = attempt_order(p2p_enabled, preferred);
        if params.tcp_addr.is_none() {
            order.retain(|kind| *kind != P2pPath::Tcp);
        }
        if params.grant.as_ref().is_some_and(|g| g.tunnel.is_some()) {
            if preferred == P2pPath::Tunnel {
                order.insert(0, P2pPath::Tunnel);
            } else {
                order.push(P2pPath::Tunnel);
            }
        }
        let mut authenticated: Option<HandshakeOk> = None;
        for kind in order {
            if shared.is_quit() || deadline.is_some_and(|end| Instant::now() >= end) {
                break;
            }
            // 每条路径最多重试一次：v2 瞬时失败 → 同路径再试一次 v2；
            // 对端明确不支持 v2 → 本次连接建立内同路径改用 v1。
            let mut v2_retried = false;
            let result: Result<HandshakeOk, HandshakeError> = loop {
                let (writer, reader) = match open_path(kind, &params, deadline) {
                    Ok(pair) => pair,
                    Err(e) => {
                        log::warn!("路径 {} 不可用：{e}", path_label(kind));
                        break Err(HandshakeError::Transient(e));
                    }
                };
                let path = if kind == P2pPath::Tunnel {
                    "ssh_tunnel"
                } else {
                    writer.path()
                };
                // A dialable address is only a candidate. Try the next target-bound
                // path when this peer cannot prove possession of the session secret.
                let attempt_deadline =
                    deadline.map(|end| end.min(Instant::now() + Duration::from_secs(8)));
                let want_v2 = !force_v1;
                let mut result = handshake(
                    writer,
                    reader,
                    &params,
                    shared,
                    attempt_deadline,
                    path,
                    want_v2,
                );
                match path_failure_action(&result, want_v2, v2_retried) {
                    PathFailureAction::RetryV2 => {
                        v2_retried = true;
                        if let Err(HandshakeError::Transient(reason)) = &result {
                            log::warn!(
                                "路径 {} v2 握手瞬时失败（{reason}）；同路径再以 v2 重试一次",
                                path_label(kind)
                            );
                        }
                        continue;
                    }
                    PathFailureAction::DowngradeV1 => {
                        let reason = match &result {
                            Err(HandshakeError::Downgrade(reason)) => reason.clone(),
                            _ => String::new(),
                        };
                        log::warn!("v2 握手不可用（{reason}）；本次连接建立内同一路径改用 v1");
                        force_v1 = true;
                        shared.set_compat_mode(true);
                        result = match open_path(kind, &params, deadline) {
                            Ok((writer, reader)) => {
                                let retry_path = if kind == P2pPath::Tunnel {
                                    "ssh_tunnel"
                                } else {
                                    writer.path()
                                };
                                handshake(
                                    writer,
                                    reader,
                                    &params,
                                    shared,
                                    attempt_deadline,
                                    retry_path,
                                    false,
                                )
                            }
                            Err(e) => {
                                Err(HandshakeError::Transient(format!("v1 降级重连失败：{e}")))
                            }
                        };
                    }
                    PathFailureAction::Continue => {}
                }
                break result;
            };
            match result {
                Ok(ok) if !deadline.is_some_and(|end| Instant::now() >= end) => {
                    preferred = kind;
                    authenticated = Some(ok);
                    break;
                }
                Err(HandshakeError::Terminal(message)) if !managed => {
                    log::error!("{message}");
                    shared.set_status(ConnStatus::Terminal { message });
                    return;
                }
                Err(HandshakeError::Terminal(e))
                | Err(HandshakeError::Transient(e))
                | Err(HandshakeError::Downgrade(e)) => {
                    log::warn!("路径 {} 握手失败：{e}", path_label(kind));
                }
                Ok(_) => {}
            }
        }

        if shared.is_quit() {
            return;
        }
        match authenticated {
            Some(handshake) => {
                let HandshakeOk {
                    writer,
                    mut reader,
                    pending,
                    path,
                    version,
                    media_id,
                    host_media,
                    media,
                } = handshake;
                shared.set_link_path(path);
                if ever_connected {
                    shared.bump_reconnects();
                }
                ever_connected = true;
                attempt = 0;
                let (tx, rx) = channel::<Outbound>();
                spawn_writer(writer, rx, shared.clone());
                // 能力协商结果稍后会被 clear_session_state 清掉，先把要用的一次性抄下来：
                // 帧率提示（FRAME_RATE_HINT）、剪贴板监听与 v2 媒体参数都在这里决定。
                let caps_now = shared.negotiated();
                let host_caps_now = shared.host_caps();
                let clipboard = if caps_now.map_or(false, |c| c.supports(feature_bits::CLIPBOARD)) {
                    let tx_clip = tx.clone();
                    lrc_clipboard::spawn(move |text: String| {
                        let msg = Message::Clipboard(Clipboard {
                            kind: clipboard_kind::SET,
                            text: &text,
                        })
                        .encode();
                        let _ = tx_clip.send(Outbound::Control(msg));
                    })
                } else {
                    None
                };
                if clipboard.is_some() {
                    log::info!("剪贴板同步：已启用");
                }
                // 新会话：清掉上一会话的脏块/视频帧/解码器状态（解码器是会话局部变量）
                shared.clear_session_state();
                // 把本次握手拿到的能力/媒体参数恢复回来（clear 只清上一会话）。
                if let Some(host) = host_caps_now {
                    let negotiated = caps_now.unwrap_or_else(|| {
                        NegotiatedCaps::intersect(local_caps(params.audio), host)
                    });
                    shared.set_caps(host, negotiated);
                }
                shared.set_session_media(version, media_id, host_media, media);
                shared.set_out_tx(Some(tx.clone()));
                shared.set_connected(true);
                shared.set_status(ConnStatus::Connected);
                if managed {
                    println!("connected {path}");
                }
                if version == PROTO_VERSION_V2 {
                    log::info!(
                        "已连接（{path}），v2 媒体会话 media_id={media_id} fps={}",
                        media.map_or(0, |m| m.max_fps)
                    );
                } else {
                    log::info!("已连接（{path}），v1 会话");
                }
                // v1 的目标帧率提示 + 首帧整帧请求；v2 用 ContentHint/KeyframeRequest。
                if version == PROTO_VERSION_V1 {
                    if caps_now.map_or(false, |c| c.supports(feature_bits::FRAME_RATE_HINT)) {
                        send(
                            &tx,
                            Message::FrameRate(lrc_proto::FrameRate { fps: 60 }).encode(),
                        );
                    }
                    // 首帧要整屏；被控端收到会回一整帧
                    send(&tx, Message::RequestFull.encode());
                }

                if let Some(sink) = audio.as_mut() {
                    sink.reset();
                }
                let setup = SessionSetup {
                    version,
                    media_id,
                    media,
                };
                let end = session_loop(
                    &mut reader,
                    shared,
                    &tx,
                    &mut audio,
                    managed,
                    pending,
                    clipboard,
                    &setup,
                );
                shared.set_out_tx(None);
                shared.set_connected(false);
                shared.clear_session_state();
                drop(tx);

                match end {
                    SessionEnd::Quit => return,
                    SessionEnd::Ended => {
                        shared.end_by_remote();
                        return;
                    }
                    SessionEnd::Disconnected(reason) => {
                        deadline = new_deadline();
                        if managed {
                            println!("disconnected");
                        }
                        if shared.is_quit() {
                            return;
                        }
                        attempt = attempt.saturating_add(1);
                        shared.set_status(ConnStatus::Reconnecting { attempt });
                        let delay = backoff_delay(attempt);
                        log::warn!(
                            "连接断开（{reason}）；第 {attempt} 次重连，{}s 后重试",
                            delay.as_secs()
                        );
                        if !sleep_backoff(shared, attempt, deadline) {
                            return;
                        }
                    }
                }
            }
            None => {
                attempt = attempt.saturating_add(1);
                shared.set_status(ConnStatus::Reconnecting { attempt });
                if !sleep_backoff(shared, attempt, deadline) {
                    return;
                }
            }
        }
    }
}
/// 退避等待；窗口关闭时立刻返回 false。
fn sleep_backoff(shared: &Shared, attempt: u32, deadline: Option<Instant>) -> bool {
    let mut left = match deadline {
        Some(until) => Duration::from_secs(1).min(until.saturating_duration_since(Instant::now())),
        None => backoff_delay(attempt),
    };
    while !left.is_zero() {
        if shared.is_quit() {
            return false;
        }
        let step = left.min(Duration::from_millis(100));
        std::thread::sleep(step);
        left -= step;
    }
    !shared.is_quit()
}

fn open_tcp(addr: &str, deadline: Option<Instant>) -> Result<(LinkWriter, LinkReader), String> {
    let connection = match deadline {
        Some(until) => {
            let addr = addr.parse::<SocketAddr>().map_err(|e| e.to_string())?;
            let timeout =
                Duration::from_secs(2).min(until.saturating_duration_since(Instant::now()));
            std::net::TcpStream::connect_timeout(&addr, timeout).and_then(Conn::from_tcp)
        }
        None => Conn::connect(addr),
    };
    connection
        .and_then(link::from_tcp)
        .map_err(|e| format!("TCP 连接失败：{e}"))
}

/// 打开一条指定路径的新连接（v2→v1 降级时同一路径要立刻重拨）。
fn open_path(
    kind: P2pPath,
    params: &ConnParams,
    deadline: Option<Instant>,
) -> Result<(LinkWriter, LinkReader), String> {
    match kind {
        P2pPath::Udp => open_udp(
            params.signal.as_deref().unwrap_or_default(),
            params.room,
            params.p2p,
            deadline,
        ),
        P2pPath::Tcp | P2pPath::Tunnel => {
            let addr = match kind {
                P2pPath::Tunnel => params.grant.as_ref().and_then(|g| g.tunnel.as_deref()),
                _ => params.tcp_addr.as_deref(),
            };
            let Some(addr) = addr else {
                return Err(String::from("该路径没有可用地址"));
            };
            open_tcp(addr, deadline)
        }
    }
}

/// 把读错误翻译成断线原因；UDP 的保活超时单独说明，方便排查。
fn disconnect_reason(err: &io::Error) -> String {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            String::from("链路保活超时（对端可能已离线，UDP 路径常见）")
        }
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted => {
            format!("连接被重置: {err}")
        }
        _ => format!("收包失败: {err}"),
    }
}

/// 握手单条消息的等待上限（UDP 下对端可能刚打完洞，给宽一点）。
const HANDSHAKE_MSG_TIMEOUT: Duration = Duration::from_secs(10);
/// v2 阶段 A 等 ServerHello 的窗口：1.5s（relay 实测 RTT 65–82ms，500ms 在主机忙时
/// 会误判成"对端不支持 v2"，见 LRC-001）。超时归类 Transient，不降级。
const V2_SERVER_HELLO_WAIT: Duration = Duration::from_millis(1500);
/// 已收到 `ServerHello.version=2` 后的认证阶段（HostProof/AuthResult）上限：
/// spec §5.1 要求 5s；超时按 v2 断线重连，不得误降 v1。
const V2_AUTH_STEP_TIMEOUT: Duration = Duration::from_secs(5);
/// v2 媒体能力交换：HostCaps 300ms（沿用 v1），Host MediaCaps 500ms。
const V2_MEDIA_CAPS_WAIT: Duration = Duration::from_millis(500);
/// MediaFeedback 聚合/发送间隔（§5.6：20Hz）。
const V2_FEEDBACK_INTERVAL: Duration = Duration::from_millis(50);
/// KeyframeRequest 限流：同一 base_frame_id 1s 内最多一次；base 变化（新基底）可立即再要。
const V2_KEYFRAME_REQUEST_MIN: Duration = Duration::from_secs(1);
/// 关键帧 deadline 宽限：host 按需 IDR 走 ffmpeg 重启时 capture→send 可能 >100ms，
/// 严格 deadline 会把所有 IDR 丢掉、陷入 KeyframeRequest 循环。P 帧仍用严格 deadline。
const V2_KEYFRAME_GRACE_MS: u32 = 500;
/// Linux host 对 v2 补丁/ANCHOR 的最小 pacing 速率（LRC-003：默认 8Mbps，
/// `LRC_V2_PACE_MBPS` 可在 8–20 调高）。客户端按该下界估算大帧传输预算，
/// 否则 700KB 补丁在 8Mbps 下要 ~717ms，会被固定 deadline 误判 late_drop。
const V2_HOST_MIN_PACE_BPS: u64 = 8_000_000;

/// 在统一链路上发一条握手消息。
fn send_link(writer: &mut LinkWriter, payload: &[u8]) -> Result<(), HandshakeError> {
    writer
        .send(payload)
        .map_err(|e| HandshakeError::Transient(format!("发送失败: {e}")))
}

/// 在统一链路上读一条握手消息；超时返回 `Ok(None)`。
///
/// Standalone TCP retains its blocking semantics. In managed mode all messages
/// share one deadline, including partial frames and the final acceptance.
fn recv_link_msg<'a>(
    reader: &mut LinkReader,
    buf: &'a mut Vec<u8>,
    deadline: Option<Instant>,
) -> Result<Option<Message<'a>>, HandshakeError> {
    let read = match (reader, deadline) {
        (LinkReader::Tcp(reader), None) => reader.recv(buf),
        // 有截止时间时统一走 LinkReader::recv_timeout：v2 framing 下必须由它来
        // 剥离 0x80 kind（直接调 ConnReader::try_recv 会按 v1 长度前缀误解析）。
        (reader, end) => {
            let until = end.unwrap_or_else(|| Instant::now() + HANDSHAKE_MSG_TIMEOUT);
            reader.recv_timeout(buf, until.saturating_duration_since(Instant::now()))
        }
    };
    match read {
        Ok(Some(_)) => Message::decode(buf)
            .map(Some)
            .map_err(|e| HandshakeError::Transient(format!("握手消息解码失败: {e}"))),
        Ok(None) => Ok(None),
        Err(e) => Err(HandshakeError::Transient(format!("读握手消息失败: {e}"))),
    }
}

/// 握手：ClientHello → ServerHello → AuthRequest → AuthResult。
///
/// 输入输出都是统一链路（TCP 或 UDP），上层协议不感知底层路径。
fn handshake(
    mut writer: LinkWriter,
    mut reader: LinkReader,
    params: &ConnParams,
    shared: &Shared,
    deadline: Option<Instant>,
    path: &'static str,
    want_v2: bool,
) -> Result<HandshakeOk, HandshakeError> {
    let offered = if want_v2 {
        PROTO_VERSION_V2
    } else {
        PROTO_VERSION_V1
    };
    let client_id = match params.grant.as_ref() {
        Some(grant) => grant.id,
        None => random_id().map_err(|e| HandshakeError::Transient(format!("{e:#}")))?,
    };
    let nonce_c = random_id().map_err(|e| HandshakeError::Transient(format!("{e:#}")))?;
    let hello = ClientHello {
        version: offered,
        client_id,
        nonce_c,
    };
    let route = lrc_proto::SessionRoute::from_label(path)
        .ok_or_else(|| HandshakeError::Terminal("未知传输路径".into()))?;
    let opening = if params.grant.is_some() {
        let _ = writer.set_write_timeout(Some(Duration::from_secs(1)));
        Message::SessionHello(hello, route)
    } else {
        Message::ClientHello(hello)
    };
    send_link(&mut writer, &opening.encode())?;

    let mut buf = Vec::with_capacity(4096);
    let server_wait = if want_v2 {
        step_deadline(deadline, V2_SERVER_HELLO_WAIT)
    } else {
        deadline
    };
    let server = match recv_link_msg(&mut reader, &mut buf, server_wait) {
        Ok(Some(Message::ServerHello(hello))) => hello,
        // v1 host 不认 v2 ClientHello 时按 spec §5.1 直接回 AuthResult(reason=2) 并关闭：
        // 这是"对端明确不支持 v2"，必须降级，不能当瞬时错误反复重试 v2。
        Ok(Some(Message::AuthResult(auth)))
            if want_v2 && !auth.ok && auth.reason == auth_reason::VERSION_MISMATCH =>
        {
            return Err(HandshakeError::Downgrade(format!(
                "认证被拒：{}",
                auth_reason_text(auth.reason)
            )))
        }
        // 期望 ServerHello 却收到别的消息：协议异常，按瞬时失败处理，不据此降级。
        Ok(Some(other)) => {
            return Err(HandshakeError::Transient(format!(
                "期望 ServerHello，收到消息类型 {:#x}",
                other.msg_type()
            )))
        }
        Ok(None) if want_v2 => {
            return Err(HandshakeError::Transient(format!(
                "{}ms 内未收到 ServerHello（主机忙/relay 抖动，稍后仍以 v2 重试）",
                V2_SERVER_HELLO_WAIT.as_millis()
            )))
        }
        Ok(None) => {
            return Err(HandshakeError::Transient(String::from(
                "对端在 ServerHello 之前关闭连接/超时",
            )))
        }
        Err(e) => {
            return Err(HandshakeError::Transient(format!(
                "读 ServerHello 失败：{e:?}"
            )))
        }
    };
    if want_v2 {
        if server.version != PROTO_VERSION_V2 {
            return Err(HandshakeError::Downgrade(format!(
                "对端协商版本 v{}，不是 v{}",
                server.version, PROTO_VERSION_V2
            )));
        }
    } else if server.version != PROTO_VERSION_V1 {
        return Err(HandshakeError::Terminal(format!(
            "协议版本不匹配：对端 v{}，本地 v{}",
            server.version, PROTO_VERSION_V1
        )));
    }
    log::info!(
        "ServerHello: {}x{} rotation={} 协议 v{}",
        server.width,
        server.height,
        server.rotation,
        server.version
    );

    let mac = if params.grant.is_some() {
        let proof_wait = if want_v2 {
            step_deadline(deadline, V2_AUTH_STEP_TIMEOUT)
        } else {
            deadline
        };
        match recv_link_msg(&mut reader, &mut buf, proof_wait)? {
            Some(Message::HostProof(tag))
                if account::verify(&params.password, Role::Host, hello, server, route, &tag) => {}
            _ => return Err(HandshakeError::Transient("目标设备身份验证失败".into())),
        }
        account::proof(&params.password, Role::Controller, hello, server, route)
    } else {
        let mut input = [0u8; 32];
        input[..16].copy_from_slice(&hello.nonce_c);
        input[16..].copy_from_slice(&server.nonce_s);
        hmac_sha256(params.password.as_bytes(), &input)
            .map_err(|e| HandshakeError::Transient(format!("{e:#}")))?
    };
    send_link(
        &mut writer,
        &Message::AuthRequest(lrc_proto::AuthRequest { mac }).encode(),
    )?;

    let auth_wait = if want_v2 {
        step_deadline(deadline, V2_AUTH_STEP_TIMEOUT)
    } else {
        deadline
    };
    let auth = match recv_link_msg(&mut reader, &mut buf, auth_wait) {
        Ok(Some(Message::AuthResult(result))) => result,
        // 协议异常/读失败/超时都是瞬时问题：不降级（spec §5.1：v2 认证超时按 v2 重连）。
        Ok(Some(other)) => {
            return Err(HandshakeError::Transient(format!(
                "期望 AuthResult，收到消息类型 {:#x}",
                other.msg_type()
            )))
        }
        Ok(None) if want_v2 => {
            return Err(HandshakeError::Transient(format!(
                "{}s 内未收到 AuthResult（按 v2 断线重连，不降级）",
                V2_AUTH_STEP_TIMEOUT.as_secs()
            )))
        }
        Ok(None) => {
            return Err(HandshakeError::Transient(String::from(
                "对端在 AuthResult 之前关闭连接",
            )))
        }
        Err(e) => return Err(e),
    };
    if !auth.ok {
        if want_v2 && auth.reason == auth_reason::VERSION_MISMATCH {
            return Err(HandshakeError::Downgrade(format!(
                "认证被拒：{}",
                auth_reason_text(auth.reason)
            )));
        }
        return Err(HandshakeError::Terminal(format!(
            "认证失败：{}",
            auth_reason_text(auth.reason)
        )));
    }
    shared.set_remote_size(server.width, server.height);
    log::info!("认证通过（v{}）", server.version);

    let our_caps = local_caps(params.audio);
    if want_v2 {
        // §5.1：阶段 B 的 ClientCaps 必须走 v2 framing。顺序不能反：
        // 先 writer/reader 同时切 v2，再发 ClientCaps / MediaCaps / ContentHint。
        writer.enter_v2();
        reader.enter_v2();
        log::info!("已切换到 v2 framing（媒体数据报 + 控制 0x80）");
        return finish_v2_handshake(
            writer, reader, params, shared, deadline, path, server, &mut buf, our_caps,
        );
    }

    // ---- 能力协商（CAPABILITIES.md §3，v1 行为保持原样）----
    if let Err(e) = send_link(&mut writer, &Message::ClientCaps(our_caps).encode()) {
        log::warn!("发送 ClientCaps 失败（按 legacy 继续）：{e:?}");
        return Ok(HandshakeOk {
            writer,
            reader,
            pending: Vec::new(),
            path,
            version: PROTO_VERSION_V1,
            media_id: 0,
            host_media: None,
            media: None,
        });
    }
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let host_caps = await_host_caps(&mut reader, &mut buf, deadline, &mut pending)?;
    match host_caps {
        Some(host) => {
            let caps = NegotiatedCaps::intersect(our_caps, host);
            shared.set_caps(host, caps);
            log::info!(
                "能力协商：本端 features=0x{:x} 对端 features=0x{:x} → 窗口={} 视频={} 音频={} 仅观看={}",
                our_caps.features,
                host.features,
                caps.window_mode(),
                caps.preferred_video_codec(),
                caps.audio_opus(),
                caps.view_only()
            );
            if caps.view_only() {
                log::warn!("被控端声明 VIEW_ONLY：只观看/协助，本端不发键鼠事件");
            }
        }
        None => {
            let legacy = legacy_peer_caps();
            let caps = NegotiatedCaps::intersect(our_caps, legacy);
            shared.set_caps(legacy, caps);
            log::info!("未收到 HostCaps（老被控端）：按 legacy 能力处理（块模式，无窗口/音视频）");
        }
    }

    Ok(HandshakeOk {
        writer,
        reader,
        pending,
        path,
        version: PROTO_VERSION_V1,
        media_id: 0,
        host_media: None,
        media: None,
    })
}
/// 本端（桌面主控端）能力声明（CAPABILITIES.md §2）。
///
/// 路径说明：
/// - 块模式永远声明（LOSSLESS + JPEG + RAW 是兜底）；
/// - 视频：桌面端有 ffmpeg 解码器，声明 H.264/HEVC；移动端不解码就不声明，被控端因此
///   不会启动编码器（移动端不再需要让被控端加 --video off）；
/// - 窗口：桌面端的窗口选择 UI 尚未实现（Phase 0 只要求被控端 C1–C7 + PICO/Harmony
///   客户端联调），所以先不声明 WINDOW_MODE，避免被控端做无用的窗口下发；
/// - AUDIO_OPUS 只有 --audio on 时才声明。
fn local_caps(audio: bool) -> Caps {
    let mut features = feature_bits::MULTI_DISPLAY
        | feature_bits::KEYBOARD
        | feature_bits::IME
        | feature_bits::CLIPBOARD
        | feature_bits::FRAME_RATE_HINT
        | feature_bits::VIDEO_H264
        | feature_bits::VIDEO_HEVC;
    let codec_mask = codec_bits::BLOCKS | codec_bits::H264 | codec_bits::HEVC;
    let mut audio_mask = 0;
    if audio {
        features |= feature_bits::AUDIO_OPUS;
        audio_mask = audio_bits::OPUS;
    }
    Caps {
        features,
        max_fps: 120,
        max_block_size: 128,
        codec_mask,
        audio_mask,
    }
}

/// 能力协商窗口上限（CAPABILITIES.md §3：300ms 内没等到 HostCaps 就回退 legacy）。
const HOST_CAPS_WAIT: Duration = Duration::from_millis(300);

/// 等 HostCaps；窗口内到达的其他消息按原顺序塞进 pending。
fn await_host_caps(
    reader: &mut LinkReader,
    buf: &mut Vec<u8>,
    deadline: Option<Instant>,
    pending: &mut Vec<Vec<u8>>,
) -> Result<Option<Caps>, HandshakeError> {
    let wait_until = Instant::now() + HOST_CAPS_WAIT;
    let until = deadline.map(|d| d.min(wait_until)).unwrap_or(wait_until);
    loop {
        if Instant::now() >= until {
            return Ok(None);
        }
        match recv_link_msg(reader, buf, Some(until)) {
            Ok(Some(Message::HostCaps(caps))) => return Ok(Some(caps)),
            Ok(Some(other)) => {
                log::debug!(
                    "能力协商窗口内收到 type=0x{:02x}，暂存给会话线程",
                    other.msg_type()
                );
                pending.push(buf.clone());
            }
            // 300ms 内没等到（老被控端）：回退 legacy
            Ok(None) => return Ok(None),
            // 读失败（对端已关/连接异常）同样按 legacy 处理：真正的断开由 session_loop 判定，
            // 不能因为"能力协商没结果"就把握手打成失败。
            Err(e) => {
                log::debug!("能力协商窗口内读失败（按 legacy 继续）：{e:?}");
                return Ok(None);
            }
        }
    }
}

/// 单步截止时间：在会话总 deadline 内给这一步一个较短的等待上限。
fn step_deadline(deadline: Option<Instant>, wait: Duration) -> Option<Instant> {
    let until = Instant::now() + wait;
    Some(deadline.map_or(until, |end| end.min(until)))
}

/// 校验 v2 协商结果：必须 H.264 + 补丁层（spec §5.2，客户端只实现 H.264/Annex-B）。
fn negotiate_v2_media(
    local: &MediaCaps,
    host: &MediaCaps,
    host_max_fps: u16,
    hint: &ContentHint,
) -> Result<NegotiatedMedia, String> {
    let media = NegotiatedMedia::negotiate(local, host, host_max_fps, Some(hint))
        .ok_or_else(|| String::from("MediaCaps 协商失败（必要位/编码交集不足）"))?;
    match media.preferred_video_codec() {
        Some(VideoCodec::H264) => {}
        other => {
            return Err(format!("首选视频编码 {other:?} 不是 H.264"));
        }
    }
    if !media.patch_layer() {
        return Err(String::from(
            "补丁层未协商成功（缺 LOSSLESS/JPEG/RAW 交集）",
        ));
    }
    Ok(media)
}

/// v2 能力交换：等 HostCaps（300ms）与 Host MediaCaps（500ms），窗口内其它消息原序暂存。
fn await_v2_caps(
    reader: &mut LinkReader,
    buf: &mut Vec<u8>,
    deadline: Option<Instant>,
    pending: &mut Vec<Vec<u8>>,
) -> Result<(Option<Caps>, Option<MediaCaps>), HandshakeError> {
    let caps_until = step_deadline(deadline, HOST_CAPS_WAIT);
    let media_until = step_deadline(deadline, V2_MEDIA_CAPS_WAIT);
    let mut caps: Option<Caps> = None;
    let mut media: Option<MediaCaps> = None;
    let mut wait_caps = true;
    let mut wait_media = true;
    while wait_caps || wait_media {
        let now = Instant::now();
        let caps_at = if wait_caps { caps_until } else { None };
        let media_at = if wait_media { media_until } else { None };
        let until = match (caps_at, media_at) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => break,
        };
        if now >= until {
            if wait_caps && now >= caps_until.unwrap_or(now) {
                wait_caps = false;
                log::debug!("v2：300ms 内未收到 HostCaps，按 legacy 能力继续");
            }
            if wait_media && now >= media_until.unwrap_or(now) {
                wait_media = false;
            }
            continue;
        }
        match recv_link_msg(reader, buf, Some(until)) {
            Ok(Some(Message::HostCaps(host))) => {
                if caps.is_none() {
                    caps = Some(host);
                    wait_caps = false;
                } else {
                    pending.push(buf.clone());
                }
            }
            Ok(Some(Message::MediaCaps(host))) => {
                if media.is_none() {
                    media = Some(host);
                    wait_media = false;
                } else {
                    pending.push(buf.clone());
                }
            }
            Ok(Some(other)) => {
                log::debug!(
                    "v2 能力交换窗口内收到 type=0x{:02x}，暂存给会话线程",
                    other.msg_type()
                );
                pending.push(buf.clone());
            }
            Ok(None) => {}
            Err(e) => {
                return Err(HandshakeError::Transient(format!(
                    "v2 能力交换读失败：{e:?}"
                )));
            }
        }
    }
    Ok((caps, media))
}

/// v2 阶段 B：v2 framing 下的 ClientCaps / MediaCaps / ContentHint 交换与校验。
fn finish_v2_handshake(
    mut writer: LinkWriter,
    mut reader: LinkReader,
    params: &ConnParams,
    shared: &Shared,
    deadline: Option<Instant>,
    path: &'static str,
    server: lrc_proto::ServerHello,
    buf: &mut Vec<u8>,
    our_caps: Caps,
) -> Result<HandshakeOk, HandshakeError> {
    let local_media = MediaCaps::v2_client_default();
    let hint = ContentHint::v2_default(params.display_hz, params.target_fps);
    if let Err(e) = send_link(&mut writer, &Message::ClientCaps(our_caps).encode()) {
        return Err(HandshakeError::Transient(format!(
            "v2 发送 ClientCaps 失败：{e:?}"
        )));
    }
    if let Err(e) = send_link(&mut writer, &Message::MediaCaps(local_media).encode()) {
        return Err(HandshakeError::Transient(format!(
            "v2 发送 MediaCaps 失败：{e:?}"
        )));
    }
    if let Err(e) = send_link(&mut writer, &Message::ContentHint(hint).encode()) {
        return Err(HandshakeError::Transient(format!(
            "v2 发送 ContentHint 失败：{e:?}"
        )));
    }
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let (host_caps, host_media) = await_v2_caps(&mut reader, buf, deadline, &mut pending)?;
    let Some(host_media) = host_media else {
        // spec §5.1：500ms 内缺少 Host MediaCaps = v2 媒体不可用，客户端重连 v1 一次。
        return Err(HandshakeError::Downgrade(String::from(
            "500ms 内未收到 Host MediaCaps（v2 媒体初始化失败）",
        )));
    };
    match host_caps {
        Some(host) => {
            let caps = NegotiatedCaps::intersect(our_caps, host);
            shared.set_caps(host, caps);
            log::info!(
                "v2 v1 能力协商：本端 features=0x{:x} 对端 features=0x{:x} → 窗口={} 仅观看={}",
                our_caps.features,
                host.features,
                caps.window_mode(),
                caps.view_only()
            );
        }
        None => {
            let legacy = legacy_peer_caps();
            let caps = NegotiatedCaps::intersect(our_caps, legacy);
            shared.set_caps(legacy, caps);
            log::warn!("v2 会话未收到 HostCaps（按 legacy 能力继续，媒体走 MediaCaps）");
        }
    }
    let host_max_fps = host_caps.map(|caps| caps.max_fps).unwrap_or(0);
    let media = match negotiate_v2_media(&local_media, &host_media, host_max_fps, &hint) {
        Ok(media) => media,
        // spec §5.1/§5.2：媒体初始化失败必须记录原因并关闭，客户端固定重试 v1 一次。
        Err(reason) => return Err(HandshakeError::Downgrade(reason)),
    };
    let media_id = media_id_from_nonce(&server.nonce_s);
    log::info!(
        "v2 媒体协商：codec={:?} patch={} 解码上限={}x{} fps={} fec_max={}% media_id={}",
        media.preferred_video_codec(),
        media.patch_layer(),
        media.max_width,
        media.max_height,
        media.max_fps,
        media.fec_max_pct,
        media_id
    );
    // v2 握手成功建立：清掉上一次 v1 回退留下的"兼容模式"标记，窗口标题恢复（LRC-001）。
    shared.set_compat_mode(false);
    Ok(HandshakeOk {
        writer,
        reader,
        pending,
        path,
        version: PROTO_VERSION_V2,
        media_id,
        host_media: Some(host_media),
        media: Some(media),
    })
}
/// 会话入口：v2 走媒体数据报，v1 完全保持原路径。
fn session_loop(
    reader: &mut LinkReader,
    shared: &Arc<Shared>,
    tx: &Sender<Outbound>,
    audio: &mut Option<AudioSink>,
    managed: bool,
    pending: Vec<Vec<u8>>,
    clipboard: Option<lrc_clipboard::Watcher>,
    setup: &SessionSetup,
) -> SessionEnd {
    if setup.version == PROTO_VERSION_V2 {
        v2_session_loop(
            reader, shared, tx, audio, managed, pending, clipboard, setup,
        )
    } else {
        v1_session_loop(reader, shared, tx, audio, managed, pending, clipboard)
    }
}

/// v1 会话循环：收消息 → 解码。连接断了返回 Disconnected（由上层重连），窗口关了返回 Quit。
fn v1_session_loop(
    reader: &mut LinkReader,
    shared: &Arc<Shared>,
    tx: &Sender<Outbound>,
    audio: &mut Option<AudioSink>,
    managed: bool,
    pending: Vec<Vec<u8>>,
    clipboard: Option<lrc_clipboard::Watcher>,
) -> SessionEnd {
    let mut buf: Vec<u8> = Vec::with_capacity(128 * 1024);
    // 解码器跟着会话走：断线时随 VideoRx drop 掉，重连后重新建（不串台）
    let mut video = VideoRx::new();
    let mut last_packet = Instant::now();
    let mut pending = pending.into_iter();
    loop {
        if shared.is_quit() {
            return SessionEnd::Quit;
        }
        // 能力协商窗口里攒下的消息先按原顺序处理（首帧同步/窗口列表不能丢）
        let n = if let Some(payload) = pending.next() {
            buf = payload;
            buf.len()
        } else {
            let read = if managed {
                reader.recv_timeout(&mut buf, Duration::from_secs(1))
            } else {
                reader.recv(&mut buf)
            };
            match read {
                Ok(Some(n)) => {
                    last_packet = Instant::now();
                    n
                }
                Ok(None) if managed && last_packet.elapsed() < Duration::from_secs(7) => continue,
                Ok(None) => {
                    if shared.is_quit() {
                        return SessionEnd::Quit;
                    }
                    return SessionEnd::Disconnected(String::from("对端关闭了连接"));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    if shared.is_quit() {
                        return SessionEnd::Quit;
                    }
                    return SessionEnd::Disconnected(disconnect_reason(&e));
                }
            }
        };
        shared.add_recv_bytes(n as u64);
        // UDP 路径：顺带把链路质量（rtt/丢包）报到共享状态，--stats 用
        if let Some(stats) = reader.udp_stats() {
            shared.set_udp_stats(stats);
        }

        match Message::decode(&buf) {
            Ok(Message::SessionEnded) if managed => return SessionEnd::Ended,
            Ok(Message::VideoFrame(frame)) => {
                if shared.is_video_mode() {
                    log::info!("从视频模式切回块模式");
                }
                shared.set_mode_block();
                if frame.is_full() {
                    // 整帧：窗口线程要用它重建 clean，清掉视频帧/光标残影
                    shared.mark_block_full_reset();
                }
                handle_frame(&frame, shared);
            }
            Ok(Message::VideoAu(au)) => video.handle_au(&au, shared, tx),
            Ok(Message::AudioFrame(af)) => {
                if let Some(sink) = audio.as_mut() {
                    sink.push_frame(&af);
                }
            }
            Ok(Message::DisplayList(list)) => {
                let displays: Vec<DisplayInfo> = list.iter().copied().collect();
                let summary: Vec<String> = displays
                    .iter()
                    .map(|d| {
                        format!(
                            "#{} {}x{}{}",
                            d.index,
                            d.width,
                            d.height,
                            if d.primary { "(primary)" } else { "" }
                        )
                    })
                    .collect();
                log::info!("可用显示输出 {} 个：{}", displays.len(), summary.join("，"));
                shared.report_displays(&displays);
                shared.set_displays(displays);
            }
            Ok(Message::SelectDisplay(sel)) => {
                log::debug!("忽略对端发来的 SelectDisplay #{}", sel.index);
            }
            Ok(Message::Ping(ping)) => {
                send(tx, Message::Pong(Pong { ts_ms: ping.ts_ms }).encode());
            }
            Ok(Message::Pong(pong)) => {
                if let Some(micros) = shared.finish_ping(pong.ts_ms) {
                    log::trace!("RTT {:.3} ms", micros as f64 / 1000.0);
                }
            }
            Ok(Message::CursorPos(pos)) => {
                // 坐标是**被控端帧像素**（与块坐标同一坐标系），y 轴向下
                shared.set_cursor_pos(i32::from(pos.x), i32::from(pos.y), pos.visible);
                log::trace!("CursorPos {pos:?}");
            }
            Ok(Message::CursorShape(shape)) => {
                // 线上字段叫 rgba，实际是 BGRA（alpha 在第 4 字节）
                let owned = if shape.width == 0 || shape.height == 0 || shape.rgba.is_empty() {
                    None
                } else {
                    Some(CursorShapeOwned {
                        width: u32::from(shape.width),
                        height: u32::from(shape.height),
                        hotspot_x: i32::from(shape.hotspot_x),
                        hotspot_y: i32::from(shape.hotspot_y),
                        bgra: shape.rgba.to_vec(),
                    })
                };
                match &owned {
                    Some(s) => log::info!(
                        "光标位图 {}x{} 热点=({},{})",
                        s.width,
                        s.height,
                        s.hotspot_x,
                        s.hotspot_y
                    ),
                    None => log::info!("光标位图被清空（隐藏）"),
                }
                shared.set_cursor_shape(owned);
            }
            Ok(Message::ServerHello(hello)) => {
                if shared.set_remote_size(hello.width, hello.height) {
                    log::info!("被控端尺寸变化: {}x{}", hello.width, hello.height);
                    send(tx, Message::RequestFull.encode());
                }
            }
            Ok(Message::AuthResult(result)) => {
                log::debug!("重复 AuthResult ok={} reason={}", result.ok, result.reason);
            }
            Ok(Message::HostCaps(caps)) => {
                // 正常情况下握手阶段已经协商完；重复/迟到的声明只记录
                log::debug!("收到重复 HostCaps features=0x{:08x}", caps.features);
            }
            Ok(Message::Clipboard(c)) => {
                if c.kind == clipboard_kind::SET && !c.text.is_empty() {
                    log::info!("收到剪贴板 {} 字，写入本机", c.text.chars().count());
                    if let Some(watcher) = clipboard.as_ref() {
                        watcher.set_text(c.text);
                    }
                }
            }
            Ok(Message::WindowList(_)) | Ok(Message::CaptureRect(_)) => {
                // 桌面客户端当前没实现窗口选择 UI（Phase 0 只要求被控端 C1–C7 +
                // PICO/Harmony 客户端联调），收到窗口模式消息只记一条日志。
                log::debug!("忽略窗口模式消息（桌面客户端未声明 WINDOW_MODE）");
            }
            Ok(other) => log::debug!("忽略消息类型 {:#x}", other.msg_type()),
            Err(e) => log::warn!("消息解码失败，丢弃: {e}"),
        }
    }
}

// ---------------------------------------------------------------- v2 会话

/// v2 视频解码器：H.264 Annex-B AU → BGRA。尺寸跟当前画布（frame_space）。
struct V2Decoder {
    decoder: Option<FfmpegDecoder>,
    width: u32,
    height: u32,
    seen_key: bool,
    errors: u32,
    last_decode_ms: u32,
}

impl V2Decoder {
    fn new() -> Self {
        Self {
            decoder: None,
            width: 0,
            height: 0,
            seen_key: false,
            errors: 0,
            last_decode_ms: 0,
        }
    }

    fn reset(&mut self) {
        if let Some(mut decoder) = self.decoder.take() {
            decoder.shutdown();
        }
        self.width = 0;
        self.height = 0;
        self.seen_key = false;
        self.errors = 0;
    }

    fn ensure(&mut self, shared: &Shared) -> Result<(u32, u32), String> {
        let Some((width, height)) = shared.remote_size() else {
            return Err(String::from("v2 画布尺寸未知（尚未收到 ServerHello）"));
        };
        if self.decoder.is_some() && (self.width != width || self.height != height) {
            log::info!(
                "v2 画布变化 {}x{} → {}x{}，重建解码器",
                self.width,
                self.height,
                width,
                height
            );
            self.reset();
        }
        if self.decoder.is_none() {
            let cfg = DecoderConfig {
                width,
                height,
                codec: String::from("h264"),
                ffmpeg_path: None,
            };
            let decoder =
                FfmpegDecoder::new(&cfg).map_err(|e| format!("v2 视频解码器创建失败：{e}"))?;
            log::info!("v2 视频解码器已建立：h264 {width}x{height}");
            self.decoder = Some(decoder);
            self.width = width;
            self.height = height;
            self.seen_key = false;
            self.errors = 0;
        }
        Ok((self.width, self.height))
    }

    /// Ok(Some(bgra)) 解码成功；Ok(None) 还没画面（P 帧/keyframe 未到）；Err 解码失败。
    fn decode(&mut self, au: &[u8], key: bool, shared: &Shared) -> Result<Option<Vec<u8>>, String> {
        let _ = self.ensure(shared)?;
        if !self.seen_key && !key {
            return Ok(None);
        }
        let started = Instant::now();
        let result = self
            .decoder
            .as_mut()
            .ok_or_else(|| String::from("v2 解码器不可用"))?
            .decode(au);
        self.last_decode_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
        match result {
            Ok(Some(bgra)) => {
                if key {
                    self.seen_key = true;
                }
                self.errors = 0;
                Ok(Some(bgra))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                self.seen_key = false;
                self.errors = self.errors.saturating_add(1);
                let message = format!("v2 视频解码失败（{}ms）：{e}", self.last_decode_ms);
                if self.errors >= 3 {
                    log::warn!("v2 连续 {} 次解码失败，丢弃解码器等下一个 IDR", self.errors);
                    self.reset();
                }
                Err(message)
            }
        }
    }
}

/// 一个 v2 媒体会话的接收/反馈/时钟状态（只被接收线程使用）。
struct V2Session {
    target_fps: u16,
    started: Instant,
    receiver: MediaReceiver,
    feedback: FeedbackBuilder,
    clock: SessionClock,
    decoder: V2Decoder,
    next_feedback: Instant,
    last_fec_recovered: u64,
    last_late_drop: u64,
    /// (最近一次请求时刻, 当时的 base_frame_id)
    last_keyframe_request: Option<(Instant, u32)>,
    clock_seq: u32,
    last_stats_log: Instant,
}

impl V2Session {
    fn new(media_id: u32, target_fps: u16, display_hz: u16) -> Self {
        let now = Instant::now();
        let mut feedback = FeedbackBuilder::new(media_id);
        feedback.note_display_hz(display_hz);
        feedback.note_target_fps(target_fps);
        let mut receiver = MediaReceiver::new(media_id, target_fps, 0);
        receiver.set_keyframe_grace_ms(V2_KEYFRAME_GRACE_MS);
        // 补丁/ANCHOR 在 host 侧按 pacing 发送（LRC-003）：deadline 叠加按帧字节数的
        // 传输预算；普通 P 帧/普通关键帧仍严格 deadline（见 media/recv.rs）。
        receiver.set_min_transfer_bps(V2_HOST_MIN_PACE_BPS);
        // 临时取舍（待 host 编码延迟下降后切回 spec 的 capture_ts deadline）：当前 host
        // 视频走 ffmpeg 子进程，capture→send 的管线延迟可达 200ms+，按 capture_ts 判 deadline
        // 会把所有视频/补丁都当过期丢掉。这里改用本地首片到达时刻；会话时钟仍用于每帧 e2e
        // 统计（SessionClock::e2e_ms），latest-wins 队列仍为 1，不会累积延迟。
        receiver.set_capture_deadline(false);
        log::debug!(
            "v2 session media_id={media_id} target_fps={target_fps} display_hz={display_hz}"
        );
        Self {
            target_fps,
            started: now,
            receiver,
            feedback,
            clock: SessionClock::new(),
            decoder: V2Decoder::new(),
            next_feedback: now,
            last_fec_recovered: 0,
            last_late_drop: 0,
            last_keyframe_request: None,
            clock_seq: 0,
            last_stats_log: now,
        }
    }

    fn now_us(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    fn now_ms(&self) -> i64 {
        i64::try_from(self.started.elapsed().as_millis()).unwrap_or(i64::MAX)
    }

    /// 发送 KeyframeRequest；同一 base 1s 内最多一次。返回是否真的发出。
    fn request_keyframe(&mut self, shared: &Shared, tx: &Sender<Outbound>, reason: u8) -> bool {
        let now = Instant::now();
        let base_frame_id = self.receiver.base_frame_id();
        if let Some((last, last_base)) = self.last_keyframe_request {
            if last_base == base_frame_id && now.duration_since(last) < V2_KEYFRAME_REQUEST_MIN {
                log::debug!("v2 KeyframeRequest 节流（base={base_frame_id} 1s 内已请求过）");
                return false;
            }
        }
        self.last_keyframe_request = Some((now, base_frame_id));
        send(
            tx,
            Message::KeyframeRequest(KeyframeRequest {
                reason,
                base_frame_id,
            })
            .encode(),
        );
        shared.bump_v2_keyframe_request();
        // 只有真正发出请求的窗口才置 keyframe_missing；解出完整关键帧后清。
        self.feedback.note_keyframe_missing(true);
        log::debug!("v2 KeyframeRequest reason={reason} base={base_frame_id}");
        true
    }

    fn on_clock_response(&mut self, response: &ClockSync, shared: &Shared) {
        let now_us = self.now_us();
        if let Some(sample) = self.clock.note_response(response, now_us) {
            let offset = self.clock.offset_us();
            self.receiver.set_clock_offset(offset);
            let rtt_ms = u32::try_from(sample.rtt_us / 1000).unwrap_or(u32::MAX);
            self.receiver.set_rtt_ms(rtt_ms);
            shared.set_clock(offset, sample.rtt_us);
            log::info!(
                "ClockSync: offset={offset:?}us rtt={:.1}ms",
                sample.rtt_us as f64 / 1000.0
            );
        }
    }

    fn on_media_datagram(&mut self, datagram: &[u8], shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        let now_us = self.now_us();
        let kind = datagram.first().copied().unwrap_or(0);
        match kind {
            datagram::MEDIA_VIDEO | datagram::MEDIA_PATCH => {
                // 先给 feedback 记账（frame_id/应到分片/线上字节/延迟梯度），再交给重组器。
                if let Ok(packet) = MediaPacket::decode(datagram) {
                    self.feedback.note_seen(packet.frame_id);
                    self.feedback
                        .note_recv_packet(packet.frame_bytes, datagram.len());
                    self.feedback.note_send_ts_us(packet.send_ts_us, now_us);
                }
                let events = self.receiver.push_datagram_at(datagram, now_us);
                for event in events {
                    self.on_event(event, shared, tx);
                }
            }
            datagram::MEDIA_FEC => {
                self.feedback.note_fec_packet(datagram.len());
                let events = self.receiver.push_datagram_at(datagram, now_us);
                for event in events {
                    self.on_event(event, shared, tx);
                }
            }
            datagram::MEDIA_FEEDBACK => {
                log::debug!("v2 客户端忽略入站 MediaFeedback（0x84 是 C→H）");
            }
            other => log::debug!("忽略 v2 媒体数据报 kind=0x{other:02x}"),
        }
    }

    fn on_event(&mut self, event: ReceiverEvent, shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        match event {
            ReceiverEvent::CompletedVideo {
                frame_id,
                payload,
                key,
                anchor,
                capture_ts_us,
                send_ts_us: _,
            } => {
                log::debug!(
                    "v2 收到完整视频帧 frame={frame_id} key={key} anchor={anchor} bytes={} now_us={}",
                    payload.len(),
                    self.now_us()
                );
                match self.decoder.decode(&payload, key, shared) {
                    Ok(Some(bgra)) => {
                        let decode_ms = self.decoder.last_decode_ms;
                        self.feedback.note_decode_ms(decode_ms);
                        shared.note_decode_ms(decode_ms);
                        let Some((width, height)) = shared.remote_size() else {
                            return;
                        };
                        let Some(stride) = (width as usize).checked_mul(4) else {
                            return;
                        };
                        let Some(need) = stride.checked_mul(height as usize) else {
                            return;
                        };
                        if bgra.len() < need {
                            log::warn!(
                                "v2 解码帧字节数不足: {} < {}（{}x{}）",
                                bgra.len(),
                                need,
                                width,
                                height
                            );
                            shared.bump_decode_error();
                            self.feedback.note_recovering(true);
                            self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                            return;
                        }
                        let mut bgra = bgra;
                        bgra.truncate(need);
                        let now_us = self.now_us();
                        // 校准时才有每帧 e2e；未校准只标 unknown，不阻塞媒体。
                        if let Some(e2e_ms) = self.clock.e2e_ms(capture_ts_us, now_us) {
                            if e2e_ms >= 0.0 {
                                shared.add_latency_ms(e2e_ms as u64);
                            }
                        }
                        shared.video_frames.fetch_add(1, Ordering::Relaxed);
                        shared.last_seq.store(frame_id, Ordering::Relaxed);
                        // 让窗口线程在首帧后做一次宽高比自适应（v1 由 FULL 帧触发）。
                        shared.mark_first_full_frame();
                        // ANCHOR 只替换基底，不切显示模式（spec §4.3）。
                        if !anchor {
                            shared.set_mode_video();
                        }
                        shared.put_video_frame(VideoFrameUpdate {
                            width,
                            height,
                            stride,
                            bgra,
                            // v2 的 capture_ts_us 是 host 单调微秒，不能塞进 v1 的 ts_ms；
                            // 管线延迟统一由 add_latency_ms（会话时钟）统计。
                            ts_ms: 0,
                            seq: frame_id,
                        });
                        // 只有解码成功才把基底推进到这一帧。
                        self.receiver.set_base_frame_id(frame_id);
                        self.receiver.note_applied(frame_id);
                        self.feedback.note_applied(frame_id);
                        if key {
                            // 收到完整关键帧立即清 keyframe_missing；P 帧不清，
                            // 避免掩盖仍在等待 IDR 的窗口。
                            self.feedback.note_keyframe_missing(false);
                        }
                        self.feedback.note_recovering(false);
                        log::trace!(
                        "v2 视频 frame={frame_id} key={key} anchor={anchor} {width}x{height} decode={decode_ms}ms"
                    );
                        if key || anchor {
                            log::info!(
                            "v2 视频基底 frame={frame_id} key={key} anchor={anchor} {width}x{height}"
                        );
                        }
                    }
                    Ok(None) => {
                        if !self.decoder.seen_key {
                            self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                        }
                    }
                    Err(e) => {
                        log::warn!("{e}");
                        shared.bump_decode_error();
                        self.feedback.note_recovering(true);
                        self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                    }
                }
            }
            ReceiverEvent::AssembledPatch {
                frame_id,
                base_frame_id: _,
                blob,
            } => match apply_patch_blob(&blob, shared) {
                Ok((count, 0)) if count > 0 => {
                    self.receiver.note_applied(frame_id);
                    self.feedback.note_applied(frame_id);
                    shared.bump_v2_patch_frame();
                    log::trace!("v2 补丁 frame={frame_id} tile={count} 已应用");
                }
                Ok((_, failed)) => {
                    // 有 tile 解不出来就不确认这一帧：host 会重发脏 tile 快照。
                    log::warn!("v2 补丁 frame={frame_id} 有 {failed} 个 tile 解码失败");
                    shared.bump_decode_error();
                    self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                }
                Err(e) => {
                    log::warn!("v2 补丁帧解码失败 frame={frame_id}: {e}");
                    shared.bump_decode_error();
                    self.request_keyframe(shared, tx, keyframe_reason::LOSS);
                }
            },
            ReceiverEvent::KeyframeNeeded { reason } => {
                if self.receiver.base_frame_id() == 0 {
                    // 还没解出任何基底视频：补丁先丢弃即可。主动要关键帧会与首帧
                    // ANCHOR 相互触发，形成请求风暴；首帧由会话起点/解码恢复路径负责。
                    log::debug!("v2 无基底，丢弃补丁帧且不请求关键帧");
                    return;
                }
                self.feedback.note_recovering(true);
                self.request_keyframe(shared, tx, reason);
            }
            ReceiverEvent::LateDrop { frame_id } => {
                log::debug!(
                    "v2 帧 {frame_id} 超过 deadline，丢弃（now_us={} deadline={}ms）",
                    self.now_us(),
                    self.receiver.deadline_ms()
                );
            }
            ReceiverEvent::Malformed => log::debug!("v2 媒体数据报非法，已丢弃"),
        }
    }

    /// 50ms feedback、30s ClockSync、过期未完成帧清理；无新包时也要跑。
    fn tick(&mut self, shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        let now_us = self.now_us();
        let events = self.receiver.poll_expired(now_us);
        for event in events {
            self.on_event(event, shared, tx);
        }
        if self.last_stats_log.elapsed() >= Duration::from_secs(1) {
            self.last_stats_log = Instant::now();
            log::debug!(
                "v2 recv 1s: frames={} patches={} bytes={} late={} dropped={} highest={} applied={:?} queue_ms={:.1} jitter_ms={} deadline_ms={} clock_offset={:?}",
                self.receiver.recv_frames(),
                self.receiver.patch_frames(),
                self.receiver.recv_bytes(),
                self.receiver.late_drop(),
                self.receiver.dropped_incomplete(),
                self.receiver.highest_seen(),
                self.receiver.applied_frame_id(),
                self.receiver.queue_ms(),
                self.receiver.jitter_ms(),
                self.receiver.deadline_ms(),
                self.receiver.clock_offset_us()
            );
        }
        // 块队列积压（Shared::push_blocks）→ 要新关键帧重建基底。
        if shared.take_want_full() {
            self.request_keyframe(shared, tx, keyframe_reason::LOSS);
        }
        if self.clock.needs_probe(now_us) {
            self.clock_seq = self.clock_seq.wrapping_add(1);
            self.clock.note_request_sent(self.clock_seq, now_us);
            send(
                tx,
                Message::ClockSync(ClockSync::request(self.clock_seq, now_us)).encode(),
            );
        }
        let now = Instant::now();
        if now < self.next_feedback {
            return;
        }
        self.next_feedback = now + V2_FEEDBACK_INTERVAL;

        let recovered = self.receiver.fec_recovered();
        if recovered > self.last_fec_recovered {
            let delta = recovered - self.last_fec_recovered;
            self.feedback
                .note_fec_recovered(u32::try_from(delta).unwrap_or(u32::MAX));
            self.last_fec_recovered = recovered;
        }
        let late = self.receiver.late_drop();
        if late > self.last_late_drop {
            let delta = late - self.last_late_drop;
            for _ in 0..delta {
                self.feedback.note_late_drop();
            }
            shared.v2_late_drop.fetch_add(delta, Ordering::Relaxed);
            self.last_late_drop = late;
        }
        shared.v2_fec_recovered.store(recovered, Ordering::Relaxed);

        self.feedback.note_present_ms(shared.present_ms());
        self.feedback.note_display_hz(shared.display_hz());
        self.feedback.note_target_fps(self.target_fps);
        if let Some(feedback) = self.feedback.build(self.now_ms()) {
            match feedback.encode() {
                Ok(bytes) => {
                    if shared.send_media(bytes) {
                        shared.v2_feedback_sent.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(e) => log::warn!("MediaFeedback 编码失败: {e}"),
            }
        }
    }
}

/// 补丁 blob → 64x64 tile 网格解码 → Shared 脏块队列（window 线程合成）。
/// 返回 (成功 tile 数, 失败 tile 数)。
fn apply_patch_blob(blob: &[u8], shared: &Shared) -> Result<(usize, usize), String> {
    let Some((screen_w, screen_h)) = shared.remote_size() else {
        return Err(String::from("画布尺寸未知"));
    };
    let Some(grid) = lrc_proto::Grid::new(64, screen_w, screen_h) else {
        return Err(String::from("画布尺寸非法"));
    };
    let tiles = decode_patch_blob(blob).map_err(|e| format!("补丁 blob 解析失败：{e}"))?;
    let tiles_total = tiles.len();
    let mut blocks = Vec::with_capacity(tiles.len());
    for tile in tiles {
        let Some(rect) = grid.block_rect(tile.idx, screen_w, screen_h) else {
            log::warn!("v2 补丁 tile 下标越界 idx={}", tile.idx);
            continue;
        };
        if tile.w != rect.w as u16 || tile.h != rect.h as u16 {
            log::warn!(
                "v2 补丁 tile {} 尺寸 {}x{} 与网格 {}x{} 不一致，丢弃",
                tile.idx,
                tile.w,
                tile.h,
                rect.w,
                rect.h
            );
            continue;
        }
        let Some(stride) = codec::row_bytes(rect.w) else {
            continue;
        };
        let Some(need) = stride.checked_mul(rect.h as usize) else {
            continue;
        };
        let mut data = vec![0u8; need];
        match codec::decode_block(tile.codec, tile.data, rect.w, rect.h, &mut data, stride) {
            Ok(()) => blocks.push(BlockUpdate {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
                data,
            }),
            Err(e) => log::warn!(
                "v2 补丁块解码失败 idx={} codec={} {}x{}: {e}",
                tile.idx,
                tile.codec,
                rect.w,
                rect.h
            ),
        }
    }
    let count = blocks.len();
    let failed = tiles_total.saturating_sub(count);
    shared.push_blocks(blocks);
    Ok((count, failed))
}

/// v2 会话线程主循环：recv_event 先交付控制、再交付媒体，控制永远不会被媒体挡住。
fn v2_session_loop(
    reader: &mut LinkReader,
    shared: &Arc<Shared>,
    tx: &Sender<Outbound>,
    audio: &mut Option<AudioSink>,
    managed: bool,
    pending: Vec<Vec<u8>>,
    clipboard: Option<lrc_clipboard::Watcher>,
    setup: &SessionSetup,
) -> SessionEnd {
    let Some(media) = setup.media else {
        return SessionEnd::Disconnected(String::from("v2 会话缺少媒体协商结果"));
    };
    let target_fps = media.max_fps.max(1);
    let mut session = V2Session::new(setup.media_id, target_fps, shared.display_hz());
    shared.set_clock(None, 0);
    shared.v2_fec_recovered.store(0, Ordering::Relaxed);
    log::info!(
        "v2 会话开始：media_id={} codec={:?} patch={} 解码上限={}x{} fps={}",
        setup.media_id,
        media.preferred_video_codec(),
        media.patch_layer(),
        media.max_width,
        media.max_height,
        media.max_fps
    );
    // 会话起点先要一次关键帧：host 可能正在 PATCH 模式等客户端基底。
    session.request_keyframe(shared, tx, keyframe_reason::MODE_SWITCH);

    let mut buf: Vec<u8> = Vec::with_capacity(64 * 1024);
    let mut pending = pending.into_iter();
    let mut last_packet = Instant::now();
    loop {
        if shared.is_quit() {
            return SessionEnd::Quit;
        }
        // 50ms feedback / 30s ClockSync / 过期帧清理。
        session.tick(shared, tx);

        // 握手能力交换窗口里攒下的控制消息先按原顺序处理（首帧/光标/剪贴板不能丢）。
        if let Some(payload) = pending.next() {
            buf = payload;
            match Message::decode(&buf) {
                Ok(message) => {
                    if let Some(end) = v2_handle_control(
                        message,
                        shared,
                        tx,
                        audio,
                        managed,
                        clipboard.as_ref(),
                        &mut session,
                    ) {
                        return end;
                    }
                }
                Err(e) => log::warn!("v2 暂存消息解码失败: {e}"),
            }
            continue;
        }

        let wait = session
            .next_feedback
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), Duration::from_millis(50));
        match reader.recv_event(&mut buf, wait) {
            Ok(Some(LinkPacket::Control)) => {
                last_packet = Instant::now();
                shared.add_recv_bytes(buf.len() as u64);
                if let Some(stats) = reader.udp_stats() {
                    shared.set_udp_stats(stats);
                }
                match Message::decode(&buf) {
                    Ok(message) => {
                        if let Some(end) = v2_handle_control(
                            message,
                            shared,
                            tx,
                            audio,
                            managed,
                            clipboard.as_ref(),
                            &mut session,
                        ) {
                            return end;
                        }
                    }
                    Err(e) => log::warn!("v2 控制消息解码失败，丢弃: {e}"),
                }
            }
            Ok(Some(LinkPacket::Media(kind))) => {
                last_packet = Instant::now();
                shared.add_recv_bytes(buf.len() as u64);
                if kind == datagram::MEDIA_FEEDBACK {
                    log::debug!("v2 客户端忽略入站 MediaFeedback");
                } else {
                    session.on_media_datagram(&buf, shared, tx);
                }
            }
            Ok(None) => {
                if managed && last_packet.elapsed() > Duration::from_secs(7) {
                    return SessionEnd::Disconnected(String::from(
                        "v2 链路 7s 无任何数据（对端可能已离线）",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                if shared.is_quit() {
                    return SessionEnd::Quit;
                }
                return SessionEnd::Disconnected(disconnect_reason(&e));
            }
        }
    }
}

/// v2 控制消息处理：输入/剪贴板/光标/时钟全走可靠控制通道。
fn v2_handle_control(
    message: Message<'_>,
    shared: &Arc<Shared>,
    tx: &Sender<Outbound>,
    audio: &mut Option<AudioSink>,
    managed: bool,
    clipboard: Option<&lrc_clipboard::Watcher>,
    session: &mut V2Session,
) -> Option<SessionEnd> {
    match message {
        Message::SessionEnded if managed => return Some(SessionEnd::Ended),
        Message::SessionEnded => log::debug!("v2 忽略 SessionEnded（未受管）"),
        // v2 会话不得用 v1 媒体消息承载画面；收到只记日志。
        Message::VideoFrame(_) => log::debug!("v2 会话收到 v1 VideoFrame，忽略"),
        Message::VideoAu(_) => log::debug!("v2 会话收到 v1 VideoAu，忽略"),
        Message::AudioFrame(af) => {
            if let Some(sink) = audio.as_mut() {
                sink.push_frame(&af);
            }
        }
        Message::DisplayList(list) => {
            let displays: Vec<DisplayInfo> = list.iter().copied().collect();
            let summary: Vec<String> = displays
                .iter()
                .map(|d| {
                    format!(
                        "#{} {}x{}{}",
                        d.index,
                        d.width,
                        d.height,
                        if d.primary { "(primary)" } else { "" }
                    )
                })
                .collect();
            log::info!("可用显示输出 {} 个：{}", displays.len(), summary.join("，"));
            shared.report_displays(&displays);
            shared.set_displays(displays);
        }
        Message::SelectDisplay(sel) => {
            log::debug!("忽略对端发来的 SelectDisplay #{}", sel.index);
        }
        Message::Ping(ping) => {
            send(tx, Message::Pong(Pong { ts_ms: ping.ts_ms }).encode());
        }
        Message::Pong(pong) => {
            if let Some(micros) = shared.finish_ping(pong.ts_ms) {
                log::trace!("RTT {:.3} ms", micros as f64 / 1000.0);
            }
        }
        Message::CursorPos(pos) => {
            shared.set_cursor_pos(i32::from(pos.x), i32::from(pos.y), pos.visible);
        }
        Message::CursorShape(shape) => {
            let owned = if shape.width == 0 || shape.height == 0 || shape.rgba.is_empty() {
                None
            } else {
                Some(CursorShapeOwned {
                    width: u32::from(shape.width),
                    height: u32::from(shape.height),
                    hotspot_x: i32::from(shape.hotspot_x),
                    hotspot_y: i32::from(shape.hotspot_y),
                    bgra: shape.rgba.to_vec(),
                })
            };
            match &owned {
                Some(s) => log::info!(
                    "光标位图 {}x{} 热点=({},{})",
                    s.width,
                    s.height,
                    s.hotspot_x,
                    s.hotspot_y
                ),
                None => log::info!("光标位图被清空（隐藏）"),
            }
            shared.set_cursor_shape(owned);
        }
        Message::ServerHello(hello) => {
            if shared.set_remote_size(hello.width, hello.height) {
                log::info!("v2 画布尺寸变化: {}x{}", hello.width, hello.height);
                session.request_keyframe(shared, tx, keyframe_reason::DISPLAY);
            }
        }
        Message::CaptureRect(rect) => {
            // 帧空间改变（切屏/窗口）——patch 网格与输入坐标都跟着变。
            if shared.set_remote_size(rect.width, rect.height) {
                log::info!(
                    "v2 CaptureRect 改变帧空间: {}x{} origin=({}, {})",
                    rect.width,
                    rect.height,
                    rect.origin_x,
                    rect.origin_y
                );
                session.request_keyframe(shared, tx, keyframe_reason::DISPLAY);
            }
        }
        Message::AuthResult(result) => {
            log::debug!("重复 AuthResult ok={} reason={}", result.ok, result.reason);
        }
        Message::HostCaps(caps) => {
            log::debug!("收到重复 HostCaps features=0x{:08x}", caps.features);
        }
        Message::MediaCaps(caps) => {
            log::debug!("收到重复 MediaCaps features=0x{:x}", caps.features_ext);
        }
        Message::ContentHint(_) => log::debug!("忽略对端 ContentHint（C→H 方向）"),
        Message::KeyframeRequest(_) => log::debug!("忽略对端 KeyframeRequest（C→H 方向）"),
        Message::ClockSync(clock) => session.on_clock_response(&clock, shared),
        Message::Clipboard(c) => {
            if c.kind == clipboard_kind::SET && !c.text.is_empty() {
                log::info!("收到剪贴板 {} 字，写入本机", c.text.chars().count());
                if let Some(watcher) = clipboard {
                    watcher.set_text(c.text);
                }
            }
        }
        Message::WindowList(_) => log::debug!("v2 桌面客户端未实现窗口选择，忽略 WindowList"),
        Message::SelectWindow(sel) => log::debug!("忽略 SelectWindow id={}", sel.id),
        Message::FrameRate(rate) => log::debug!("忽略 FrameRate {}", rate.fps),
        Message::RequestFull => log::debug!("v2 忽略 RequestFull（恢复用 KeyframeRequest）"),
        Message::VideoAck(ack) => log::debug!("v2 忽略 VideoAck seq={}", ack.seq),
        other => log::debug!("忽略 v2 控制消息类型 {:#x}", other.msg_type()),
    }
    None
}
/// 逐块解码一帧，把成功解出的块塞进共享队列。
/// 视频通道接收侧状态（只被接收线程使用）。
struct VideoRx {
    /// (codec_tag, 解码器)
    decoder: Option<(u8, FfmpegDecoder)>,
    /// 是否已经解出过关键帧：没拿到 IDR 之前收到的 P 帧全丢
    seen_key: bool,
    /// 连续解码失败次数：连坏几次就把解码器扔掉，等下一帧 IDR 重建
    consecutive_errors: u32,
    /// 上次发 RequestFull 的时刻（1 秒最多一次，避免刷屏）
    last_full_request: Option<Instant>,
}

impl VideoRx {
    fn new() -> Self {
        Self {
            decoder: None,
            seen_key: false,
            consecutive_errors: 0,
            last_full_request: None,
        }
    }

    /// 限流版 RequestFull（host 收到会立刻出 IDR）。
    fn request_full(&mut self, tx: &Sender<Outbound>, why: &str) {
        let now = Instant::now();
        if let Some(last) = self.last_full_request {
            if now.duration_since(last) < Duration::from_secs(1) {
                return;
            }
        }
        self.last_full_request = Some(now);
        log::info!("请求整帧（{why}）");
        send(tx, Message::RequestFull.encode());
    }

    /// 处理一个视频访问单元：解码 → 存最新帧；缺 IDR/解码失败 → 请求整帧。
    fn handle_au(&mut self, au: &VideoAu<'_>, shared: &Arc<Shared>, tx: &Sender<Outbound>) {
        let Some(name) = codec_name(au.codec) else {
            log::warn!("未知视频码流 codec={}", au.codec);
            shared.bump_decode_error();
            self.request_full(tx, "未知视频 codec");
            return;
        };
        // 解码器要精确的宽高来定 frame_bytes；ServerHello 之后才有
        let Some((width, height)) = shared.remote_size() else {
            self.request_full(tx, "收到视频帧但还不知道被控端尺寸");
            return;
        };

        // 解码器按需建立；codec 变了且来了 IDR → 重建
        let need_decoder = match &self.decoder {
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
                Ok(decoder) => {
                    log::info!("视频解码器已建立：{} {}x{}", cfg.codec, width, height);
                    self.decoder = Some((au.codec, decoder));
                    self.seen_key = false;
                    self.consecutive_errors = 0;
                }
                Err(e) => {
                    log::error!("视频解码器创建失败: {e}");
                    shared.bump_decode_error();
                    self.request_full(tx, "视频解码器不可用");
                    return;
                }
            }
        }

        // 还没见过关键帧：P 帧解不出来，直接丢并要 IDR
        if !self.seen_key && !au.is_key() {
            log::debug!("视频 AU 非关键帧且还没见过 IDR（seq={}），丢弃", au.seq);
            self.request_full(tx, "缺少关键帧");
            return;
        }

        let Some((_, decoder)) = self.decoder.as_mut() else {
            return;
        };
        let started = Instant::now();
        let result = decoder.decode(au.data);
        let decode_ms = started.elapsed().as_secs_f64() * 1000.0;

        match result {
            Ok(Some(bgra)) => {
                let need = (width as usize)
                    .saturating_mul(height as usize)
                    .saturating_mul(4);
                if bgra.len() < need {
                    log::warn!("解码帧字节数不足: {} < {}", bgra.len(), need);
                    shared.bump_decode_error();
                    self.request_full(tx, "解码帧尺寸不符");
                    return;
                }
                if au.is_key() {
                    self.seen_key = true;
                }
                self.consecutive_errors = 0;
                // 管线延迟：ts_ms 用 GetTickCount64（系统开机毫秒）作基准，
                // 同机时 host/client 共享同一系统时钟 → 是真延迟；
                // 跨机时两端开机时间不同，这个数只作参考。
                let lat_ms = u64::from(host_clock_ms().wrapping_sub(au.ts_ms));
                shared.add_latency_ms(lat_ms);
                shared.video_frames.fetch_add(1, Ordering::Relaxed);
                shared.last_seq.store(au.seq, Ordering::Relaxed);
                shared.set_mode_video();
                // 只保留最新一帧：解码跟不上时旧的直接覆盖丢掉
                shared.put_video_frame(VideoFrameUpdate {
                    width,
                    height,
                    stride: width as usize * 4,
                    bgra,
                    ts_ms: au.ts_ms,
                    seq: au.seq,
                });
                log::trace!(
                    "视频帧 seq={} key={} 解码 {decode_ms:.1}ms lat={lat_ms}ms",
                    au.seq,
                    au.is_key()
                );
            }
            Ok(None) => log::debug!("视频 AU 没有产出画面（seq={}）", au.seq),
            Err(e) => {
                log::warn!(
                    "视频解码失败 seq={} key={}（{decode_ms:.1}ms）: {e}",
                    au.seq,
                    au.is_key()
                );
                shared.bump_decode_error();
                self.seen_key = false;
                self.consecutive_errors = self.consecutive_errors.saturating_add(1);
                if self.consecutive_errors >= 3 {
                    log::warn!(
                        "连续 {} 次解码失败，丢弃解码器等新的 IDR",
                        self.consecutive_errors
                    );
                    if let Some((_, mut decoder)) = self.decoder.take() {
                        decoder.shutdown();
                    }
                    self.consecutive_errors = 0;
                }
                self.request_full(tx, "视频解码失败");
            }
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

fn handle_frame(frame: &VideoFrame<'_>, shared: &Shared) {
    let Some(grid) = frame.grid() else {
        log::warn!("帧几何非法: block_size/blocks 为 0");
        return;
    };
    if frame.is_full() {
        shared.mark_first_full_frame();
        // 服务端降分辨率时 ServerHello 的宽高不再等于实际帧：以 FULL 帧网格为准
        if let Some(grid) = frame.grid() {
            if shared.reconcile_canvas_from_grid(grid) {
                log::info!(
                    "按 FULL 帧网格校正画布（grid={:?}）→ {:?}",
                    grid,
                    shared.remote_size()
                );
            }
        }
    }
    let (screen_w, screen_h) = match shared.remote_size() {
        Some(size) => size,
        None => {
            // 兜底：ServerHello 没给尺寸时按网格估一个（可能比真实尺寸大不到一个块）
            let w = u32::from(grid.blocks_x) * u32::from(grid.block_size);
            let h = u32::from(grid.blocks_y) * u32::from(grid.block_size);
            if w == 0 || h == 0 {
                log::warn!("帧尺寸未知，丢弃");
                return;
            }
            log::warn!("ServerHello 未提供尺寸，按网格估算 {w}x{h}");
            shared.set_remote_size(w, h);
            (w, h)
        }
    };

    let mut blocks: Vec<BlockUpdate> = Vec::with_capacity(frame.entries.len());
    let mut decoded = 0u64;
    for entry in &frame.entries {
        let Some(rect) = grid.block_rect(entry.idx, screen_w, screen_h) else {
            log::warn!("块下标越界 idx={} grid={:?}", entry.idx, grid);
            continue;
        };
        let Some(stride) = codec::row_bytes(rect.w) else {
            continue;
        };
        let Some(need) = stride.checked_mul(rect.h as usize) else {
            continue;
        };
        let mut data = vec![0u8; need];
        match codec::decode_block(entry.codec, entry.data, rect.w, rect.h, &mut data, stride) {
            Ok(()) => {
                blocks.push(BlockUpdate {
                    x: rect.x,
                    y: rect.y,
                    w: rect.w,
                    h: rect.h,
                    data,
                });
                decoded = decoded.saturating_add(1);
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

    shared
        .decoded_blocks
        .fetch_add(decoded, std::sync::atomic::Ordering::Relaxed);
    shared
        .frame_count
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    shared
        .last_seq
        .store(frame.seq, std::sync::atomic::Ordering::Relaxed);
    log::trace!(
        "帧 seq={} flags={:#x} 解出 {}/{} 块",
        frame.seq,
        frame.flags,
        decoded,
        frame.entries.len()
    );
    shared.push_blocks(blocks);
}

/// 发送线程：从 channel 取控制消息/媒体数据报写 socket，窗口关闭后自退。
fn spawn_writer(mut writer: LinkWriter, rx: Receiver<Outbound>, shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new()
        .name(String::from("lrc-client-send"))
        .spawn(move || {
            let _ = writer.set_write_timeout(Some(Duration::from_secs(5)));
            loop {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(outbound) => {
                        let result = match &outbound {
                            Outbound::Control(payload) => writer.send(payload),
                            Outbound::Media(payload) => writer.send_media(payload),
                        };
                        if let Err(e) = result {
                            if matches!(&outbound, Outbound::Media(_)) {
                                // 媒体不可靠、不重传；丢一个数据报不影响控制通道。
                                log::debug!("媒体数据报发送失败（已丢弃）: {e}");
                            } else {
                                log::warn!("发送失败，结束发送线程: {e}");
                                break;
                            }
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if shared.is_quit() {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            // 关掉两个方向，让阻塞中的接收线程退出。
            writer.shutdown();
        });
    if let Err(e) = spawned {
        log::error!("发送线程启动失败: {e}");
    }
}

fn send(tx: &Sender<Outbound>, payload: Vec<u8>) {
    // 发送线程退出（连接已断）时这里会失败，属于正常情况。
    let _ = tx.send(Outbound::Control(payload));
}

fn random_id() -> anyhow::Result<[u8; 16]> {
    let mut id = [0u8; 16];
    let status = unsafe { BCryptGenRandom(None, &mut id, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    status
        .ok()
        .map_err(|e| anyhow::anyhow!("BCryptGenRandom 失败: {e}"))?;
    Ok(id)
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> anyhow::Result<[u8; 32]> {
    let mut mac = HmacSha256::new_from_slice(key)
        .map_err(|e| anyhow::anyhow!("HMAC-SHA256 初始化失败: {e}"))?;
    mac.update(msg);
    let tag = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&tag[..]);
    Ok(out)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_tcp_verifies_target_before_sending_proof_and_stops_on_end() {
        for correct_target in [false, true] {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let key = "ab".repeat(32);
            let host_key = if correct_target {
                key.clone()
            } else {
                "cd".repeat(32)
            };
            let server = std::thread::spawn(move || {
                let mut conn = Conn::accept(&listener).unwrap();
                let mut buf = Vec::new();
                conn.recv(&mut buf).unwrap().unwrap();
                let Message::SessionHello(client, route) = Message::decode(&buf).unwrap() else {
                    panic!("expected session hello")
                };
                assert_eq!(client.client_id, [7; 16]);
                assert_eq!(route, lrc_proto::SessionRoute::Tunnel);
                let server = lrc_proto::ServerHello {
                    version: PROTO_VERSION_V1,
                    width: 640,
                    height: 480,
                    rotation: 0,
                    nonce_s: [2; 16],
                };
                conn.send(&Message::ServerHello(server).encode()).unwrap();
                let tag = account::proof(&host_key, Role::Host, client, server, route);
                conn.send(&Message::HostProof(tag).encode()).unwrap();
                if !correct_target {
                    // The controller drops this candidate without disclosing its proof.
                    assert!(!matches!(conn.recv(&mut buf), Ok(Some(_))));
                    return;
                }
                conn.recv(&mut buf).unwrap().unwrap();
                let Message::AuthRequest(req) = Message::decode(&buf).unwrap() else {
                    panic!("expected controller proof")
                };
                assert!(account::verify(
                    &host_key,
                    Role::Controller,
                    client,
                    server,
                    route,
                    &req.mac
                ));
                conn.send(
                    &Message::AuthResult(lrc_proto::AuthResult {
                        ok: true,
                        reason: auth_reason::OK,
                    })
                    .encode(),
                )
                .unwrap();
                conn.send(&Message::SessionEnded.encode()).unwrap();
            });
            let params = ConnParams {
                target_name: "家里电脑".into(),
                grant: Some(Grant {
                    id: [7; 16],
                    tunnel: None,
                }),
                tcp_addr: None,
                signal: None,
                room: 2,
                p2p: P2pMode::Off,
                password: key,
                audio: true,
                display_hz: 60,
                target_fps: 60,
            };
            let shared = Arc::new(Shared::new());
            let (writer, reader) =
                link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
            let result = handshake(
                writer,
                reader,
                &params,
                &shared,
                Some(Instant::now() + Duration::from_secs(3)),
                "ssh_tunnel",
                false,
            );
            if correct_target {
                let Ok(handshake) = result else {
                    panic!("authorized target rejected")
                };
                let mut reader = handshake.reader;
                let (tx, _rx) = channel();
                assert!(matches!(
                    session_loop(
                        &mut reader,
                        &shared,
                        &tx,
                        &mut None,
                        true,
                        handshake.pending,
                        None,
                        &SessionSetup::v1(),
                    ),
                    SessionEnd::Ended
                ));
            } else {
                assert!(matches!(result, Err(HandshakeError::Transient(_))));
            }
            server.join().unwrap();
        }
    }

    #[test]
    fn handshake_sends_client_caps_and_applies_host_caps() {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut conn = Conn::accept(&listener).unwrap();
            let mut buf = Vec::new();
            conn.recv(&mut buf).unwrap();
            let Message::ClientHello(_hello) = Message::decode(&buf).unwrap() else {
                panic!("expected client hello")
            };
            let server_hello = lrc_proto::ServerHello {
                version: PROTO_VERSION_V1,
                width: 800,
                height: 600,
                rotation: 0,
                nonce_s: [4; 16],
            };
            conn.send(&Message::ServerHello(server_hello).encode())
                .unwrap();
            conn.recv(&mut buf).unwrap();
            assert!(matches!(
                Message::decode(&buf).unwrap(),
                Message::AuthRequest(_)
            ));
            conn.send(
                &Message::AuthResult(lrc_proto::AuthResult {
                    ok: true,
                    reason: auth_reason::OK,
                })
                .encode(),
            )
            .unwrap();
            // 客户端必须在 AuthResult 之后发 ClientCaps
            conn.recv(&mut buf).unwrap();
            let Message::ClientCaps(client) = Message::decode(&buf).unwrap() else {
                panic!("expected client caps")
            };
            assert!(client.supports(feature_bits::VIDEO_H264));
            assert!(client.supports(feature_bits::AUDIO_OPUS));
            assert!(
                !client.supports(feature_bits::WINDOW_MODE),
                "桌面端暂不声明窗口模式"
            );
            // 被控端回 HostCaps：VIEW_ONLY + 多屏，但没有视频/音频 → 交集应为空
            conn.send(
                &Message::HostCaps(Caps {
                    features: feature_bits::VIEW_ONLY | feature_bits::MULTI_DISPLAY,
                    max_fps: 30,
                    max_block_size: 64,
                    codec_mask: codec_bits::BLOCKS,
                    audio_mask: 0,
                })
                .encode(),
            )
            .unwrap();
            conn.send(&Message::SessionEnded.encode()).unwrap();
        });

        let params = ConnParams {
            target_name: "h".into(),
            grant: None,
            tcp_addr: None,
            signal: None,
            room: 1,
            p2p: P2pMode::Off,
            password: "1234".into(),
            audio: true,
            display_hz: 60,
            target_fps: 60,
        };
        let shared = Arc::new(Shared::new());
        let (writer, reader) = link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
        let handshake = handshake(
            writer,
            reader,
            &params,
            &shared,
            Some(Instant::now() + Duration::from_secs(3)),
            "tcp",
            false,
        )
        .expect("handshake");
        let mut reader = handshake.reader;
        drop(handshake.writer);
        let host = shared.host_caps().expect("host caps recorded");
        assert!(host.supports(feature_bits::VIEW_ONLY));
        let negotiated = shared.negotiated().expect("negotiated");
        assert!(negotiated.view_only());
        assert!(shared.view_only(), "VIEW_ONLY 要传到窗口线程（禁用键鼠）");
        assert_eq!(negotiated.preferred_video_codec(), 0, "HostCaps 未声明视频");
        assert!(!negotiated.audio_opus(), "HostCaps 未声明音频");
        let (tx, _rx) = channel();
        // 对端发了 SessionEnded：managed 语义下视为"对方结束会话"
        assert!(matches!(
            session_loop(
                &mut reader,
                &shared,
                &tx,
                &mut None,
                true,
                handshake.pending,
                None,
                &SessionSetup::v1(),
            ),
            SessionEnd::Ended
        ));
        server.join().unwrap();
    }

    fn test_v2_params(password: &str) -> ConnParams {
        ConnParams {
            target_name: "h".into(),
            grant: None,
            tcp_addr: None,
            signal: None,
            room: 1,
            p2p: P2pMode::Off,
            password: password.to_string(),
            audio: true,
            display_hz: 60,
            target_fps: 60,
        }
    }

    #[test]
    fn v2_media_negotiation_requires_h264_and_patch_layer() {
        let local = MediaCaps::v2_client_default();
        let host = MediaCaps::v2_host_default(1920, 1080);
        let hint = ContentHint::v2_default(60, 60);
        let media = negotiate_v2_media(&local, &host, 60, &hint).expect("默认 v2 能力应可协商");
        assert_eq!(media.preferred_video_codec(), Some(VideoCodec::H264));
        assert!(media.patch_layer());
        assert!(media.max_fps <= 60);

        // 缺 PATCH_LAYER：v2 必须回退 v1（spec §5.2 必要位）。
        let mut no_patch = host;
        no_patch.features_ext &= !lrc_proto::media::media_feature::PATCH_LAYER;
        let reason =
            negotiate_v2_media(&local, &no_patch, 60, &hint).expect_err("缺补丁层必须失败");
        assert!(
            reason.contains("协商失败") || reason.contains("补丁"),
            "{reason}"
        );

        // 没有块编码也算缺补丁层。
        let mut no_blocks = host;
        no_blocks.codec_mask_ext = lrc_proto::media::media_codec::H264;
        assert!(negotiate_v2_media(&local, &no_blocks, 60, &hint).is_err());

        // 只有 HEVC、本端只实现 H.264 时必须降级（客户端不会误选 HEVC）。
        let mut hevc_only = host;
        hevc_only.codec_mask_ext =
            lrc_proto::media::media_codec::BLOCKS | lrc_proto::media::media_codec::HEVC;
        assert!(negotiate_v2_media(&local, &hevc_only, 60, &hint).is_err());
    }

    #[test]
    fn v2_handshake_downgrades_when_server_negotiates_v1() {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut conn = Conn::accept(&listener).unwrap();
            let mut buf = Vec::new();
            conn.recv(&mut buf).unwrap().unwrap();
            let Message::ClientHello(hello) = Message::decode(&buf).unwrap() else {
                panic!("expected client hello")
            };
            assert_eq!(
                hello.version, PROTO_VERSION_V2,
                "v2 客户端必须用 version=2 发起"
            );
            // v1 host 把版本协商成 1：客户端必须返回 Downgrade 而不是继续半 v2。
            conn.send(
                &Message::ServerHello(lrc_proto::ServerHello {
                    version: PROTO_VERSION_V1,
                    width: 640,
                    height: 480,
                    rotation: 0,
                    nonce_s: [3; 16],
                })
                .encode(),
            )
            .unwrap();
        });

        let shared = Arc::new(Shared::new());
        let params = test_v2_params("1234");
        let (writer, reader) = link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
        let result = handshake(
            writer,
            reader,
            &params,
            &shared,
            Some(Instant::now() + Duration::from_secs(3)),
            "tcp",
            true,
        );
        assert!(
            matches!(result, Err(HandshakeError::Downgrade(_))),
            "v1 ServerHello 必须触发专用降级错误"
        );
        server.join().unwrap();
    }

    #[test]
    fn v2_handshake_downgrades_when_v1_host_rejects_version_before_server_hello() {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut conn = Conn::accept(&listener).unwrap();
            let mut buf = Vec::new();
            conn.recv(&mut buf).unwrap().unwrap();
            let Message::ClientHello(hello) = Message::decode(&buf).unwrap() else {
                panic!("expected client hello")
            };
            assert_eq!(hello.version, PROTO_VERSION_V2);
            // v1 host 老行为：不认 v2，连 ServerHello 都不发，直接回 AuthResult(reason=2)
            // （spec §5.1）。这属于"对端明确不支持 v2"，必须降级。
            conn.send(
                &Message::AuthResult(lrc_proto::AuthResult {
                    ok: false,
                    reason: auth_reason::VERSION_MISMATCH,
                })
                .encode(),
            )
            .unwrap();
        });

        let shared = Arc::new(Shared::new());
        let params = test_v2_params("1234");
        let (writer, reader) = link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
        let result = handshake(
            writer,
            reader,
            &params,
            &shared,
            Some(Instant::now() + Duration::from_secs(3)),
            "tcp",
            true,
        );
        assert!(
            matches!(result, Err(HandshakeError::Downgrade(_))),
            "v1 host 的 AuthResult(reason=2) 必须触发降级错误，不能按瞬时失败重试 v2"
        );
        server.join().unwrap();
    }

    #[test]
    fn v2_server_hello_timeout_is_transient_not_downgrade() {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let mut conn = Conn::accept(&listener).unwrap();
            let mut buf = Vec::new();
            conn.recv(&mut buf).unwrap().unwrap();
            assert!(matches!(
                Message::decode(&buf).unwrap(),
                Message::ClientHello(_)
            ));
            // 主机忙：窗口内不回 ServerHello。等客户端超时/断开后再退出。
            std::thread::sleep(Duration::from_millis(600));
        });

        let shared = Arc::new(Shared::new());
        let params = test_v2_params("1234");
        let (writer, reader) = link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
        // 用较短的会话 deadline 注入超时，避免真的等满 1.5s。
        let result = handshake(
            writer,
            reader,
            &params,
            &shared,
            Some(Instant::now() + Duration::from_millis(200)),
            "tcp",
            true,
        );
        match result {
            Err(HandshakeError::Transient(reason)) => {
                assert!(reason.contains("ServerHello"), "reason={reason}");
            }
            Err(other) => panic!("ServerHello 超时必须归类 Transient，实际 {other:?}"),
            Ok(_) => panic!("ServerHello 超时不应握手成功"),
        }
        assert!(!shared.compat_mode(), "瞬时超时不得置兼容模式（LRC-001）");
        server.join().unwrap();
    }

    #[test]
    fn v2_auth_phase_timeout_or_eof_is_transient_not_downgrade() {
        use std::net::TcpListener;

        for close_after_auth_request in [false, true] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let mut conn = Conn::accept(&listener).unwrap();
                let mut buf = Vec::new();
                conn.recv(&mut buf).unwrap().unwrap();
                assert!(matches!(
                    Message::decode(&buf).unwrap(),
                    Message::ClientHello(_)
                ));
                conn.send(
                    &Message::ServerHello(lrc_proto::ServerHello {
                        version: PROTO_VERSION_V2,
                        width: 640,
                        height: 480,
                        rotation: 0,
                        nonce_s: [5; 16],
                    })
                    .encode(),
                )
                .unwrap();
                conn.recv(&mut buf).unwrap().unwrap();
                assert!(matches!(
                    Message::decode(&buf).unwrap(),
                    Message::AuthRequest(_)
                ));
                if close_after_auth_request {
                    // 认证阶段断链：客户端只能归为 Transient，不得据此降级 v1。
                    drop(conn);
                } else {
                    // 认证阶段超时：主机忙/relay 抖动，5s 内没回 AuthResult。
                    std::thread::sleep(Duration::from_millis(700));
                }
            });

            let shared = Arc::new(Shared::new());
            let params = test_v2_params("1234");
            let (writer, reader) =
                link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
            // 用较短的会话 deadline 注入认证超时，避免真的等满 5s。
            let result = handshake(
                writer,
                reader,
                &params,
                &shared,
                Some(Instant::now() + Duration::from_millis(400)),
                "tcp",
                true,
            );
            match result {
                Err(HandshakeError::Transient(reason)) => {
                    assert!(!reason.is_empty(), "Transient 必须带原因");
                }
                Err(other) => panic!("认证阶段超时/断链必须归为 Transient，实际 {other:?}"),
                Ok(_) => panic!("认证阶段超时/断链不应握手成功"),
            }
            assert!(
                !shared.compat_mode(),
                "认证阶段超时/断链不得置兼容模式（close={close_after_auth_request}）"
            );
            server.join().unwrap();
        }
    }

    #[test]
    fn v2_handshake_timeouts_match_spec() {
        // LRC-001：ServerHello 窗口 500ms → 1.5s；收到 v2 ServerHello 后认证阶段 5s（spec §5.1）。
        assert_eq!(V2_SERVER_HELLO_WAIT, Duration::from_millis(1500));
        assert_eq!(V2_AUTH_STEP_TIMEOUT, Duration::from_secs(5));
    }

    #[test]
    fn path_failure_classification_retries_v2_once_and_downgrades_only_explicitly() {
        let transient = || HandshakeError::Transient(String::from("timeout"));
        let downgrade = || HandshakeError::Downgrade(String::from("server v1"));

        assert_eq!(
            path_failure_action(&Err(transient()), true, false),
            PathFailureAction::RetryV2,
            "瞬时失败先同路径以 v2 重试一次"
        );
        assert_eq!(
            path_failure_action(&Err(transient()), true, true),
            PathFailureAction::Continue,
            "同一路径最多重试一次 v2，避免无限重试"
        );
        assert_eq!(
            path_failure_action(&Err(downgrade()), true, false),
            PathFailureAction::DowngradeV1,
            "只有明确不支持 v2 才降级"
        );
        assert_eq!(
            path_failure_action(&Err(downgrade()), false, false),
            PathFailureAction::Continue,
            "已经在 v1 时不再降级"
        );
        assert_eq!(
            path_failure_action(
                &Err(HandshakeError::Terminal(String::from("auth"))),
                true,
                false
            ),
            PathFailureAction::Continue,
            "认证失败不属于 v2 降级"
        );
    }

    #[test]
    fn v2_handshake_negotiates_media_and_runs_session() {
        use std::net::TcpListener;

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (writer, mut reader) = link::from_tcp(Conn::accept(&listener).unwrap()).unwrap();
            let mut writer = writer;
            let mut buf = Vec::new();
            reader.recv(&mut buf).unwrap().unwrap();
            let Message::ClientHello(hello) = Message::decode(&buf).unwrap() else {
                panic!("expected client hello")
            };
            assert_eq!(hello.version, PROTO_VERSION_V2);
            writer
                .send(
                    &Message::ServerHello(lrc_proto::ServerHello {
                        version: PROTO_VERSION_V2,
                        width: 640,
                        height: 480,
                        rotation: 0,
                        nonce_s: [9; 16],
                    })
                    .encode(),
                )
                .unwrap();
            reader.recv(&mut buf).unwrap().unwrap();
            assert!(matches!(
                Message::decode(&buf).unwrap(),
                Message::AuthRequest(_)
            ));
            writer
                .send(
                    &Message::AuthResult(lrc_proto::AuthResult {
                        ok: true,
                        reason: auth_reason::OK,
                    })
                    .encode(),
                )
                .unwrap();
            // AuthResult 是 v1 framing，之后双方同时切 v2。
            writer.enter_v2();
            reader.enter_v2();
            // 客户端顺序：ClientCaps → MediaCaps → ContentHint。
            let mut order = Vec::new();
            for _ in 0..3 {
                reader
                    .recv_timeout(&mut buf, Duration::from_secs(2))
                    .unwrap()
                    .expect("control");
                match Message::decode(&buf).unwrap() {
                    Message::ClientCaps(_) => order.push(1),
                    Message::MediaCaps(caps) => {
                        assert_eq!(caps, MediaCaps::v2_client_default());
                        order.push(2);
                    }
                    Message::ContentHint(hint) => {
                        assert_eq!(hint.display_hz, 60);
                        order.push(3);
                    }
                    other => panic!("unexpected {:?}", other.msg_type()),
                }
            }
            assert_eq!(order, vec![1, 2, 3], "v2 启动顺序必须固定");
            writer
                .send(
                    &Message::HostCaps(Caps {
                        features: feature_bits::MULTI_DISPLAY,
                        max_fps: 60,
                        max_block_size: 64,
                        codec_mask: codec_bits::BLOCKS | codec_bits::H264,
                        audio_mask: 0,
                    })
                    .encode(),
                )
                .unwrap();
            writer
                .send(&Message::MediaCaps(MediaCaps::v2_host_default(640, 480)).encode())
                .unwrap();
            // 给客户端一个明确的会话结束，验证 v2 session loop 能跑起来。
            writer.send(&Message::SessionEnded.encode()).unwrap();
        });

        let shared = Arc::new(Shared::new());
        // 模拟上一连接降级到 v1 留下的兼容模式标记：v2 握手成功必须复位。
        shared.set_compat_mode(true);
        let params = test_v2_params("1234");
        let (writer, reader) = link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
        let handshake_result = handshake(
            writer,
            reader,
            &params,
            &shared,
            Some(Instant::now() + Duration::from_secs(3)),
            "tcp",
            true,
        );
        let server_result = server.join();
        if handshake_result.is_err() {
            server_result.expect("server thread must not panic");
        }
        let handshake = handshake_result.expect("v2 handshake");
        assert!(
            !shared.compat_mode(),
            "v2 握手成功建立必须清除兼容模式（LRC-001）"
        );
        assert_eq!(handshake.version, PROTO_VERSION_V2);
        assert_eq!(handshake.media_id, media_id_from_nonce(&[9; 16]));
        let media = handshake.media.expect("v2 media negotiated");
        assert_eq!(media.preferred_video_codec(), Some(VideoCodec::H264));
        assert!(media.patch_layer());
        assert_eq!(
            handshake.host_media.map(|c| c.codec_mask_ext),
            Some(lrc_proto::media::media_codec::BLOCKS | lrc_proto::media::media_codec::H264)
        );
        let setup = SessionSetup {
            version: handshake.version,
            media_id: handshake.media_id,
            media: Some(media),
        };
        let mut reader = handshake.reader;
        let (tx, _rx) = channel::<Outbound>();
        assert!(
            matches!(
                session_loop(
                    &mut reader,
                    &shared,
                    &tx,
                    &mut None,
                    true,
                    handshake.pending,
                    None,
                    &setup,
                ),
                SessionEnd::Ended
            ),
            "v2 session 应处理控制通道 SessionEnded"
        );
    }

    #[test]
    fn keyframe_requests_are_throttled_and_ignored_without_base() {
        let shared = Arc::new(Shared::new());
        let (tx, rx) = channel::<Outbound>();
        let mut session = V2Session::new(7, 60, 60);

        // 无基底时收到补丁的 KeyframeNeeded：不请求（避免和首帧 ANCHOR 互相触发）。
        session.on_event(
            ReceiverEvent::KeyframeNeeded {
                reason: keyframe_reason::LOSS,
            },
            &shared,
            &tx,
        );
        assert!(rx.try_recv().is_err(), "base=0 不应发 KeyframeRequest");
        assert_eq!(shared.v2_keyframe_requests.load(Ordering::Relaxed), 0);

        // 有基底后：同一 base 1s 内只发一次。
        session.receiver.set_base_frame_id(10);
        session.on_event(
            ReceiverEvent::KeyframeNeeded {
                reason: keyframe_reason::LOSS,
            },
            &shared,
            &tx,
        );
        session.on_event(
            ReceiverEvent::KeyframeNeeded {
                reason: keyframe_reason::LOSS,
            },
            &shared,
            &tx,
        );
        match rx.try_recv().expect("first request") {
            Outbound::Control(payload) => match Message::decode(&payload).unwrap() {
                Message::KeyframeRequest(req) => {
                    assert_eq!(req.reason, keyframe_reason::LOSS);
                    assert_eq!(req.base_frame_id, 10);
                }
                other => panic!("unexpected {other:?}"),
            },
            Outbound::Media(_) => panic!("KeyframeRequest 必须走控制通道"),
        }
        assert!(rx.try_recv().is_err(), "同一 base 1s 内必须节流");
        assert_eq!(shared.v2_keyframe_requests.load(Ordering::Relaxed), 1);

        // 基底变化后允许立即再请求。
        session.receiver.set_base_frame_id(20);
        assert!(session.request_keyframe(&shared, &tx, keyframe_reason::LOSS));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn v2_patch_blob_decodes_to_blocks_on_64px_grid() {
        let shared = Shared::new();
        shared.set_remote_size(128, 128);
        // idx=1 → 第 2 列、第 1 行，64x64 整块。
        let mut src = vec![0u8; 64 * 64 * 4];
        for (index, px) in src.chunks_exact_mut(4).enumerate() {
            px[0] = index as u8;
            px[1] = (index / 256) as u8;
            px[2] = 0x5a;
            px[3] = 255;
        }
        // 用 lossless 块编码保证 blob 校验通过且像素可逐字节比对。
        let mut encoded = Vec::new();
        codec::encode_lossless_block(&src, 64 * 4, 64, 64, 3, &mut encoded)
            .expect("encode patch tile");
        let blob = lrc_proto::media::encode_patch_blob(&[lrc_proto::media::PatchTile {
            idx: 1,
            codec: codec_tag::LOSSLESS,
            w: 64,
            h: 64,
            data: &encoded,
        }])
        .expect("patch blob");
        assert_eq!(apply_patch_blob(&blob, &shared).expect("apply"), (1, 0));
        let blocks = shared.take_blocks();
        assert_eq!(blocks.len(), 1);
        let block = &blocks[0];
        assert_eq!((block.x, block.y, block.w, block.h), (64, 0, 64, 64));
        assert_eq!(block.data, src, "补丁 tile 像素必须无损落到脏块队列");

        // 边缘 tile 按帧边界裁剪：100x70 屏幕的 idx=3 → (64,64) 36x6。
        let shared = Shared::new();
        shared.set_remote_size(100, 70);
        let mut edge = vec![0u8; 36 * 6 * 4];
        for (index, px) in edge.chunks_exact_mut(4).enumerate() {
            px[0] = index as u8;
            px[1] = 0x11;
            px[2] = 0x22;
            px[3] = 255;
        }
        let mut encoded = Vec::new();
        codec::encode_lossless_block(&edge, 36 * 4, 36, 6, 3, &mut encoded)
            .expect("encode edge tile");
        let blob = lrc_proto::media::encode_patch_blob(&[lrc_proto::media::PatchTile {
            idx: 3,
            codec: codec_tag::LOSSLESS,
            w: 36,
            h: 6,
            data: &encoded,
        }])
        .expect("patch blob");
        assert_eq!(apply_patch_blob(&blob, &shared).expect("apply"), (1, 0));
        let blocks = shared.take_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            (blocks[0].x, blocks[0].y, blocks[0].w, blocks[0].h),
            (64, 64, 36, 6)
        );
        assert_eq!(blocks[0].data, edge);

        // JPEG 补丁块（lrc-codec 内部头 quality+w+h，媒体层已按此校验）也必须能解。
        let shared = Shared::new();
        shared.set_remote_size(36, 6);
        let mut jpeg = Vec::new();
        codec::encode_jpeg_block(&edge, 36 * 4, 36, 6, 85, &mut jpeg).expect("encode jpeg tile");
        let blob = lrc_proto::media::encode_patch_blob(&[lrc_proto::media::PatchTile {
            idx: 0,
            codec: codec_tag::JPEG,
            w: 36,
            h: 6,
            data: &jpeg,
        }])
        .expect("jpeg patch blob");
        assert_eq!(
            apply_patch_blob(&blob, &shared).expect("apply jpeg"),
            (1, 0)
        );
        let blocks = shared.take_blocks();
        assert_eq!(blocks.len(), 1);
        assert_eq!(
            (blocks[0].x, blocks[0].y, blocks[0].w, blocks[0].h),
            (0, 0, 36, 6)
        );
    }
    #[test]
    fn hmac_matches_rfc4231_test_case_2() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha256(b"Jefe", b"what do ya want for nothing?").expect("hmac");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn attempt_order_prefers_previous_path() {
        // 不启用 P2P：只有 TCP
        assert_eq!(attempt_order(false, P2pPath::Udp), vec![P2pPath::Tcp]);
        assert_eq!(attempt_order(false, P2pPath::Tcp), vec![P2pPath::Tcp]);
        // 上次是 UDP 路径：先重试 P2P，失败再降级 TCP
        assert_eq!(
            attempt_order(true, P2pPath::Udp),
            vec![P2pPath::Udp, P2pPath::Tcp]
        );
        // 上次是 TCP：先 TCP（快速恢复），失败再试 P2P
        assert_eq!(
            attempt_order(true, P2pPath::Tcp),
            vec![P2pPath::Tcp, P2pPath::Udp]
        );
    }

    #[test]
    fn timed_out_read_is_disconnect_reason() {
        // UDP 保活超时 = 对端离线，必须按断线处理（触发重连，而不是当成"对端正常关闭"）
        let timeout = io::Error::from(io::ErrorKind::TimedOut);
        let reason = disconnect_reason(&timeout);
        assert!(reason.contains("保活超时"), "reason={reason}");

        let reset = io::Error::from(io::ErrorKind::ConnectionReset);
        let reason = disconnect_reason(&reset);
        assert!(reason.contains("重置"), "reason={reason}");

        let other = io::Error::from(io::ErrorKind::Other);
        assert!(disconnect_reason(&other).contains("收包失败"));
    }

    #[test]
    fn auth_reason_text_covers_known_codes() {
        assert_eq!(auth_reason_text(auth_reason::BAD_PASSWORD), "密码错误");
        assert_eq!(
            auth_reason_text(auth_reason::RATE_LIMITED),
            "尝试过于频繁，被限流"
        );
        // 采集失败不能被说成「被限流」，否则用户不知道该去关 HDR/解锁
        let unavailable = auth_reason_text(auth_reason::SERVER_UNAVAILABLE);
        assert!(unavailable.contains("无法采集"), "{unavailable}");
        assert_ne!(unavailable, auth_reason_text(auth_reason::RATE_LIMITED));
        assert_eq!(auth_reason_text(99), "未知原因");
    }

    #[test]
    fn random_id_is_not_constant() {
        let a = random_id().expect("random");
        let b = random_id().expect("random");
        assert_ne!(a, b);
    }
}
