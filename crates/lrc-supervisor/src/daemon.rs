//! 监督主循环：拉起/看守 host 与隧道，处理 IPC 命令。
//!
//! 单线程事件循环 + 非阻塞 accept。命令都很短，不值得为它引异步运行时——
//! 和仓库其它部分（std 线程、手写轮询）保持同一套取舍。
//!
//! host 有两种托管方式（见 HostMode）：
//! - Direct：本进程 spawn 子进程并当它的父进程（Windows 面板一直是这种）；
//! - Systemd（仅 Linux）：host 是独立的 systemd 用户服务，本进程只负责
//!   systemctl start/stop/restart 和状态观测。配置的单元不可用时回落 Direct。
//!
//! 一切平台相关的操作系统查询（进程/端口/systemd）都走 crate::sys。

use std::io::{BufReader, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::config::{Config, TunnelConfig};
use crate::exe::{freshness, identify, Freshness};
use crate::ipc::{self, Command as IpcCommand};
use crate::probe;
use crate::status::{HostStatus, Status, TunnelStatus};
use crate::sys;

/// 主循环单次睡眠：决定命令响应延迟。
const TICK: Duration = Duration::from_millis(100);
/// 健康探测总预算。
const PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// 重启退避上限。
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// 启用 P2P 时的最小健康探测间隔（TCP 探测会打断 host 的 P2P 等待）。
const PROBE_INTERVAL_P2P: Duration = Duration::from_secs(15);
/// 准备重启前的等待，避免「启动即失败」死循环打满 CPU。
const MIN_BACKOFF: Duration = Duration::from_secs(1);

/// host 的托管方式。
#[derive(Debug, Clone, PartialEq, Eq)]
enum HostMode {
    /// 本进程 spawn 子进程 / 接管端口上已有的实例（Windows 永远是它）
    Direct,
    /// 交给 systemd 用户单元托管（仅 Linux；单元不可用时回落 Direct）
    #[cfg(not(windows))]
    Systemd(String),
}

/// 一个被监督的子进程。
struct Slot {
    child: Option<Child>,
    pid: Option<u32>,
    /// 实际在跑的那个二进制的身份（前端拿它和磁盘上的比，识别「跑着旧 exe」）
    exe: Option<crate::status::ExeIdentity>,
    /// 端口上已经有别人起的实例，我们只是接管观测
    adopted: bool,
    /// Systemd 模式：单元当前是否 active（Direct 模式下恒为 false）
    systemd_active: bool,
    healthy: bool,
    /// 正在为某个客户端服务（host 是单流的：有人连上时探测必然失败，
    /// 那不是故障，是它在干活）。
    busy: bool,
    probe_ms: Option<u64>,
    last_error: Option<String>,
    restarts: u32,
    /// 下次允许启动的时刻（退避）
    next_start: Option<Instant>,
    backoff: Duration,
}

impl Slot {
    fn new() -> Self {
        Self {
            child: None,
            pid: None,
            exe: None,
            adopted: false,
            systemd_active: false,
            healthy: false,
            busy: false,
            probe_ms: None,
            last_error: None,
            restarts: 0,
            next_start: None,
            backoff: MIN_BACKOFF,
        }
    }

    /// 子进程还活着吗？顺带把退出码记进 last_error。
    fn poll_exit(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                self.child = None;
                self.pid = None;
                self.exe = None;
                self.healthy = false;
                self.busy = false;
                let code = status
                    .code()
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| String::from("signal"));
                self.last_error = Some(format!("进程退出（code={code}）"));
                self.restarts = self.restarts.saturating_add(1);
                self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                self.next_start = Some(Instant::now() + self.backoff);
            }
            Ok(None) => {}
            Err(e) => {
                self.last_error = Some(format!("等待子进程失败: {e}"));
            }
        }
    }

    fn note_started(&mut self, child: Child) {
        self.pid = child.id().into();
        self.child = Some(child);
        self.healthy = false;
        self.busy = false;
        self.adopted = false;
        self.next_start = None;
    }

    fn reset_backoff(&mut self) {
        self.backoff = MIN_BACKOFF;
    }
}

pub struct Daemon {
    cfg: Config,
    started: Instant,
    accept_clients: bool,
    host: Slot,
    tunnel: Slot,
    /// 期望的 host exe 身份（磁盘上的），用于前端比对
    expected_exe: Option<crate::status::ExeIdentity>,
    shutting_down: bool,
    /// host 的托管方式：本进程 spawn（Windows 永远）还是 systemd 用户单元
    #[cfg_attr(windows, allow(dead_code))] // Windows 上恒为 Direct，只在 Linux 分支里读
    host_mode: HostMode,
}

