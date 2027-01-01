//! 每条账号 WebSocket 独占一个目录登录。浏览器只收设备摘要和已鉴权的
//! v1 消息和 WebRTC 协商信息，不接触目录令牌、会话密钥或房间号。
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, RecvTimeoutError, SyncSender},
    Arc,
};
use std::thread;
use std::time::{Duration, Instant};

use lrc_directory::{
    display_name, DeviceStatus, DirectoryClient, DirectoryError, GatewayFallback, Grant, Report,
    RtcAnswer, Snapshot,
};
use lrc_proto::message::{Message as Lrc, MSG_SESSION_ENDED};
use lrc_proto::{
    feature_bits, frame_flags, input::input_kind, MSG_CURSOR_POS, MSG_HOST_CAPS, MSG_INPUT_EVENT,
    MSG_PONG, MSG_REQUEST_FULL, MSG_VIDEO_ACK, MSG_VIDEO_FRAME,
};
use lrc_transport::link::LinkWriter;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{local_ice, managed, ws};

const REFRESH: Duration = Duration::from_secs(8);
const MIN_REFRESH: Duration = Duration::from_secs(1);
// Native WebSocket pongs are independent of throttled page timers. The
// managed TCP host times out after 7s, sooner than a directory heartbeat.
const PROBE_INTERVAL: Duration = Duration::from_secs(2);

struct BrowserProbe {
    next: Instant,
    sequence: u64,
    pending: Option<[u8; 8]>,
    last_control: Instant,
}

impl BrowserProbe {
    fn new(now: Instant) -> Self {
        Self {
            next: now,
            sequence: 0,
            pending: None,
            last_control: now,
        }
    }

    fn issue(&mut self, now: Instant) -> [u8; 8] {
        self.next = now + PROBE_INTERVAL;
        self.sequence = self.sequence.wrapping_add(1);
        let challenge = self.sequence.to_be_bytes();
        self.pending = Some(challenge);
        challenge
    }

