//! A managed relay link can move traffic to its original, authenticated peer.
//! Probe traffic never enters the reliable stream, changes its sequence space,
//! or resets its dead timer. A port change on the signaled IP requires a
//! fresh signed request and two independent return-path checks.
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::{RELAY_HDR, RELAY_IN, RELAY_OUT};

const PROBE: u8 = 0x85;
const OFFER: u8 = 1;
const CHALLENGE: u8 = 2;
const RESPONSE: u8 = 3;
const SIZE: usize = 2 + 8 + 32;
const INTERVAL: Duration = Duration::from_millis(500);
const LEASE: Duration = Duration::from_millis(1750);

struct PortCheck {
    addr: SocketAddr,
    seen: Instant,
}

pub(super) struct Probes {
    relay: SocketAddr,
    peer: SocketAddr,
    tx: [u8; 32],
    rx: [u8; 32],
    next_offer: Instant,
    next_probe: Instant,
    offered: bool,
    serial: u64,
    answered: bool,
    streak: u8,
    last_good: Option<Instant>,
    peer_serial: u64,
    peer_seen: Option<Instant>,
    checking: Option<PortCheck>,
    next_port_check: Instant,
    pub direct: bool,
}

fn sign(key: &[u8; 32], data: &[u8]) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("valid HMAC key");
    mac.update(data);
    mac
}

fn packet(key: &[u8; 32], kind: u8, serial: u64) -> [u8; SIZE] {
    let mut buf = [0; SIZE];
    buf[0] = PROBE;
    buf[1] = kind;
    buf[2..10].copy_from_slice(&serial.to_be_bytes());
    let tag = sign(key, &buf[..10]).finalize().into_bytes();
    buf[10..].copy_from_slice(&tag);
    buf
}

impl Probes {
    pub fn new(relay: SocketAddr, peer: SocketAddr, tx: [u8; 32], rx: [u8; 32]) -> Self {
        let now = Instant::now();
        Self {
            relay,
            peer,
            tx,
            rx,
            next_offer: now,
            next_probe: now,
            offered: false,
            serial: 0,
            answered: false,
            streak: 0,
            last_good: None,
            peer_serial: 0,
            peer_seen: None,
            checking: None,
            next_port_check: now,
            direct: false,
        }
    }

    pub fn tick(&mut self, sock: &UdpSocket, now: Instant) {
        // Old peers ignore the reserved datagram. Keep the room and relay NAT
        // mapping alive after promotion in case the direct path disappears.
        if now >= self.next_offer {
            let mut offer = [0; RELAY_HDR + SIZE];
            offer[0] = RELAY_OUT;
            offer[RELAY_HDR..].copy_from_slice(&packet(&self.tx, OFFER, 0));
            let _ = sock.send_to(&offer, self.relay);
            self.next_offer = now + Duration::from_secs(if self.offered { 4 } else { 1 });
        }
        if !self.offered {
            return;
        }
        if self.direct
            && (!self.peer_recent(now)
                || self
                    .last_good
                    .is_none_or(|t| now.saturating_duration_since(t) >= LEASE))
        {
            self.direct = false;
            self.streak = 0;
        }
        if now >= self.next_probe {
            if !self.answered || now.saturating_duration_since(self.next_probe) >= INTERVAL {
                self.streak = 0;
                self.checking = None;
            }
            self.challenge(sock, now);
        }
    }

    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    fn target(&self) -> SocketAddr {
        self.checking.as_ref().map_or(self.peer, |p| p.addr)
    }

    fn challenge(&mut self, sock: &UdpSocket, now: Instant) {
        self.answered = false;
        self.next_probe = now + INTERVAL;
        // Even a peer holding its own signing key must receive packets at
        // the new port. Keep serials increasing for existing implementations.
        let mut step = 1;
        if self.checking.is_some() {
            let mut random = [0; 8];
            if getrandom::getrandom(&mut random).is_ok() {
                // Two independent 48-bit offsets leave room for repeated
                // address changes within a monotonically increasing u64.
                step += u64::from_be_bytes(random) >> 16;
            } else {
                self.checking = None;
                self.streak = 0;
            }
        }
        let Some(serial) = self.serial.checked_add(step) else {
            self.checking = None;
            self.answered = true;
            self.streak = 0;
            return;
        };
        self.serial = serial;
        let _ = sock.send_to(&packet(&self.tx, CHALLENGE, serial), self.target());
    }

    fn peer_recent(&self, now: Instant) -> bool {
        self.peer_seen
            .is_some_and(|t| now.saturating_duration_since(t) < LEASE)
    }

