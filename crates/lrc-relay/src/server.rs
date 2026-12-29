//! relay 服务端：房间登记 + 地址交换 + UDP 中继转发。
//!
//! 单线程 `recv_from` 循环就够（自用场景 1–2 个房间）。
//! 关键点：
//! - 每个 peer 分配一个 `tag`，`tag -> addr`、`addr -> room` 双向索引；
//! - `RELAY_OUT{dst_tag}`：dst_tag != 0 走 tag 精确路由；**dst_tag == 0 表示"同房间另一端"**，
//!   按发送方的房间找对端（协议表里 PEER_WANTS/CONNECT_OK 都不带对方 tag，所以两个方向都用 0）；
//! - 房间 `last_seen` 超过 `room_ttl` 就清掉，client 再来会收到 `ROOM_EMPTY`。

use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::{RelayMsg, Room, T_CONNECT, T_KEEPALIVE, T_REGISTER, T_RELAY_OUT};

/// 服务端配置。
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// 监听地址
    pub bind: SocketAddr,
    /// 房间空闲多久算过期
    pub room_ttl: Duration,
    /// 最多同时存在多少个房间
    pub max_rooms: usize,
    /// --stats 打印间隔（None = 关闭）
    pub stats_interval: Option<Duration>,
    /// 每个包打一行日志
    pub verbose: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([0, 0, 0, 0], crate::DEFAULT_RELAY_PORT)),
            room_ttl: Duration::from_secs(60),
            max_rooms: 64,
            stats_interval: Some(Duration::from_secs(5)),
            verbose: false,
        }
    }
}

#[derive(Debug)]
struct RoomState {
    host: Option<SocketAddr>,
    host_tag: u32,
    client: Option<SocketAddr>,
    client_tag: u32,
    last_seen: Instant,
    /// Replay a missed PEER_WANTS only while pairing is pending. Traffic from
    /// an established session must not re-arm it on the next host registration.
    pending_client_seen: Option<Instant>,
}

impl RoomState {
    fn new() -> Self {
        Self {
            host: None,
            host_tag: 0,
            client: None,
            client_tag: 0,
            last_seen: Instant::now(),
            pending_client_seen: None,
        }
    }
}

/// relay 服务端。
/// 客户端最后一次发包距今超过这个时长，就认为它已经放弃，不再给 host 补发 PeerWants。
const GHOST_CLIENT_TTL: Duration = Duration::from_secs(8);

pub struct Server {
    sock: UdpSocket,
    cfg: ServerConfig,
    rooms: HashMap<Room, RoomState>,
    /// tag -> 地址
    tag_addr: HashMap<u32, SocketAddr>,
    /// 地址 -> (房间, tag)
    addr_info: HashMap<SocketAddr, (Room, u32)>,
    next_tag: u32,
    /// 中转统计
    pub relayed_bytes: u64,
    pub relayed_pkts: u64,
    last_stats: Instant,
    stun_window: Instant,
    stun_replies: u32,
}

