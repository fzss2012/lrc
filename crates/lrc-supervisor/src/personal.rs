//! The panel and personal supervisor share an in-process command channel. The directory
//! worker serializes HTTPS requests while the supervisor remains free to close entrances.
use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use lrc_directory::{
    Device, DirectoryClient, DirectoryError, Grant, Report, Session, Snapshot, DEFAULT_ENDPOINT,
    DEFAULT_SIGNAL,
};

use crate::personal_store::{vault, write_atomic, Credential, Preferences};
use crate::{config_file, Config, Daemon};

const HEARTBEAT: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersonalSnapshot {
    pub device_id: String,
    pub name: String,
    pub account: Option<String>,
    pub allow: bool,
    pub ssh_enabled: bool,
    pub ssh_configured: bool,
    pub ssh_ready: bool,
    pub host_ready: bool,
    pub directory_fresh: bool,
    pub updated_at: u64,
    pub revision: u64,
    pub devices: Vec<Device>,
    pub incoming_name: Option<String>,
    pub incoming_path: Option<String>,
    pub sessions: Vec<Session>,
    pub error: Option<String>,
}

impl PersonalSnapshot {
    pub fn controller_name(&self, id: &str) -> Option<String> {
        if lrc_directory::is_web_controller(id) {
            return Some("Web 浏览器".into());
        }
        self.devices
            .iter()
            .find(|d| d.id == id)
            .map(|d| lrc_directory::display_name(id, &d.name, &self.devices))
    }
}

type Event = Box<dyn FnOnce(&mut PersonalDaemon) + Send>;
type NetworkJob = Box<dyn FnOnce(&DirectoryClient) -> Event + Send>;
type Reply<T> = mpsc::Sender<Result<T, String>>;

#[derive(Clone)]
pub struct PersonalHandle {
    events: mpsc::Sender<Event>,
    snapshot: Arc<Mutex<PersonalSnapshot>>,
}

impl PersonalHandle {
    pub fn snapshot(&self) -> PersonalSnapshot {
        self.snapshot.lock().unwrap().clone()
    }

    fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut PersonalDaemon, Reply<T>) + Send + 'static,
    ) -> Result<T, String> {
        let (tx, rx) = mpsc::channel();
        self.events
            .send(Box::new(move |daemon| f(daemon, tx)))
            .map_err(|_| "后台已退出")?;
        rx.recv().map_err(|_| "后台已退出")?
    }

    pub fn login(&self, account: String, password: String, allow: bool) -> Result<(), String> {
        self.call(move |d, tx| d.login(account, password, allow, tx))
    }
    pub fn rename(&self, name: String) -> Result<(), String> {
        self.call(move |d, tx| d.rename(name, tx))
    }
    pub fn set_allow(&self, allow: bool) -> Result<(), String> {
        self.call(move |d, tx| {
            let result = d.set_switches(Some(allow), None);
            d.reply(tx, result);
        })
    }
    pub fn set_ssh(&self, enabled: bool) -> Result<(), String> {
        self.call(move |d, tx| {
            let result = d.set_switches(None, Some(enabled));
            d.reply(tx, result);
        })
    }
    pub fn end_incoming(&self) -> Result<(), String> {
        self.call(|d, tx| {
            d.end_incoming();
            d.reply(tx, Ok(()));
        })
    }
    pub fn connect(&self, target_id: String) -> Result<Grant, String> {
        self.call(move |d, tx| d.connect(target_id, tx))
    }
    pub fn end_outgoing(&self, session_id: String) -> Result<(), String> {
        self.call(move |d, tx| {
            d.end(&session_id);
            d.reply(tx, Ok(()));
        })
    }
    pub fn logout(&self) -> Result<(), String> {
        self.call(|d, tx| d.logout(tx))
    }
    pub fn shutdown(&self) -> Result<(), String> {
        self.call(|d, tx| d.shutdown(tx))
    }
}

pub struct PersonalDaemon {
    cfg: Config,
    // Reserve the legacy control port for mutual exclusion only. Personal commands never
    // travel over TCP and untrusted local processes cannot become an account daemon.
    _exclusive: TcpListener,
    prefs: Preferences,
    vault_key: String,
    cache: PathBuf,
    credential: Option<Credential>,
    state: PersonalSnapshot,
    handle: PersonalHandle,
    inbox: mpsc::Receiver<Event>,
    network: mpsc::Sender<NetworkJob>,
    account_generation: u64,
    report_generation: u64,
    heartbeat_inflight: bool,
    next_heartbeat: Instant,
    login_pending: bool,
    host: Option<Child>,
    host_pipe: Option<ChildStdin>,
    host_generation: u64,
    udp_ready: bool,
    tcp_ready: bool,
    host_retry: Instant,
    rtc: Option<Child>,
    rtc_retry: Instant,
    tunnel: Option<Child>,
    tunnel_generation: u64,
    tunnel_retry: Instant,
    #[cfg(windows)]
    job: std::os::windows::io::OwnedHandle,
    // Accepted host lookup, retained during the recovery window.
    admission: Option<(String, String, Instant)>,
    active_id: Option<String>,
    ending: HashSet<String>,
    end_inflight: HashSet<String>,
    stopping: bool,
    done: bool,
}

