//! 账号模式下网关使用一次性目录授权与桌面 host 相互验证，浏览器只接收 v1 会话。

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use lrc_directory::Grant;
use lrc_proto::{
    auth_reason, message::MSG_HOST_PROOF, AuthRequest, ClientHello, Message, ServerHello,
    SessionRoute, MAX_VIEWPORT, MSG_AUTH_RESULT, MSG_SERVER_HELLO, PROTO_VERSION_V1,
};
use lrc_transport::account::{self, Role};
use lrc_transport::link::{self, LinkReader, LinkWriter};
use lrc_transport::Conn;

pub(crate) struct Connected {
    pub reader: LinkReader,
    pub writer: LinkWriter,
    pub hello: ServerHello,
    /// 主机从这条消息开始计算 VideoAck 的累计字节数，保留原始 payload。
    pub auth: Vec<u8>,
    pub path: String,
}

/// Only a locally configured managed port is eligible. Neither the browser
/// nor the directory may tell this gateway which TCP address to dial.
pub(crate) struct LocalHost(NonZeroU16);

impl LocalHost {
    pub(crate) fn for_grant(grant: &Grant) -> Option<Self> {
        let port = std::env::var("LRC_WEB_LOCAL_PORT").ok()?.parse().ok()?;
        #[cfg(windows)]
        let root = PathBuf::from(std::env::var_os("APPDATA")?);
        #[cfg(not(windows))]
        let root = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))?;
        if !root.is_absolute() {
            return None;
        }
        let prefs = std::fs::read_to_string(root.join("lrc/personal-device.txt")).ok()?;
        Self::matches(&grant.target_id, &prefs).then_some(Self(port))
    }

    fn matches(target: &str, prefs: &str) -> bool {
        let mut lines = prefs.lines();
        target.len() == 32
            && target.bytes().all(|b| b.is_ascii_hexdigit())
            && lines.next() == Some(target)
            && lines.next() == Some("true")
    }

    /// Ok(None) is reserved for transport failures. An authentication error
    /// or a user cancellation must not silently fall through to another route.
    pub(crate) fn connect(
        &self,
        grant: &Grant,
        stop: &AtomicBool,
    ) -> Result<Option<Connected>, String> {
        let (id, _) = validate(grant)?;
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, self.0.get()));
        let until = Instant::now() + Duration::from_secs(grant.ttl_secs.min(6));
        if stop.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        let link = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
            .and_then(Conn::from_tcp)
            .and_then(link::from_tcp);
        let Ok((writer, reader)) = link else {
            return Ok(None);
        };
        if writer
            .set_write_timeout(Some(Duration::from_secs(2)))
            .is_err()
        {
            return Ok(None);
        }
        match handshake(writer, reader, id, &grant.secret, until, stop) {
            Ok(connected) => Ok(Some(connected)),
            Err(Failure::Transport) => Ok(None),
            Err(Failure::Rejected(reason)) => Err(reason.into()),
        }
    }
}

pub(crate) fn web_path(path: &str) -> &str {
    match path {
        link::PATH_TCP => "local_tcp",
        _ => path,
    }
}