impl Server {
    /// 绑定端口（`cfg.bind` 的端口可以传 0，测试用）。
    pub fn bind(cfg: ServerConfig) -> io::Result<Self> {
        let sock = UdpSocket::bind(cfg.bind)?;
        sock.set_read_timeout(Some(Duration::from_millis(200)))?;
        Ok(Self {
            sock,
            cfg,
            rooms: HashMap::new(),
            tag_addr: HashMap::new(),
            addr_info: HashMap::new(),
            next_tag: 1,
            relayed_bytes: 0,
            relayed_pkts: 0,
            last_stats: Instant::now(),
            stun_window: Instant::now(),
            stun_replies: 0,
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.sock.local_addr()
    }

    fn alloc_tag(&mut self) -> u32 {
        let t = self.next_tag;
        self.next_tag = self.next_tag.wrapping_add(1).max(1);
        t
    }

    fn send_msg(&self, msg: &RelayMsg, to: SocketAddr) {
        let buf = msg.encode();
        if let Err(e) = self.sock.send_to(&buf, to) {
            log::warn!("relay: 发给 {to} 失败: {e}");
        }
    }

    /// 找"同房间里除去 sender 的另一端"。
    fn room_other(&self, room: Room, sender: SocketAddr) -> Option<(SocketAddr, u32)> {
        let st = self.rooms.get(&room)?;
        if Some(sender) == st.host {
            st.client.map(|a| (a, st.client_tag))
        } else if Some(sender) == st.client {
            st.host.map(|a| (a, st.host_tag))
        } else {
            None
        }
    }

    fn handle(&mut self, buf: &[u8], from: SocketAddr) {
        // STUN Binding and the existing room protocol share the public UDP port.
        // No registration, state allocation or room keepalive for ICE discovery.
        if buf.first() == Some(&0) {
            if self.stun_window.elapsed() >= Duration::from_secs(1) {
                self.stun_window = Instant::now();
                self.stun_replies = 0;
            }
            if self.stun_replies < 128 {
                if let Some(reply) = binding_reply(buf, from) {
                    self.stun_replies += 1;
                    let _ = self.sock.send_to(&reply, from);
                }
            }
            return;
        }
        if buf.len() == 1 && buf[0] == crate::PUNCH_BYTE {
            // 打洞探测包：relay 不参与，直接忽略
            return;
        }
        let ty = buf.first().copied().unwrap_or(0);
        // 刷新 last_seen（任何来自已登记地址的包都算活跃）
        if let Some((room, _tag)) = self.addr_info.get(&from).copied() {
            if let Some(st) = self.rooms.get_mut(&room) {
                st.last_seen = Instant::now();
                if st.client == Some(from) && st.pending_client_seen.is_some() {
                    st.pending_client_seen = Some(Instant::now());
                }
            }
        }
        match ty {
            T_REGISTER => {
                let room = match read_room_and_role(buf) {
                    Some((r, _role)) => r,
                    None => return,
                };
                if !self.rooms.contains_key(&room) && self.rooms.len() >= self.cfg.max_rooms {
                    log::warn!("relay: 房间数已满({})，拒绝 room={room}", self.cfg.max_rooms);
                    return;
                }
                let tag = self.alloc_tag();
                let st = self.rooms.entry(room).or_insert_with(RoomState::new);
                // 同一个 host 重新登记：把旧 tag 清掉
                if st.host_tag != 0 {
                    self.tag_addr.remove(&st.host_tag);
                }
                st.host = Some(from);
                st.host_tag = tag;
                st.last_seen = Instant::now();
                self.tag_addr.insert(tag, from);
                self.addr_info.insert(from, (room, tag));
                self.send_msg(&RelayMsg::RegisterOk { room, tag }, from);
                // 房间里有客户端在等：把它重新告知 host。
                //
                // host 侧等 peer 的窗口很短（面板下发 --peer-wait 2），没等到就关掉 socket
                // 重新登记，端口和 tag 都换一套。客户端只发一次 CONNECT 时，那条 PeerWants
                // 往往落在已经关闭的旧地址上，host 永远不知道有人来，客户端 6 秒判死。
                // 这里在每次（重新）登记时补发一次，配对最多晚一个登记周期。
                if let Some(st) = self.rooms.get(&room) {
                    if let Some(client) = st.client {
                        if st
                            .pending_client_seen
                            .is_some_and(|t| t.elapsed() <= GHOST_CLIENT_TTL)
                        {
                            self.send_msg(&RelayMsg::PeerWants { room, client }, from);
                        }
                    }
                }
                if self.cfg.verbose {
                    log::info!("relay: REGISTER room={room} host={from} tag={tag}");
                }
            }
            T_CONNECT => {
                let room = match read_room_u32(buf) {
                    Some(r) => r,
                    None => return,
                };
                let host = self
                    .rooms
                    .get(&room)
                    .and_then(|st| st.host)
                    .filter(|_| {
                        self.rooms
                            .get(&room)
                            .map(|st| st.last_seen.elapsed() <= self.cfg.room_ttl)
                            .unwrap_or(false)
                    });
                match host {
                    Some(host) => {
                        let tag = self.alloc_tag();
                        if let Some(st) = self.rooms.get_mut(&room) {
                            st.client = Some(from);
                            st.client_tag = tag;
                            st.last_seen = Instant::now();
                            st.pending_client_seen = Some(Instant::now());
                        }
                        self.tag_addr.insert(tag, from);
                        self.addr_info.insert(from, (room, tag));
                        self.send_msg(
                            &RelayMsg::ConnectOk {
                                room,
                                tag,
                                host,
                            },
                            from,
                        );
                        self.send_msg(
                            &RelayMsg::PeerWants {
                                room,
                                client: from,
                            },
                            host,
                        );
                        if self.cfg.verbose {
                            log::info!("relay: CONNECT room={room} client={from} tag={tag} host={host}");
                        }
                    }
                    None => {
                        self.send_msg(&RelayMsg::RoomEmpty { room }, from);
                        if self.cfg.verbose {
                            log::info!("relay: CONNECT room={room} 无 host -> ROOM_EMPTY");
                        }
                    }
                }
            }
            T_KEEPALIVE => {
                // A managed controller sends this once after verifying the host.
                // It only retires a pending notification. Keep the relay route
                // intact, and ignore late acknowledgments for an older CONNECT.
                let Ok(RelayMsg::Keepalive { room, tag }) = RelayMsg::decode(buf) else {
                    return;
                };
                if let Some(st) = self.rooms.get_mut(&room) {
                    if st.client == Some(from) && st.client_tag == tag {
                        st.pending_client_seen = None;
                    }
                }
            }
            T_RELAY_OUT => {
                let dst_tag = match read_dst_tag(buf) {
                    Some(t) => t,
                    None => return,
                };
                let target = if dst_tag != 0 {
                    self.tag_addr.get(&dst_tag).copied()
                } else {
                    // 0 = 同房间的另一端
                    self.addr_info
                        .get(&from)
                        .copied()
                        .and_then(|(room, _)| self.room_other(room, from))
                        .map(|(a, _)| a)
                };
                let src_tag = self
                    .addr_info
                    .get(&from)
                    .map(|(_, t)| *t)
                    .unwrap_or(0);
                let payload = buf.get(5..).unwrap_or(&[]);
                match target {
                    Some(to) => {
                        let out = RelayMsg::RelayIn {
                            src_tag,
                            payload: payload.to_vec(),
                        };
                        let enc = out.encode();
                        match self.sock.send_to(&enc, to) {
                            Ok(_) => {
                                self.relayed_bytes = self.relayed_bytes.saturating_add(payload.len() as u64);
                                self.relayed_pkts = self.relayed_pkts.saturating_add(1);
                            }
                            Err(e) => log::warn!("relay: 转发给 {to} 失败: {e}"),
                        }
                    }
                    None => {
                        log::debug!("relay: RELAY_OUT 找不到对端（from={from} dst_tag={dst_tag}）");
                    }
                }
            }
            _ => {}
        }
    }

    /// 清理过期房间 + 打印统计。
    fn tick(&mut self) {
        let now = Instant::now();
        let ttl = self.cfg.room_ttl;
        let expired: Vec<Room> = self
            .rooms
            .iter()
            .filter(|(_, st)| now.duration_since(st.last_seen) > ttl)
            .map(|(r, _)| *r)
            .collect();
        for room in expired {
            if let Some(st) = self.rooms.remove(&room) {
                for tag in [st.host_tag, st.client_tag] {
                    if tag != 0 {
                        self.tag_addr.remove(&tag);
                    }
                }
                for a in [st.host, st.client].into_iter().flatten() {
                    self.addr_info.remove(&a);
                }
                log::info!("relay: 房间 {room} 过期清除");
            }
        }
        if let Some(iv) = self.cfg.stats_interval {
            if self.last_stats.elapsed() >= iv {
                self.last_stats = now;
                self.print_stats();
            }
        }
    }

    pub fn print_stats(&self) {
        let reachable = self
            .rooms
            .values()
            .filter(|st| st.host.is_some() && st.last_seen.elapsed() <= self.cfg.room_ttl)
            .count();
        println!(
            "rooms={} reachable={} relayed_bytes={} relayed_pkts={}",
            self.rooms.len(),
            reachable,
            self.relayed_bytes,
            self.relayed_pkts
        );
    }

    /// 主循环；`stop` 置 true 后退出（测试用，正常运行时永不置位）。
    pub fn run(&mut self, stop: &AtomicBool) -> io::Result<()> {
        let mut buf = vec![0u8; 4096];
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            match self.sock.recv_from(&mut buf) {
                Ok((n, from)) => self.handle(&buf[..n], from),
                // 超时 → 继续循环；Windows 上 UDP 收到 ICMP 端口不可达会在下一次 recv 返回
                // WSAECONNRESET(10054)。relay 上这种情况很常见（客户端重启/断线），
                // **绝对不能因此退出**，否则整个信令/中继服务直接挂掉。
                Err(e) if crate::is_transient_recv_error(&e) => {}
                Err(e) => return Err(e),
            }
            self.tick();
        }
    }
}

// IPv4 STUN Binding (RFC 8489). Respond only to plain discovery requests.
// In particular, never answer authenticated ICE connectivity checks here.
fn binding_reply(buf: &[u8], from: SocketAddr) -> Option<[u8; 32]> {
    const COOKIE: u32 = 0x2112_a442;
    let SocketAddr::V4(v4) = from else { return None };
    if !(20..=512).contains(&buf.len())
        || buf[..2] != [0, 1]
        || buf[4..8] != COOKIE.to_be_bytes()
        || u16::from_be_bytes([buf[2], buf[3]]) as usize != buf.len() - 20
    {
        return None;
    }
    let mut attrs = &buf[20..];
    while !attrs.is_empty() {
        let [a, b, hi, lo] = *attrs.first_chunk::<4>()?;
        if !matches!(u16::from_be_bytes([a, b]), 0x8022 | 0x8028 | 0x8027) {
            return None;
        }
        let len = u16::from_be_bytes([hi, lo]) as usize;
        attrs = attrs.get(4 + len.next_multiple_of(4)..)?;
    }
    let mut reply = [0u8; 32];
    reply[..4].copy_from_slice(&[1, 1, 0, 12]);
    reply[4..20].copy_from_slice(&buf[4..20]);
    reply[20..26].copy_from_slice(&[0, 0x20, 0, 8, 0, 1]);
    reply[26..28].copy_from_slice(&(v4.port() ^ 0x2112).to_be_bytes());
    reply[28..].copy_from_slice(&(u32::from(*v4.ip()) ^ COOKIE).to_be_bytes());
    Some(reply)
}

fn read_room_u32(buf: &[u8]) -> Option<Room> {
    let s = buf.get(1..5)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_room_and_role(buf: &[u8]) -> Option<(Room, u8)> {
    let room = read_room_u32(buf)?;
    let role = *buf.get(5)?;
    Some((room, role))
}

fn read_dst_tag(buf: &[u8]) -> Option<u32> {
    let s = buf.get(1..5)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ClientSession, HostSession, PunchResult, RelayError, T_CONNECT_OK, T_REGISTER_OK,
    };
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn stun_discovery_returns_only_the_observed_source() {
        let mut request = [0u8; 20];
        request[1] = 1;
        request[4..8].copy_from_slice(&0x2112_a442u32.to_be_bytes());
        request[8..].fill(42);
        let peer = "192.0.2.1:32853".parse().unwrap();
        let reply = binding_reply(&request, peer).unwrap();
        assert_eq!(&reply[4..20], &request[4..20]);
        assert_eq!(&reply[26..], &[0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43]);
        for n in 0..20 {
            assert!(binding_reply(&request[..n], peer).is_none());
        }
        request[3] = 4;
        assert!(binding_reply(&request, peer).is_none());
        let mut check = request.to_vec();
        check.extend_from_slice(&[0, 6, 0, 0]);
        assert!(binding_reply(&check, peer).is_none());
    }

    /// 收包直到拿到 RELAY_IN（中间可能有 PEER_WANTS/探测包等干扰）。
    fn recv_relay_in(sock: &UdpSocket, timeout: Duration) -> Option<Vec<u8>> {
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 2048];
        while Instant::now() < deadline {
            if let Ok((n, _)) = sock.recv_from(&mut buf) {
                if let Ok(RelayMsg::RelayIn { payload, .. }) = RelayMsg::decode(&buf[..n]) {
                    return Some(payload);
                }
            }
        }
        None
    }