impl Daemon {
    pub fn personal(cfg: Config) -> Result<(PersonalDaemon, PersonalHandle), String> {
        PersonalDaemon::open(cfg, &config_file::config_dir(), vault::read)
    }
}

impl PersonalDaemon {
    fn open(
        cfg: Config,
        dir: &Path,
        read_credential: impl FnOnce(&str) -> Result<Option<Credential>, String>,
    ) -> Result<(Self, PersonalHandle), String> {
        let exclusive = crate::ipc::bind(cfg.ipc_addr())?;
        let prefs = Preferences::open(dir, cfg.tunnel.is_some())?;
        let vault_key = format!("LRC/{DEFAULT_ENDPOINT}/{}", prefs.device_id);
        let (credential, restore_error) = if prefs.restore_login {
            match read_credential(&vault_key) {
                Ok(saved) => (saved, None),
                Err(reason) => (None, Some(reason)),
            }
        } else {
            (None, None)
        };
        let cache = dir.join("personal-directory.txt");
        let cached = credential
            .as_ref()
            .and_then(|c| read_cache(&cache, &c.account))
            .unwrap_or_default();
        let state = PersonalSnapshot {
            name: cached
                .devices
                .iter()
                .find(|d| d.id == prefs.device_id)
                .map(|d| d.name.clone())
                .unwrap_or_else(computer_name),
            device_id: prefs.device_id.clone(),
            account: credential.as_ref().map(|c| c.account.clone()),
            allow: prefs.allow,
            ssh_configured: cfg.tunnel.is_some(),
            ssh_enabled: prefs.ssh_enabled,
            updated_at: cached.updated_at,
            devices: cached.devices,
            error: restore_error,
            ..Default::default()
        };
        let (events, inbox) = mpsc::channel();
        let handle = PersonalHandle {
            events,
            snapshot: Arc::new(Mutex::new(state.clone())),
        };
        let (network, jobs) = mpsc::channel::<NetworkJob>();
        let replies = handle.events.clone();
        std::thread::Builder::new()
            .name("lrc-directory".into())
            .spawn(move || {
                let directory = DirectoryClient::default();
                for job in jobs {
                    if replies.send(job(&directory)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        let now = Instant::now();
        Ok((
            PersonalDaemon {
                cfg,
                _exclusive: exclusive,
                prefs,
                vault_key,
                cache,
                credential,
                state,
                handle: handle.clone(),
                inbox,
                network,
                account_generation: 0,
                report_generation: 0,
                heartbeat_inflight: false,
                next_heartbeat: now,
                login_pending: false,
                host: None,
                host_pipe: None,
                host_generation: 0,
                udp_ready: false,
                tcp_ready: false,
                host_retry: now,
                rtc: None,
                rtc_retry: now,
                tunnel: None,
                tunnel_generation: 0,
                tunnel_retry: now,
                #[cfg(windows)]
                job: child_job()?,
                admission: None,
                active_id: None,
                ending: HashSet::new(),
                end_inflight: HashSet::new(),
                stopping: false,
                done: false,
            },
            handle,
        ))
    }
}

fn computer_name() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(name) = std::fs::read_to_string("/proc/sys/kernel/hostname") {
        if !name.trim().is_empty() {
            return name.trim().to_owned();
        }
    }
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "我的电脑".into())
}

fn read_cache(path: &Path, account: &str) -> Option<Snapshot> {
    let text = std::fs::read_to_string(path).ok()?;
    let (owner, snapshot) = text.split_once('\n')?;
    if owner != account {
        return None;
    }
    Snapshot::decode(snapshot).ok()
}

impl PersonalDaemon {
    pub fn run(&mut self) -> Result<(), String> {
        while !self.done {
            if let Ok(event) = self.inbox.recv_timeout(Duration::from_millis(50)) {
                event(self);
            }
            if !self.stopping {
                self.supervise();
                if self.credential.is_some()
                    && !self.heartbeat_inflight
                    && Instant::now() >= self.next_heartbeat
                {
                    self.heartbeat();
                }
            }
            self.publish();
        }
        Ok(())
    }

    fn publish(&self) {
        let mut published = self.handle.snapshot.lock().unwrap();
        if *published != self.state {
            published.clone_from(&self.state);
        }
    }
    fn reply<T>(&self, tx: Reply<T>, result: Result<T, String>) {
        self.publish();
        let _ = tx.send(result);
    }
    fn request<T: Send + 'static>(
        &self,
        work: impl FnOnce(&DirectoryClient) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T) + Send + 'static,
    ) {
        let _ = self.network.send(Box::new(move |client| {
            let result = work(client);
            Box::new(move |d| done(d, result))
        }));
    }
    fn token(&self) -> Option<String> {
        self.credential.as_ref().map(|c| c.token.clone())
    }
    fn changed(&mut self) {
        self.state.host_ready = self.report().ready;
        self.report_generation += 1;
        self.next_heartbeat = Instant::now();
    }

