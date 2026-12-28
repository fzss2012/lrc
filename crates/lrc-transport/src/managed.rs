//! Private inherited pipes connect the host to its account supervisor.
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::link::{LinkReader, LinkWriter};
use crate::{account, link, Conn};
use lrc_udp::UdpConn;
use std::net::{SocketAddr, TcpListener};

/// Mirror changes from the UDP reader to local stats and the panel. There is
/// only one active session on each inherited host pipe.
#[derive(Default)]
pub struct PathStatus(std::sync::atomic::AtomicBool);

impl PathStatus {
    pub fn observe(&self, stats: &lrc_udp::UdpStats) {
        use std::sync::atomic::Ordering::Relaxed;
        if let Some(path) = stats.reprobe_path {
            let direct = path == link::PATH_DIRECT_UDP;
            if self.0.load(Relaxed) != direct {
                self.0.store(direct, Relaxed);
                event(&format!("path {path}"));
            }
        }
    }

    pub fn current(&self, initial: &'static str) -> &'static str {
        if self.0.load(std::sync::atomic::Ordering::Relaxed) {
            link::PATH_DIRECT_UDP
        } else {
            initial
        }
    }
}

pub trait ManagedSession: Send + Sync {
    fn end_by_user(&self);
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Lookup(String),
    Granted {
        id: String,
        secret: String,
        deadline: Instant,
    },
    Active {
        id: String,
        connection: Weak<dyn ManagedSession>,
    },
}

#[derive(Default)]
pub struct Managed {
    state: Mutex<State>,
    changed: Condvar,
}

pub fn event(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

impl Managed {
    pub fn start() -> Arc<Self> {
        let control = Arc::new(Self::default());
        let worker = Arc::clone(&control);
        std::thread::spawn(move || {
            for line in io::stdin().lock().lines() {
                match line {
                    Ok(line) => worker.command(&line),
                    Err(_) => break,
                }
            }
            // An orphan cannot receive revocations or check grants.
            std::process::exit(0);
        });
        control
    }

    fn command(&self, line: &str) {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        let mut state = self.state.lock().unwrap();
        match fields.as_slice() {
            ["grant", id, secret, ttl] if account::valid_secret(secret) => {
                let Ok(ttl) = ttl.parse::<u64>() else { return };
                if ttl > 0 && matches!(&*state, State::Lookup(waiting) if waiting == id) {
                    *state = State::Granted {
                        id: id.to_string(),
                        secret: secret.to_string(),
                        deadline: Instant::now() + Duration::from_secs(ttl.min(30)),
                    };
                }
            }
            ["revoke", id] => {
                let connection = match &*state {
                    State::Lookup(waiting) | State::Granted { id: waiting, .. }
                        if waiting == id =>
                    {
                        None
                    }
                    State::Active {
                        id: active,
                        connection,
                    } if active == id => connection.upgrade(),
                    _ => return,
                };
                *state = State::Idle;
                self.changed.notify_all();
                drop(state);
                if let Some(connection) = connection {
                    connection.end_by_user();
                }
                return;
            }
            _ => return,
        }
        self.changed.notify_all();
    }

    pub fn lookup(&self, id: &str) -> Option<String> {
        let mut state = self.state.lock().unwrap();
        *state = State::Lookup(id.to_owned());
        event(&format!("lookup {id}"));
        let (mut state, _) = self
            .changed
            .wait_timeout_while(state, Duration::from_secs(6), |s| {
                matches!(s, State::Lookup(_))
            })
            .unwrap();
        match &*state {
            State::Granted {
                id: got,
                secret,
                deadline,
            } if got == id && *deadline > Instant::now() => Some(secret.clone()),
            _ => {
                *state = State::Idle;
                None
            }
        }
    }

    pub fn activate<S: ManagedSession + 'static>(
        &self,
        id: &str,
        path: &str,
        session: &Arc<S>,
    ) -> bool {
        let mut state = self.state.lock().unwrap();
        if !matches!(&*state, State::Granted { id: got, deadline, .. } if got == id && *deadline > Instant::now())
        {
            return false;
        }
        *state = State::Active {
            id: id.to_owned(),
            connection: Arc::downgrade(session) as Weak<dyn ManagedSession>,
        };
        event(&format!("connected {id} {path}"));
        true
    }

    pub fn disconnected(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        if matches!(&*state, State::Active { id: got, .. } if got == id) {
            *state = State::Idle;
            event(&format!("disconnected {id}"));
        }
    }
}

/// 一条已经就绪的链路。
pub struct AcquiredLink {
    pub writer: LinkWriter,
    pub reader: LinkReader,
    /// 进 --stats 的 path= 字段（tcp / direct_udp / relay_udp）
    pub path: &'static str,
    /// UDP 路径时带上（读 rtt/loss 给 stats 与自适应控制器）
    pub udp: Option<Arc<UdpConn>>,
}

// Holding this sender until the session returns prevents the UDP worker from
// re-registering the room and replacing the relay tag of the active link.
pub type ManagedLink = (AcquiredLink, Option<std::sync::mpsc::Sender<()>>);

pub fn managed_links(
    listener: Option<&TcpListener>,
    signal: Option<SocketAddr>,
    room: u32,
    peer_wait: Duration,
    punch_timeout: Duration,
    direct_only: bool,
) -> Result<std::sync::mpsc::Receiver<ManagedLink>, String> {
    let (links, incoming) = std::sync::mpsc::sync_channel(0);
    if let Some(listener) = listener {
        let tcp = listener.try_clone().map_err(|e| e.to_string())?;
        event("tcp_ready");
        let links = links.clone();
        std::thread::spawn(move || loop {
            match Conn::accept(&tcp).and_then(link::from_tcp) {
                Ok((writer, reader)) => {
                    let link = AcquiredLink {
                        writer,
                        reader,
                        path: link::PATH_TCP,
                        udp: None,
                    };
                    let _ = links.try_send((link, None));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(200)),
            }
        });
    }
    if let Some(relay) = signal {
        std::thread::spawn(move || loop {
            let mut host = match lrc_relay::HostSession::register(relay, room, None) {
                Ok(host) => host,
                Err(e) => {
                    event("preparing");
                    log::warn!("登记设备房间失败：{e}");
                    std::thread::sleep(Duration::from_secs(1));
                    continue;
                }
            };
            event("ready");
            // Periodic re-registration also recovers from a relay restart.
            let Ok(Some(peer)) = host.wait_peer(peer_wait) else {
                continue;
            };
            let mode = match host.punch(peer, punch_timeout) {
                Ok(lrc_relay::PunchResult::Direct(_)) => lrc_udp::PeerMode::Direct,
                Ok(lrc_relay::PunchResult::Failed) if !direct_only => lrc_udp::PeerMode::Relay {
                    relay,
                    src_tag: host.tag(),
                    dst_tag: lrc_relay::RELAY_DST_TAG_ROOM,
                },
                _ => continue,
            };
            let path = mode.kind();
            // Preserve the signal-provided candidate for authenticated retries.
            // An explicit relay-only host must never contact the peer directly.
            let destination = if punch_timeout.is_zero() { relay } else { peer };
            let Ok(conn) = UdpConn::new(host.take_socket(), destination, mode) else {
                continue;
            };
            let udp = Arc::new(conn);
            let link = AcquiredLink {
                writer: LinkWriter::Udp(udp.clone()),
                reader: LinkReader::Udp(udp.clone()),
                path,
                udp: Some(udp),
            };
            let (slot, done) = std::sync::mpsc::channel();
            if links.try_send((link, Some(slot))).is_ok() {
                let _ = done.recv();
            }
        });
    }
    Ok(incoming)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revoked_lookup_cannot_be_reopened_by_a_delayed_grant() {
        let control = Managed::default();
        *control.state.lock().unwrap() = State::Lookup("session-a".into());
        let key = "aa".repeat(32);
        control.command(&format!("grant session-b {key} 20"));
        control.command(&format!("grant session-a {key} 0"));
        assert!(matches!(*control.state.lock().unwrap(), State::Lookup(_)));
        control.command(&format!("grant session-a {key} 20"));
        assert!(matches!(
            *control.state.lock().unwrap(),
            State::Granted { .. }
        ));
        control.command("revoke session-a");
        control.command(&format!("grant session-a {key} 30"));
        assert!(matches!(*control.state.lock().unwrap(), State::Idle));
    }
}
