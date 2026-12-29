//! Optional egress for a browser on this machine. The browser keeps both
//! endpoints of DTLS/SCTP unchanged. Only ICE datagrams and encrypted records
//! go between loopback and a socket pinned to the configured physical uplink.
#[cfg(target_os = "linux")]
use hmac::{Hmac, Mac};
#[cfg(target_os = "linux")]
use sha1::Sha1;
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const COOKIE: [u8; 4] = 0x2112a442u32.to_be_bytes();
const MAX_SDP: usize = 12 * 1024;
const PATHS: usize = 2;

pub(crate) struct LocalPath(Arc<AtomicBool>);
impl LocalPath {
    pub fn used(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

struct Candidate {
    local: UdpSocket,
    outer: UdpSocket,
    mapped: SocketAddrV4,
}

pub(crate) struct Pending {
    paths: Vec<Candidate>,
    browser: Credentials,
    ports: Vec<u16>,
}

struct Credentials {
    user: String,
    password: String,
}

impl Credentials {
    fn parse(sdp: &str) -> Option<Self> {
        let value = |key: &str| {
            let mut found = sdp.lines().filter_map(|line| line.strip_prefix(key));
            let v = found.next()?;
            (found.next().is_none() && v.is_ascii() && v.len() <= 256).then(|| v.to_owned())
        };
        let user = value("a=ice-ufrag:")?;
        let password = value("a=ice-pwd:")?;
        (user.len() >= 4 && password.len() >= 22).then_some(Self { user, password })
    }
}

// Use only real IPv4 server-reflexive RTP-component UDP candidates, never
// remote host, mDNS, TURN, loopback, private or privileged destinations.
fn public(addr: SocketAddrV4) -> bool {
    let ip = addr.ip();
    let [a, b, c, _] = ip.octets();
    addr.port() >= 1024
        && a != 0
        && a < 224
        && !ip.is_loopback()
        && !ip.is_private()
        && !ip.is_link_local()
        && !ip.is_documentation()
        && !(a == 100 && (64..=127).contains(&b))
        && !(a == 198 && (18..=19).contains(&b))
        && !(a == 192 && b == 0 && c == 0)
}

fn candidates<'a>(sdp: &'a str, kind: &'a str) -> impl Iterator<Item = (&'a str, u16)> {
    sdp.lines().filter_map(move |line| {
        let mut f = line.strip_prefix("a=candidate:")?.split_ascii_whitespace();
        if f.nth(1)? != "1" || !f.next()?.eq_ignore_ascii_case("udp") {
            return None;
        }
        let host = f.nth(1)?;
        let port = f.next()?.parse::<u16>().ok()?;
        (f.next()? == "typ" && f.next()? == kind && port >= 1024).then_some((host, port))
    })
}

fn reflexive(sdp: &str) -> impl Iterator<Item = SocketAddrV4> + '_ {
    candidates(sdp, "srflx")
        .filter_map(|(host, port)| Some(SocketAddrV4::new(host.parse().ok()?, port)))
        .filter(|a| public(*a))
}

fn insert(sdp: &mut String, candidate: &str) -> bool {
    if sdp.len() + candidate.len() > MAX_SDP || !sdp.ends_with('\n') {
        return false;
    }
    let pos = sdp
        .find("\na=end-of-candidates")
        .map_or(sdp.len(), |i| i + 1);
    sdp.insert_str(pos, candidate);
    true
}

// The LRC STUN service returns a single XOR-MAPPED-ADDRESS. Match its
// endpoint, transaction ID, address family and lengths before using it.
fn mapping(reply: &[u8], request: &[u8; 20]) -> Option<SocketAddrV4> {
    if reply.len() != 32
        || reply[..4] != [1, 1, 0, 12]
        || reply[4..20] != request[4..]
        || reply[20..26] != [0, 0x20, 0, 8, 0, 1]
    {
        return None;
    }
    let port = u16::from_be_bytes(reply[26..28].try_into().ok()?) ^ 0x2112;
    let ip = u32::from_be_bytes(reply[28..32].try_into().ok()?) ^ u32::from_be_bytes(COOKIE);
    let addr = SocketAddrV4::new(ip.into(), port);
    public(addr).then_some(addr)
}