    fn login(&mut self, account: String, password: String, allow: bool, tx: Reply<()>) {
        if self.stopping || self.credential.is_some() || self.login_pending {
            self.reply(tx, Err("已有登录或登录请求".into()));
            return;
        }
        let account = account.trim().to_owned();
        if account.is_empty() || account.contains(['\r', '\n']) || password.is_empty() {
            self.reply(tx, Err("请输入账号和密码".into()));
            return;
        }
        self.login_pending = true;
        let generation = self.account_generation;
        let user = account.clone();
        let id = self.prefs.device_id.clone();
        let name = computer_name();
        self.request(
            move |c| c.login(&user, &password, &id, &name),
            move |d, result| {
                d.login_pending = false;
                let result = match result {
                    Ok(login) => {
                        let credential = Credential {
                            account,
                            room: login.room,
                            token: login.token,
                        };
                        let saved = if d.stopping || d.account_generation != generation {
                            Err("登录已取消".into())
                        } else {
                            d.set_switches(Some(allow), None)
                                .and_then(|_| vault::write(&d.vault_key, &credential))
                                .and_then(|()| {
                                    d.prefs.restore_login = true;
                                    let result = d.prefs.save();
                                    if result.is_err() {
                                        d.prefs.restore_login = false;
                                        let _ = vault::delete(&d.vault_key);
                                    }
                                    result
                                })
                        };
                        match saved {
                            Ok(()) => {
                                d.state.account = Some(credential.account.clone());
                                d.state.error = None;
                                d.credential = Some(credential);
                                d.account_generation += 1;
                                d.changed();
                                if let Ok(exe) = std::env::current_exe() {
                                    if let Err(e) =
                                        crate::autostart::enable(&exe, &config_file::config_path())
                                    {
                                        d.state.error = Some(e);
                                    }
                                }
                                Ok(())
                            }
                            Err(e) => {
                                d.login_pending = true;
                                d.request(
                                    move |c| c.logout(&credential.token),
                                    |d, result| {
                                        d.login_pending = false;
                                        if let Err(DirectoryError::Unavailable) = result {
                                            d.state.error = Some(
                                                "本机未保存登录，目录未确认撤销本次凭据".into(),
                                            );
                                        }
                                    },
                                );
                                Err(e)
                            }
                        }
                    }
                    Err(DirectoryError::Unauthorized) => Err("账号或密码错误".into()),
                    Err(e) => Err(e.to_string()),
                };
                d.reply(tx, result);
            },
        );
    }

    fn rename(&mut self, name: String, tx: Reply<()>) {
        let Some(token) = self.token() else {
            self.reply(tx, Err("请先登录".into()));
            return;
        };
        let generation = self.account_generation;
        let new_name = name.trim().to_owned();
        self.request(
            move |c| c.rename(&token, &new_name),
            move |d, r| {
                if generation != d.account_generation {
                    d.reply(tx, Err("账号已退出".into()));
                    return;
                }
                if r.is_ok() {
                    d.state.name = name.trim().to_owned();
                    d.changed();
                }
                d.reply(tx, r.map_err(|e| e.to_string()));
            },
        );
    }

    fn connect(&mut self, target: String, tx: Reply<Grant>) {
        let Some(token) = self.token() else {
            self.reply(tx, Err("请先登录".into()));
            return;
        };
        if !self.state.directory_fresh || self.stopping {
            self.reply(tx, Err("设备列表未更新".into()));
            return;
        }
        let generation = self.account_generation;
        let requested = target.clone();
        self.request(
            move |c| c.allocate(&token, &target),
            move |d, result| {
                if d.stopping || generation != d.account_generation {
                    d.reply(tx, Err("账号已退出".into()));
                    return;
                }
                match result {
                    Ok(grant)
                        if grant.controller_id == d.prefs.device_id
                            && grant.target_id == requested =>
                    {
                        d.state.sessions.push(Session {
                            id: grant.id.clone(),
                            controller_id: grant.controller_id.clone(),
                            target_id: grant.target_id.clone(),
                            phase: "pending".into(),
                            path: String::new(),
                        });
                        d.changed();
                        d.state.revision += 1;
                        d.reply(tx, Ok(grant));
                    }
                    Ok(_) => d.reply(tx, Err("连接授权与本机不符".into())),
                    Err(e) => {
                        if e == DirectoryError::Unavailable {
                            d.state.directory_fresh = false;
                        }
                        d.changed();
                        d.reply(tx, Err(e.to_string()));
                    }
                }
            },
        );
    }

    fn set_switches(&mut self, allow: Option<bool>, ssh: Option<bool>) -> Result<(), String> {
        let mut prefs = self.prefs.clone();
        if let Some(v) = allow {
            prefs.allow = v;
        }
        if let Some(v) = ssh {
            if v && self.cfg.tunnel.is_none() {
                return Err("尚未配置 SSH 隧道".into());
            }
            prefs.ssh_enabled = v;
        }
        let saved = prefs.save();
        if saved.is_err() && (allow == Some(true) || ssh == Some(true)) {
            return saved;
        }
        self.state.allow = prefs.allow;
        self.state.ssh_enabled = prefs.ssh_enabled;
        self.prefs = prefs;
        if !self.prefs.allow {
            self.end_incoming();
            self.stop_host();
        }
        if !self.prefs.allow || !self.prefs.ssh_enabled {
            self.stop_tunnel();
        }
        self.changed();
        saved
    }

