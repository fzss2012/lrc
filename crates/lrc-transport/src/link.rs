//! 统一连接抽象：把 TCP（`lrc-transport`）与可靠 UDP（`lrc-udp`）收敛成同一套读写接口，
//! 让 host/client 的上层协议（握手、VideoFrame、AudioFrame…）**完全不感知底层走哪条路**。
//!
//! 由 Lead 维护（跨 crate 共享契约）。

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::{Conn, ConnReader, ConnWriter};
use lrc_udp::{UdpConn, UdpStats};

/// 路径名字（直接进 `--stats` 的 `path=` 字段）。
pub const PATH_TCP: &str = "tcp";
pub const PATH_DIRECT_UDP: &str = "direct_udp";
pub const PATH_RELAY_UDP: &str = "relay_udp";

fn udp_path(mode: lrc_udp::PeerMode) -> &'static str {
    match mode {
        lrc_udp::PeerMode::Direct => PATH_DIRECT_UDP,
        lrc_udp::PeerMode::Relay { .. } => PATH_RELAY_UDP,
    }
}

/// 链路事件：可靠控制消息，或 v2 媒体数据报（out 里是完整数据报，含首字节 kind）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkPacket {
    Control,
    Media(u8),
}

/// 写半边。
pub enum LinkWriter {
    Tcp(ConnWriter),
    Udp(Arc<UdpConn>),
}

impl LinkWriter {
    /// 鉴权完成且双方版本为 2 后调用：控制消息走 v2 framing，媒体改发数据报。
    pub fn enter_v2(&mut self) {
        match self {
            LinkWriter::Tcp(w) => w.set_v2(true),
            LinkWriter::Udp(u) => u.set_v2(true),
        }
    }

    pub fn is_v2(&self) -> bool {
        match self {
            LinkWriter::Tcp(w) => w.is_v2(),
            LinkWriter::Udp(u) => u.is_v2(),
        }
    }

    /// 发送一条 v2 媒体数据报（首字节 kind；不可靠、不分片、不进可靠窗口）。
    pub fn send_media(&mut self, datagram: &[u8]) -> io::Result<()> {
        match self {
            LinkWriter::Tcp(w) => w.send_media(datagram),
            LinkWriter::Udp(u) => u.send_media(datagram),
        }
    }

    pub fn send(&mut self, payload: &[u8]) -> io::Result<()> {
        match self {
            LinkWriter::Tcp(w) => w.send(payload),
            LinkWriter::Udp(u) => u.send(payload),
        }
    }

    pub fn shutdown(&self) {
        match self {
            LinkWriter::Tcp(w) => w.shutdown(),
            LinkWriter::Udp(_) => {}
        }
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            LinkWriter::Tcp(w) => w.set_write_timeout(timeout),
            LinkWriter::Udp(_) => Ok(()),
        }
    }

    pub fn path(&self) -> &'static str {
        match self {
            LinkWriter::Tcp(_) => PATH_TCP,
            LinkWriter::Udp(u) => udp_path(u.mode()),
        }
    }
}

/// 读半边。
pub enum LinkReader {
    Tcp(ConnReader),
    Udp(Arc<UdpConn>),
}

impl LinkReader {
    /// Keep a UDP host session bound to the sender of the authenticated message.
    pub fn confirm_udp_peer(&self) {
        if let Self::Udp(conn) = self {
            conn.confirm_peer();
        }
    }

    /// 鉴权完成且双方版本为 2 后调用（与 LinkWriter::enter_v2 成对使用）。
    pub fn enter_v2(&mut self) {
        match self {
            LinkReader::Tcp(r) => r.set_v2(true),
            LinkReader::Udp(u) => u.set_v2(true),
        }
    }

    pub fn is_v2(&self) -> bool {
        match self {
            LinkReader::Tcp(r) => r.is_v2(),
            LinkReader::Udp(u) => u.is_v2(),
        }
    }