    fn start_server(ttl: Duration) -> (SocketAddr, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let cfg = ServerConfig {
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            room_ttl: ttl,
            max_rooms: 8,
            stats_interval: None,
            verbose: false,
        };
        let mut srv = Server::bind(cfg).expect("bind");
        let addr = srv.local_addr().expect("addr");
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let h = thread::spawn(move || {
            let _ = srv.run(&st);
        });
        (addr, stop, h)
    }

    #[test]
    fn register_and_connect_exchange_addrs() {
        let (addr, stop, h) = start_server(Duration::from_secs(30));
        let host = HostSession::register(addr, 1, None).expect("register");
        let host_local = host.local_addr().expect("host addr");
        assert!(host.tag() > 0);

        let client = ClientSession::connect(addr, 1, None).expect("connect");
        assert!(client.tag() > 0);
        // relay 把 host 的**观测地址**告诉 client（host 绑的是 0.0.0.0，所以只比端口）
        assert_eq!(client.host_addr().port(), host_local.port());
        assert!(client.host_addr().ip().is_loopback());
        stop.store(true, Ordering::Relaxed);
        let _ = h.join();
    }

    #[test]
    fn connect_to_missing_room_is_room_empty() {
        let (addr, stop, h) = start_server(Duration::from_secs(30));
        let r = ClientSession::connect(addr, 999, None);
        assert!(matches!(r, Err(RelayError::RoomEmpty)));
        stop.store(true, Ordering::Relaxed);
        let _ = h.join();
    }