    fn shutdown(&mut self, tx: Reply<()>) {
        self.stopping = true;
        self.end_incoming();
        self.stop_host();
        self.stop_tunnel();
        if let Some(token) = self.token() {
            self.request(
                move |c| c.offline(&token),
                move |d, r| {
                    d.done = true;
                    d.reply(tx, r.map_err(|e| e.to_string()));
                },
            );
        } else if self.login_pending {
            self.request(|_| (), move |d, ()| d.shutdown(tx));
        } else {
            self.done = true;
            self.reply(tx, Ok(()));
        }
    }

    fn logout(&mut self, tx: Reply<()>) {
        let token = self.token();
        let cleared = self.forget_login();
        if let Some(token) = token {
            self.request(
                move |c| c.logout(&token),
                move |d, r| {
                    let result = match r {
                        Ok(()) | Err(DirectoryError::Unauthorized) => cleared,
                        Err(e) => Err(match cleared {
                            Ok(()) => format!("本机已退出，目录未确认注销：{e}"),
                            Err(local) => format!("{local}。目录未确认注销：{e}"),
                        }),
                    };
                    d.reply(tx, result);
                },
            );
        } else {
            self.reply(tx, cleared);
        }
    }

    fn forget_login(&mut self) -> Result<(), String> {
        self.end_incoming();
        self.stop_host();
        self.stop_tunnel();
        self.credential = None;
        self.account_generation += 1;
        self.heartbeat_inflight = false;
        self.ending.clear();
        self.end_inflight.clear();
        self.state.account = None;
        self.state.name = computer_name();
        self.state.devices.clear();
        self.state.sessions.clear();
        self.state.directory_fresh = false;
        self.state.updated_at = 0;
        self.state.error = None;
        self.state.revision += 1;
        let _ = std::fs::remove_file(&self.cache);
        // A failed CredDelete must not cause a later restart to restore this account.
        self.prefs.restore_login = false;
        let marked = self.prefs.save();
        let removed = vault::delete(&self.vault_key);
        marked.and(removed)
    }
}

impl PersonalDaemon {
    fn heartbeat(&mut self) {
        let Some(token) = self.token() else {
            return;
        };
        let generation = self.account_generation;
        let report_version = self.report_generation;
        self.heartbeat_inflight = true;
        self.next_heartbeat = Instant::now() + HEARTBEAT;
        for id in self.ending.clone() {
            self.send_end(id);
        }
        let report = self.report();
        self.request(
            move |c| c.heartbeat(&token, &report),
            move |d, result| {
                if generation != d.account_generation || d.stopping {
                    return;
                }
                d.heartbeat_inflight = false;
                match result {
                    Ok(snapshot) if report_version == d.report_generation => {
                        d.apply_snapshot(snapshot)
                    }
                    Ok(_) => d.next_heartbeat = Instant::now(),
                    Err(DirectoryError::Unauthorized) => {
                        let result = d.forget_login();
                        d.state.error = Some(
                            result
                                .err()
                                .unwrap_or_else(|| "本机登录已失效，请重新登录".into()),
                        );
                    }
                    Err(e) => {
                        d.state.directory_fresh = false;
                        d.state.error = Some(e.to_string());
                    }
                }
            },
        );
    }

    fn report(&self) -> Report {
        let mut report = routes(
            &self.cfg,
            self.prefs.allow,
            self.udp_ready,
            self.tcp_ready,
            self.state.ssh_ready,
        );
        report.active_session = self.active_id.clone();
        report.active_path = self.state.incoming_path.clone();
        report
    }

    fn apply_snapshot(&mut self, snapshot: Snapshot) {
        if let Some((id, _, _)) = &self.admission {
            if !snapshot
                .sessions
                .iter()
                .any(|s| &s.id == id && s.target_id == self.prefs.device_id)
            {
                self.revoke_local(&id.clone());
            }
        }
        let Some(credential) = self.credential.as_mut() else {
            return;
        };
        // Keep device lists across restarts, scoped to the account. Session grants and
        // secrets are never cached. Only the device's own account credential is renewable.
        let cached = Snapshot {
            updated_at: snapshot.updated_at,
            devices: snapshot.devices.clone(),
            sessions: Vec::new(),
        };
        let cache = format!("{}\n{}", credential.account, cached.encode());
        let cache_error = write_atomic(&self.cache, &cache).err();
        if let Some(local) = snapshot
            .devices
            .iter()
            .find(|d| d.id == self.prefs.device_id)
        {
            self.state.name.clone_from(&local.name);
            if credential.room != local.room {
                credential.room = local.room;
                if let Err(e) = vault::write(&self.vault_key, credential) {
                    self.state.error = Some(e);
                }
                self.stop_host();
            }
        }
        self.state.devices = snapshot.devices;
        self.state.sessions = snapshot
            .sessions
            .into_iter()
            .filter(|s| !self.ending.contains(&s.id))
            .collect();
        if self.state.incoming_path.as_deref() == Some("tcp")
            && self.state.sessions.iter().any(|s| {
                Some(&s.id) == self.active_id.as_ref() && s.path == "webrtc"
            })
        {
            self.state.incoming_path = Some("webrtc".into());
        }
        self.state.updated_at = snapshot.updated_at;
        self.state.directory_fresh = true;
        self.state.revision += 1;
        if let Some(e) = cache_error {
            self.state.error = Some(format!("保存设备列表失败：{e}"));
        } else if self.state.error.as_deref() == Some("暂时无法连接账号服务") {
            self.state.error = None;
        }
    }

