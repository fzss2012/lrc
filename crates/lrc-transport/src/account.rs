//! Mutual challenge/response using a fresh directory secret for one target and controller.
use hmac::{Hmac, Mac};
use lrc_proto::{ClientHello, Message, ServerHello, SessionRoute};
use sha2::Sha256;

pub enum Role {
    Host,
    Controller,
}

/// Bind both nonces, the session ID, protocol version and initial geometry to the proof.
fn transcript(
    secret: &str,
    role: Role,
    client: ClientHello,
    server: ServerHello,
    route: SessionRoute,
) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(match role {
        Role::Host => b"LRC/session/v1/host",
        Role::Controller => b"LRC/session/v1/controller",
    });
    mac.update(&Message::SessionHello(client, route).encode());
    mac.update(&Message::ServerHello(server).encode());
    mac
}

pub fn proof(
    secret: &str,
    role: Role,
    client: ClientHello,
    server: ServerHello,
    route: SessionRoute,
) -> [u8; 32] {
    transcript(secret, role, client, server, route)
        .finalize()
        .into_bytes()
        .into()
}

pub fn verify(
    secret: &str,
    role: Role,
    client: ClientHello,
    server: ServerHello,
    route: SessionRoute,
    got: &[u8; 32],
) -> bool {
    transcript(secret, role, client, server, route)
        .verify_slice(got)
        .is_ok()
}

/// Arm background UDP checks only after the managed handshake succeeds.
/// Keys are direction-specific, scoped to this signed session and both nonces.
pub fn enable_reprobe(
    reader: &crate::link::LinkReader,
    secret: &str,
    role: Role,
    client: ClientHello,
    server: ServerHello,
    route: SessionRoute,
) {
    let crate::link::LinkReader::Udp(conn) = reader else { return };
    // A direct managed controller must also retire its pending room request.
    conn.confirm_peer();
    if route != SessionRoute::RelayUdp {
        return;
    }
    let key = |direction: Role| -> [u8; 32] {
        let mut mac = transcript(secret, direction, client, server, route);
        mac.update(b"LRC/session/path-check/v1");
        mac.finalize().into_bytes().into()
    };
    let host = key(Role::Host);
    let controller = key(Role::Controller);
    match role {
        Role::Host => conn.enable_reprobe(host, controller),
        Role::Controller => conn.enable_reprobe(controller, host),
    }
}

pub fn parse_id(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut id = [0; 16];
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(id)
}

pub fn valid_secret(secret: &str) -> bool {
    secret.len() == 64 && secret.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Short-lived grant read once from the panel's inherited pipe.
#[derive(Clone)]
pub struct ViewerGrant {
    pub id: [u8; 16],
    pub secret: String,
    pub signal: Option<String>,
    pub room: u32,
    pub tcp: Option<String>,
    pub tunnel: Option<String>,
}

impl ViewerGrant {
    pub fn parse(line: &str) -> Result<Self, String> {
        use std::net::SocketAddr;
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let [id, key, signal, room, tcp, tunnel] = fields.as_slice() else {
            return Err("会话参数不完整".into());
        };
        let id = parse_id(id).ok_or("会话标识无效")?;
        if !valid_secret(key) {
            return Err("本次会话凭据无效".into());
        }
        let room = room.parse::<u32>().map_err(|_| "信令房间无效")?;
        let signal = match *signal {
            "-" => None,
            addr => Some(addr.parse::<SocketAddr>().map_err(|_| "信令地址无效")?),
        };
        let endpoint = |value: &str| {
            if value.contains('%') {
                return None;
            }
            let addr = value.parse::<SocketAddr>().ok()?;
            let ip = addr.ip().to_canonical();
            let usable = match ip {
                std::net::IpAddr::V4(v4) => {
                    let first = v4.octets()[0];
                    first != 0 && first < 240 && !v4.is_link_local()
                }
                std::net::IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 != 0xfe80,
            };
            let normalized = SocketAddr::new(ip, addr.port());
            (addr.port() > 0
                && usable
                && !ip.is_loopback()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && !signal.is_some_and(|s| s.port() == addr.port() && s.ip().to_canonical() == ip))
            .then(|| normalized.to_string())
        };
        let connect = endpoint(tcp);
        let tunnel = endpoint(tunnel).filter(|addr| Some(addr) != connect.as_ref());
        if signal.is_none() && connect.is_none() && tunnel.is_none() {
            return Err("目标设备没有可拨的连接入口".into());
        }
        Ok(Self {
            id,
            secret: key.to_string(),
            signal: signal.map(|s| s.to_string()),
            room,
            tcp: connect,
            tunnel,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_is_bound_to_role_session_and_handshake() {
        let mut client = ClientHello {
            version: 1,
            client_id: [3; 16],
            nonce_c: [4; 16],
        };
        let server = ServerHello {
            version: 1,
            width: 800,
            height: 600,
            rotation: 0,
            nonce_s: [5; 16],
        };
        let tag = proof("first", Role::Host, client, server, SessionRoute::Tcp);
        assert!(verify(
            "first",
            Role::Host,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
        assert!(!verify(
            "second",
            Role::Host,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
        assert!(!verify(
            "first",
            Role::Controller,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
        assert!(!verify(
            "first",
            Role::Host,
            client,
            server,
            SessionRoute::Tunnel,
            &tag
        ));
        client.client_id[0] ^= 1;
        assert!(!verify(
            "first",
            Role::Host,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
    }
}