impl Pending {
    pub fn prepare(offer: &mut String) -> Option<Self> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        let signal = std::env::var("LRC_WEB_LOCAL_ICE")
            .ok()?
            .parse::<SocketAddrV4>()
            .ok()?;
        let browser = Credentials::parse(offer)?;
        let ports: Vec<_> = candidates(offer, "host").take(8).map(|(_, p)| p).collect();
        if ports.is_empty() || reflexive(offer).next().is_none() {
            return None;
        }
        let mut sockets = Vec::new();
        for _ in 0..PATHS {
            let outer = lrc_relay::bind_pinned_v4(signal).ok()?;
            let mut request = [0; 20];
            request[1] = 1;
            request[4..8].copy_from_slice(&COOKIE);
            getrandom::getrandom(&mut request[8..]).ok()?;
            outer.send_to(&request, signal).ok()?;
            sockets.push((outer, request));
        }
        let until = Instant::now() + Duration::from_millis(420);
        let mut paths = Vec::new();
        for (outer, request) in sockets {
            let wait = until
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            if outer.set_read_timeout(Some(wait)).is_err() {
                continue;
            }
            let mut buf = [0; 64];
            let Ok((n, source)) = outer.recv_from(&mut buf) else {
                continue;
            };
            if source != signal.into() {
                continue;
            }
            let Some(mapped) = mapping(&buf[..n], &request) else {
                continue;
            };
            // Never advertise this gateway's address to an unrelated network.
            if !reflexive(offer).any(|addr| addr.ip() == mapped.ip()) {
                continue;
            }
            let Ok(local) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else {
                continue;
            };
            let foundation = 8900 + paths.len();
            let line = format!(
                "a=candidate:{foundation} 1 udp 1677721855 {} {} typ srflx raddr 0.0.0.0 rport 0\r\n",
                mapped.ip(), mapped.port()
            );
            if insert(offer, &line) {
                paths.push(Candidate {
                    local,
                    outer,
                    mapped,
                });
            }
        }
        (!paths.is_empty()).then_some(Self {
            paths,
            browser,
            ports,
        })
    }

    pub fn attach(self, answer: &mut String) -> Option<LocalPath> {
        let remote = Credentials::parse(answer)?;
        let mut peers = Vec::new();
        for addr in reflexive(answer) {
            if !peers.contains(&addr) && !self.paths.iter().any(|p| p.mapped.ip() == addr.ip()) {
                peers.push(addr);
            }
        }
        if peers.is_empty() {
            return None;
        }
        let path = LocalPath(Arc::new(AtomicBool::new(false)));
        let keys = Arc::new(Keys {
            outbound: format!("{}:{}", remote.user, self.browser.user),
            inbound: format!("{}:{}", self.browser.user, remote.user),
            browser: self.browser.password,
            peer: remote.password,
            ports: self.ports,
        });
        let mut added = 0;
        for (i, c) in self.paths.into_iter().enumerate() {
            let Ok(addr) = c.local.local_addr() else {
                continue;
            };
            if c.outer.connect(peers[i % peers.len()]).is_err() {
                continue;
            }
            let foundation = 8900 + i;
            let line = format!(
                "a=candidate:{foundation} 1 udp 1509949439 127.0.0.1 {} typ host\r\n",
                addr.port()
            );
            let route = Arc::downgrade(&path.0);
            let credentials = keys.clone();
            if answer.len() + line.len() <= MAX_SDP
                && answer.ends_with('\n')
                && std::thread::Builder::new()
                    .name("lrc-local-ice".into())
                    .spawn(move || c.run(route, &credentials))
                    .is_ok()
            {
                insert(answer, &line);
                added += 1;
            }
        }
        if added > 0 {
            log::info!("WebRTC 本机网卡候选已就绪 count={added}");
            Some(path)
        } else {
            None
        }
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct Keys {
    outbound: String,
    inbound: String,
    browser: String,
    peer: String,
    ports: Vec<u16>,
}

// Before accepting DTLS in either direction verify ICE's short-term
// MESSAGE-INTEGRITY with the recipient's credentials. The STUN header length
// for verification ends at MESSAGE-INTEGRITY, excluding FINGERPRINT.
#[cfg(target_os = "linux")]
fn authenticated(msg: &[u8], user: &str, password: &str, response_password: &str) -> Option<bool> {
    if msg.len() < 20
        || msg[4..8] != COOKIE
        || u16::from_be_bytes([msg[2], msg[3]]) as usize != msg.len() - 20
    {
        return None;
    }
    let request = match &msg[..2] {
        [0, 1] => true,
        [1, 1] => false,
        _ => return None,
    };
    let mut pos = 20;
    let mut username = None;
    while pos < msg.len() {
        let [a, b, h, l] = *msg.get(pos..)?.first_chunk::<4>()?;
        let size = u16::from_be_bytes([h, l]) as usize;
        let data = msg.get(pos + 4..pos + 4 + size)?;
        match u16::from_be_bytes([a, b]) {
            6 if username.is_none() => username = Some(data),
            6 => return None,
            8 if size == 20 => {
                if request && username != Some(user.as_bytes()) {
                    return None;
                }
                let key = if request { password } else { response_password };
                let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).ok()?;
                mac.update(&msg[..2]);
                mac.update(&((pos + 4) as u16).to_be_bytes());
                mac.update(&msg[4..pos]);
                mac.verify_slice(data).ok()?;
                return Some(request);
            }
            _ => {}
        }
        pos += 4 + size.next_multiple_of(4);
    }
    None
}