    fn end_incoming(&mut self) {
        let mut ids: Vec<_> = self
            .state
            .sessions
            .iter()
            .filter(|s| s.target_id == self.prefs.device_id)
            .map(|s| s.id.clone())
            .collect();
        if let Some((id, _, _)) = &self.admission {
            ids.push(id.clone());
        }
        for id in ids {
            self.end(&id);
        }
    }

    fn end(&mut self, id: &str) {
        self.revoke_local(id);
        self.state.sessions.retain(|s| s.id != id);
        self.ending.insert(id.to_owned());
        self.send_end(id.to_owned());
        self.changed();
    }

    fn send_end(&mut self, id: String) {
        let Some(token) = self.token() else {
            return;
        };
        if !self.end_inflight.insert(id.clone()) {
            return;
        }
        let generation = self.account_generation;
        let session = id.clone();
        self.request(
            move |c| c.end(&token, &session),
            move |d, result| {
                if generation != d.account_generation {
                    return;
                }
                d.end_inflight.remove(&id);
                if !matches!(result, Err(DirectoryError::Unavailable)) {
                    d.ending.remove(&id);
                }
            },
        );
    }

    fn write_host(&mut self, line: &str) {
        if let Some(pipe) = &mut self.host_pipe {
            if writeln!(pipe, "{line}").is_err() {
                self.stop_host();
            }
        }
    }
    fn revoke_local(&mut self, id: &str) {
        self.write_host(&format!("revoke {id}"));
        if self
            .admission
            .as_ref()
            .is_some_and(|(session, _, _)| session == id)
        {
            self.clear_admission();
        }
    }
    fn clear_admission(&mut self) {
        self.admission = None;
        self.active_id = None;
        self.state.incoming_name = None;
        self.state.incoming_path = None;
    }

    fn lookup(&mut self, id: String) {
        let valid = !id.is_empty()
            && id.len() <= 128
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        if !valid {
            return;
        }
        let generation = self.host_generation;
        if !self.prefs.allow
            || self.ending.contains(&id)
            || self.active_id.is_some()
            || self
                .admission
                .as_ref()
                .is_some_and(|(current, _, until)| current != &id && *until > Instant::now())
        {
            self.write_host(&format!("revoke {id}"));
            return;
        }
        let Some(token) = self.token() else {
            self.write_host(&format!("revoke {id}"));
            return;
        };
        let session = id.clone();
        let requested = Instant::now();
        self.request(
            move |c| c.incoming(&token, &session),
            move |d, result| {
                if generation != d.host_generation {
                    return;
                }
                if let Ok(g) = result {
                    let remaining = g
                        .ttl_secs
                        .min(30)
                        .saturating_sub(requested.elapsed().as_secs());
                    if d.prefs.allow
                        && !d.ending.contains(&id)
                        && g.id == id
                        && g.target_id == d.prefs.device_id
                        && remaining > 0
                        && g.secret.bytes().all(|b| b.is_ascii_hexdigit())
                        && !g.secret.is_empty()
                    {
                        let until = Instant::now() + Duration::from_secs(remaining);
                        d.admission = Some((g.id.clone(), g.controller_id, until));
                        d.write_host(&format!("grant {} {} {}", g.id, g.secret, remaining));
                        return;
                    }
                }
                d.write_host(&format!("revoke {id}"));
            },
        );
    }

    fn connected(&mut self, id: &str, path: &str) {
        let accepted = self
            .admission
            .as_ref()
            .filter(|(session, _, until)| session == id && *until > Instant::now());
        let Some((_, controller, _)) = accepted else {
            self.revoke_local(id);
            return;
        };
        if !self.prefs.allow || self.ending.contains(id) {
            self.revoke_local(id);
            return;
        }
        let Some(token) = self.token() else {
            self.revoke_local(id);
            return;
        };
        let name = self
            .state
            .controller_name(controller)
            .unwrap_or_else(|| controller.clone());
        self.state.incoming_name = Some(name);
        self.state.incoming_path = Some(path.to_string());
        self.active_id = Some(id.to_owned());
        let session = id.to_owned();
        let session_path = path.to_owned();
        let check_id = session.clone();
        let generation = self.host_generation;
        self.request(
            move |c| c.active(&token, &session, &session_path),
            move |d, res| {
                if d.host_generation != generation {
                    return;
                }
                if matches!(
                    res,
                    Err(DirectoryError::Rejected(_) | DirectoryError::Unauthorized)
                ) {
                    d.revoke_local(&check_id);
                }
            },
        );
        self.changed();
    }