impl Daemon {
    pub fn new(mut cfg: Config) -> Self {
        let host_mode = choose_host_mode(&cfg);
        // 开了 P2P 时把健康探测间隔放长：每次 TCP 探测都会打断 host 的 P2P 等待
        // （host 是单流设计，TCP 连接一到就取消 relay 登记/打洞），探测太勤会把
        // 客户端刚建立的 P2P 配对冲掉、还会在 relay 上留下大量无效登记。
        if !cfg.signal.trim().is_empty() && cfg.probe_interval < PROBE_INTERVAL_P2P {
            cfg.probe_interval = PROBE_INTERVAL_P2P;
        }
        let expected_exe = expected_exe_for(&cfg, &host_mode);
        Self {
            cfg,
            started: Instant::now(),
            accept_clients: true,
            host: Slot::new(),
            tunnel: Slot::new(),
            expected_exe,
            shutting_down: false,
            host_mode,
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// host 是否交给 systemd 用户单元托管（测试 / 排障用）。
    pub fn host_managed_by_systemd(&self) -> bool {
        #[cfg(not(windows))]
        {
            matches!(self.host_mode, HostMode::Systemd(_))
        }
        #[cfg(windows)]
        {
            false
        }
    }

    /// 跑起来就不返回（除非收到 shutdown）。
    pub fn run(&mut self) -> Result<(), String> {
        let listener = ipc::bind(self.cfg.ipc_addr())?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("IPC 监听设为非阻塞失败: {e}"))?;
        log::info!("监督进程就绪：IPC={}", self.cfg.ipc_addr());
        log::info!(
            "host={} listen={} display={} 隧道={}",
            self.cfg.host_exe.display(),
            self.cfg.listen,
            self.cfg.display_desc(),
            match self.cfg.tunnel.as_ref() {
                Some(t) => format!("{}:{}<->{}", t.ssh_host, t.remote_port, t.local_port),
                None => String::from("关闭"),
            }
        );
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = &self.host_mode {
            log::info!("host 托管方式：systemd 用户单元 {unit}");
        }

        // 启动阶段：先看 host 是否已经在跑（Direct 看端口 / Systemd 看单元）
        self.startup_host();
        if self.cfg.tunnel.is_some() {
            self.start_tunnel();
        }

        // 启动后立刻探测一次：开了 P2P 时探测间隔是 15s，否则面板会先显示
        // 15 秒“服务正在恢复…”，看起来像启动失败。
        let mut last_probe = Instant::now()
            .checked_sub(self.cfg.probe_interval)
            .unwrap_or_else(Instant::now);
        while !self.shutting_down {
            self.handle_ipc(&listener);
            self.host.poll_exit();
            self.tunnel.poll_exit();

            if last_probe.elapsed() >= self.cfg.probe_interval {
                last_probe = Instant::now();
                self.probe_all();
            }
            self.supervise();

            std::thread::sleep(TICK);
        }
        self.shutdown_children();
        log::info!("监督进程退出");
        Ok(())
    }

    /// 启动阶段：Direct 端口上已有实例就接管观测；Systemd 直接查询单元状态。
    fn startup_host(&mut self) {
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = self.host_mode.clone() {
            self.startup_systemd_host(&unit);
            return;
        }
        let addr = self.cfg.host_addr();
        let r = probe::probe_host(&addr, PROBE_TIMEOUT);
        if r.ok {
            log::warn!("{addr} 上已有 lrc-host 在跑（非本进程拉起），接管观测；不会重复启动");
            self.host.adopted = true;
            self.host.healthy = true;
            self.host.probe_ms = Some(r.elapsed_ms);
            self.host.pid = sys::find_pid_on_port(&addr);
            // 外部实例的 exe 路径尽量查出来；查不到就留空，前端显示为 unknown
            self.host.exe = self
                .host
                .pid
                .and_then(sys::process_image_path)
                .and_then(|p| identify(std::path::Path::new(&p)));
            return;
        }
        self.spawn_host();
    }

    /// Systemd 模式启动阶段：查询单元状态；未运行且该拉起时 start（失败进入退避）。
    #[cfg(not(windows))]
    fn startup_systemd_host(&mut self, unit: &str) {
        self.refresh_systemd_host(unit);
        if self.host.systemd_active {
            log::info!("systemd 单元 {unit} 已在运行，接管观测");
            return;
        }
        if self.accept_clients && self.cfg.supervise_host {
            log::info!("systemd 单元 {unit} 未运行，尝试启动");
            self.start_systemd_unit(unit);
        }
    }

    /// 查询 systemd 单元状态并刷新 host 槽。
    #[cfg(not(windows))]
    fn refresh_systemd_host(&mut self, unit: &str) {
        let was_active = self.host.systemd_active;
        match sys::systemd_unit_status(unit) {
            Some(st) => {
                self.host.systemd_active = st.active;
                if st.active {
                    self.host.pid = st.pid;
                    self.host.exe = st
                        .pid
                        .and_then(sys::process_image_path)
                        .and_then(|p| identify(std::path::Path::new(&p)));
                    self.host.next_start = None;
                    if !was_active {
                        log::info!("systemd 单元 {unit} 运行中（pid={:?}）", self.host.pid);
                    }
                } else {
                    self.host.pid = None;
                    self.host.exe = None;
                    self.host.healthy = false;
                    self.host.busy = false;
                    if was_active {
                        // 单元自己退了（崩溃 / 被 systemctl stop）：按异常退出处理，进入退避
                        self.host.restarts = self.host.restarts.saturating_add(1);
                        self.host.last_error = Some(format!("systemd 单元 {unit} 已停止"));
                        self.host.backoff = (self.host.backoff * 2).min(MAX_BACKOFF);
                        self.host.next_start = Some(Instant::now() + self.host.backoff);
                    }
                }
            }
            None => {
                self.host.systemd_active = false;
                self.host.pid = None;
                self.host.exe = None;
                self.host.healthy = false;
                self.host.busy = false;
                self.host.last_error = Some(format!("systemd 单元 {unit} 不可用"));
            }
        }
    }

    /// 启动 systemd 单元并刷新状态；失败记 last_error + 进入退避。
    #[cfg(not(windows))]
    fn start_systemd_unit(&mut self, unit: &str) {
        match sys::systemd_unit_start(unit) {
            Ok(()) => {
                self.refresh_systemd_host(unit);
                if self.host.systemd_active {
                    self.host.reset_backoff();
                    log::info!("systemd 单元 {unit} 已启动（pid={:?}）", self.host.pid);
                } else {
                    log::warn!("systemd 单元 {unit} start 返回成功但状态不是 active");
                    self.host.last_error = Some(format!("systemd 单元 {unit} 启动后仍未运行"));
                    self.host.next_start = Some(Instant::now() + self.host.backoff);
                    self.host.backoff = (self.host.backoff * 2).min(MAX_BACKOFF);
                }
            }
            Err(e) => {
                log::error!("启动 systemd 单元 {unit} 失败: {e}");
                self.host.last_error = Some(format!("systemctl start 失败: {e}"));
                self.host.next_start = Some(Instant::now() + self.host.backoff);
                self.host.backoff = (self.host.backoff * 2).min(MAX_BACKOFF);
            }
        }
    }

    fn spawn_host(&mut self) {
        #[cfg(not(windows))]
        if matches!(self.host_mode, HostMode::Systemd(_)) {
            // Systemd 模式下 host 不是本进程的子进程，启动由 systemctl 负责
            return;
        }
        if let Some(at) = self.host.next_start {
            if Instant::now() < at {
                return;
            }
        }
        let mut cmd = Command::new(&self.cfg.host_exe);
        cmd.args(build_host_args(&self.cfg))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let spawned_for = self.cfg.host_exe.clone();
        match cmd.spawn() {
            Ok(child) => {
                log::info!("已启动 lrc-host（pid={}）", child.id());
                self.host.exe = identify(&spawned_for);
                self.host.note_started(child);
                self.host.reset_backoff();
            }
            Err(e) => {
                log::error!("启动 lrc-host 失败: {e}");
                self.host.last_error = Some(format!("启动失败: {e}"));
                self.host.next_start = Some(Instant::now() + self.host.backoff);
                self.host.backoff = (self.host.backoff * 2).min(MAX_BACKOFF);
            }
        }
    }

    /// IPC start-host：立即启动 host（Direct = spawn；Systemd = systemctl start）。
    fn start_host_now(&mut self) {
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = self.host_mode.clone() {
            self.start_systemd_unit(&unit);
            return;
        }
        if self.host.child.is_none() && !self.host.adopted {
            self.host.next_start = Some(Instant::now());
            self.spawn_host();
        }
    }

    /// IPC restart-host：Direct = 杀子进程再 spawn；Systemd = systemctl restart。
    fn restart_host_now(&mut self) {
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = self.host_mode.clone() {
            log::info!("重启 systemd 单元 {unit}");
            match sys::systemd_unit_restart(&unit) {
                Ok(()) => {
                    self.refresh_systemd_host(&unit);
                    if self.host.systemd_active {
                        self.host.reset_backoff();
                    }
                }
                Err(e) => {
                    log::error!("重启 systemd 单元 {unit} 失败: {e}");
                    self.host.last_error = Some(format!("systemctl restart 失败: {e}"));
                    self.host.next_start = Some(Instant::now() + self.host.backoff);
                    self.host.backoff = (self.host.backoff * 2).min(MAX_BACKOFF);
                }
            }
            return;
        }
        self.stop_host();
        self.host.next_start = Some(Instant::now());
        self.spawn_host();
    }

    /// 「服务开启」时拉起 host（受 supervise_host 约束）。
    fn start_host_if_supervised(&mut self) {
        if !self.cfg.supervise_host {
            return;
        }
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = self.host_mode.clone() {
            self.start_systemd_unit(&unit);
            return;
        }
        self.spawn_host();
    }

    fn start_tunnel(&mut self) {
        let Some(t) = self.cfg.tunnel.clone() else {
            return;
        };
        if let Some(at) = self.tunnel.next_start {
            if Instant::now() < at {
                return;
            }
        }
        // 关键：清掉远端可能残留的「能连但不转发」的僵死监听。
        // 不清的话 ExitOnForwardFailure=yes 会让 ssh 每轮都绑不上、永远起不来。
        if let Err(e) = clear_remote_stale(&t) {
            log::warn!("清理远端残留监听失败（不阻塞启动）: {e}");
        }
        let child = spawn_tunnel(&t);
        match child {
            Ok(child) => {
                log::info!(
                    "已启动隧道 {}:{} <-> 127.0.0.1:{}（pid={}）",
                    t.ssh_host,
                    t.remote_port,
                    t.local_port,
                    child.id()
                );
                self.tunnel.note_started(child);
                self.tunnel.reset_backoff();
            }
            Err(e) => {
                log::error!("启动隧道失败: {e}");
                self.tunnel.last_error = Some(format!("启动失败: {e}"));
                self.tunnel.next_start = Some(Instant::now() + self.tunnel.backoff);
                self.tunnel.backoff = (self.tunnel.backoff * 2).min(MAX_BACKOFF);
            }
        }
    }

    /// 健康探测 + 该死就让它死。
    fn probe_all(&mut self) {
        // 每次探测都重读磁盘身份：用户重建了 exe 时，前端才能看到 stale。
        // Systemd 模式下二进制由单元决定，这里返回 None（freshness=unknown）。
        self.expected_exe = expected_exe_for(&self.cfg, &self.host_mode);
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = self.host_mode.clone() {
            // 单元状态是 Systemd 模式下 host.running / pid 的唯一来源
            self.refresh_systemd_host(&unit);
        }
        if self.host.child.is_some() || self.host.adopted || self.host.systemd_active {
            let addr = self.cfg.host_addr();
            let r = probe::probe_host(&addr, PROBE_TIMEOUT);
            self.host.probe_ms = Some(r.elapsed_ms);
            if r.ok {
                self.host.healthy = true;
                self.host.busy = false;
                self.host.last_error = None;
            } else {
                // host 是单流的：一个客户端占着连接时，探测连不进来、
                // 或者连进来也拿不到握手回应——这是「正在服务」，不是「坏了」。
                //
                // 之前没区分这两种情况，探测一失败就当成 host 挂了并重启，
                // 等于把用户正在用的远程会话直接掐断（实测复现）。
                // host 单流：TCP 客户端占着连接时探测必失败（端口上有 ESTABLISHED）。
                // 开了 P2P 时客户端走 UDP，端口上根本没有 ESTABLISHED，所以
                // “进程还活着 + 探测失败”按“正在服务”处理，避免误报故障。
                let serving = self.host_alive()
                    && (sys::port_has_established(&addr) || !self.cfg.signal.trim().is_empty());
                self.host.busy = serving;
                self.host.healthy = serving;
                self.host.last_error = if serving { None } else { r.error.clone() };
                if !serving {
                    log::warn!("host 探测失败: {:?}", r.error);
                }
            }
        }
        // 隧道：本地端口通只说明 ssh 客户端还活着；真正的判据是**远端在监听**。
        // yanfa2 那次事故里本地一切正常、远端端口被僵死会话占着不转发，
        // 只看本地会把黑洞当健康。所以这里去远端查一次（频率低于本地探测）。
        if let Some(t) = self.cfg.tunnel.clone() {
            let local = format!("127.0.0.1:{}", t.local_port);
            let local_ok = probe::probe_tcp(&local, PROBE_TIMEOUT);
            if !local_ok.ok {
                self.tunnel.healthy = false;
                self.tunnel.probe_ms = Some(local_ok.elapsed_ms);
                self.tunnel.last_error = local_ok.error.clone();
            } else {
                let started = Instant::now();
                let remote_ok = remote_port_listening(&t);
                self.tunnel.probe_ms = Some(started.elapsed().as_millis() as u64);
                self.tunnel.healthy = remote_ok;
                self.tunnel.last_error = if remote_ok {
                    None
                } else {
                    Some(format!("远端 {}:{} 未监听", t.ssh_host, t.remote_port))
                };
            }
        }
    }

    /// 监督：死了就按退避重启（暂停状态下完全不拉起）。
    fn supervise(&mut self) {
        if !self.accept_clients {
            return;
        }
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = self.host_mode.clone() {
            self.supervise_systemd_host(&unit);
            self.supervise_tunnel();
            return;
        }
        // Direct：host
        if self.cfg.supervise_host && !self.host.adopted && self.host.child.is_none() {
            let due = self
                .host
                .next_start
                .map(|t| Instant::now() >= t)
                .unwrap_or(true);
            if due {
                log::info!("host 不在运行，尝试拉起");
                self.spawn_host();
            }
        }
        // host 被接管后进程可能被别人杀掉。
        // 判据必须是「进程真的没了」——不能看探测结果：它在服务客户端时
        // 探测一定失败，那时候重拉等于把用户的会话踢掉。
        if self.host.adopted && !self.host_alive() {
            log::warn!("接管的 host 进程已不存在，转为自行拉起");
            self.host.adopted = false;
            self.host.pid = None;
            self.host.healthy = false;
            self.host.busy = false;
            self.host.next_start = Some(Instant::now());
        }
        self.supervise_tunnel();
    }

    /// Systemd 模式监督：单元不 active 就按退避 start（accept_clients 已在外层判过）。
    #[cfg(not(windows))]
    fn supervise_systemd_host(&mut self, unit: &str) {
        if !self.cfg.supervise_host || self.host.systemd_active {
            return;
        }
        let due = self
            .host
            .next_start
            .map(|t| Instant::now() >= t)
            .unwrap_or(true);
        if !due {
            return;
        }
        log::info!("systemd 单元 {unit} 不在运行，尝试拉起");
        self.start_systemd_unit(unit);
    }

    fn supervise_tunnel(&mut self) {
        if self.cfg.tunnel.is_some() && self.tunnel.child.is_none() {
            let due = self
                .tunnel
                .next_start
                .map(|t| Instant::now() >= t)
                .unwrap_or(true);
            if due {
                self.start_tunnel();
            }
        }
    }

    fn stop_host(&mut self) {
        #[cfg(not(windows))]
        if let HostMode::Systemd(unit) = self.host_mode.clone() {
            match sys::systemd_unit_stop(&unit) {
                Ok(()) => log::info!("已停止 systemd 单元 {unit}"),
                Err(e) => {
                    log::warn!("停止 systemd 单元 {unit} 失败: {e}");
                    self.host.last_error = Some(format!("systemctl stop 失败: {e}"));
                }
            }
            self.host.systemd_active = false;
            self.host.pid = None;
            self.host.exe = None;
            self.host.healthy = false;
            self.host.busy = false;
            self.host.next_start = None;
            return;
        }
        if let Some(mut child) = self.host.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            log::info!("已停止 lrc-host");
        }
        if let Some(pid) = self.host.pid.take() {
            sys::kill_pid(pid);
        }
        self.host.adopted = false;
        self.host.healthy = false;
        self.host.pid = None;
        self.host.next_start = None;
    }

