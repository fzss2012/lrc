//! Private inherited pipes connect the host to its account supervisor.
use std::io::{self, BufRead, Write};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

use crate::session::Shared;
use lrc_transport::account;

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
        connection: Weak<Shared>,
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

    pub fn activate(&self, id: &str, path: &str, session: &Arc<Shared>) -> bool {
        let mut state = self.state.lock().unwrap();
        if !matches!(&*state, State::Granted { id: got, deadline, .. } if got == id && *deadline > Instant::now())
        {
            return false;
        }
        *state = State::Active {
            id: id.to_owned(),
            connection: Arc::downgrade(session),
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
        assert!(matches!(*control.state.lock().unwrap(), State::Granted { .. }));
        control.command("revoke session-a");
        control.command(&format!("grant session-a {key} 30"));
        assert!(matches!(*control.state.lock().unwrap(), State::Idle));
    }
}