fn validate(grant: &Grant) -> Result<([u8; 16], SocketAddr), String> {
    let device = |id: &str| {
        (16..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let id = account::parse_id(&grant.id).ok_or("会话标识无效")?;
    if !account::valid_secret(&grant.secret)
        || !device(&grant.controller_id)
        || !device(&grant.target_id)
        || grant.controller_id == grant.target_id
        || grant.room == 0
        || grant.ttl_secs == 0
    {
        return Err("设备连接授权无效或已过期".into());
    }
    // connect_udp 使用 IPv4 套接字。只接受目录指定的数字信令地址，不解析主机名。
    let signal: SocketAddrV4 = grant.signal.parse().map_err(|_| "信令地址无效")?;
    if signal.port() == 0 || !(1..224).contains(&signal.ip().octets()[0]) {
        return Err("信令地址无效".into());
    }
    Ok((id, signal.into()))
}

/// 调用方先将授权中的控制端和目标设备分别与当前登录设备、所选设备核对。
/// 仅拨目录授权的 UDP 房间，忽略设备自行上报的 TCP 和 SSH 地址。
pub(crate) fn connect(grant: &Grant, stop: &AtomicBool) -> Result<Connected, String> {
    let (id, signal) = validate(grant)?;
    let deadline = Instant::now() + Duration::from_secs(grant.ttl_secs.min(25));
    let mut punch = Duration::from_secs(2);
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        if let Ok((writer, reader)) =
            link::connect_udp(signal, grant.room, punch, false, Some(deadline))
        {
            // 打洞失败由 connect_udp 自动降级。直连成功但握手无响应时也换中继重试。
            let direct = writer.path() == link::PATH_DIRECT_UDP;
            if !direct {
                log::info!(
                    "Web 初始链路 relay_udp，原因为{}",
                    if punch.is_zero() {
                        "直连握手未完成"
                    } else {
                        "P2P 探测超时"
                    }
                );
            }
            punch = Duration::from_secs(2);
            let until = deadline.min(Instant::now() + Duration::from_secs(7));
            match handshake(writer, reader, id, &grant.secret, until, stop) {
                Ok(connected) => return Ok(connected),
                Err(Failure::Rejected(reason)) => return Err(reason.into()),
                Err(Failure::Transport) if direct => punch = Duration::ZERO,
                Err(Failure::Transport) => {}
            }
        }
        let retry = deadline.min(Instant::now() + Duration::from_millis(500));
        while !stop.load(Ordering::Acquire) && Instant::now() < retry {
            std::thread::sleep(retry.saturating_duration_since(Instant::now()).min(POLL));
        }
    }
    if stop.load(Ordering::Acquire) {
        return Err(CANCELLED.into());
    }
    Err("连接目标设备超时，请检查设备和中继状态".into())
}

const CANCELLED: &str = "连接已取消";
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug)]
enum Failure {
    Transport,
    Rejected(&'static str),
}

fn remaining(until: Instant, stop: &AtomicBool) -> Result<Duration, Failure> {
    if stop.load(Ordering::Acquire) {
        return Err(Failure::Rejected(CANCELLED));
    }
    until
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .ok_or(Failure::Transport)
}

fn receive<'a>(
    reader: &mut LinkReader,
    buf: &'a mut Vec<u8>,
    expected: u8,
    until: Instant,
    stop: &AtomicBool,
) -> Result<Message<'a>, Failure> {
    while reader
        .recv_timeout(buf, remaining(until, stop)?.min(POLL))
        .map_err(|_| Failure::Transport)?
        .is_none()
    {}
    remaining(until, stop)?;
    let invalid = || Failure::Rejected("目标设备握手消息无效");
    if buf.as_slice() == [MSG_AUTH_RESULT, 0, auth_reason::SERVER_UNAVAILABLE] {
        return Err(Failure::Rejected("目标设备暂时无法采集桌面"));
    }
    if buf.first() != Some(&expected) {
        return Err(invalid());
    }
    let message = Message::decode(buf).map_err(|_| invalid())?;
    // 通用解码器允许扩展尾部，认证阶段只接受与签名输入完全一致的规范编码。
    if message.encode() != *buf {
        return Err(invalid());
    }
    Ok(message)
}