    fn needs_keepalive(&mut self, reply: &[u8], now: Instant) -> bool {
        if self
            .pending
            .as_ref()
            .is_none_or(|expected| expected != reply)
            || now >= self.next
        {
            return false;
        }
        self.pending = None;
        now.saturating_duration_since(self.last_control) >= PROBE_INTERVAL
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum Command {
    Login {
        account: String,
        password: String,
        #[serde(rename = "deviceId")]
        device_id: String,
    },
    Refresh {},
    Connect {
        target: String,
        offer: Option<String>,
    },
    RtcConnected {
        attempt: String,
    },
    RtcFailed {
        attempt: String,
    },
    RtcRetry {
        attempt: String,
        offer: String,
    },
    Disconnect {},
    Logout {},
}

fn parse_command(bytes: &[u8]) -> Option<Command> {
    if bytes.len() > 16 * 1024 {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

fn send(ws: &ws::Writer, value: Value) -> io::Result<()> {
    ws.send(1, value.to_string().as_bytes())
}

fn error(ws: &ws::Writer, text: &str, fatal: bool) -> io::Result<()> {
    send(ws, json!({"type":"error","message":text,"fatal":fatal}))
}

fn device_list(snapshot: &Snapshot, own_id: &str) -> Value {
    let list: Vec<_> = snapshot
        .devices
        .iter()
        .filter(|d| d.id != own_id)
        .map(|d| {
            let status = match d.status {
                DeviceStatus::Available => "available",
                DeviceStatus::Busy => "busy",
                DeviceStatus::Disabled => "disabled",
                DeviceStatus::Preparing => "preparing",
                DeviceStatus::Offline => "offline",
            };
            json!({"id":d.id,"name":display_name(&d.id,&d.name,&snapshot.devices),"status":status})
        })
        .collect();
    json!({"type":"devices","devices":list})
}

// 一个浏览器二进制帧对应一条带小端长度前缀的 v1 消息。链路层自行分帧，
// 不允许浏览器在身份验证后再次发送握手或更改协议版本。
fn outbound(data: &[u8]) -> Option<&[u8]> {
    let len = u32::from_le_bytes(data.get(..4)?.try_into().ok()?) as usize;
    let payload = &data[4..];
    if len != payload.len() {
        return None;
    }
    match Lrc::decode(payload).ok()? {
        Lrc::ClientCaps(_)
        | Lrc::VideoAck(_)
        | Lrc::Input(_)
        | Lrc::RequestFull
        | Lrc::SelectDisplay(_)
        | Lrc::SelectWindow(_)
        | Lrc::FrameRate(_)
        | Lrc::Clipboard(_)
        | Lrc::Ping(_)
        | Lrc::Pong(_)
        | Lrc::TextCommit(_)
        | Lrc::WindowKey(_) => Some(payload),
        _ => None,
    }
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(4 + payload.len());
    result.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    result.extend_from_slice(payload);
    result
}

enum Event {
    Browser(ws::Message),
    Closed,
    Snapshot(Instant, Result<Snapshot, DirectoryError>),
    Answer(
        String,
        String,
        Result<RtcAnswer, DirectoryError>,
        Option<local_ice::LocalPath>,
    ),
    Ready(String, Result<managed::Connected, String>),
    Ended(String),
}

enum RtcPhase {
    Offering,
    Negotiating(Instant),
    Direct,
}

struct DirectAttempt {
    grant: Grant,
    // WebSocket-local generation, independent of the directory session ID.
    attempt: String,
    phase: RtcPhase,
    retried: bool,
    local_path: Option<local_ice::LocalPath>,
}

// Log counts only. An SDP may contain local addresses and ICE credentials.
fn ice_counts(sdp: &str) -> (usize, usize) {
    let (mut host, mut mapped) = (0, 0);
    for candidate in sdp.lines().filter(|line| line.starts_with("a=candidate:")) {
        match candidate.split_ascii_whitespace().nth(7) {
            Some("host") => host += 1,
            Some("srflx") => mapped += 1,
            _ => {}
        }
    }
    (host, mapped)
}

fn mapped_ips(sdp: &str) -> impl Iterator<Item = std::net::IpAddr> + '_ {
    sdp.lines().filter_map(|line| {
        let mut fields = line.strip_prefix("a=candidate:")?.split_ascii_whitespace();
        let address = fields.nth(4)?;
        if fields.nth(1)? != "typ" || fields.next()? != "srflx" {
            return None;
        }
        address.parse().ok()
    })
}

// Only expose whether two STUN mappings share an IP. A shared address
// alone does not tell us whether the users share a LAN or a VPN.
fn shared_egress(offer: &str, answer: &str) -> Option<bool> {
    let peer: Vec<_> = mapped_ips(answer).collect();
    let mut browser = mapped_ips(offer).peekable();
    if peer.is_empty() || browser.peek().is_none() {
        return None;
    }
    Some(browser.any(|ip| peer.contains(&ip)))
}

impl DirectAttempt {
    fn can_retry(&self, attempt: &str) -> bool {
        !self.retried
            && self.attempt == attempt
            && matches!(self.phase, RtcPhase::Negotiating(until) if Instant::now() < until)
    }

    fn send_offer(
        &self,
        client: &DirectoryClient,
        token: &str,
        mut offer: String,
        reply: SyncSender<Event>,
    ) {
        let (client, token) = (client.clone(), token.to_owned());
        let (id, attempt, retry) = (self.grant.id.clone(), self.attempt.clone(), self.retried);
        thread::spawn(move || {
            let original = offer.clone();
            let pending = if retry {
                local_ice::Pending::prepare(&mut offer)
            } else {
                None
            };
            let mut result = client.rtc_offer(&token, &id, &offer, retry);
            let mut local_path = None;
            if let Ok(answer) = &mut result {
                if !answer.sdp.is_empty() {
                    let (bh, bs) = ice_counts(&original);
                    let (ph, ps) = ice_counts(&answer.sdp);
                    let legacy = answer.legacy_helper;
                    let shared = match shared_egress(&original, &answer.sdp) {
                        Some(true) => "yes",
                        Some(false) => "no",
                        None => "unknown",
                    };
                    log::info!("WebRTC ICE retry={retry} legacy_helper={legacy} shared_egress={shared} browser_host={bh} browser_srflx={bs} peer_host={ph} peer_srflx={ps}");
                    local_path = pending.and_then(|p| p.attach(&mut answer.sdp));
                }
            }
            let _ = reply.send(Event::Answer(id, attempt, result, local_path));
        });
    }
}

// Only count successfully forwarded messages. Never log input values, screen
// content, session IDs or addresses. Direct WebRTC media bypasses the gateway.
#[derive(Default)]
struct Controls {
    actions: AtomicU64,
    requests: AtomicU64,
    acks: AtomicU64,
}

impl Controls {
    fn sent(&self, data: &[u8]) {
        let counter = match data {
            [MSG_INPUT_EVENT, kind, ..] if *kind != input_kind::MOUSE_MOVE => &self.actions,
            [MSG_REQUEST_FULL] => &self.requests,
            [MSG_VIDEO_ACK, ..] => &self.acks,
            _ => return,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct PictureStats {
    last: Option<(u32, Instant)>,
    frames: u64,
    full: u64,
    pongs: u64,
    cursors: u64,
}

impl PictureStats {
    fn forwarded(&mut self, data: &[u8]) {
        match data {
            // V1 splits a picture into multiple messages sharing the sequence.
            // Read only the fixed prefix, without parsing every tile twice.
            [MSG_VIDEO_FRAME, a, b, c, d, flags, ..] if data.len() >= 18 => {
                let seq = u32::from_le_bytes([*a, *b, *c, *d]);
                if self.last.is_none_or(|(previous, _)| previous != seq) {
                    self.frames += 1;
                    self.full += u64::from(flags & frame_flags::FULL != 0);
                    self.last = Some((seq, Instant::now()));
                }
            }
            [MSG_PONG, ..] => self.pongs += 1,
            [MSG_CURSOR_POS, ..] => self.cursors += 1,
            [MSG_HOST_CAPS, ..] => {
                if let Ok(Lrc::HostCaps(caps)) = Lrc::decode(data) {
                    log::info!(
                        "Web 被控端 fresh_full={} view_only={}",
                        caps.features & feature_bits::FRESH_FULL != 0,
                        caps.features & feature_bits::VIEW_ONLY != 0
                    );
                }
            }
            _ => {}
        }
    }

    fn report(&self, path: &str, controls: &Controls) {
        let age = self
            .last
            .map_or(-1, |(_, at)| at.elapsed().as_millis() as i64);
        log::info!("Web 画面 path={path} frames={} full={} last_frame_ms={age} pongs={} cursors={} actions={} requests={} acks={}",
            self.frames, self.full, self.pongs, self.cursors,
            controls.actions.load(Ordering::Relaxed), controls.requests.load(Ordering::Relaxed),
            controls.acks.load(Ordering::Relaxed));
    }
}

struct Session {
    id: String,
    allocated: Instant,
    rtc: Option<DirectAttempt>,
    link: Option<LinkWriter>,
    controls: Arc<Controls>,
    stop: Arc<AtomicBool>,
    down: Option<thread::JoinHandle<()>>,
}

impl Session {
    fn negotiation_deadline(&self) -> Option<Instant> {
        match &self.rtc.as_ref()?.phase {
            RtcPhase::Negotiating(until) => Some(*until),
            _ => None,
        }
    }

    fn current_attempt(&self, attempt: &str) -> bool {
        self.rtc
            .as_ref()
            .is_some_and(|rtc| rtc.attempt == attempt && !matches!(rtc.phase, RtcPhase::Offering))
    }

    fn connect_gateway(
        &self,
        grant: Grant,
        client: &DirectoryClient,
        token: &str,
        cancel_rtc: bool,
        reply: SyncSender<Event>,
    ) {
        let stop = self.stop.clone();
        let (client, token) = (client.clone(), token.to_owned());
        thread::spawn(move || {
            let connect = || {
                let local = managed::LocalHost::for_grant(&grant);
                if cancel_rtc || local.is_some() {
                    // The controller must still own this grant. Never allocate a
                    // new session automatically after the target has ended it.
                    let until = Instant::now() + Duration::from_secs(7);
                    let fallback = |want_local| {
                        if stop.load(Ordering::Acquire) {
                            return Err("连接已取消".to_owned());
                        }
                        client
                            .rtc_fallback(&token, &grant.id, want_local)
                            .map_err(|_| "远端会话已结束或目录不可用，请重新连接".to_owned())
                    };
                    loop {
                        match fallback(local.is_some())? {
                            GatewayFallback::Draining if Instant::now() < until => {
                                thread::sleep(Duration::from_millis(350));
                            }
                            GatewayFallback::Draining => {
                                return Err("被控端尚未释放连接，请重试".into())
                            }
                            GatewayFallback::Udp => break,
                            GatewayFallback::LocalTcp => {
                                let host = local.as_ref().ok_or("网关未配置本机受管端口")?;
                                if let Some(link) = host.connect(&grant, &stop)? {
                                    return Ok(link);
                                }
                                log::info!("网关本机受管连接不可用，尝试 UDP 直连");
                                // Reject late TCP activation before trying UDP.
                                if fallback(false)? != GatewayFallback::Udp {
                                    return Err("本机连接尚未释放，请重试".into());
                                }
                                break;
                            }
                        }
                    }
                }
                managed::connect(&grant, &stop)
            };
            let result = connect();
            if !stop.load(Ordering::Acquire) {
                let _ = reply.send(Event::Ready(grant.id, result));
            }
        });
    }

    fn start(
        &mut self,
        connected: managed::Connected,
        ws: ws::Writer,
        tx: SyncSender<Event>,
    ) -> io::Result<()> {
        let managed::Connected {
            mut reader,
            writer,
            hello,
            auth,
            path,
        } = connected;
        send(
            &ws,
            json!({"type":"connected","width":hello.width,"height":hello.height,
            "version": hello.version, "rotation":hello.rotation, "path":path}),
        )?;
        ws.send_binary(&frame(&auth))?;
        let done = self.stop.clone();
        let id = self.id.clone();
        self.link = Some(writer);
        let controls = self.controls.clone();
        self.down = Some(thread::spawn(move || {
            let mut buf = Vec::new();
            let mut current = path.as_str();
            log::info!("Web 账号会话已建立 path={current}");
            let mut report = Instant::now();
            let mut pictures = PictureStats::default();
            while !done.load(Ordering::Acquire) {
                let result = reader.recv_timeout(&mut buf, Duration::from_millis(100));
                let active = managed::web_path(reader.path());
                if current != active {
                    log::info!("Web 账号会话链路切换 {current} → {active}");
                    current = active;
                    if send(&ws, json!({"type":"path","path":current})).is_err() {
                        break;
                    }
                }
                if report.elapsed() >= Duration::from_secs(10) {
                    report = Instant::now();
                    pictures.report(current, &controls);
                    if let Some(s) = reader.udp_stats() {
                        log::info!("Web 账号链路 path={current} rtt_ms={:.1} pending={} rx_fragments={} nacks={}",
                            s.rtt_ms, s.pending, s.recv_frags, s.nacks_sent);
                    }
                }
                match result {
                    Ok(None) => continue,
                    Ok(Some(_)) if buf.first() != Some(&MSG_SESSION_ENDED) => {
                        if let Err(e) = ws.send_binary(&frame(&buf)) {
                            log::info!("Web 画面写入结束 kind={:?}", e.kind());
                            break;
                        }
                        pictures.forwarded(&buf);
                    }
                    _ => break,
                }
            }
            pictures.report(current, &controls);
            log::info!("Web 账号会话结束 path={current}");
            // 队列满时也要允许 owner 取消并 join 下行线程。
            let mut event = Event::Ended(id);
            while !done.load(Ordering::Acquire) {
                match tx.try_send(event) {
                    Err(mpsc::TrySendError::Full(e)) => {
                        event = e;
                        thread::sleep(Duration::from_millis(5));
                    }
                    _ => break,
                }
            }
        }));
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(link) = self.link.take() {
            link.shutdown();
        }
        if let Some(thread) = self.down.take() {
            let _ = thread.join();
        }
    }
}

struct Account<'a> {
    client: &'a DirectoryClient,
    token: String,
    own_id: String,
    session: Option<Session>,
    socket: &'a ws::Writer,
}

impl Drop for Account<'_> {
    fn drop(&mut self) {
        self.session.take();
        // 目录 logout 同时回收此控制端的会话，浏览器异常退出也走这里。
        let _ = self.client.logout(&self.token);
    }
}

impl Account<'_> {
    fn fallback(&mut self, reply: SyncSender<Event>) -> io::Result<()> {
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        let Some(rtc) = session.rtc.take() else {
            return Ok(());
        };
        let cancel = rtc.retried || !matches!(rtc.phase, RtcPhase::Offering);
        send(self.socket, json!({"type":"fallback"}))?;
        log::info!("WebRTC 未建立或已断开，尝试通过网关连接");
        session.connect_gateway(rtc.grant, self.client, &self.token, cancel, reply);
        Ok(())
    }

    fn finish(&mut self, why: &str) -> io::Result<()> {
        if let Some(session) = self.session.take() {
            let id = session.id.clone();
            drop(session); // 等上一台设备的下行完全停止，再允许切换。
            let _ = self.client.end(&self.token, &id);
        }
        send(self.socket, json!({"type":"ended","message":why}))
    }

    fn run(&mut self, mut reader: ws::Reader) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(32);
        let input = tx.clone();
        thread::spawn(move || {
            loop {
                let message = match reader.read_message() {
                    Ok(Some(ws::Message::Close(detail))) => {
                        log::info!("Web 浏览器关闭 code={}", detail.map_or(0, |(code, _)| code));
                        break;
                    }
                    Ok(Some(message)) => message,
                    Ok(None) => break,
                    Err(e) => {
                        log::info!("Web 账号连接读取结束 kind={:?}", e.kind());
                        break;
                    }
                };
                if input.send(Event::Browser(message)).is_err() {
                    break;
                }
            }
            let _ = input.send(Event::Closed);
        });
        let mut devices = Snapshot::default();
        let mut next = Instant::now();
        let mut last_request = None;
        let mut outstanding = false;
        let mut failures = 0;
        let mut generation = 0u64;
        let mut probe = BrowserProbe::new(Instant::now());
        loop {
            let now = Instant::now();
            if now >= probe.next {
                self.socket.send(9, &probe.issue(now))?;
                // Older WebRTC helpers rely on page pings. A network event
                // can still wake a hidden page whose timers have been throttled.
                if self
                    .session
                    .as_ref()
                    .and_then(|s| s.rtc.as_ref())
                    .is_some_and(|rtc| matches!(rtc.phase, RtcPhase::Direct))
                {
                    send(self.socket, json!({"type":"pulse"}))?;
                }
            }
            if !outstanding && Instant::now() >= next {
                outstanding = true;
                let started = Instant::now();
                last_request = Some(started);
                next = started + REFRESH;
                let (client, token, reply) = (self.client.clone(), self.token.clone(), tx.clone());
                // curl/WinHTTP 可能阻塞，不让心跳暂停鼠标、键盘或视频 ACK。
                thread::spawn(move || {
                    let snapshot = client.heartbeat(&token, &Report::default());
                    let _ = reply.send(Event::Snapshot(started, snapshot));
                });
            }
            let mut wait = if outstanding {
                REFRESH
            } else {
                next.saturating_duration_since(Instant::now())
            };
            if let Some(until) = self
                .session
                .as_ref()
                .and_then(Session::negotiation_deadline)
            {
                let remaining = until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    self.fallback(tx.clone())?;
                    continue;
                }
                wait = wait.min(remaining);
            }
            wait = wait.min(probe.next.saturating_duration_since(Instant::now()));
            let event = match rx.recv_timeout(wait) {
                Ok(e) => e,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            match event {
                Event::Closed => break,
                Event::Browser(ws::Message::Ping(bytes)) => self.socket.send_pong(&bytes)?,
                Event::Browser(ws::Message::Pong(bytes)) => {
                    let now = Instant::now();
                    if probe.needs_keepalive(&bytes, now) {
                        if let Some(writer) = self.session.as_mut().and_then(|s| s.link.as_mut()) {
                            // A zero timestamp cannot be mistaken for a browser RTT sample.
                            // Forward its reply as usual to preserve cumulative byte ACKs.
                            if writer
                                .send(&Lrc::Ping(lrc_proto::Ping { ts_ms: 0 }).encode())
                                .is_err()
                            {
                                self.finish("与设备的连接已中断")?;
                                next = now;
                            } else {
                                probe.last_control = now;
                            }
                        }
                    }
                }
                Event::Browser(ws::Message::Binary(data)) => {
                    if let Some(Session {
                        link: Some(writer),
                        controls,
                        ..
                    }) = self.session.as_mut()
                    {
                        let Some(payload) = outbound(&data) else {
                            return error(self.socket, "无效的控制消息", true);
                        };
                        if writer.send(payload).is_ok() {
                            probe.last_control = Instant::now();
                            controls.sent(payload);
                        } else {
                            self.finish("与设备的连接已中断")?;
                            next = Instant::now();
                        }
                    }
                }
                Event::Browser(ws::Message::Text(raw)) => match parse_command(&raw) {
                    Some(Command::Refresh {}) => {
                        if !outstanding {
                            next = last_request.unwrap_or_else(Instant::now) + MIN_REFRESH;
                        }
                    }
                    Some(Command::Logout {}) => break,
                    Some(Command::Disconnect {}) => {
                        if self.session.is_none() {
                            continue;
                        }
                        self.finish("")?;
                        next = Instant::now();
                    }
                    Some(Command::RtcConnected { attempt }) => {
                        if let Some(session) = self
                            .session
                            .as_mut()
                            .filter(|s| s.current_attempt(&attempt))
                        {
                            if let Some(rtc) = &mut session.rtc {
                                rtc.phase = RtcPhase::Direct;
                                let local = rtc
                                    .local_path
                                    .as_ref()
                                    .is_some_and(local_ice::LocalPath::used);
                                log::info!("Web 账号会话已建立 path=webrtc local_ice={local}");
                                if local {
                                    send(
                                        self.socket,
                                        json!({"type":"path","path":"webrtc","localIce":true}),
                                    )?;
                                }
                            }
                        }
                    }
                    Some(Command::RtcFailed { attempt }) => {
                        if self
                            .session
                            .as_ref()
                            .is_some_and(|s| s.current_attempt(&attempt))
                        {
                            self.fallback(tx.clone())?;
                        }
                    }
                    Some(Command::RtcRetry { attempt, offer }) => {
                        let Some(rtc) = self
                            .session
                            .as_mut()
                            .and_then(|s| s.rtc.as_mut())
                            .filter(|rtc| rtc.can_retry(&attempt))
                        else {
                            // Ignore stale, duplicate and post-connect retries.
                            continue;
                        };
                        if offer.is_empty() || offer.len() > 12 * 1024 {
                            self.fallback(tx.clone())?;
                            continue;
                        }
                        generation += 1;
                        rtc.attempt = generation.to_string();
                        rtc.phase = RtcPhase::Offering;
                        rtc.retried = true;
                        log::info!("WebRTC 首次协商未连通，使用原授权重试一次");
                        rtc.send_offer(self.client, &self.token, offer, tx.clone());
                    }
                    Some(Command::Connect { target, offer }) if self.session.is_none() => {
                        let available = devices.devices.iter().any(|d| {
                            d.id == target
                                && d.id != self.own_id
                                && d.status == DeviceStatus::Available
                        });
                        if !available {
                            error(self.socket, "设备当前不可连接，请刷新列表", false)?;
                            continue;
                        }
                        let grant = match self.client.allocate(&self.token, &target) {
                            Ok(g) if g.target_id == target && g.controller_id == self.own_id => g,
                            Ok(_) => return error(self.socket, "会话授权与所选设备不符", true),
                            Err(DirectoryError::Unauthorized) => {
                                return error(self.socket, "登录已失效，请重新登录", true)
                            }
                            Err(e) => {
                                error(self.socket, &e.to_string(), false)?;
                                next = Instant::now();
                                continue;
                            }
                        };
                        let id = grant.id.clone();
                        let mut session = Session {
                            id: id.clone(),
                            allocated: Instant::now(),
                            rtc: None,
                            link: None,
                            controls: Arc::default(),
                            stop: Arc::new(AtomicBool::new(false)),
                            down: None,
                        };
                        let requested = offer.is_some();
                        if let Some(sdp) = offer.filter(|s| !s.is_empty() && s.len() <= 12 * 1024) {
                            generation += 1;
                            let rtc = DirectAttempt {
                                grant,
                                attempt: generation.to_string(),
                                phase: RtcPhase::Offering,
                                retried: false,
                                local_path: None,
                            };
                            rtc.send_offer(self.client, &self.token, sdp, tx.clone());
                            session.rtc = Some(rtc);
                        } else {
                            if requested {
                                send(self.socket, json!({"type":"fallback"}))?;
                            }
                            session.connect_gateway(
                                grant,
                                self.client,
                                &self.token,
                                false,
                                tx.clone(),
                            );
                        }
                        self.session = Some(session);
                    }
                    _ => return error(self.socket, "账号操作顺序无效，请重新登录", true),
                },
                Event::Browser(_) => (),
                Event::Answer(id, attempt, result, local_path) => {
                    let Some(rtc) = self
                        .session
                        .as_mut()
                        .filter(|s| s.id == id)
                        .and_then(|s| s.rtc.as_mut())
                        .filter(|rtc| {
                            rtc.attempt == attempt && matches!(rtc.phase, RtcPhase::Offering)
                        })
                    else {
                        continue;
                    };
                    match result {
                        Ok(answer) if !answer.sdp.is_empty() && answer.sdp.len() <= 12 * 1024 => {
                            rtc.local_path = local_path;
                            // Allow 4.5s of checks plus 2.4s to gather a new offer and
                            // some time for a mobile browser's signaling round trip.
                            rtc.phase =
                                RtcPhase::Negotiating(Instant::now() + Duration::from_secs(8));
                            send(
                                self.socket,
                                json!({"type":"rtcanswer","answer":answer.sdp,"attempt":rtc.attempt,
                                    "legacyHelper":answer.legacy_helper}),
                            )?;
                        }
                        Err(DirectoryError::Unauthorized) => {
                            return error(self.socket, "登录已失效，请重新登录", true)
                        }
                        _ => {
                            log::info!("WebRTC 无应答，目标未就绪、版本不支持或信令不可用");
                            self.fallback(tx.clone())?;
                        }
                    }
                }
                Event::Ready(id, result) => {
                    let Some(session) = self.session.as_mut().filter(|s| s.id == id) else {
                        continue;
                    };
                    match result {
                        Ok(connected) => {
                            probe.pending = None;
                            probe.last_control = Instant::now();
                            session.start(connected, self.socket.clone(), tx.clone())?
                        }
                        Err(why) => {
                            self.finish(&why)?;
                            next = Instant::now();
                        }
                    }
                }
                Event::Ended(id) => {
                    if self.session.as_ref().is_some_and(|s| s.id == id) {
                        self.finish("远端已结束会话或连接中断")?;
                        next = Instant::now();
                    }
                }
                Event::Snapshot(started, result) => {
                    outstanding = false;
                    match result {
                        Ok(snapshot) => {
                            failures = 0;
                            devices = snapshot;
                            if self.session.as_ref().is_some_and(|s| {
                                started >= s.allocated
                                    && !devices
                                        .sessions
                                        .iter()
                                        .any(|v| v.id == s.id && v.controller_id == self.own_id)
                            }) {
                                self.finish("会话已结束")?;
                            }
                            if self.session.is_none() {
                                send(self.socket, device_list(&devices, &self.own_id))?;
                            }
                        }
                        Err(DirectoryError::Unauthorized) => {
                            return error(self.socket, "登录已失效，请重新登录", true)
                        }
                        Err(_) => {
                            failures += 1;
                            if failures >= 3 || devices.updated_at == 0 {
                                return error(
                                    self.socket,
                                    "暂时无法连接账号目录，请稍后再试",
                                    true,
                                );
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn authenticate(
    mut reader: ws::Reader,
    stream: &TcpStream,
    ws: &ws::Writer,
    client: &DirectoryClient,
) -> io::Result<()> {
    let Some(ws::Message::Text(raw)) = reader.read_message()? else {
        return error(ws, "请先登录账号", true);
    };
    let Some(Command::Login {
        account,
        password,
        device_id,
    }) = parse_command(&raw)
    else {
        return error(ws, "登录信息格式无效", true);
    };
    drop(raw);
    if device_id.len() != 32
        || !device_id.bytes().all(|c| c.is_ascii_hexdigit())
        || password.is_empty()
        || password.len() > 2048
        || account.trim().is_empty()
        || account.chars().count() > 128
    {
        return error(ws, "账号、密码或浏览器设备标识无效", true);
    }
    let own_id = format!("web-{}", device_id.to_ascii_lowercase());
    let login = client.login(account.trim(), &password, &own_id, "Web 浏览器");
    drop(password);
    let login = match login {
        Ok(login) => login,
        Err(e) => return error(ws, &e.to_string(), true),
    };
    let mut account = Account {
        client,
        token: login.token,
        own_id,
        session: None,
        socket: ws,
    };
    stream.set_read_timeout(Some(Duration::from_secs(45)))?;
    log::debug!("Web 账号登录成功");
    account.run(reader)
}

pub(crate) fn serve(
    stream: TcpStream,
    initial: Vec<u8>,
    client: &DirectoryClient,
) -> io::Result<()> {
    let writer = ws::Writer::new(stream.try_clone()?);
    let reader = ws::Reader::new(stream.try_clone()?, initial);
    let result = authenticate(reader, &stream, &writer, client);
    let _ = writer.send_close(1000, "bye");
    let _ = stream.shutdown(Shutdown::Both);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_directory::Device;

    #[test]
    fn devices_exclude_self_and_only_expose_picker_fields() {
        let make = |id: &str, status| Device {
            name: "办公室".into(),
            id: id.into(),
            status,
            last_seen: 8422,
            room: 7331,
        };
        let snapshot = Snapshot {
            devices: vec![
                make("web-012345", DeviceStatus::Disabled),
                make("windows-000001", DeviceStatus::Available),
                make("linux-000002", DeviceStatus::Busy),
                make("offline-000003", DeviceStatus::Offline),
                make("disabled-000004", DeviceStatus::Disabled),
                make("starting-000005", DeviceStatus::Preparing),
            ],
            ..Snapshot::default()
        };
        let message = device_list(&snapshot, "web-012345");
        let devices = message["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 5);
        assert_ne!(devices[0]["name"], devices[1]["name"]);
        for (d, status) in
            devices
                .iter()
                .zip(["available", "busy", "offline", "disabled", "preparing"])
        {
            assert_eq!(d["status"], status);
            assert_ne!(d["id"], "web-012345");
            assert_eq!(d.as_object().unwrap().len(), 3);
            assert!(d.get("room").is_none());
        }
    }

    #[test]
    fn browser_commands_cannot_select_network_addresses_or_inject_directory_tokens() {
        assert!(
            matches!(parse_command(br#"{"type":"connect","target":"desktop-1"}"#),
            Some(Command::Connect{target, offer: None}) if target=="desktop-1")
        );
        assert!(
            parse_command(br#"{"type":"connect","target":"x","host":"127.0.0.1:80"}"#).is_none()
        );
        assert!(parse_command(br#"{"type":"refresh","token":"injected"}"#).is_none());
        assert!(parse_command(&vec![b'x'; 16 * 1024 + 1]).is_none());
    }

    #[test]
    fn host_keepalive_requires_a_fresh_unique_pong_and_a_quiet_controller() {
        let start = Instant::now();
        let mut probe = BrowserProbe::new(start);
        let first = probe.issue(start);
        assert!(!probe.needs_keepalive(&first, start));
        let now = start + PROBE_INTERVAL;
        let second = probe.issue(now);
        assert!(!probe.needs_keepalive(&first, now));
        assert!(probe.needs_keepalive(&second, now));
        assert!(!probe.needs_keepalive(&second, now));
        let now = now + PROBE_INTERVAL;
        let third = probe.issue(now);
        assert!(!probe.needs_keepalive(&third, now + PROBE_INTERVAL));
        let now = now + PROBE_INTERVAL;
        let fourth = probe.issue(now);
        probe.last_control = now;
        assert!(!probe.needs_keepalive(&fourth, now + Duration::from_millis(1)));
    }

    #[test]
    fn picture_counts_ignore_heartbeats_and_deduplicate_split_frames() {
        let mut stats = PictureStats::default();
        let picture = |seq, flags| {
            Lrc::VideoFrame(lrc_proto::VideoFrame {
                seq,
                flags,
                base_seq: 0,
                block_size: 64,
                blocks_x: 30,
                blocks_y: 17,
                entries: vec![lrc_proto::BlockEntry {
                    idx: 0,
                    codec: 1,
                    data: &[1],
                }],
            })
            .encode()
        };
        stats.forwarded(&picture(u32::MAX, frame_flags::FULL));
        stats.forwarded(&picture(u32::MAX, 0));
        stats.forwarded(&[MSG_PONG]);
        stats.forwarded(&[MSG_CURSOR_POS]);
        stats.forwarded(&picture(0, 0));
        assert_eq!(
            (stats.frames, stats.full, stats.pongs, stats.cursors),
            (2, 1, 1, 1)
        );
        let controls = Controls::default();
        controls.sent(&[MSG_INPUT_EVENT, input_kind::MOUSE_MOVE]);
        controls.sent(&[MSG_INPUT_EVENT, input_kind::MOUSE_BUTTON]);
        controls.sent(&[MSG_VIDEO_ACK]);
        controls.sent(&[MSG_REQUEST_FULL]);
        assert_eq!(controls.actions.load(Ordering::Relaxed), 1);
        assert_eq!(controls.acks.load(Ordering::Relaxed), 1);
        assert_eq!(controls.requests.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn compares_only_mapped_ips_and_treats_missing_addresses_as_unknown() {
        let a = "a=candidate:a 1 udp 1 192.0.2.10 1000 typ srflx\r\n";
        let b = "a=candidate:b 1 udp 1 192.0.2.10 2000 typ srflx\r\n";
        let c = "a=candidate:c 1 udp 1 192.0.2.20 1000 typ srflx\r\n";
        assert_eq!(shared_egress(a, &format!("{c}{b}")), Some(true));
        assert_eq!(shared_egress(a, c), Some(false));
        assert_eq!(shared_egress(a, &b.replace("srflx", "host")), None);
        assert_eq!(shared_egress("", b), None);
    }

    #[test]
    fn retries_only_the_current_unexpired_negotiation_once() {
        assert!(matches!(
            parse_command(br#"{"type":"rtcretry","attempt":"12","offer":"v=0"}"#),
            Some(Command::RtcRetry { attempt, offer }) if attempt == "12" && offer == "v=0"
        ));
        assert!(parse_command(
            br#"{"type":"rtcretry","attempt":"12","offer":"v=0","target":"other"}"#
        )
        .is_none());
        let mut rtc = DirectAttempt {
            grant: Grant {
                id: "00".repeat(16),
                secret: String::new(),
                controller_id: "web".into(),
                target_id: "target".into(),
                target_name: "local".into(),
                signal: String::new(),
                room: 1,
                tcp: None,
                tunnel: None,
                ttl_secs: 30,
            },
            attempt: "12".into(),
            phase: RtcPhase::Offering,
            retried: false,
            local_path: None,
        };
        assert!(!rtc.can_retry("12"));
        rtc.phase = RtcPhase::Direct;
        assert!(!rtc.can_retry("12"));
        rtc.phase = RtcPhase::Negotiating(Instant::now());
        assert!(!rtc.can_retry("12"));
        rtc.phase = RtcPhase::Negotiating(Instant::now() + Duration::from_secs(7));
        assert!(!rtc.can_retry("11"));
        assert!(rtc.can_retry("12"));
        rtc.retried = true;
        assert!(!rtc.can_retry("12"));
    }

    #[test]
    fn v1_bridge_only_forwards_one_framed_controller_message() {
        let payload = Lrc::RequestFull.encode();
        let bytes = frame(&payload);
        assert_eq!(outbound(&bytes), Some(payload.as_slice()));
        assert!(outbound(&bytes[..3]).is_none());
        assert!(outbound(&[bytes.clone(), bytes].concat()).is_none());
        assert!(outbound(&frame(&Lrc::SessionEnded.encode())).is_none());
        assert!(outbound(&frame(&Lrc::HostProof([0; 32]).encode())).is_none());
    }
}