    /// v2 混合读：控制消息优先，其次媒体数据报。
    ///
    /// `Ok(None)` 只表示真超时；对端关闭仍按 UnexpectedEof 报错。
    pub fn recv_event(
        &mut self,
        out: &mut Vec<u8>,
        timeout: Duration,
    ) -> io::Result<Option<LinkPacket>> {
        match self {
            LinkReader::Tcp(r) => {
                r.set_read_timeout(Some(timeout))?;
                match r.recv_event(out) {
                    Ok(Some(0)) => Ok(Some(LinkPacket::Control)),
                    Ok(Some(kind)) => Ok(Some(LinkPacket::Media(kind))),
                    Ok(None) => Ok(None),
                    Err(e) => Err(e),
                }
            }
            LinkReader::Udp(u) => match u.recv_event(out, timeout) {
                Ok(Some(0)) => Ok(Some(LinkPacket::Control)),
                Ok(Some(kind)) => Ok(Some(LinkPacket::Media(kind))),
                Ok(None) => Ok(None),
                Err(e) => Err(e),
            },
        }
    }

    /// 阻塞读一条完整消息；`Ok(None)` 表示对端关闭（UDP 下不会返回 None）。
    pub fn recv(&mut self, out: &mut Vec<u8>) -> io::Result<Option<usize>> {
        if self.is_v2() {
            loop {
                match self.recv_event(out, Duration::from_millis(200)) {
                    Ok(Some(LinkPacket::Control)) => return Ok(Some(out.len())),
                    Ok(Some(LinkPacket::Media(_))) => continue,
                    Ok(None) => continue,
                    Err(e) => return Err(e),
                }
            }
        }
        match self {
            LinkReader::Tcp(r) => r.recv(out),
            LinkReader::Udp(u) => loop {
                match u.recv_timeout(out, Duration::from_millis(200)) {
                    Ok(Some(n)) => return Ok(Some(n)),
                    Ok(None) => continue,
                    Err(e) => return Err(e),
                }
            },
        }
    }

    /// 带超时的读：**只有真的超时**才返回 `Ok(None)`。
    ///
    /// 这条区分是整个抽象里最容易被写错、也最贵的一处（P0）：
    /// Windows 上对端正常断开时 `read` 返回 `Ok(0)`（EOF），而读超时返回
    /// `Err(TimedOut)`。如果把两者都翻译成 `Ok(None)`，调用方的 poll 循环
    /// 就会把"对端已经没了"当成"再等一会儿"，于是 `Ok(0)` 立刻返回、循环里
    /// 没有任何阻塞点 → 单核 100% 空转，且永远不会退出会话去 accept 下一条连接。
    /// 所以这里：超时 → `Ok(None)`；对端关闭 → `Err(UnexpectedEof)`。
    pub fn recv_timeout(&mut self, out: &mut Vec<u8>, timeout: Duration) -> io::Result<Option<usize>> {
        if self.is_v2() {
            let deadline = Instant::now() + timeout;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match self.recv_event(out, remaining) {
                    Ok(Some(LinkPacket::Control)) => return Ok(Some(out.len())),
                    Ok(Some(LinkPacket::Media(_))) => continue,
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            return Ok(None);
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        match self {
            LinkReader::Tcp(r) => {
                r.set_read_timeout(Some(timeout))?;
                match r.recv(out) {
                    // recv_blocking 的 Ok(None) 只在"一条没攒到且对端已关闭"时出现，
                    // 那是 EOF，不是超时。
                    Ok(None) => Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "对端已关闭连接",
                    )),
                    Ok(Some(n)) => Ok(Some(n)),
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut =>
                    {
                        Ok(None)
                    }
                    Err(e) => Err(e),
                }
            }
            LinkReader::Udp(u) => u.recv_timeout(out, timeout),
        }
    }

    pub fn path(&self) -> &'static str {
        match self {
            LinkReader::Tcp(_) => PATH_TCP,
            LinkReader::Udp(u) => udp_path(u.mode()),
        }
    }

    /// 仅 UDP：设置“卡住即丢”阈值（视频等允许丢帧的场景用；TCP 路径忽略）。
    /// `None`/0 关闭；块模式等需要像素正确性的场景必须保持关闭。
    pub fn set_drop_stalled(&self, after: Option<Duration>) {
        if let Self::Udp(conn) = self {
            conn.set_drop_stalled(after);
        }
    }

    /// UDP 路径下返回链路质量；TCP 路径返回 `None`（由上层用 ack 估算）。
    pub fn udp_stats(&self) -> Option<UdpStats> {
        match self {
            LinkReader::Tcp(_) => None,
            LinkReader::Udp(u) => Some(u.stats()),
        }
    }
}