    fn disconnected(&mut self, id: &str) {
        if self.active_id.as_deref() != Some(id) {
            return;
        }
        self.active_id = None;
        self.state.incoming_name = None;
        self.state.incoming_path = None;
        if let Some((_, _, until)) = &mut self.admission {
            *until = Instant::now() + Duration::from_secs(30);
        }
        if let Some(token) = self.token() {
            let session = id.to_owned();
            self.request(move |c| c.disconnected(&token, &session), |_, _| {});
        }
        self.changed();
    }

    fn host_event(&mut self, generation: u64, line: &str) {
        if self.host_generation != generation {
            return;
        }
        let mut words = line.split_ascii_whitespace();
        match (words.next(), words.next(), words.next(), words.next()) {
            (Some("ready"), None, None, None) if !self.udp_ready => {
                self.udp_ready = true;
                self.changed();
            }
            (Some("tcp_ready"), None, None, None) if !self.tcp_ready => {
                self.tcp_ready = true;
                self.changed();
            }
            (Some("preparing"), None, None, None) if self.udp_ready => {
                self.udp_ready = false;
                self.changed();
            }
            (Some("lookup"), Some(id), None, None) => self.lookup(id.to_owned()),
            (Some("connected"), Some(id), Some(path), None) => self.connected(id, path),
            (Some("path"), Some(path @ ("direct_udp" | "relay_udp")), None, None)
                if self.active_id.is_some()
                    && matches!(self.state.incoming_path.as_deref(), Some("direct_udp" | "relay_udp")) =>
            {
                self.state.incoming_path = Some(path.to_owned());
                self.changed();
            }
            (Some("disconnected"), Some(id), None, None) => self.disconnected(id),
            _ => {}
        }
    }

    fn supervise(&mut self) {
        if self.credential.is_none() || !self.prefs.allow {
            return;
        }
        let now = Instant::now();
        if self.active_id.is_none() {
            if let Some((id, _, until)) = self.admission.as_ref() {
                if *until <= now {
                    self.end(&id.clone());
                }
            }
        }
        if exited(&mut self.host) {
            stop(&mut self.rtc);
            if let Some(id) = self.active_id.clone() {
                self.disconnected(&id);
            }
            self.host_generation += 1;
            self.host_pipe = None;
            self.host_retry = now + RETRY;
            self.tcp_ready = false;
            self.udp_ready = false;
            self.stop_tunnel();
            self.changed();
        }
        if self.host.is_none() && now >= self.host_retry {
            if let Err(e) = self.spawn_host() {
                self.state.error = Some(format!("启动画面服务失败：{e}"));
            }
            self.host_retry = now + RETRY;
        }
        if exited(&mut self.rtc) {
            self.rtc_retry = now + RETRY;
        }
        // The bridge is optional. Older installs and explicit relay/off policies
        // keep their original behavior; a failed bridge never disables the host.
        if self.tcp_ready && self.cfg.p2p == "auto" && self.rtc.is_none() && now >= self.rtc_retry {
            self.rtc_retry = now + Duration::from_secs(15);
            if let Err(e) = self.spawn_rtc() {
                log::warn!("WebRTC 助手启动失败：{e}");
            }
        }
        if exited(&mut self.tunnel) {
            self.tunnel_generation += 1;
            self.state.ssh_ready = false;
            self.tunnel_retry = now + RETRY;
            self.changed();
        }
        if self.prefs.ssh_enabled
            && self.cfg.tunnel.is_some()
            && self.tunnel.is_none()
            && self.tcp_ready
            && now >= self.tunnel_retry
        {
            if let Err(e) = self.spawn_tunnel() {
                self.state.error = Some(format!("启动 SSH 隧道失败：{e}"));
            }
            self.tunnel_retry = now + RETRY;
        }
    }

