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
use lrc_proto::{
    audio_bits, auth_reason, codec_bits, codec_tag, feature_bits, legacy_peer_caps, Caps,
    ClientHello, DisplayInfo, Message, NegotiatedCaps, Pong, VideoAu, VideoFrame, PROTO_VERSION,
};
use lrc_transport::link::{self, LinkReader, LinkWriter};
use lrc_transport::Conn;
use lrc_udp::PeerMode;
use lrc_video::{DecoderConfig, FfmpegDecoder, VideoDecoder};
use sha2::Sha256;
use std::net::SocketAddr;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

use crate::audio::AudioSink;
use crate::cli::{Config, Grant, P2pMode};
use lrc_transport::account::{self, Role};
use crate::state::{
    backoff_delay, host_clock_ms, BlockUpdate, ConnStatus, CursorShapeOwned, Shared,
    VideoFrameUpdate,
};

type HmacSha256 = Hmac<Sha256>;

/// 会话结束原因（供重连逻辑判断）。
enum SessionEnd {
    Ended,
    /// 窗口关闭，接收线程直接退出
    Quit,
    /// 连接断了（可以重连）
    Disconnected(String),
}

/// 握手失败：认证/版本问题不重试，IO/时序问题可以重连。
#[derive(Debug)]
enum HandshakeError {
    /// 认证失败、协议版本不匹配等：再试也没用
    Terminal(String),
    /// 网络类问题：退避后重连
    Transient(String),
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
    let established = match deadline {
        None => lrc_relay::establish(false, relay, room, None, Duration::from_secs(2), punch),
        Some(until) => {
            let mut client = lrc_relay::ClientSession::connect_until(
                relay,
                room,
                None,
                until.min(Instant::now() + Duration::from_secs(3)),
            )
            .map_err(|e| e.to_string())?;
            let result = client
                .punch(punch.min(until.saturating_duration_since(Instant::now())))
                .map_err(|e| e.to_string())?;
            let (peer_mode, direct_peer) = match result {
                lrc_relay::PunchResult::Direct(peer) => (PeerMode::Direct, Some(peer)),
                lrc_relay::PunchResult::Failed => (
                    PeerMode::Relay {
                        relay,
                        src_tag: client.tag(),
                        dst_tag: lrc_relay::RELAY_DST_TAG_ROOM,
                    },
                    None,
                ),
            };
            Ok(lrc_relay::Established {
                socket: client.take_socket(),
                mode: peer_mode,
                direct_peer,
            })
        }
    }
    .map_err(|e| format!("P2P 建立失败：{e}"))?;
    if mode == P2pMode::Direct && established.mode != PeerMode::Direct {
        return Err(String::from("--p2p direct 要求打洞成功，但已降级 relay"));
    }
    let peer = established.conn_peer();
    let peer_mode = established.mode;
    log::info!("UDP 链路建立：{}（peer={peer}）", peer_mode.kind());
    let conn = lrc_udp::UdpConn::new(established.socket, peer, peer_mode)
        .map_err(|e| format!("UdpConn 初始化失败：{e}"))?;
    Ok(link::from_udp(conn))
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
        let mut authenticated: Option<(
            lrc_transport::link::LinkWriter,
            lrc_transport::link::LinkReader,
            Vec<Vec<u8>>,
            &'static str,
        )> = None;
        for kind in order {
            if shared.is_quit() || deadline.is_some_and(|end| Instant::now() >= end) {
                break;
            }
            let result = match kind {
                P2pPath::Udp => open_udp(
                    params.signal.as_deref().unwrap(),
                    params.room,
                    params.p2p,
                    deadline,
                ),
                P2pPath::Tcp | P2pPath::Tunnel => {
                    let addr = match kind {
                        P2pPath::Tunnel => params.grant.as_ref().and_then(|g| g.tunnel.as_deref()),
                        _ => params.tcp_addr.as_deref(),
                    };
                    let Some(addr) = addr else { continue };
                    open_tcp(addr, deadline)
                }
            };
            let (writer, reader) = match result {
                Ok(pair) => pair,
                Err(e) => {
                    log::warn!("路径 {} 不可用：{e}", path_label(kind));
                    continue;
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
            match handshake(writer, reader, &params, shared, attempt_deadline, path) {
                Ok((writer, reader, pending))
                    if !deadline.is_some_and(|end| Instant::now() >= end) =>
                {
                    preferred = kind;
                    authenticated = Some((writer, reader, pending, path));
                    break;
                }
                Err(HandshakeError::Terminal(message)) if !managed => {
                    log::error!("{message}");
                    shared.set_status(ConnStatus::Terminal { message });
                    return;
                }
                Err(HandshakeError::Terminal(e) | HandshakeError::Transient(e)) => {
                    log::warn!("路径 {} 握手失败：{e}", path_label(kind));
                }
                Ok(_) => {}
            }
        }

        if shared.is_quit() {
            return;
        }
        match authenticated {
            Some((writer, mut reader, pending, path)) => {
                shared.set_link_path(path);
                if ever_connected {
                    shared.bump_reconnects();
                }
                ever_connected = true;
                attempt = 0;
                let (tx, rx) = channel::<Vec<u8>>();
                spawn_writer(writer, rx, shared.clone());
                // 新会话：清掉上一会话的脏块/视频帧/解码器状态（解码器是 VideoRx 的局部变量，随会话结束 drop）
                shared.clear_session_state();
                shared.set_out_tx(Some(tx.clone()));
                shared.set_connected(true);
                shared.set_status(ConnStatus::Connected);
                if managed {
                    println!("connected {path}");
                }
                log::info!("已连接（{path}），开始接收");
                // 目标帧率提示（CAPABILITIES.md §5 / 窗口模式规范 §5.5，对端可忽略）
                if shared
                    .negotiated()
                    .map(|c| c.supports(feature_bits::FRAME_RATE_HINT))
                    .unwrap_or(false)
                {
                    send(&tx, Message::FrameRate(lrc_proto::FrameRate { fps: 60 }).encode());
                }
                // 首帧要整屏；被控端收到会回一整帧
                send(&tx, Message::RequestFull.encode());

                if let Some(sink) = audio.as_mut() {
                    sink.reset();
                }
                let end = session_loop(&mut reader, shared, &tx, &mut audio, managed, pending);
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
        (LinkReader::Tcp(reader), Some(end)) => loop {
            if Instant::now() >= end {
                break Ok(None);
            }
            match reader.try_recv(buf) {
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                result => break result,
            }
        },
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
    path: &str,
) -> Result<(LinkWriter, LinkReader, Vec<Vec<u8>>), HandshakeError> {
    let client_id = match params.grant.as_ref() {
        Some(grant) => grant.id,
        None => random_id().map_err(|e| HandshakeError::Transient(format!("{e:#}")))?,
    };
    let nonce_c = random_id().map_err(|e| HandshakeError::Transient(format!("{e:#}")))?;
    let hello = ClientHello {
        version: PROTO_VERSION,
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
    let server = match recv_link_msg(&mut reader, &mut buf, deadline) {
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
    if server.version != PROTO_VERSION {
        return Err(HandshakeError::Terminal(format!(
            "协议版本不匹配：对端 v{}，本地 v{}",
            server.version, PROTO_VERSION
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
        match recv_link_msg(&mut reader, &mut buf, deadline)? {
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

    match recv_link_msg(&mut reader, &mut buf, deadline) {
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
    shared.set_remote_size(server.width, server.height);
    log::info!("认证通过");

    // ---- 能力协商（CAPABILITIES.md §3）----
    // 客户端在鉴权成功后发 ClientCaps；300ms 内没等到 HostCaps 就按 legacy 处理，
    // 期间到达的其他消息原样留到 session_loop 处理（不能丢，否则首帧同步会晚一拍）。
    let our_caps = local_caps(params.audio);
    // 能力声明发不出去不影响已建立的鉴权：最坏情况是对端按 legacy 处理（下面 300ms 会超时）
    if let Err(e) = send_link(&mut writer, &Message::ClientCaps(our_caps).encode()) {
        log::warn!("发送 ClientCaps 失败（按 legacy 继续）：{e:?}");
        return Ok((writer, reader, Vec::new()));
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
            // 老被控端不认 0x08/0x09：按 CAPABILITIES.md §4 的默认值（块模式/无音视频/无窗口）
            let legacy = legacy_peer_caps();
            let caps = NegotiatedCaps::intersect(our_caps, legacy);
            shared.set_caps(legacy, caps);
            log::info!("未收到 HostCaps（老被控端）：按 legacy 能力处理（块模式，无窗口/音视频）");
        }
    }

    Ok((writer, reader, pending))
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

/// 会话循环：收消息 → 解码。连接断了返回 Disconnected（由上层重连），窗口关了返回 Quit。
fn session_loop(
    reader: &mut LinkReader,
    shared: &Arc<Shared>,
    tx: &Sender<Vec<u8>>,
    audio: &mut Option<AudioSink>,
    managed: bool,
    pending: Vec<Vec<u8>>,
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
    fn request_full(&mut self, tx: &Sender<Vec<u8>>, why: &str) {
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
    fn handle_au(&mut self, au: &VideoAu<'_>, shared: &Arc<Shared>, tx: &Sender<Vec<u8>>) {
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

/// 发送线程：从 channel 取已编码 payload 写 socket，窗口关闭后自退。
fn spawn_writer(mut writer: LinkWriter, rx: Receiver<Vec<u8>>, shared: Arc<Shared>) {
    let spawned = std::thread::Builder::new()
        .name(String::from("lrc-client-send"))
        .spawn(move || {
            let _ = writer.set_write_timeout(Some(Duration::from_secs(5)));
            loop {
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(payload) => {
                        if let Err(e) = writer.send(&payload) {
                            log::warn!("发送失败，结束发送线程: {e}");
                            break;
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

fn send(tx: &Sender<Vec<u8>>, payload: Vec<u8>) {
    // 发送线程退出（连接已断）时这里会失败，属于正常情况。
    let _ = tx.send(payload);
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
        auth_reason::SERVER_UNAVAILABLE => "被控端暂时无法采集画面（锁屏/桌面格式不支持/显示输出不可用），请稍后重试",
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
                    version: PROTO_VERSION,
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
            );
            if correct_target {
                let Ok((_w, mut reader, pending)) = result else {
                    panic!("authorized target rejected")
                };
                let (tx, _rx) = channel();
                assert!(matches!(
                    session_loop(&mut reader, &shared, &tx, &mut None, true, pending),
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
                version: PROTO_VERSION,
                width: 800,
                height: 600,
                rotation: 0,
                nonce_s: [4; 16],
            };
            conn.send(&Message::ServerHello(server_hello).encode())
                .unwrap();
            conn.recv(&mut buf).unwrap();
            assert!(matches!(Message::decode(&buf).unwrap(), Message::AuthRequest(_)));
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
            assert!(!client.supports(feature_bits::WINDOW_MODE), "桌面端暂不声明窗口模式");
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
        };
        let shared = Arc::new(Shared::new());
        let (writer, reader) = link::from_tcp(Conn::connect(&addr.to_string()).unwrap()).unwrap();
        let (writer, mut reader, pending) = handshake(
            writer,
            reader,
            &params,
            &shared,
            Some(Instant::now() + Duration::from_secs(3)),
            "tcp",
        )
        .expect("handshake");
        drop(writer);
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
            session_loop(&mut reader, &shared, &tx, &mut None, true, pending),
            SessionEnd::Ended
        ));
        server.join().unwrap();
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
        assert_eq!(auth_reason_text(auth_reason::RATE_LIMITED), "尝试过于频繁，被限流");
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