    #[test]
    fn room_expires_and_then_is_empty() {
        let (addr, stop, h) = start_server(Duration::from_millis(400));
        let host = HostSession::register(addr, 5, None).expect("register");
        // 不发 keepalive，等 TTL 过去
        thread::sleep(Duration::from_millis(900));
        let r = ClientSession::connect(addr, 5, None);
        assert!(
            matches!(r, Err(RelayError::RoomEmpty)),
            "房间过期后必须 ROOM_EMPTY（拿到 {:?}）",
            r.err()
        );
        drop(host);
        stop.store(true, Ordering::Relaxed);
        let _ = h.join();
    }

    #[test]
    fn punch_succeeds_on_loopback() {
        let (addr, stop, h) = start_server(Duration::from_secs(30));
        let mut host = HostSession::register(addr, 2, None).expect("register");
        let mut client = ClientSession::connect(addr, 2, None).expect("connect");

        // 双线程同时 punch（host 先 wait_peer 拿地址）
        let t = thread::spawn(move || {
            let peer = host.wait_peer(Duration::from_secs(3)).expect("wait_peer");
            let peer = peer.expect("应该有 client");
            let t0 = Instant::now();
            let r = host.punch(peer, Duration::from_millis(1500)).expect("punch");
            (r, t0.elapsed())
        });
        let t0 = Instant::now();
        let cr = client.punch(Duration::from_millis(1500)).expect("punch");
        let client_elapsed = t0.elapsed();
        let (hr, host_elapsed) = t.join().expect("join");
        assert!(matches!(cr, PunchResult::Direct(_)), "client 打洞应成功");
        assert!(matches!(hr, PunchResult::Direct(_)), "host 打洞应成功");
        println!(
            "punch 成功：client {:.1}ms, host {:.1}ms",
            client_elapsed.as_secs_f64() * 1000.0,
            host_elapsed.as_secs_f64() * 1000.0
        );
        stop.store(true, Ordering::Relaxed);
        let _ = h.join();
    }