impl Candidate {
    #[cfg(not(target_os = "linux"))]
    fn run(self, _: Weak<AtomicBool>, _: &Keys) {}

    #[cfg(target_os = "linux")]
    fn run(self, route: Weak<AtomicBool>, keys: &Keys) {
        use rustix::event::{poll, PollFd, PollFlags, Timespec};
        if self.local.set_nonblocking(true).is_err() || self.outer.set_nonblocking(true).is_err() {
            return;
        }
        let wait = Timespec {
            tv_sec: 0,
            tv_nsec: 150_000_000,
        };
        let mut fds = [
            PollFd::new(&self.local, PollFlags::IN),
            PollFd::new(&self.outer, PollFlags::IN),
        ];
        let mut client = None;
        let mut peer_proven = false;
        let mut established = false;
        let started = Instant::now();
        let mut buf = [0; 4096];
        while route.strong_count() > 0
            && (established || started.elapsed() < Duration::from_secs(8))
        {
            if poll(&mut fds, Some(&wait)).is_err() {
                break;
            }
            for (i, fd) in fds.iter().enumerate() {
                let outgoing = i == 0;
                let (src, dst) = if outgoing {
                    (&self.local, &self.outer)
                } else {
                    (&self.outer, &self.local)
                };
                if fd.revents().is_empty() {
                    continue;
                }
                let Ok((n, from)) = src.recv_from(&mut buf) else {
                    continue;
                };
                if route.strong_count() == 0 {
                    return;
                }
                let data = &buf[..n];
                if outgoing
                    && (!from.ip().is_loopback()
                        || !keys.ports.contains(&from.port())
                        || client.is_some_and(|addr| addr != from))
                {
                    continue;
                }
                if !outgoing && client.is_none() {
                    continue;
                }
                if data.len() >= 13 && (20..=25).contains(&data[0]) && data[1] == 0xfe {
                    if !peer_proven {
                        continue;
                    }
                    if !established {
                        established = true;
                        if let Some(used) = route.upgrade() {
                            used.store(true, Ordering::Relaxed);
                        }
                        log::info!("WebRTC 本机网卡已双向验证，正在传输 DTLS");
                    }
                } else if outgoing {
                    let Some(request) =
                        authenticated(data, &keys.outbound, &keys.peer, &keys.browser)
                    else {
                        continue;
                    };
                    if client.is_none() {
                        if !request || self.local.connect(from).is_err() {
                            continue;
                        }
                        client = Some(from);
                    }
                } else {
                    if authenticated(data, &keys.inbound, &keys.browser, &keys.peer).is_none() {
                        continue;
                    }
                    peer_proven = true;
                }
                let _ = dst.send(data);
            }
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    fn check(user: &str, key: &str) -> Vec<u8> {
        let mut msg = vec![0; 20];
        msg[1] = 1;
        msg[4..8].copy_from_slice(&COOKIE);
        msg.extend([0, 6, 0, user.len() as u8]);
        msg.extend(user.as_bytes());
        msg.resize(msg.len().next_multiple_of(4), 0);
        let len = (msg.len() + 4) as u16;
        msg[2..4].copy_from_slice(&len.to_be_bytes());
        let mut mac = Hmac::<Sha1>::new_from_slice(key.as_bytes()).unwrap();
        mac.update(&msg);
        msg.extend([0, 8, 0, 20]);
        msg.extend(mac.finalize().into_bytes());
        msg
    }

    #[test]
    fn only_public_udp_server_reflexive_addresses_are_eligible() {
        let mut sdp = "v=0\r\na=end-of-candidates\r\n".to_string();
        for candidate in [
            "1 udp 1 10.4.5.6 5400 typ srflx",
            "1 udp 1 127.0.0.1 5555 typ srflx",
            "1 udp 1 118.24.79.47 7777 typ host",
            "1 udp 1 118.24.79.47 7777 typ relay",
            "1 tcp 1 118.24.79.47 7777 typ srflx",
            "1 udp 1 118.24.79.47 443 typ srflx",
            "2 udp 1 118.24.79.47 8888 typ srflx",
            "1 udp 1 118.24.79.47 7801 typ srflx",
        ] {
            assert!(insert(&mut sdp, &format!("a=candidate:a {candidate}\r\n")));
        }
        assert!(sdp.ends_with("a=end-of-candidates\r\n"));
        assert_eq!(
            reflexive(&sdp).collect::<Vec<_>>(),
            vec!["118.24.79.47:7801".parse::<SocketAddrV4>().unwrap()]
        );
        assert!(!insert(&mut sdp, &"x".repeat(MAX_SDP)));
    }

    #[test]
    fn local_packets_need_credentials_both_ways_and_expire_with_the_attempt() {
        let endpoint = || {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            s.set_read_timeout(Some(Duration::from_millis(500)))
                .unwrap();
            s
        };
        let (client, peer, local, outer) = (endpoint(), endpoint(), endpoint(), endpoint());
        outer.connect(peer.local_addr().unwrap()).unwrap();
        peer.connect(outer.local_addr().unwrap()).unwrap();
        client.connect(local.local_addr().unwrap()).unwrap();
        let keys = Keys {
            outbound: "peer:browser".into(),
            inbound: "browser:peer".into(),
            peer: "p".repeat(24),
            browser: "b".repeat(24),
            ports: vec![client.local_addr().unwrap().port()],
        };
        let local_check = check(&keys.outbound, &keys.peer);
        let peer_check = check(&keys.inbound, &keys.browser);
        let wrong = check(&keys.outbound, "not-the-key");
        let bad_user = check("not-the-user", &keys.peer);
        let mut dtls = [0u8; 13];
        dtls[..3].copy_from_slice(&[23, 0xfe, 0xfd]);
        let candidate = Candidate {
            local,
            outer,
            mapped: "127.0.0.1:8000".parse().unwrap(),
        };
        let owner = LocalPath(Arc::new(AtomicBool::new(false)));
        let route = Arc::downgrade(&owner.0);
        let worker = std::thread::spawn(move || candidate.run(route, &keys));
        let mut buf = [0; 512];
        for invalid in [&wrong[..], &bad_user, &dtls, &local_check[..18]] {
            client.send(invalid).unwrap();
        }
        client.send(&local_check).unwrap();
        let n = peer.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], &local_check);
        peer.send(&dtls).unwrap();
        peer.send(&wrong).unwrap();
        peer.send(&peer_check).unwrap();
        let n = client.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], &peer_check);
        assert!(!owner.used());
        client.send(b"cleartext").unwrap();
        client.send(&dtls).unwrap();
        let n = peer.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], &dtls);
        assert!(owner.used());
        drop(owner);
        worker.join().unwrap();
    }
}