    fn stop_tunnel(&mut self) {
        if let Some(mut child) = self.tunnel.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            log::info!("已停止隧道");
        }
        self.tunnel.healthy = false;
        self.tunnel.pid = None;
        self.tunnel.next_start = None;
    }

    fn shutdown_children(&mut self) {
        #[cfg(not(windows))]
        if matches!(self.host_mode, HostMode::Systemd(_)) {
            // systemd 才是 host 的守护者：面板/监督器退出只是「前端退出」，
            // 不能让被控端服务跟着停（否则用户关个面板就把远程服务停到下次开机）。
            // 用户显式「暂停服务」/stop-host 走的 stop_host 仍然会 systemctl stop。
            log::info!("host 由 systemd 单元托管，监督进程退出时保持其运行");
            self.stop_tunnel();
            return;
        }
        self.stop_host();
        self.stop_tunnel();
    }

    fn handle_ipc(&mut self, listener: &TcpListener) {
        let stream = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
            Err(e) => {
                log::warn!("IPC accept 失败: {e}");
                return;
            }
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
        let mut reader = BufReader::new(match stream.try_clone() {
            Ok(s) => s,
            Err(e) => {
                log::warn!("IPC 复制句柄失败: {e}");
                return;
            }
        });
        let line = match ipc::read_command(&mut reader) {
            Ok(Some(l)) => l,
            Ok(None) => return,
            Err(e) => {
                log::warn!("IPC 读命令失败: {e}");
                return;
            }
        };
        let mut out = stream;
        let reply = match IpcCommand::parse(&line) {
            Ok(cmd) => self.dispatch(cmd),
            Err(e) => format!("error={e}\n"),
        };
        let _ = out.write_all(reply.as_bytes());
        let _ = out.flush();
    }

    fn dispatch(&mut self, cmd: IpcCommand) -> String {
        match cmd {
            IpcCommand::Ping => String::from("ok=pong\n"),
            IpcCommand::Status => self.render_status(),
            IpcCommand::StartHost => {
                self.start_host_now();
                self.render_status()
            }
            IpcCommand::StopHost => {
                self.stop_host();
                self.render_status()
            }
            IpcCommand::RestartHost => {
                self.restart_host_now();
                self.render_status()
            }
            IpcCommand::StartTunnel => {
                if self.tunnel.child.is_none() {
                    self.tunnel.next_start = Some(Instant::now());
                    self.start_tunnel();
                }
                self.render_status()
            }
            IpcCommand::StopTunnel => {
                self.stop_tunnel();
                self.render_status()
            }
            // 主开关（面板上的「启动服务/暂停服务」）：
            // 关闭时必须真的停掉 host 和隧道，并且阻止监督循环自动重启，
            // 否则用户点了「暂停」、100ms 后服务又自己活过来——那是骗人的按钮。
            IpcCommand::SetAccept(v) => {
                self.accept_clients = v;
                if v {
                    log::info!("服务已开启");
                    self.host.next_start = Some(Instant::now());
                    self.tunnel.next_start = Some(Instant::now());
                    self.start_host_if_supervised();
                    if self.cfg.tunnel.is_some() {
                        self.start_tunnel();
                    }
                } else {
                    log::info!("服务已暂停：停止 host 与隧道，并停止自动重启");
                    self.stop_host();
                    self.stop_tunnel();
                    self.host.next_start = None;
                    self.tunnel.next_start = None;
                }
                self.render_status()
            }
            IpcCommand::Shutdown => {
                self.shutting_down = true;
                String::from("ok=shutdown\n")
            }
        }
    }

    pub fn status(&self) -> Status {
        Status {
            host: HostStatus {
                running: self.host.child.is_some() || self.host.adopted || self.host.systemd_active,
                pid: self.host.pid,
                exe: self.host.exe.clone(),
                healthy: self.host.healthy,
                busy: self.host.busy,
                probe_ms: self.host.probe_ms,
                last_error: self.host.last_error.clone(),
                restarts: self.host.restarts,
            },
            tunnel: TunnelStatus {
                enabled: self.cfg.tunnel.is_some(),
                running: self.tunnel.child.is_some(),
                pid: self.tunnel.pid,
                remote: self
                    .cfg
                    .tunnel
                    .as_ref()
                    .map(|t| format!("{}:{}", t.ssh_host, t.remote_port))
                    .unwrap_or_default(),
                remote_listening: self.tunnel.healthy,
                last_error: self.tunnel.last_error.clone(),
                reconnects: self.tunnel.restarts,
            },
            supervisor_pid: std::process::id(),
            uptime: self.started.elapsed(),
            accept_clients: self.accept_clients,
        }
    }

    /// 把状态渲染成 key=value 行：前端和命令行共用同一份数据。
    ///
    /// 字段键名是稳定契约：Windows 面板的 render() 和 lrc-ctl 都按它们取值，
    /// 新增 Linux 支持时一个都不能改。
    pub fn render_status(&self) -> String {
        let s = self.status();
        let mut out = String::new();
        out.push_str(&format!("host.running={}\n", s.host.running));
        out.push_str(&format!(
            "host.pid={}\n",
            s.host
                .pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| String::from("-"))
        ));
        out.push_str(&format!("host.healthy={}\n", s.host.healthy));
        out.push_str(&format!("host.busy={}\n", s.host.busy));
        out.push_str(&format!(
            "host.probe_ms={}\n",
            s.host
                .probe_ms
                .map(|v| v.to_string())
                .unwrap_or_else(|| String::from("-"))
        ));
        out.push_str(&format!("host.restarts={}\n", s.host.restarts));
        out.push_str(&format!(
            "host.exe={}\n",
            s.host
                .exe
                .as_ref()
                .map(|e| e.path.clone())
                .unwrap_or_else(|| String::from("-"))
        ));
        out.push_str(&format!(
            "host.exe_built={}\n",
            crate::exe::format_time(s.host.exe.as_ref().and_then(|e| e.modified))
        ));
        out.push_str(&format!(
            "host.exe_len={}\n",
            s.host
                .exe
                .as_ref()
                .map(|e| e.len.to_string())
                .unwrap_or_else(|| String::from("-"))
        ));
        out.push_str(&format!(
            "host.last_error={}\n",
            s.host.last_error.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!("tunnel.enabled={}\n", s.tunnel.enabled));
        out.push_str(&format!("tunnel.running={}\n", s.tunnel.running));
        out.push_str(&format!(
            "tunnel.pid={}\n",
            s.tunnel
                .pid
                .map(|p| p.to_string())
                .unwrap_or_else(|| String::from("-"))
        ));
        out.push_str(&format!("tunnel.remote={}\n", s.tunnel.remote));
        out.push_str(&format!("tunnel.healthy={}\n", s.tunnel.remote_listening));
        out.push_str(&format!("tunnel.reconnects={}\n", s.tunnel.reconnects));
        out.push_str(&format!(
            "tunnel.last_error={}\n",
            s.tunnel.last_error.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!("supervisor.pid={}\n", s.supervisor_pid));
        out.push_str(&format!("supervisor.uptime_s={}\n", s.uptime.as_secs()));
        out.push_str(&format!("accept_clients={}\n", s.accept_clients));
        // 同一个状态的两个名字：accept_clients 给老命令行用，
        // service_enabled 给面板用（面板显示「服务运行中/已暂停」）。
        out.push_str(&format!("service_enabled={}\n", s.accept_clients));
        // 磁盘上（期望）vs 实际在跑的：不一致说明「换了 exe 没重启」，前端应标红
        out.push_str(&format!(
            "host.exe_freshness={}\n",
            match freshness(self.expected_exe.as_ref(), s.host.exe.as_ref()) {
                Freshness::Match => "match",
                Freshness::Stale => "stale",
                Freshness::Unknown => "unknown",
            }
        ));
        out.push_str(&format!(
            "host.exe_expected_built={}\n",
            crate::exe::format_time(self.expected_exe.as_ref().and_then(|e| e.modified))
        ));
        out
    }
}