    #[test]
    fn relay_forwards_data_both_ways() {
        let (addr, stop, h) = start_server(Duration::from_secs(30));
        let host = HostSession::register(addr, 3, None).expect("register");
        let host_tag = host.tag();
        let client = ClientSession::connect(addr, 3, None).expect("connect");
        let client_tag = client.tag();

        // 用裸包验证 relay 转发：client -> host
        let cs = client.take_socket();
        let hs = host.take_socket();
        cs.set_read_timeout(Some(Duration::from_millis(500))).expect("rt");
        hs.set_read_timeout(Some(Duration::from_millis(500))).expect("rt");

        let out = RelayMsg::RelayOut {
            dst_tag: 0, // 0 = 同房间另一端（host）
            payload: b"hello-host".to_vec(),
        };
        cs.send_to(&out.encode(), addr).expect("send");
        let payload = recv_relay_in(&hs, Duration::from_secs(2)).expect("host 应收到转发包");
        assert_eq!(payload, b"hello-host");

        // host -> client（host 不知道 client tag，同样用 0）
        let out = RelayMsg::RelayOut {
            dst_tag: 0,
            payload: b"hello-client".to_vec(),
        };
        hs.send_to(&out.encode(), addr).expect("send");
        let payload = recv_relay_in(&cs, Duration::from_secs(2)).expect("client 应收到转发包");
        assert_eq!(payload, b"hello-client");
        // client 的 tag 拿到过（CONNECT_OK 里）
        assert!(client_tag > 0 && host_tag > 0 && client_tag != host_tag);
        stop.store(true, Ordering::Relaxed);
        let _ = h.join();
    }