fn handshake(
    mut writer: LinkWriter,
    mut reader: LinkReader,
    id: [u8; 16],
    secret: &str,
    until: Instant,
    stop: &AtomicBool,
) -> Result<Connected, Failure> {
    remaining(until, stop)?;
    let route = match writer.path() {
        link::PATH_DIRECT_UDP => SessionRoute::DirectUdp,
        link::PATH_RELAY_UDP => SessionRoute::RelayUdp,
        link::PATH_TCP => SessionRoute::Tcp,
        _ => return Err(Failure::Rejected("未知的账号连接链路")),
    };
    let mut nonce_c = [0; 16];
    getrandom::getrandom(&mut nonce_c).map_err(|_| Failure::Rejected("无法生成会话随机数"))?;
    let client = ClientHello {
        version: PROTO_VERSION_V1,
        client_id: id,
        nonce_c,
    };
    writer
        .send(&Message::SessionHello(client, route).encode())
        .map_err(|_| Failure::Transport)?;
    let mut buf = Vec::new();
    let hello = match receive(&mut reader, &mut buf, MSG_SERVER_HELLO, until, stop)? {
        Message::ServerHello(server)
            if server.version == PROTO_VERSION_V1
                && (1..=MAX_VIEWPORT).contains(&server.width)
                && (1..=MAX_VIEWPORT).contains(&server.height) =>
        {
            server
        }
        _ => return Err(Failure::Rejected("目标设备的协议版本或画面尺寸不兼容")),
    };
    match receive(&mut reader, &mut buf, MSG_HOST_PROOF, until, stop)? {
        Message::HostProof(tag)
            if account::verify(secret, Role::Host, client, hello, route, &tag) =>
        {
            reader.confirm_udp_peer();
        }
        _ => return Err(Failure::Rejected("目标设备身份验证失败")),
    }
    let mac = account::proof(secret, Role::Controller, client, hello, route);
    writer
        .send(&Message::AuthRequest(AuthRequest { mac }).encode())
        .map_err(|_| Failure::Transport)?;
    match receive(&mut reader, &mut buf, MSG_AUTH_RESULT, until, stop)? {
        Message::AuthResult(result) if result.ok && result.reason == auth_reason::OK => {}
        _ => return Err(Failure::Rejected("目标设备拒绝了本次连接")),
    }
    account::enable_reprobe(&reader, secret, Role::Controller, client, hello, route);
    Ok(Connected {
        reader,
        writer,
        hello,
        auth: buf,
        path: web_path(route.label()).into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lrc_proto::{legacy_peer_caps, AuthResult, MSG_HOST_CAPS};
    use lrc_relay::server::{Server, ServerConfig};
    use lrc_relay::{HostSession, PunchResult};
    use lrc_udp::{PeerMode, UdpConn};
    use std::thread;

    fn grant(signal: SocketAddr) -> Grant {
        Grant {
            id: "ab".repeat(16),
            secret: "cd".repeat(32),
            controller_id: "web-controller-0123".into(),
            target_id: "windows-target-0123".into(),
            target_name: "Windows".into(),
            signal: signal.to_string(),
            room: 42,
            tcp: Some("127.0.0.1:1".into()),
            tunnel: None,
            ttl_secs: 8,
        }
    }

    #[test]
    fn local_requires_exact_device_id_and_consent() {
        let target = "f0".repeat(16);
        let prefs = format!("{target}\ntrue\nfalse\nfalse\n");
        assert!(LocalHost::matches(&target, &prefs));
        assert!(!LocalHost::matches(&"ff".repeat(16), &prefs));
        assert!(!LocalHost::matches(
            &target,
            &format!("{target}\nfalse\ntrue\ntrue")
        ));
        assert!(!LocalHost::matches("same-name", "same-name\ntrue\n"));
        assert!(!LocalHost::matches(&target, &target));
        assert_eq!(web_path(link::PATH_TCP), "local_tcp");
        assert_eq!(web_path(link::PATH_DIRECT_UDP), "direct_udp");
    }

    #[test]
    fn local_tcp_does_not_retry_a_bad_host_proof() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let host = LocalHost(NonZeroU16::new(port).unwrap());
        let grant = grant("127.0.0.1:7801".parse().unwrap());
        let stop = AtomicBool::new(false);
        thread::scope(|scope| {
            let client = scope.spawn(|| host.connect(&grant, &stop));
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut socket = Conn::from_tcp(stream).unwrap();
            let mut buf = Vec::new();
            socket.recv(&mut buf).unwrap().unwrap();
            let Message::SessionHello(hello, SessionRoute::Tcp) = Message::decode(&buf).unwrap()
            else {
                panic!("expected a managed loopback hello");
            };
            assert_eq!(hello.client_id, [0xab; 16]);
            let server = ServerHello {
                version: PROTO_VERSION_V1,
                width: 800,
                height: 600,
                rotation: 0,
                nonce_s: [9; 16],
            };
            socket.send(&Message::ServerHello(server).encode()).unwrap();
            socket.send(&Message::HostProof([0; 32]).encode()).unwrap();
            assert_eq!(
                client.join().unwrap().err().unwrap(),
                "目标设备身份验证失败"
            );
            assert!(socket.recv(&mut buf).unwrap().is_none());
        });
    }

    #[test]
    fn cancellation_stops_pending_handshake() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let peer = socket.local_addr().unwrap();
        let (_, mut reader) = link::from_udp(UdpConn::new(socket, peer, PeerMode::Direct).unwrap());
        let stop = AtomicBool::new(false);
        let deadline = Instant::now() + Duration::from_secs(3);
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(20));
                stop.store(true, Ordering::Release);
            });
            let mut buf = Vec::new();
            assert!(matches!(
                receive(&mut reader, &mut buf, MSG_SERVER_HELLO, deadline, &stop),
                Err(Failure::Rejected(CANCELLED))
            ));
        });
        assert!(Instant::now() < deadline);
    }

    #[test]
    fn rejects_invalid_directory_fields_before_dialing() {
        let good = grant("127.0.0.1:7801".parse().unwrap());
        let invalid: [fn(&mut Grant); 8] = [
            |g| g.id.truncate(31),
            |g| g.secret.push('x'),
            |g| g.target_id = g.controller_id.clone(),
            |g| g.controller_id.push(' '),
            |g| g.room = 0,
            |g| g.ttl_secs = 0,
            |g| g.signal = "localhost:7801".into(),
            |g| g.signal = "0.0.0.0:0".into(),
        ];
        for change in invalid {
            let mut bad = good.clone();
            change(&mut bad);
            let error = validate(&bad).unwrap_err();
            assert!(!error.contains(&bad.secret));
        }
    }

    fn roundtrip(route: SessionRoute, wrong_proof: bool) {
        let mut server = Server::bind(ServerConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            ..ServerConfig::default()
        })
        .unwrap();
        let relay = server.local_addr().unwrap();
        let grant = grant(relay);
        let stop = AtomicBool::new(false);
        let hello = ServerHello {
            version: PROTO_VERSION_V1,
            width: 1920,
            height: 1080,
            rotation: 0,
            nonce_s: [7; 16],
        };
        let accepted = Message::AuthResult(AuthResult {
            ok: true,
            reason: auth_reason::OK,
        })
        .encode();
        thread::scope(|scope| {
            scope.spawn(|| server.run(&stop).unwrap());
            struct Stop<'a>(&'a AtomicBool);
            impl Drop for Stop<'_> {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let _stop = Stop(&stop);
            let mut host = HostSession::register(relay, grant.room, None).unwrap();
            let client = scope.spawn(|| connect(&grant, &stop));
            let peer = host.wait_peer(Duration::from_secs(3)).unwrap().unwrap();
            let mode = if route == SessionRoute::DirectUdp {
                assert!(matches!(
                    host.punch(peer, Duration::from_secs(2)).unwrap(),
                    PunchResult::Direct(_)
                ));
                PeerMode::Direct
            } else {
                // 不响应打洞，客户端应自动切到同一房间的中继。
                PeerMode::Relay {
                    relay,
                    src_tag: host.tag(),
                    dst_tag: lrc_relay::RELAY_DST_TAG_ROOM,
                }
            };
            let (mut writer, mut reader) =
                link::from_udp(UdpConn::new(host.take_socket(), peer, mode).unwrap());
            let until = Instant::now() + Duration::from_secs(6);
            let mut buf = Vec::new();
            let Message::SessionHello(open, path) = receive(
                &mut reader,
                &mut buf,
                lrc_proto::message::MSG_SESSION_HELLO,
                until,
                &stop,
            )
            .unwrap() else {
                panic!("缺少 SessionHello");
            };
            assert_eq!(open.version, PROTO_VERSION_V1);
            assert_eq!(open.client_id, [0xab; 16]);
            assert_eq!(path, route);
            writer.send(&Message::ServerHello(hello).encode()).unwrap();
            let signed_route = if wrong_proof {
                SessionRoute::Tcp
            } else {
                route
            };
            let proof = account::proof(&grant.secret, Role::Host, open, hello, signed_route);
            writer.send(&Message::HostProof(proof).encode()).unwrap();
            if wrong_proof {
                assert!(reader
                    .recv_timeout(&mut buf, Duration::from_millis(250))
                    .unwrap()
                    .is_none());
                let error = client.join().unwrap().err().unwrap();
                assert_eq!(error, "目标设备身份验证失败");
                return;
            }
            let Message::AuthRequest(request) = receive(
                &mut reader,
                &mut buf,
                lrc_proto::MSG_AUTH_REQUEST,
                until,
                &stop,
            )
            .unwrap() else {
                panic!("缺少 AuthRequest");
            };
            assert!(account::verify(
                &grant.secret,
                Role::Controller,
                open,
                hello,
                route,
                &request.mac
            ));
            writer.send(&accepted).unwrap();
            writer
                .send(&Message::HostCaps(legacy_peer_caps()).encode())
                .unwrap();
            let mut connected = client.join().unwrap().unwrap();
            assert_eq!(connected.hello, hello);
            assert_eq!(connected.auth, accepted);
            assert_eq!(connected.path, route.label());
            assert_eq!(connected.writer.path(), route.label());
            receive(&mut connected.reader, &mut buf, MSG_HOST_CAPS, until, &stop).unwrap();
        });
    }

    #[test]
    fn authenticates_on_direct_udp() {
        roundtrip(SessionRoute::DirectUdp, false);
    }

    #[test]
    fn authenticates_after_relay_fallback() {
        roundtrip(SessionRoute::RelayUdp, false);
    }

    #[test]
    fn withholds_controller_proof_on_mismatched_route() {
        roundtrip(SessionRoute::DirectUdp, true);
    }
}