/// 构造 host 命令行参数（不含 exe 本身）。抽成纯函数是为了能单测两个平台的分支。
pub fn build_host_args(cfg: &Config) -> Vec<String> {
    #[cfg(windows)]
    {
        let mut args = vec![
            String::from("--listen"),
            cfg.listen.clone(),
            String::from("--password"),
            cfg.password.clone(),
            String::from("--display"),
            cfg.display.to_string(),
        ];
        push_p2p_args(cfg, &mut args);
        args.push(String::from("--stats"));
        args
    }
    #[cfg(not(windows))]
    {
        let mut args = vec![
            String::from("--listen"),
            cfg.listen.clone(),
            String::from("--password"),
            cfg.password.clone(),
            String::from("--display"),
            cfg.display_name.clone(),
        ];
        // monitor / region 二选一，都空 = 整张 X root；host 自己也会拒绝两个都给的写法。
        if !cfg.monitor.trim().is_empty() {
            args.push(String::from("--monitor"));
            args.push(cfg.monitor.clone());
        } else if !cfg.region.trim().is_empty() {
            args.push(String::from("--region"));
            args.push(cfg.region.clone());
        }
        args.push(String::from("--video"));
        args.push(cfg.video.clone());
        args.push(String::from("--video-bitrate"));
        args.push(cfg.video_bitrate.to_string());
        args.push(String::from("--video-max-fps"));
        args.push(cfg.video_max_fps.to_string());
        push_p2p_args(cfg, &mut args);
        args.push(String::from("--stats"));
        args
    }
}