    fn spawn_rtc(&mut self) -> Result<(), String> {
        let exe = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name(format!("lrc-webrtc{}", std::env::consts::EXE_SUFFIX));
        if !exe.is_file() {
            return Ok(());
        }
        let config = serde_json::json!({
            "directory": DEFAULT_ENDPOINT,
            "token": self.token().ok_or("请先登录")?,
            "local": self.cfg.host_addr(),
            "stun": DirectoryClient::default().rtc_stun(),
        });
        let mut command = Command::new(exe);
        command
            .env_remove("LRC_PASSWORD")
            .stdin(Stdio::piped())
            .stdout(Stdio::null());
        let mut child = self.spawn_background(&mut command)?;
        // Keep stdin open for the lifetime of this login. The helper exits on
        // EOF even when the panel is killed without running its shutdown code.
        if let Err(e) = writeln!(child.stdin.as_mut().expect("piped stdin"), "{config}") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.to_string());
        }
        self.rtc = Some(child);
        Ok(())
    }

    fn spawn_host(&mut self) -> Result<(), String> {
        let mut cfg = self.cfg.clone();
        cfg.room = self.credential.as_ref().ok_or("请先登录")?.room;
        cfg.signal = Some(DEFAULT_SIGNAL.to_owned());
        let mut command = Command::new(&cfg.host_exe);
        command
            .args(cfg.managed_host_args())
            .env_remove("LRC_PASSWORD")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = self.spawn_background(&mut command)?;
        let out = child.stdout.take().expect("stdout piped");
        self.host_pipe = child.stdin.take();
        self.host = Some(child);
        self.host_generation += 1;
        let generation = self.host_generation;
        let events = self.handle.events.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if events
                    .send(Box::new(move |d| d.host_event(generation, &line)))
                    .is_err()
                {
                    break;
                }
            }
        });
        Ok(())
    }

    fn spawn_tunnel(&mut self) -> Result<(), String> {
        let tunnel = self.cfg.tunnel.as_ref().ok_or("尚未配置 SSH 隧道")?;
        let mut target = self
            .cfg
            .listen
            .parse::<SocketAddr>()
            .map_err(|_| "无效的本机监听地址")?;
        if target.ip().is_unspecified() {
            target.set_ip(if target.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            });
        }
        let public = self
            .cfg
            .public_tunnel
            .as_deref()
            .and_then(|s| dialable(s, DEFAULT_SIGNAL))
            .is_some();
        let mut command = crate::daemon::tunnel_command(tunnel, public, true, &target.to_string());
        command.stderr(Stdio::piped());
        let mut child = self.spawn_background(&mut command)?;
        let stderr = child.stderr.take().expect("stderr piped");
        self.tunnel = Some(child);
        self.tunnel_generation += 1;
        let generation = self.tunnel_generation;
        let events = self.handle.events.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                if line.starts_with("debug1: remote forward success for:") {
                    let _ = events.send(Box::new(move |d| {
                        if generation == d.tunnel_generation {
                            d.state.ssh_ready = true;
                            d.changed();
                        }
                    }));
                }
            }
        });
        Ok(())
    }
    fn stop_host(&mut self) {
        self.host_generation += 1;
        self.host_pipe = None;
        // EOF follows any pending revoke in the inherited pipe. Give the host a chance
        // to send its authenticated end-of-session message before forcing shutdown.
        let deadline = Instant::now() + Duration::from_millis(400);
        while self.host.is_some() && !exited(&mut self.host) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        stop(&mut self.host);
        stop(&mut self.rtc);
        self.rtc_retry = Instant::now();
        self.clear_admission();
        self.tcp_ready = false;
        self.udp_ready = false;
        self.state.host_ready = false;
    }
    fn stop_tunnel(&mut self) {
        self.tunnel_generation += 1;
        stop(&mut self.tunnel);
        self.state.ssh_ready = false;
    }
}

impl Drop for PersonalDaemon {
    fn drop(&mut self) {
        self.stop_host();
        self.stop_tunnel();
    }
}

#[cfg(windows)]
fn child_job() -> Result<std::os::windows::io::OwnedHandle, String> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::core::PCWSTR;
    use windows::Win32::System::JobObjects::*;
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.map_err(|e| e.to_string())?;
    let owned = unsafe { OwnedHandle::from_raw_handle(job.0) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&limits) as u32,
        )
    }
    .map_err(|e| e.to_string())?;
    Ok(owned)
}

impl PersonalDaemon {
    fn spawn_background(&self, command: &mut Command) -> Result<Child, String> {
        #[cfg(windows)]
        {
            use std::os::windows::{io::AsRawHandle, process::CommandExt};
            use windows::Win32::{
                Foundation::HANDLE,
                System::{JobObjects::AssignProcessToJobObject, Threading::CREATE_NO_WINDOW},
            };
            command.creation_flags(CREATE_NO_WINDOW.0);
            let mut child = command.spawn().map_err(|e| e.to_string())?;
            if let Err(e) = unsafe {
                AssignProcessToJobObject(
                    HANDLE(self.job.as_raw_handle()),
                    HANDLE(child.as_raw_handle()),
                )
            } {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e.to_string());
            }
            Ok(child)
        }
        #[cfg(not(windows))]
        command.spawn().map_err(|e| e.to_string())
    }
}
fn stop(slot: &mut Option<Child>) {
    if let Some(mut child) = slot.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}
fn exited(slot: &mut Option<Child>) -> bool {
    if slot
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
    {
        *slot = None;
        true
    } else {
        false
    }
}

// Accept explicit dialable IP:port. Relay destinations, SSH
// aliases, wildcard listeners and loopback sockets never become viewer fallback routes.
fn dialable(value: &str, signal: &str) -> Option<String> {
    let addr = value.parse::<SocketAddr>().ok()?;
    if value.contains('%') {
        return None;
    }
    let ip = addr.ip().to_canonical();
    let reserved = match ip {
        std::net::IpAddr::V4(ip) => {
            ip.is_link_local() || ip.octets()[0] == 0 || ip.octets()[0] >= 240
        }
        std::net::IpAddr::V6(ip) => ip.segments()[0] & 0xffc0 == 0xfe80,
    };
    let address = SocketAddr::new(ip, addr.port());
    if reserved
        || ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || address.port() == 0
        || Some(address) == signal.parse().ok()
    {
        return None;
    }
    Some(address.to_string())
}