    #[test]
    fn only_the_current_controller_can_retire_its_pending_notification() {
        let mut relay = Server::bind(ServerConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..ServerConfig::default()
        })
        .unwrap();
        let host = UdpSocket::bind("127.0.0.1:0").unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let h = host.local_addr().unwrap();
        let c = client.local_addr().unwrap();
        let room = 81;
        let connect = RelayMsg::Connect { room }.encode();
        let notice = |tag| RelayMsg::Keepalive { room, tag }.encode();
        relay.handle(&RelayMsg::Register { room, role: 1 }.encode(), h);
        relay.handle(&connect, c);
        let previous = relay.rooms[&room].client_tag;
        relay.handle(&connect, c);
        let current = relay.rooms[&room].client_tag;
        relay.handle(&notice(previous), c);
        relay.handle(&notice(current), h);
        assert!(relay.rooms[&room].pending_client_seen.is_some());
        relay.handle(&notice(current), c);
        relay.handle(
            &RelayMsg::RelayOut {
                dst_tag: 0,
                payload: vec![1],
            }
            .encode(),
            c,
        );
        assert!(relay.rooms[&room].pending_client_seen.is_none());
        assert_eq!(relay.room_other(room, h), Some((c, current)));
        relay.handle(&connect, c);
        assert!(relay.rooms[&room].pending_client_seen.is_some());
    }

    #[test]
    fn raw_protocol_constants_are_stable() {
        // 线格式钉死，改常量等于改协议
        assert_eq!(T_REGISTER, 0x01);
        assert_eq!(T_REGISTER_OK, 0x81);
        assert_eq!(T_CONNECT_OK, 0x82);
    }

    /// 回归（PICO 连 Linux「对端 6 秒无响应」的第二道兜底）：
    /// host 换 socket 重新登记后错过了 PEER_WANTS，只要客户端还在往房间里发数据，
    /// host 就必须认出来并按 relay 配对，不能再空等到判死。
    #[test]
    fn host_pairs_on_forwarded_data_without_peer_wants() {
        let (addr, stop, h) = start_server(Duration::from_secs(30));
        let room = 11;

        let old = HostSession::register(addr, room, None).expect("register old");
        let client = ClientSession::connect(addr, room, None).expect("connect");
        // host 丢掉旧 socket（--peer-wait 2 的真实行为），PEER_WANTS 随之丢掉
        drop(old);
        let mut fresh = HostSession::register(addr, room, None).expect("register fresh");
        // 把可能补发来的 PEER_WANTS 消费掉，模拟“这条广播丢了”
        let stop_flag = std::sync::atomic::AtomicBool::new(false);
        let _ = fresh
            .wait_peer_or_data(Duration::from_millis(200), &stop_flag)
            .expect("drain");

        // 客户端仍持续往房间发数据
        let cs = client.take_socket();
        let out = RelayMsg::RelayOut {
            dst_tag: 0,
            payload: b"still-here".to_vec(),
        };
        cs.send_to(&out.encode(), addr).expect("send");
        thread::sleep(Duration::from_millis(150));

        let mut seen = Vec::new();
        for _ in 0..5 {
            let w = fresh
                .wait_peer_or_data(Duration::from_millis(400), &stop_flag)
                .expect("wait");
            seen.push(w);
            if w == crate::PeerWait::RelayData {
                break;
            }
        }
        assert_eq!(
            seen.last().copied(),
            Some(crate::PeerWait::RelayData),
            "收到转发数据后应直接判定可走 relay（实际 {seen:?}）"
        );

        stop.store(true, Ordering::Relaxed);
        let _ = h.join();
    }

    /// 回归（PICO 连 Linux「对端 6 秒无响应」）：
    ///
    /// host 用很短的 --peer-wait 等客户端时，没等到就关掉 socket、换端口重新登记。
    /// 客户端只发一次 CONNECT，那条 PeerWants 落在已关闭的旧地址上；host 再登记时
    /// relay 必须补发一次，否则 host 永远不知道有人来，客户端 6 秒判死。
    #[test]
    fn re_register_resends_peer_wants_to_new_host_socket() {
        let (addr, stop, h) = start_server(Duration::from_secs(30));
        let mut buf = [0u8; 2048];

        // 1) host 从旧 socket 登记
        let old = UdpSocket::bind("127.0.0.1:0").expect("bind old host");
        old.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("rt");
        old.send_to(&RelayMsg::Register { room: 7, role: 1 }.encode(), addr)
            .expect("register");
        let (n, _) = old.recv_from(&mut buf).expect("RegisterOk");
        assert!(matches!(
            RelayMsg::decode(&buf[..n]).expect("decode"),
            RelayMsg::RegisterOk { .. }
        ));

        // 2) 客户端 CONNECT：PeerWants 发给旧地址（host 随后放弃这个 socket）
        let client = UdpSocket::bind("127.0.0.1:0").expect("bind client");
        client
            .set_read_timeout(Some(Duration::from_millis(500)))
            .expect("rt");
        client
            .send_to(&RelayMsg::Connect { room: 7 }.encode(), addr)
            .expect("connect");
        let (n, _) = client.recv_from(&mut buf).expect("ConnectOk");
        assert!(matches!(
            RelayMsg::decode(&buf[..n]).expect("decode"),
            RelayMsg::ConnectOk { .. }
        ));
        let (n, _) = old.recv_from(&mut buf).expect("旧 socket 应收到 PeerWants");
        assert!(matches!(
            RelayMsg::decode(&buf[..n]).expect("decode"),
            RelayMsg::PeerWants { .. }
        ));
        drop(old);

        // 3) host 换新 socket 重新登记 → 必须补发 PeerWants
        let fresh = UdpSocket::bind("127.0.0.1:0").expect("bind new host");
        fresh
            .set_read_timeout(Some(Duration::from_millis(1000)))
            .expect("rt");
        fresh
            .send_to(&RelayMsg::Register { room: 7, role: 1 }.encode(), addr)
            .expect("register again");
        let mut got_register_ok = false;
        let mut got_peer_wants = false;
        for _ in 0..3 {
            match fresh.recv_from(&mut buf) {
                Ok((n, _)) => match RelayMsg::decode(&buf[..n]).expect("decode") {
                    RelayMsg::RegisterOk { .. } => got_register_ok = true,
                    RelayMsg::PeerWants { .. } => {
                        got_peer_wants = true;
                        break;
                    }
                    _ => {}
                },
                Err(_) => break,
            }
        }
        assert!(got_register_ok, "新 socket 应先收到 RegisterOk");
        assert!(
            got_peer_wants,
            "host 重新登记后必须收到补发的 PeerWants（否则客户端 6 秒判死）"
        );

        stop.store(true, Ordering::Relaxed);
        let _ = h.join();
    }
}