/// P2P 相关参数：只有配置了信令服务器（signal 非空）才传给 host。
///
/// 两端（host/client）要填同一个 signal + room 才能打洞；--p2p 决定
/// auto/direct/relay。--peer-wait 只有 Linux host 有（Windows host 没有这个参数）。
fn push_p2p_args(cfg: &Config, args: &mut Vec<String>) {
    let signal = cfg.signal.trim();
    if signal.is_empty() {
        return;
    }
    // Windows 被控端还没移植「等不到 peer 不算会话」的修复：lrc-host 在 Windows 上
    // 等 peer 期间不 accept TCP，没客户端时会长时间不可连。所以 Windows 上配置里的
    // signal/room 只作用于面板的「远程画面」（控制端），不给 host 传；等移植后再放开。
    #[cfg(windows)]
    {
        let _ = (cfg, args);
        return;
    }
    #[cfg(not(windows))]
    {
        args.push(String::from("--signal"));
        args.push(signal.to_string());
        args.push(String::from("--room"));
        args.push(cfg.room.to_string());
        args.push(String::from("--p2p"));
        args.push(cfg.p2p.clone());
        args.push(String::from("--peer-wait"));
        args.push(cfg.peer_wait.to_string());
    }
}

/// 磁盘上「期望的 host exe」身份，用于前端识别「换了 exe 没重启」。
///
/// Systemd 模式返回 None：unit 的 ExecStart 可能指向任意路径（和面板同目录的
/// cfg.host_exe 无关），拿它们比较只会误报 stale；前端显示 unknown 即可。
fn expected_exe_for(cfg: &Config, mode: &HostMode) -> Option<crate::status::ExeIdentity> {
    #[cfg(not(windows))]
    if matches!(mode, HostMode::Systemd(_)) {
        let _ = cfg;
        return None;
    }
    #[cfg(windows)]
    let _ = mode;
    identify(&cfg.host_exe)
}