/// 从已建立的 TCP 连接拆出读写两半。
pub fn from_tcp(conn: Conn) -> io::Result<(LinkWriter, LinkReader)> {
    let (w, r) = conn.split()?;
    Ok((LinkWriter::Tcp(w), LinkReader::Tcp(r)))
}

/// 从一个可靠的 UDP 连接拆出读写两半（共享同一个 `Arc<UdpConn>`）。
pub fn from_udp(conn: UdpConn) -> (LinkWriter, LinkReader) {
    let shared = Arc::new(conn);
    (LinkWriter::Udp(shared.clone()), LinkReader::Udp(shared))
}

/// Connect a controller to its room. A managed caller bounds discovery and punching
/// so a missing UDP path leaves time to try the target's advertised TCP endpoints.
pub fn connect_udp(
    relay: std::net::SocketAddr,
    room: u32,
    punch: Duration,
    direct_only: bool,
    deadline: Option<std::time::Instant>,
) -> Result<(LinkWriter, LinkReader), String> {
    use std::time::Instant;
    let mut pairing = None;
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
            pairing = Some((client.host_addr(), client.tag()));
            let result = client
                .punch(punch.min(until.saturating_duration_since(Instant::now())))
                .map_err(|e| e.to_string())?;
            let (peer_mode, direct_peer) = match result {
                lrc_relay::PunchResult::Direct(peer) => (lrc_udp::PeerMode::Direct, Some(peer)),
                lrc_relay::PunchResult::Failed => (
                    lrc_udp::PeerMode::Relay {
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
                // 控制端发起打洞时对端一定在场；peer_seen 只对 host 侧有意义。
                peer_seen: true,
            })
        }
    }
    .map_err(|e| format!("P2P 建立失败：{e}"))?;
    if direct_only && established.mode != lrc_udp::PeerMode::Direct {
        return Err(String::from("--p2p direct 要求打洞成功，但已降级 relay"));
    }
    let peer = established.conn_peer();
    let peer_mode = established.mode;
    log::info!("UDP 链路建立：{}（peer={peer}）", peer_mode.kind());
    let conn = lrc_udp::UdpConn::new(established.socket, pairing.map_or(peer, |p| p.0), peer_mode)
        .map_err(|e| format!("UdpConn 初始化失败：{e}"))?;
    if let Some((_, tag)) = pairing {
        // Old relays treat this as an ordinary keepalive. New relays stop
        // replaying our endpoint to a newly registered host after authentication.
        conn.set_pairing_notice(relay, lrc_relay::RelayMsg::Keepalive { room, tag }.encode());
    }
    Ok(from_udp(conn))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn rapid_room_reconnect_uses_the_new_controller_port() {
        use lrc_relay::server::{Server, ServerConfig};
        use lrc_relay::{HostSession, PunchResult, RELAY_DST_TAG_ROOM};
        use lrc_udp::PeerMode;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut relay = Server::bind(ServerConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..ServerConfig::default()
        })
        .unwrap();
        let address = relay.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::spawn(move || relay.run(&flag));
        let timeout = Duration::from_secs(2);
        let room = 121;
        // Retain the old sockets to guarantee distinct ports and reproduce
        // rapid reconnects well inside the relay's pending pairing window.
        let mut old = Vec::new();
        for direct in [true, false, true] {
            let mut host = HostSession::register(address, room, None).unwrap();
            let client = thread::spawn(move || {
                let punch = if direct { timeout } else { Duration::ZERO };
                connect_udp(address, room, punch, false, Some(Instant::now() + timeout)).unwrap()
            });
            let peer = host.wait_peer(timeout).unwrap().unwrap();
            let mode = if direct {
                assert_eq!(
                    host.punch(peer, timeout).unwrap(),
                    PunchResult::Direct(peer)
                );
                PeerMode::Direct
            } else {
                PeerMode::Relay {
                    relay: address,
                    src_tag: host.tag(),
                    dst_tag: RELAY_DST_TAG_ROOM,
                }
            };
            let (tx, mut rx) = client.join().unwrap();
            let LinkWriter::Udp(conn) = &tx else {
                unreachable!()
            };
            assert_eq!(conn.local_addr().unwrap().port(), peer.port());
            assert_eq!(tx.path(), mode.kind());
            let host = UdpConn::new(host.take_socket(), peer, mode).unwrap();
            host.send(b"proof").unwrap();
            let mut buf = Vec::new();
            assert_eq!(rx.recv_timeout(&mut buf, timeout).unwrap(), Some(5));
            assert_eq!(buf, b"proof");
            rx.confirm_udp_peer();
            old.push((host, tx, rx));
        }
        stop.store(true, Ordering::Relaxed);
        worker.join().unwrap().unwrap();
    }

    fn bind_local() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        (listener, addr.to_string())
    }

    /// 服务端拿到一条链路，并设好读超时，避免实现有 bug 时测试永远挂着。
    fn accept_link(listener: TcpListener) -> (LinkWriter, LinkReader) {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let conn = Conn::from_tcp(stream).unwrap();
        from_tcp(conn).unwrap()
    }

    /// P0 回归：对端正常关闭时，`recv_timeout` 必须报 UnexpectedEof，**不能**返回 Ok(None)。
    ///
    /// 返回 Ok(None) 会让调用方的 poll 循环把"对端已经没了"当成"再等一会儿"：
    /// 每次 read 都立刻拿到 0 字节 → 循环里没有任何阻塞点 → 单核 100% 空转，
    /// 且永远不会判定会话结束，也就再也回不到 accept（Windows host 的实际故障）。
    #[test]
    fn recv_timeout_reports_eof_instead_of_timeout() {
        let (listener, addr) = bind_local();
        let server = thread::spawn(move || {
            let (writer, mut reader) = accept_link(listener);
            let mut out = Vec::new();
            let started = Instant::now();
            let err = reader
                .recv_timeout(&mut out, Duration::from_secs(2))
                .expect_err("对端已关闭必须报错，不能当成超时的 Ok(None)");
            let elapsed = started.elapsed();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "错误类型: {err:?}");
            assert!(out.is_empty(), "不该交出半条消息");
            assert!(
                elapsed < Duration::from_secs(1),
                "对端关闭应立即返回，实际用了 {elapsed:?}"
            );
            // 反复调用也必须一直是 Err，而不是 Ok(None) 的忙循环
            for _ in 0..5 {
                let again = reader.recv_timeout(&mut out, Duration::from_millis(200));
                assert_eq!(
                    again.expect_err("关闭后必须持续报错").kind(),
                    io::ErrorKind::UnexpectedEof
                );
            }
            // 写端 keep 到断言之后：只靠对端的 FIN 触发 EOF
            drop(writer);
        });

        let raw = std::net::TcpStream::connect(addr).unwrap();
        thread::sleep(Duration::from_millis(50));
        drop(raw); // 干净关闭（FIN）→ 对端 read 得到 0 字节
        server.join().unwrap();
    }

    /// 真超时仍必须是 `Ok(None)`：修复不能把"对端还活着只是没数据"也判成断线。
    #[test]
    fn recv_timeout_still_returns_none_on_real_timeout() {
        let (listener, addr) = bind_local();
        let server = thread::spawn(move || {
            let (_writer, mut reader) = accept_link(listener);
            let mut out = Vec::new();
            let started = Instant::now();
            let got = reader
                .recv_timeout(&mut out, Duration::from_millis(150))
                .expect("对端还活着，真超时不该报错");
            assert!(got.is_none(), "超时应返回 Ok(None)");
            assert!(
                started.elapsed() >= Duration::from_millis(120),
                "返回得太早，不像真超时"
            );
            // 连接还好着：之后能正常收到消息
            let n = reader
                .recv_timeout(&mut out, Duration::from_secs(5))
                .expect("对端仍在，后续读必须成功")
                .expect("应收到消息");
            assert_eq!(n, out.len());
            out.clone()
        });

        let mut raw = std::net::TcpStream::connect(addr).unwrap();
        thread::sleep(Duration::from_millis(400)); // 先什么都不发，制造一次真超时
        raw.write_all(&(5u32).to_le_bytes()).unwrap();
        raw.write_all(b"hello").unwrap();
        raw.flush().unwrap();

        assert_eq!(server.join().unwrap(), b"hello");
    }

    /// 读超时之前已经到达的字节**不能丢**。
    ///
    /// 这是老实现真正丢数据的路径：它用 `read_exact` 直接往 rx 里补消息体，
    /// 一旦这次 read 只拿到一部分就超时，那些刚读进 rx 的字节会被 `truncate` 掉，
    /// 而它们在 socket 里已经被消费——消息永远凑不齐，会话从此半死不活。
    /// 所以这里让消息体**一块一块慢慢到**，每块之间都跨过一次读超时。
    #[test]
    fn partial_reads_survive_repeated_timeouts() {
        let (listener, addr) = bind_local();
        let server = thread::spawn(move || {
            let (_writer, mut reader) = accept_link(listener);
            let mut out = Vec::new();
            let mut timeouts = 0usize;
            let n = loop {
                match reader.recv_timeout(&mut out, Duration::from_millis(100)) {
                    Ok(Some(n)) => break n,
                    Ok(None) => {
                        timeouts += 1;
                        assert!(timeouts < 200, "消息一直凑不齐（已超时 {timeouts} 次）");
                    }
                    Err(e) => panic!("读失败：{e}"),
                }
            };
            assert_eq!(n, out.len());
            (timeouts, out.clone())
        });

        let payload: Vec<u8> = (0..6000u32).map(|i| (i % 251) as u8).collect();
        let mut raw = std::net::TcpStream::connect(addr).unwrap();
        raw.write_all(&(payload.len() as u32).to_le_bytes()).unwrap();
        // 消息体切成 6 块，每块之间停 150ms —— 比读端 100ms 的超时更长，
        // 于是每次 read 都会"读到一点 → 等不全 → 超时"。
        for chunk in payload.chunks(1000) {
            raw.write_all(chunk).unwrap();
            raw.flush().unwrap();
            thread::sleep(Duration::from_millis(150));
        }

        let (timeouts, got) = server.join().unwrap();
        assert!(timeouts > 0, "这条用例应当至少撞到一次读超时");
        assert_eq!(got.len(), payload.len(), "超时把已到达的字节丢了");
        assert!(got == payload, "拼接后的内容不一致");
    }

    /// v2 framing：0x80 控制 + 0x81..0x84 媒体共用一条 TCP，读端按 kind 分流。
    #[test]
    fn tcp_v2_control_and_media_events() {
        let (listener, addr) = bind_local();
        let server = thread::spawn(move || {
            let (_writer, mut reader) = accept_link(listener);
            reader.enter_v2();
            let mut out = Vec::new();
            assert_eq!(
                reader
                    .recv_event(&mut out, Duration::from_secs(2))
                    .expect("recv")
                    .expect("event"),
                LinkPacket::Control
            );
            assert_eq!(out, b"ctrl-v2");
            assert_eq!(
                reader
                    .recv_event(&mut out, Duration::from_secs(2))
                    .expect("recv")
                    .expect("event"),
                LinkPacket::Media(0x81)
            );
            assert_eq!(out, b"\x81\x09\x09");
            // v2 下 recv_timeout 只交付控制消息（媒体事件被跳过）
            let n = reader
                .recv_timeout(&mut out, Duration::from_secs(2))
                .expect("recv")
                .expect("len");
            assert_eq!(n, 4);
            assert_eq!(out, b"ctrl");
        });
        let conn = Conn::connect(&addr.to_string()).expect("connect");
        let (mut writer, _reader) = from_tcp(conn).expect("split");
        writer.enter_v2();
        writer.send(b"ctrl-v2").expect("send control");
        writer.send_media(&[0x81, 9, 9]).expect("send media");
        writer.send(b"ctrl").expect("send control 2");
        assert!(
            writer.send_media(&[0x01, 2]).is_err(),
            "媒体 kind 必须 0x81..0x84"
        );
        assert!(
            writer.send_media(&vec![0x81; 1201]).is_err(),
            "媒体数据报上限 1200B"
        );
        drop(writer);
        server.join().expect("server");
    }
}