    /// Only a fresh authenticated challenge from the signaled IP may
    /// nominate its source port. Keep at most one trial on an idle route.
    fn check_port(&mut self, sock: &UdpSocket, from: SocketAddr, n: u64, now: Instant) {
        if !self.offered || self.direct || self.peer_recent(now) {
            return;
        }
        if let Some(check) = &mut self.checking {
            if check.addr == from {
                check.seen = now;
                self.peer_serial = n;
                // Both endpoints may be validating a new mapping at once.
                let _ = sock.send_to(&packet(&self.tx, RESPONSE, n), from);
            }
        } else if now >= self.next_port_check {
            self.peer_serial = n;
            self.next_port_check = now + LEASE;
            self.checking = Some(PortCheck {
                addr: from,
                seen: now,
            });
            self.streak = 0;
            self.challenge(sock, now);
        }
    }

    /// Allow ordinary packets from the relay, and from the validated peer
    /// during a short overlap while the two directions change independently.
    pub fn accept(&mut self, sock: &UdpSocket, from: SocketAddr, raw: &[u8], now: Instant) -> bool {
        let relayed = from == self.relay;
        let data = if relayed {
            if raw.len() <= RELAY_HDR || raw[0] != RELAY_IN {
                return false;
            }
            &raw[RELAY_HDR..]
        } else if from.ip() == self.peer.ip() && from.port() != 0 && raw.first() != Some(&RELAY_IN)
        {
            raw
        } else {
            return false;
        };
        if data.first() != Some(&PROBE) {
            return relayed || (from == self.peer && self.peer_recent(now));
        }
        if data.len() != SIZE
            || sign(&self.rx, &data[..10])
                .verify_slice(&data[10..])
                .is_err()
        {
            return false;
        }
        let n = u64::from_be_bytes(data[2..10].try_into().unwrap());
        match data[1] {
            OFFER if relayed && n == 0 => self.offered = true,
            CHALLENGE if !relayed && n > self.peer_serial => {
                if from != self.peer {
                    self.check_port(sock, from, n, now);
                    return false;
                }
                self.peer_serial = n;
                self.peer_seen = Some(now);
                let _ = sock.send_to(&packet(&self.tx, RESPONSE, n), self.peer);
            }
            RESPONSE
                if !relayed
                    && from == self.target()
                    && n != 0
                    && n == self.serial
                    && !self.answered
                    && now < self.next_probe =>
            {
                self.answered = true;
                self.streak = self.streak.saturating_add(1);
                if self.checking.is_some() && self.streak < 2 {
                    return false;
                }
                if let Some(check) = self.checking.take() {
                    self.peer = check.addr;
                    self.peer_seen = Some(check.seen);
                    log::info!("UDP 对端端口变化，已通过双向认证探测");
                }
                self.last_good = Some(now);
                if self.streak >= 2 && self.peer_recent(now) {
                    self.direct = true;
                }
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TX: [u8; 32] = [0x17; 32];
    const RX: [u8; 32] = [0x64; 32];

    fn socket() -> UdpSocket {
        UdpSocket::bind("127.0.0.1:0").unwrap()
    }

    fn offer() -> Vec<u8> {
        let mut data = vec![RELAY_IN, 0, 0, 0, 1];
        data.extend_from_slice(&packet(&RX, OFFER, 0));
        data
    }

    fn read_challenge(sock: &UdpSocket) -> u64 {
        let mut msg = [0; SIZE];
        sock.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(sock.recv(&mut msg).unwrap(), SIZE);
        let n = u64::from_be_bytes(msg[2..10].try_into().unwrap());
        assert_eq!(msg, packet(&TX, CHALLENGE, n));
        n
    }

    #[test]
    fn a_new_port_requires_two_signed_return_path_checks() {
        let (sock, relay, old, new) = (socket(), socket(), socket(), socket());
        let r = relay.local_addr().unwrap();
        let previous = old.local_addr().unwrap();
        let addr = new.local_addr().unwrap();
        let mut probes = Probes::new(r, previous, TX, RX);
        let now = Instant::now();
        let request = packet(&RX, CHALLENGE, 1);
        probes.accept(&sock, addr, &request, now); // no peer capability yet
        assert!(probes.checking.is_none());
        probes.accept(&sock, r, &offer(), now);
        probes.accept(&sock, addr, &request, now);
        let first = read_challenge(&new);
        let response = packet(&RX, RESPONSE, first);
        probes.accept(&sock, previous, &response, now);
        probes.accept(&sock, addr, &packet(&TX, RESPONSE, first), now);
        assert_eq!(probes.streak, 0);
        probes.accept(&sock, addr, &response, now);
        probes.accept(&sock, addr, &response, now);
        assert_eq!(probes.streak, 1);
        assert!(!probes.direct);
        assert_eq!(probes.peer(), previous);
        assert!(!probes.accept(&sock, addr, &[1], now));
        let next = now + INTERVAL;
        probes.tick(&sock, next);
        let second = read_challenge(&new);
        assert!(second > first);
        probes.accept(&sock, addr, &response, next);
        assert!(!probes.direct);
        probes.accept(&sock, addr, &packet(&RX, RESPONSE, second), next);
        assert!(probes.direct);
        assert_eq!(probes.peer(), addr);
        assert!(probes.accept(&sock, addr, &[1], next));
        assert!(!probes.accept(&sock, previous, &[1], next));
        probes.accept(&sock, previous, &packet(&RX, CHALLENGE, 2), next);
        assert!(probes.checking.is_none(), "do not disturb a healthy path");
    }

    #[test]
    fn forged_replayed_or_expired_probes_cannot_move_a_peer() {
        let (sock, relay, old, new) = (socket(), socket(), socket(), socket());
        let r = relay.local_addr().unwrap();
        let previous = old.local_addr().unwrap();
        let addr = new.local_addr().unwrap();
        let mut probes = Probes::new(r, previous, TX, RX);
        let now = Instant::now();
        probes.accept(&sock, r, &offer(), now);
        let request = packet(&RX, CHALLENGE, 1);
        let mut invalid = request;
        invalid[SIZE - 1] ^= 1;
        probes.accept(&sock, addr, &invalid, now);
        probes.accept(&sock, addr, &packet(&TX, CHALLENGE, 1), now);
        probes.accept(&sock, "127.0.0.2:12345".parse().unwrap(), &request, now);
        let mut wrapped = vec![RELAY_IN, 0, 0, 0, 1];
        wrapped.extend_from_slice(&request);
        probes.accept(&sock, r, &wrapped, now);
        assert!(!probes.accept(&sock, addr, &[0xff], now));
        assert!(probes.checking.is_none());
        probes.accept(&sock, addr, &request, now);
        let first = read_challenge(&new);
        probes.accept(&sock, addr, &packet(&RX, RESPONSE, first), now + INTERVAL);
        probes.tick(&sock, now + INTERVAL);
        assert!(probes.checking.is_none());
        probes.accept(&sock, addr, &request, now + LEASE);
        assert!(probes.checking.is_none());
        assert!(!probes.direct);
        assert_eq!(probes.peer(), previous);
    }

    #[test]
    fn only_fresh_authenticated_round_trips_promote_and_expiry_falls_back() {
        let (sock, relay, peer) = (socket(), socket(), socket());
        let (r, p) = (relay.local_addr().unwrap(), peer.local_addr().unwrap());
        let mut probes = Probes::new(r, p, TX, RX);
        let now = Instant::now();
        probes.tick(&sock, now);
        assert_eq!(probes.serial, 0); // old relay-only peer
        probes.accept(&sock, r, &offer(), now);
        probes.tick(&sock, now);
        assert!(!probes.accept(&sock, p, &[1, 2, 3], now));
        probes.accept(&sock, p, &packet(&RX, CHALLENGE, 1), now);
        assert!(probes.accept(&sock, p, &[1, 2, 3], now));
        let reply = packet(&RX, RESPONSE, 1);
        probes.accept(&sock, p, &reply, now);
        probes.accept(&sock, p, &reply, now);
        assert_eq!(probes.streak, 1);
        assert!(!probes.direct);
        let next = now + INTERVAL;
        probes.tick(&sock, next);
        probes.accept(&sock, p, &reply, next);
        assert!(!probes.direct);
        probes.accept(&sock, p, &packet(&RX, RESPONSE, 2), next);
        assert!(probes.direct);
        probes.tick(&sock, next + LEASE);
        assert!(!probes.direct);
        assert!(!probes.accept(&sock, p, &[1, 2, 3], next + LEASE));
        assert!(probes.accept(&sock, r, &[RELAY_IN, 0, 0, 0, 1, 1], next + LEASE));
    }

    #[test]
    fn invalid_direction_origin_type_or_tag_never_switches_the_route() {
        let (sock, relay, peer) = (socket(), socket(), socket());
        let (r, p) = (relay.local_addr().unwrap(), peer.local_addr().unwrap());
        let mut probes = Probes::new(r, p, TX, RX);
        let now = Instant::now();
        let mut invalid = offer();
        invalid[12] ^= 1;
        probes.accept(&sock, r, &invalid, now);
        probes.accept(&sock, p, &offer(), now);
        assert!(!probes.offered);
        probes.accept(&sock, r, &offer(), now);
        for n in 1..=5 {
            let t = now + INTERVAL * n;
            probes.tick(&sock, t);
            let seq = u64::from(n);
            probes.accept(&sock, p, &packet(&RX, CHALLENGE, seq), t);
            probes.accept(&sock, p, &packet(&TX, RESPONSE, seq), t);
            probes.accept(&sock, r, &packet(&RX, RESPONSE, seq), t);
            probes.accept(
                &sock,
                sock.local_addr().unwrap(),
                &packet(&RX, RESPONSE, seq),
                t,
            );
            let mut wrapped = vec![RELAY_IN, 0, 0, 0, 1];
            wrapped.extend_from_slice(&packet(&RX, RESPONSE, seq));
            probes.accept(&sock, r, &wrapped, t);
            assert!(!probes.direct);
            assert_eq!(probes.streak, 0);
        }
    }
}