/// 选择 host 托管方式：配置了 unit 且该 unit 真实存在（LoadState=loaded）才用 systemd。
#[cfg(not(windows))]
fn choose_host_mode(cfg: &Config) -> HostMode {
    if cfg.systemd_unit.trim().is_empty() {
        return HostMode::Direct;
    }
    let available = sys::systemd_unit_available(&cfg.systemd_unit);
    if !available {
        log::warn!(
            "配置的 systemd 单元 {} 不可用，改为直接拉起 host",
            cfg.systemd_unit
        );
    }
    pick_host_mode(&cfg.systemd_unit, available)
}

/// 纯函数版本（便于单测「可用才走 systemd」的判断）。
#[cfg(not(windows))]
fn pick_host_mode(unit: &str, available: bool) -> HostMode {
    if unit.trim().is_empty() || !available {
        HostMode::Direct
    } else {
        HostMode::Systemd(unit.to_string())
    }
}

#[cfg(windows)]
fn choose_host_mode(_cfg: &Config) -> HostMode {
    HostMode::Direct
}

/// 去远端确认隧道端口真的在监听。
///
/// 注意用的是 ss -tln（真的有监听），而不是「能连上」——黑洞端口也能连上。
fn remote_port_listening(t: &TunnelConfig) -> bool {
    let script = format!("ss -tln | grep -q ':{} '", t.remote_port);
    let mut cmd = Command::new("ssh");
    if let Some(cfg) = t.ssh_config.as_ref() {
        cmd.arg("-F").arg(cfg);
    }
    cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=8"])
        .arg(&t.ssh_host)
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

/// 远端清残留：只在隧道主机上执行，失败不影响启动。
fn clear_remote_stale(t: &TunnelConfig) -> Result<(), String> {
    let script = format!(
        "for p in $(sudo -n ss -tlnp 2>/dev/null | grep ':{} ' | grep -oP 'pid=\\K[0-9]+' | sort -u); do sudo -n kill $p 2>/dev/null; done",
        t.remote_port
    );
    let mut cmd = Command::new("ssh");
    if let Some(cfg) = t.ssh_config.as_ref() {
        cmd.arg("-F").arg(cfg);
    }
    cmd.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=15"])
        .arg(&t.ssh_host)
        .arg(&script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| format!("调用 ssh 失败: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

fn spawn_tunnel(t: &TunnelConfig) -> Result<Child, String> {
    let mut cmd = Command::new("ssh");
    if let Some(cfg) = t.ssh_config.as_ref() {
        cmd.arg("-F").arg(cfg);
    }
    cmd.arg("-N")
        .args(["-o", "ServerAliveInterval=15"])
        .args(["-o", "ServerAliveCountMax=3"])
        .args(["-o", "TCPKeepAlive=yes"])
        .args(["-o", "ExitOnForwardFailure=yes"])
        .args(["-o", "BatchMode=yes"])
        .arg("-R")
        .arg(format!("{}:127.0.0.1:{}", t.remote_port, t.local_port))
        .arg(&t.ssh_host)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.spawn().map_err(|e| format!("spawn ssh 失败: {e}"))
}

impl Daemon {
    /// host 进程本身是否还在（不管它健不健康）。
    fn host_alive(&self) -> bool {
        #[cfg(not(windows))]
        if matches!(self.host_mode, HostMode::Systemd(_)) {
            return self.host.systemd_active;
        }
        if self.host.child.is_some() {
            return true;
        }
        if !self.host.adopted {
            return false;
        }
        // 接管的实例：看 PID 还在不在
        match self.host.pid {
            Some(pid) => sys::pid_running(pid),
            None => sys::find_pid_on_port(&self.cfg.host_addr()).is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            host_exe: std::path::PathBuf::from(crate::config::DEFAULT_HOST_EXE),
            listen: String::from("127.0.0.1:17805"),
            password: String::from("p"),
            display: 0,
            display_name: String::from(":99"),
            monitor: String::new(),
            region: String::new(),
            video: String::from("off"),
            video_bitrate: 4_000_000,
            video_max_fps: 30,
            // 单测绝不能碰真实 systemd：空 unit 强制 Direct 模式，
            // 这样 Daemon::new 不会调用 systemctl，也不会启停机器上现有的服务。
            systemd_unit: String::new(),
            signal: String::new(),
            room: 1,
            p2p: String::from("auto"),
            peer_wait: 60,
            // 单测绝不能真的拉起子进程：SetAccept(true) 会 spawn lrc-host，
            // 测试进程结束后它就变成孤儿，占着端口和 CPU（实测泄漏过）。
            supervise_host: false,
            tunnel: None,
            ipc_port: 0,
            probe_interval: Duration::from_secs(2),
            restart_backoff: Duration::from_secs(2),
        }
    }

    #[test]
    fn host_addr_rewrites_wildcard_to_loopback() {
        let mut c = cfg();
        c.listen = String::from("0.0.0.0:7805");
        assert_eq!(c.host_addr(), "127.0.0.1:7805");
        c.listen = String::from("127.0.0.1:9000");
        assert_eq!(c.host_addr(), "127.0.0.1:9000");
    }

    #[test]
    fn status_renders_all_expected_keys() {
        let d = Daemon::new(cfg());
        let text = d.render_status();
        for key in [
            "host.running=",
            "host.pid=",
            "host.healthy=",
            "host.busy=",
            "host.probe_ms=",
            "host.restarts=",
            "host.exe=",
            "host.exe_built=",
            "host.exe_len=",
            "host.last_error=",
            "host.exe_freshness=",
            "host.exe_expected_built=",
            "tunnel.enabled=",
            "tunnel.running=",
            "tunnel.remote=",
            "tunnel.healthy=",
            "tunnel.reconnects=",
            "tunnel.last_error=",
            "supervisor.pid=",
            "supervisor.uptime_s=",
            "accept_clients=",
            "service_enabled=",
        ] {
            assert!(text.contains(key), "缺少字段 {key}\n{text}");
        }
    }

    #[test]
    fn dispatch_set_accept_toggles_flag() {
        let mut d = Daemon::new(cfg());
        assert!(d.status().accept_clients);
        d.dispatch(IpcCommand::SetAccept(false));
        assert!(!d.status().accept_clients, "accept off 必须生效");
        d.dispatch(IpcCommand::SetAccept(true));
        assert!(d.status().accept_clients);
        // 这个用例只验证开关状态；cfg() 里 supervise_host=false，
        // 所以不会真的 spawn 子进程、也不会动 systemd。
        assert!(d.status().host.pid.is_none(), "测试不该拉起真实 host 进程");
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let mut s = Slot::new();
        s.backoff = MIN_BACKOFF;
        for _ in 0..10 {
            s.backoff = (s.backoff * 2).min(MAX_BACKOFF);
        }
        assert_eq!(s.backoff, MAX_BACKOFF, "退避必须有上限，不能无限增长");
    }

    #[test]
    fn default_mode_is_direct_without_systemd_unit() {
        let d = Daemon::new(cfg());
        assert!(!d.host_managed_by_systemd(), "空 unit 必须是 Direct");
    }

    #[cfg(not(windows))]
    #[test]
    fn missing_systemd_unit_falls_back_to_direct() {
        let mut c = cfg();
        c.systemd_unit = String::from("lrc-supervisor-unit-does-not-exist-9d3f.service");
        let d = Daemon::new(c);
        assert!(!d.host_managed_by_systemd(), "不存在的单元必须回落 Direct");
    }

    #[cfg(not(windows))]
    #[test]
    fn pick_host_mode_requires_available_unit() {
        assert_eq!(pick_host_mode("", true), HostMode::Direct);
        assert_eq!(pick_host_mode("lrc-x.service", false), HostMode::Direct);
        assert_eq!(
            pick_host_mode("lrc-x.service", true),
            HostMode::Systemd(String::from("lrc-x.service"))
        );
    }

    #[test]
    fn systemd_slot_reflects_running_state() {
        // Systemd 模式下 running/pid 来自单元状态；这里直接验证状态映射
        let mut d = Daemon::new(cfg());
        d.host.systemd_active = true;
        d.host.pid = Some(4242);
        let text = d.render_status();
        assert!(text.contains("host.running=true"), "{text}");
        assert!(text.contains("host.pid=4242"), "{text}");
    }

    /// 构造一个 Systemd 模式的 Daemon（不调 systemctl、不碰真实 unit，只测本地语义）。
    #[cfg(not(windows))]
    fn systemd_daemon(unit: &str) -> Daemon {
        Daemon {
            cfg: cfg(),
            started: Instant::now(),
            accept_clients: true,
            host: Slot::new(),
            tunnel: Slot::new(),
            expected_exe: None,
            shutting_down: false,
            host_mode: HostMode::Systemd(String::from(unit)),
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn systemd_shutdown_keeps_unit_running() {
        // 面板退出（IPC shutdown）不能停 systemd 托管的 host：systemd 才是守护者。
        // 这里用不存在的 unit——如果错误地走到 stop_host → systemctl stop，
        // 会把「systemctl stop 失败」记进 last_error，测试就能抓到。
        let mut d = systemd_daemon("lrc-supervisor-missing-shutdown-test.service");
        d.host.systemd_active = true;
        d.host.pid = Some(4242);
        d.host.healthy = true;
        d.shutdown_children();
        assert!(d.host.systemd_active, "监督器退出后单元状态不能被清掉");
        assert_eq!(
            d.host.pid,
            Some(4242),
            "监督器退出不该动 systemd 管着的 pid"
        );
        assert!(
            d.host.last_error.is_none(),
            "不该调用 systemctl stop: {:?}",
            d.host.last_error
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn systemd_explicit_stop_still_stops_unit() {
        // 对照：用户显式 stop-host / 暂停服务时仍然要 systemctl stop。
        // unit 不存在 → stop 失败会被记进 last_error，证明真的调用了 systemctl。
        let mut d = systemd_daemon("lrc-supervisor-missing-stop-test.service");
        d.host.systemd_active = true;
        d.stop_host();
        assert!(!d.host.systemd_active, "显式 stop 必须清掉运行状态");
        assert!(
            d.host.last_error.is_some(),
            "显式 stop 应真的调用 systemctl（这里 unit 不存在，失败要记录）"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn systemd_mode_skips_disk_exe_freshness() {
        // systemd 单元的 ExecStart 可能指向和面板目录完全不同的路径，
        // 拿面板旁边的 exe 去比会误报 stale；Systemd 模式必须显示 unknown。
        let mode = HostMode::Systemd(String::from("lrc-x.service"));
        assert!(
            expected_exe_for(&cfg(), &mode).is_none(),
            "Systemd 模式不该拿面板目录的 exe 做比较"
        );
        let mut d = systemd_daemon("lrc-x.service");
        d.host.exe = Some(crate::status::ExeIdentity {
            path: String::from("/home/u/lrc/bin/lrc-host-linux"),
            len: 123,
            modified: None,
        });
        let text = d.render_status();
        assert!(text.contains("host.exe_freshness=unknown"), "{text}");
        assert!(!text.contains("host.exe_freshness=stale"), "{text}");
    }

    #[cfg(not(windows))]
    #[test]
    fn build_host_args_has_display_video_and_region() {
        let mut c = cfg();
        c.display_name = String::from(":1");
        c.monitor = String::new();
        c.region = String::from("1920x1080+0+0");
        c.video = String::from("h264");
        c.video_bitrate = 6_000_000;
        c.video_max_fps = 60;
        let args = build_host_args(&c);
        let joined = args.join(" ");
        assert!(joined.contains("--display :1"), "{joined}");
        assert!(joined.contains("--region 1920x1080+0+0"), "{joined}");
        assert!(
            !joined.contains("--monitor"),
            "region 模式不该带 monitor: {joined}"
        );
        assert!(
            joined.contains("--video h264 --video-bitrate 6000000 --video-max-fps 60"),
            "{joined}"
        );
        assert_eq!(args.last().map(String::as_str), Some("--stats"));
    }

    #[cfg(not(windows))]
    #[test]
    fn build_host_args_prefers_monitor_over_region() {
        let mut c = cfg();
        c.monitor = String::from("DP-1");
        c.region = String::from("1920x1080+0+0");
        let joined = build_host_args(&c).join(" ");
        assert!(joined.contains("--monitor DP-1"), "{joined}");
        assert!(
            !joined.contains("--region"),
            "monitor 优先，不该同时给 region: {joined}"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn build_host_args_carries_p2p_settings() {
        let mut c = cfg();
        c.signal = String::from("118.24.79.47:7801");
        c.room = 7;
        c.p2p = String::from("relay");
        c.peer_wait = 9;
        let joined = build_host_args(&c).join(" ");
        assert!(joined.contains("--signal 118.24.79.47:7801"), "{joined}");
        assert!(joined.contains("--room 7"), "{joined}");
        assert!(joined.contains("--p2p relay"), "{joined}");
        #[cfg(not(windows))]
        assert!(joined.contains("--peer-wait 9"), "{joined}");
    }

    #[cfg(windows)]
    #[test]
    fn build_host_args_never_pass_p2p_on_windows() {
        // Windows 被控端 P2P 待移植；配置里的 signal 只给控制端（远程画面）用
        let mut c = cfg();
        c.signal = String::from("118.24.79.47:7801");
        let joined = build_host_args(&c).join(" ");
        assert!(!joined.contains("--signal"), "{joined}");
        assert!(!joined.contains("--p2p"), "{joined}");
    }

    #[test]
    fn build_host_args_omits_p2p_when_signal_empty() {
        let c = cfg();
        let joined = build_host_args(&c).join(" ");
        assert!(!joined.contains("--signal"), "{joined}");
        assert!(!joined.contains("--room"), "{joined}");
        assert!(!joined.contains("--p2p"), "{joined}");
    }

    #[cfg(not(windows))]
    #[test]
    fn build_host_args_omits_empty_monitor_and_region() {
        let mut c = cfg();
        c.monitor = String::new();
        c.region = String::new();
        let joined = build_host_args(&c).join(" ");
        assert!(!joined.contains("--monitor"), "{joined}");
        assert!(!joined.contains("--region"), "{joined}");
        assert!(joined.contains("--display :99"), "{joined}");
    }
}