fn routes(cfg: &Config, allow: bool, udp_ready: bool, tcp_ready: bool, ssh_ready: bool) -> Report {
    let tcp = cfg
        .public_tcp
        .as_ref()
        .filter(|_| {
            allow
                && tcp_ready
                && cfg
                    .listen
                    .parse::<SocketAddr>()
                    .is_ok_and(|addr| !addr.ip().to_canonical().is_loopback())
        })
        .and_then(|s| dialable(s, DEFAULT_SIGNAL));
    let tunnel = cfg
        .public_tunnel
        .as_ref()
        .filter(|_| allow && tcp_ready && ssh_ready)
        .and_then(|s| dialable(s, DEFAULT_SIGNAL));
    Report {
        allow,
        ready: allow && ((cfg.p2p != "off" && udp_ready) || tcp.is_some() || tunnel.is_some()),
        tcp,
        tunnel,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_from_panel_survive_restart_and_cached_rows_cannot_connect() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("lrc-personal-{}-{nonce}", std::process::id()));
        let mut cfg = config_file::parse("ssh_host=test-fixture").unwrap();
        cfg.ipc_port = 0;
        let (mut daemon, panel) =
            PersonalDaemon::open(cfg.clone(), &dir, |_| panic!("fresh installation")).unwrap();
        let worker = std::thread::spawn(move || daemon.run());
        let id = panel.snapshot().device_id;
        panel.set_ssh(false).unwrap();
        panel.set_allow(false).unwrap();
        panel.set_allow(true).unwrap();
        assert!(!panel.snapshot().ssh_enabled);
        panel.set_allow(false).unwrap();
        panel.shutdown().unwrap();
        worker.join().unwrap().unwrap();
        let mut prefs = Preferences::open(&dir, true).unwrap();
        prefs.restore_login = true;
        prefs.save().unwrap();
        let snapshot = Snapshot {
            devices: vec![Device {
                id: "peer".into(),
                name: "书房".into(),
                room: 3,
                last_seen: 60,
                status: lrc_directory::DeviceStatus::Available,
            }],
            updated_at: 60,
            ..Default::default()
        };
        let cache = dir.join("personal-directory.txt");
        write_atomic(&cache, &format!("fixture\n{}", snapshot.encode())).unwrap();
        assert!(read_cache(&cache, "another account").is_none());
        let (mut restored, handle) = PersonalDaemon::open(cfg, &dir, |_| {
            Ok(Some(Credential {
                account: "fixture".into(),
                token: "local-test".into(),
                room: 1,
            }))
        })
        .unwrap();
        let state = handle.snapshot();
        assert_eq!(state.device_id, id);
        assert!(!state.allow && !state.ssh_enabled && !state.directory_fresh);
        assert_eq!(state.devices, snapshot.devices);
        assert_eq!(state.updated_at, 60);
        let (tx, rx) = mpsc::channel();
        restored.connect("peer".into(), tx);
        assert!(matches!(rx.recv().unwrap(),Err(e) if e=="设备列表未更新"));
        drop(restored);
        std::fs::remove_file(cache).unwrap();
        std::fs::remove_file(dir.join("personal-device.txt")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn routes_require_ready_target_specific_entrances() {
        let mut cfg = Config::default();
        cfg.public_tcp = Some("192.168.1.4:4000".into());
        cfg.public_tunnel = Some("203.0.113.8:17801".into());
        // A loopback-only listener can serve an established SSH forward.
        assert!(!routes(&cfg, true, false, true, false).ready);
        let ssh = routes(&cfg, true, false, true, true);
        assert!(ssh.ready);
        assert_eq!(ssh.tcp, None);
        assert_eq!(ssh.tunnel, cfg.public_tunnel);
        cfg.listen = "0.0.0.0:4000".into();
        assert!(!routes(&cfg, true, false, false, false).ready);
        assert!(routes(&cfg, true, false, true, false).ready);
        assert!(routes(&cfg, true, true, false, false).ready);
        cfg.p2p = "off".into();
        assert!(!routes(&cfg, true, true, false, false).ready);
        let disabled = routes(&cfg, false, true, true, true);
        assert!(!disabled.ready && disabled.tcp.is_none() && disabled.tunnel.is_none());
    }

    #[test]
    fn fallback_filters_private_listeners_and_signalling_ports() {
        for value in [
            DEFAULT_SIGNAL,
            "127.0.0.1:80",
            "0.0.0.0:10",
            "[::1]:10",
            "[::ffff:127.0.0.1]:80",
            "server-alias:88",
            "[fe80::2]:20",
            "[ffff::2]:42",
            "224.1.2.3:90",
            "192.168.2.1:0",
        ] {
            assert_eq!(dialable(value, DEFAULT_SIGNAL), None, "{value}");
        }
        assert_eq!(
            dialable("[::ffff:192.168.1.2]:81", DEFAULT_SIGNAL).as_deref(),
            Some("192.168.1.2:81")
        );
    }

    #[test]
    fn managed_host_does_not_expose_or_accept_a_legacy_password() {
        let mut cfg = Config::default();
        cfg.password = "old-device-password".into();
        let args = cfg.managed_host_args();
        assert!(args.iter().any(|s| s == "--managed"));
        assert!(!args.iter().any(|s| s == "--password" || s == &cfg.password));
        assert!(cfg
            .host_args()
            .windows(2)
            .any(|pair| pair == ["--password", "old-device-password"]));
    }
}
