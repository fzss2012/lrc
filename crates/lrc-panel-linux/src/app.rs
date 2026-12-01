//! 事件循环：窗口 ↔ 面板 ↔ 监督器/子进程。
//!
//! 窗口线程只做四件事：泵 X11 事件、定期读监督器状态快照、处理用户操作、
//! 重画面板。监督器在另一个线程（main 启动），状态轮询也在独立线程里——
//! 监督器探测 host 时可能阻塞几百毫秒，不能让它把 UI 卡住。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use lrc_supervisor::{autostart, ipc, Config};

use crate::panel::{self, Action, Panel, PanelStatus, ViewerInfo};
use crate::text::TextRenderer;
use crate::window::{Cursor, Event, Window, WindowConfig};

/// 状态轮询周期（监督器单线程，探测时 IPC 会晚到，别压太紧）。
const STATUS_POLL: Duration = Duration::from_millis(700);
/// UI 事件泵单次最长等待（也决定光标闪烁/状态刷新的粒度）。
const TICK: Duration = Duration::from_millis(100);
/// 面板点击后等监督器回话的预算（ms）。
const IPC_TIMEOUT: Duration = Duration::from_secs(3);

/// App 运行参数（main 组装好传进来）。
pub struct AppOptions {
    /// 监督器 IPC 地址
    pub ipc_addr: SocketAddr,
    /// 配置文件路径（“设置”按钮用；视口密码也从 config 来）
    pub config_path: PathBuf,
    pub config: Config,
    /// 启动时先隐藏窗口（开机自启、缩后台启动）
    pub hidden: bool,
    /// 演示模式：不连监督器，用假状态渲染面板（截图/验收用）
    pub demo: bool,
    /// 监督器是否由本进程拉起（决定退出时要不要发 shutdown；
    /// 连着别人起的监督器时不能把人家关掉）
    pub owns_daemon: bool,
    /// 单实例监听：第二个面板实例连上它会发 "show"，这里负责把窗口叫出来
    pub instance_listener: std::os::unix::net::UnixListener,
}

/// 跑 UI 主循环，直到用户退出。
pub fn run(opts: AppOptions) -> Result<(), String> {
    let window = Window::open(
        WindowConfig::new("远程控制服务", panel::WINDOW_W, panel::WINDOW_H).hidden(opts.hidden),
    )?;
    let text = TextRenderer::new()?;
    let mut app = App {
        opts,
        window,
        text,
        panel: Panel::new(),
        viewer: None,
        viewer_stats: Arc::new(Mutex::new(ViewerInfo::default())),
        viewer_stats_handle: None,
        last_cursor: None,
        status_snapshot: Arc::new(Mutex::new(String::new())),
        status_stop: Arc::new(AtomicBool::new(false)),
        status_thread: None,
        last_raw: String::from("\u{0}never"),
        last_viewer: false,
        last_viewer_summary: String::from("never"),
        last_autostart: false,
        demo_enabled: true,
        demo_tunnel: false,
        quit: false,
        needs_redraw: true,
    };
    app.start();
    let result = app.event_loop();
    app.cleanup();
    result
}

struct App {
    opts: AppOptions,
    window: Window,
    text: TextRenderer,
    panel: Panel,
    viewer: Option<Child>,
    /// 视口客户端 --stats 输出的最新一行（链路/帧率）
    viewer_stats: Arc<Mutex<ViewerInfo>>,
    viewer_stats_handle: Option<JoinHandle<()>>,
    last_cursor: Option<Cursor>,
    /// 后台线程写、UI 线程读的状态快照
    status_snapshot: Arc<Mutex<String>>,
    status_stop: Arc<AtomicBool>,
    status_thread: Option<JoinHandle<()>>,
    last_raw: String,
    last_viewer: bool,
    /// 视口摘要（"P2P 中继 · 27 fps · 74 ms"），用来判断要不要重画
    last_viewer_summary: String,
    last_autostart: bool,
    demo_enabled: bool,
    demo_tunnel: bool,
    quit: bool,
    needs_redraw: bool,
}

impl App {
    fn start(&mut self) {
        if self.opts.demo {
            log::info!("演示模式：不连监督器，用假状态渲染");
        } else {
            self.status_thread = spawn_status_thread(
                self.opts.ipc_addr,
                Arc::clone(&self.status_snapshot),
                Arc::clone(&self.status_stop),
            );
        }
        if self.opts.hidden {
            // 窗口建出来就是 unmapped（见 WindowConfig::hidden），这里不用再 hide
            log::info!("启动参数 --hidden：窗口不显示，后台运行");
        } else if let Err(e) = self.window.show() {
            log::warn!("显示窗口失败: {e}");
        }
        // 先拉一次状态，避免第一帧是“无法连接后台服务”
        self.refresh_status();
    }

    fn event_loop(&mut self) -> Result<(), String> {
        let mut last_refresh = Instant::now();
        loop {
            if self.quit {
                break;
            }

            // 1) X11 事件
            let events = self.window.poll_events(TICK)?;
            for ev in events {
                self.needs_redraw = true;
                match ev {
                    Event::Close => {
                        // 关窗 = 缩到后台，服务继续跑（和 Windows 面板托盘的语义一致）
                        if let Err(e) = self.window.hide() {
                            log::warn!("隐藏窗口失败: {e}");
                        }
                        self.panel.show_hint("窗口已收到后台，服务继续运行；再次打开面板可回到这里。");
                    }
                    Event::Resize => {}
                    Event::Focus(f) => {
                        let _ = self.panel.on_event(&Event::Focus(f));
                    }
                    other => {
                        if let Some(action) = self.panel.on_event(&other) {
                            self.handle_action(action);
                        }
                    }
                }
            }

            // 2) 第二个实例要求显示窗口
            self.accept_instance_requests();

            // 3) 远程视口进程退出检测
            self.poll_viewer();

            // 4) 定期状态刷新
            if last_refresh.elapsed() >= STATUS_POLL {
                last_refresh = Instant::now();
                self.refresh_status();
            }

            // 5) 输入框聚焦时要闪烁光标，持续重画
            if self.panel.is_editing() {
                self.needs_redraw = true;
            }

            // 6) 重画（隐藏时先攒着，等 Expose/显示再画）
            if self.needs_redraw && self.window.visible() {
                self.draw()?;
            }
        }
        Ok(())
    }

    fn draw(&mut self) -> Result<(), String> {
        {
            let mut canvas = self.window.canvas();
            self.panel.draw(&mut canvas, &mut self.text);
        }
        self.window.present()?;
        self.needs_redraw = false;

        let cursor = self.panel.cursor();
        if self.last_cursor != Some(cursor) {
            self.window.set_cursor(cursor)?;
            self.last_cursor = Some(cursor);
        }
        Ok(())
    }

    fn refresh_status(&mut self) {
        let raw = if self.opts.demo {
            self.demo_status()
        } else {
            self.status_snapshot
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        };
        let viewer_running = self.viewer.is_some();
        let viewer_info = if viewer_running {
            self.viewer_stats
                .lock()
                .map(|g| g.clone())
                .unwrap_or_default()
        } else {
            ViewerInfo::default()
        };
        let viewer_summary = viewer_info.summary();
        let autostart_on = matches!(autostart::query(), autostart::Autostart::Enabled { .. });

        if raw == self.last_raw
            && viewer_running == self.last_viewer
            && viewer_summary == self.last_viewer_summary
            && autostart_on == self.last_autostart
        {
            return;
        }
        self.last_raw = raw.clone();
        self.last_viewer = viewer_running;
        self.last_viewer_summary = viewer_summary;
        self.last_autostart = autostart_on;
        self.panel.update_status(PanelStatus {
            raw,
            viewer_running,
            viewer: viewer_running.then_some(viewer_info),
            autostart: autostart_on,
        });
        self.needs_redraw = true;
    }

    /// 演示模式用的假状态：能点主开关/隧道开关，看文案变化。
    fn demo_status(&self) -> String {
        let enabled = self.demo_enabled;
        let tunnel = self.demo_tunnel;
        format!(
            "service_enabled={enabled}\naccept_clients={enabled}\nhost.healthy={enabled}\n\
             host.busy=false\nhost.running={enabled}\nhost.probe_ms=3\nhost.restarts=0\n\
             supervisor.pid=1234\nsupervisor.uptime_s=125\n\
             tunnel.enabled=true\ntunnel.running={tunnel}\ntunnel.healthy={tunnel}\n\
             tunnel.remote=yanfa2:17800\ntunnel.reconnects=0\n\
             host.exe_freshness=match\nhost.last_error=-\ntunnel.last_error=-\n\
             host.exe=/home/yanfa2/lrc/bin/lrc-host-linux\n\
             host.exe_built=2026-11-27T00:00\n"
        )
    }

    fn handle_action(&mut self, action: Action) {
        match action {
            Action::SetServiceEnabled(on) => {
                if self.opts.demo {
                    self.demo_enabled = on;
                    self.panel
                        .show_hint(if on { "演示：服务已启动" } else { "演示：服务已暂停" });
                } else {
                    self.send(if on { "accept on" } else { "accept off" });
                }
            }
            Action::RestartHost => {
                if self.opts.demo {
                    self.panel.show_hint("演示：已重启（假动作）");
                } else {
                    self.send("restart-host");
                }
            }
            Action::SetTunnel(on) => {
                if self.opts.demo {
                    self.demo_tunnel = on;
                    self.panel
                        .show_hint(if on { "演示：已允许远程接入" } else { "演示：已停止远程接入" });
                } else {
                    self.send(if on { "start-tunnel" } else { "stop-tunnel" });
                }
            }
            Action::OpenSettings => self.open_settings(),
            Action::ToggleViewer { addr } => {
                if self.opts.demo {
                    self.panel.show_hint("演示模式不启动远程画面");
                } else {
                    self.toggle_viewer(&addr);
                }
            }
            Action::SetAutostart(on) => {
                let exe = std::env::current_exe().unwrap_or_default();
                let r = if on {
                    autostart::enable(&exe, &self.opts.config_path)
                } else {
                    autostart::disable()
                };
                match r {
                    Ok(()) => self.panel.show_hint(if on {
                        "已开启开机自动启动"
                    } else {
                        "已关闭开机自动启动"
                    }),
                    Err(e) => self.panel.show_hint(format!("设置开机自启失败：{e}")),
                }
                self.needs_redraw = true;
            }
            Action::RequestPaste => {
                if let Some(text) = self.window.request_selection_text(Duration::from_millis(300)) {
                    self.panel.insert_text(&text);
                }
                self.needs_redraw = true;
            }
            Action::Quit => {
                self.quit = true;
            }
        }
        self.needs_redraw = true;
    }

    fn send(&mut self, cmd: &str) {
        match ipc::call(self.opts.ipc_addr, cmd, IPC_TIMEOUT) {
            Ok(_) => {
                // 命令成功后立刻拉一次状态，按钮文案跟手
                self.refresh_status_now();
                self.panel.show_hint(match cmd {
                    "accept on" => "服务已启动",
                    "accept off" => "服务已暂停",
                    "restart-host" => "已重启被控端",
                    "start-tunnel" => "已开启远程接入",
                    "stop-tunnel" => "已停止远程接入",
                    _ => "已执行",
                });
            }
            Err(e) => {
                log::warn!("发送 {cmd} 失败: {e}");
                self.panel.show_hint(format!("后台服务没有响应：{e}"));
            }
        }
        self.needs_redraw = true;
    }

    /// 强制刷新（命令返回的状态里其实带最新数据，但状态线程有延迟，主动拉一次）。
    fn refresh_status_now(&mut self) {
        if self.opts.demo {
            return;
        }
        if let Ok(raw) = ipc::call(self.opts.ipc_addr, "status", Duration::from_millis(600)) {
            if let Ok(mut g) = self.status_snapshot.lock() {
                *g = raw;
            }
        }
        self.refresh_status();
    }

    fn open_settings(&mut self) {
        let path = self.opts.config_path.clone();
        let r = Command::new("xdg-open").arg(&path).spawn();
        match r {
            Ok(_) => {}
            Err(e) => {
                self.panel.show_hint(format!(
                    "打不开配置文件（{}）：{e}。文件位置：{}",
                    "xdg-open",
                    path.display()
                ));
            }
        }
    }

    fn toggle_viewer(&mut self, addr: &str) {
        if self.viewer.is_some() {
            self.stop_viewer();
            self.panel.show_hint("已关闭远程画面");
            self.needs_redraw = true;
            self.refresh_status();
            return;
        }

        let Some(client) = find_client_exe() else {
            self.panel.show_hint(
                "找不到远程画面程序 lrc-client-linux。请把它和面板放在同一目录，或装到 PATH 里。",
            );
            return;
        };
        let signal = self
            .opts
            .config
            .signal
            .as_deref()
            .unwrap_or("")
            .trim()
            .to_string();
        let mut cmd = Command::new(&client);
        // P2P：面板配置了信令服务器才加；host/client 两端 signal+room 一致才通。
        // 同时仍然给 --connect，P2P 失败时客户端会回退 TCP（不会直接连不上）。
        if !signal.is_empty() {
            cmd.arg("--signal")
                .arg(&signal)
                .arg("--room")
                .arg(self.opts.config.room.to_string())
                .arg("--p2p")
                .arg(&self.opts.config.p2p);
        }
        cmd.arg("--connect")
            .arg(addr)
            .arg("--stats")
            .env("LRC_PASSWORD", &self.opts.config.password)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        match cmd.spawn() {
            Ok(mut child) => {
                log::info!(
                    "已打开远程画面：{addr}（pid={}，P2P={}）",
                    child.id(),
                    if signal.is_empty() {
                        String::from("关")
                    } else {
                        signal.clone()
                    }
                );
                // 客户端每秒往 stdout 打一行 stats；读出来显示在面板上，
                // 让用户一眼看到“是 P2P 还是 TCP、多少帧”
                if let Some(stdout) = child.stdout.take() {
                    if let Ok(mut stats) = self.viewer_stats.lock() {
                        *stats = ViewerInfo::default();
                    }
                    let slot = Arc::clone(&self.viewer_stats);
                    let handle = std::thread::Builder::new()
                        .name("lrc-viewer-stats".to_string())
                        .spawn(move || {
                            use std::io::BufRead;
                            let reader = std::io::BufReader::new(stdout);
                            for line in reader.lines().map_while(Result::ok) {
                                if let Some(info) = App::parse_viewer_stats(&line) {
                                    if let Ok(mut g) = slot.lock() {
                                        *g = info;
                                    }
                                }
                            }
                        })
                        .ok();
                    self.viewer_stats_handle = handle;
                }
                self.viewer = Some(child);
                self.panel.show_hint(if signal.is_empty() {
                    format!("已打开远程画面：{addr}")
                } else {
                    format!("已打开远程画面：{addr}（P2P 优先）")
                });
            }
            Err(e) => {
                self.panel.show_hint(format!("打开远程画面失败：{e}"));
            }
        }
        self.needs_redraw = true;
        self.refresh_status();
    }

    /// 杀掉视口进程并清掉它的链路统计。
    fn stop_viewer(&mut self) {
        if let Some(mut child) = self.viewer.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.viewer_stats_handle.take();
        if let Ok(mut stats) = self.viewer_stats.lock() {
            *stats = ViewerInfo::default();
        }
    }

    /// 解析 lrc-client-linux --stats 的一行输出（key=value 空格分隔）。
    ///
    /// 只取面板要显示的：path（链路）/fps/udp_rtt/mode。
    fn parse_viewer_stats(line: &str) -> Option<ViewerInfo> {
        if !line.contains("fps=") || !line.contains("path=") {
            return None;
        }
        let mut info = ViewerInfo::default();
        for token in line.split_whitespace() {
            let Some((k, v)) = token.split_once('=') else {
                continue;
            };
            match k {
                "fps" => info.fps = v.parse().unwrap_or(0.0),
                "path" => info.path = v.to_string(),
                "udp_rtt" => info.udp_rtt_ms = v.parse().unwrap_or(0.0),
                "mode" => info.mode = v.to_string(),
                _ => {}
            }
        }
        Some(info)
    }

    fn poll_viewer(&mut self) {
        let Some(child) = self.viewer.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(None) => {}
            Ok(Some(_)) | Err(_) => {
                self.viewer = None;
                self.viewer_stats_handle.take();
                if let Ok(mut stats) = self.viewer_stats.lock() {
                    *stats = ViewerInfo::default();
                }
                self.needs_redraw = true;
                self.refresh_status();
            }
        }
    }

    fn accept_instance_requests(&mut self) {
        loop {
            match self.opts.instance_listener.accept() {
                Ok((mut stream, _)) => {
                    use std::io::Read;
                    // 第二个实例会立刻写一行；这里加读超时，防止异常连接把 UI 卡住
                    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                    let mut buf = [0u8; 64];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).trim().to_string();
                    log::info!("单实例请求：{req}");
                    if req == "show" {
                        if let Err(e) = self.window.show() {
                            log::warn!("显示窗口失败: {e}");
                        }
                        self.needs_redraw = true;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    log::warn!("单实例 socket accept 失败: {e}");
                    break;
                }
            }
        }
    }

    fn cleanup(&mut self) {
        self.status_stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.status_thread.take() {
            let _ = h.join();
        }
        self.stop_viewer();
        if !self.opts.demo && self.opts.owns_daemon {
            shutdown_daemon(self.opts.ipc_addr);
        }
    }
}

/// 后台线程：定期向监督器要 status，写进共享快照。
///
/// 超时/失败时**保留上一次成功的状态**（连续失败 3 次才清空），
/// 否则监督器偶尔在探测 host（阻塞几百 ms）时会让面板闪“无法连接后台服务”。
fn spawn_status_thread(
    addr: SocketAddr,
    slot: Arc<Mutex<String>>,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    let handle = std::thread::Builder::new()
        .name("lrc-panel-status".to_string())
        .spawn(move || {
            let mut last = String::new();
            let mut fails = 0u32;
            while !stop.load(Ordering::Relaxed) {
                match ipc::call(addr, "status", Duration::from_millis(900)) {
                    Ok(text) => {
                        last = text;
                        fails = 0;
                        if let Ok(mut g) = slot.lock() {
                            *g = last.clone();
                        }
                    }
                    Err(_) => {
                        fails += 1;
                        if fails >= 3 {
                            last.clear();
                        }
                        if let Ok(mut g) = slot.lock() {
                            *g = last.clone();
                        }
                    }
                }
                // 可被 stop 打断的睡眠（100ms 粒度）
                for _ in 0..7 {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });
    handle.ok()
}

/// 停掉本进程拉起的监督器，并**等它真的退出**再返回。
///
/// 为什么不能只发一次 shutdown：监督器是单线程的，探测 host 时（最长 800ms）
/// 收不到 IPC；发完就走的话，进程退出会把监督线程直接干掉，lrc-host 就变成
/// 占着端口的孤儿进程。所以这里重试发送，再等 IPC 端口彻底连不上（监听已关闭
/// = 子进程已经清完）。
pub fn shutdown_daemon(addr: SocketAddr) {
    let mut sent = false;
    for _ in 0..20 {
        match ipc::call(addr, "shutdown", Duration::from_millis(400)) {
            Ok(_) => sent = true,
            Err(_) => {
                if sent {
                    // 监听过关了：监督器已经退出
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !sent {
        log::warn!("退出时连不上监督器（可能正忙），无法确认子进程已停止");
        return;
    }
    // 等监听过关（监督器退出前会先杀掉子进程）
    for _ in 0..20 {
        if ipc::call(addr, "ping", Duration::from_millis(200)).is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    log::warn!("监督器 2s 内没有退出，可能存在残留子进程");
}

/// 找远程画面客户端：先看面板同目录，再查 PATH。
pub fn find_client_exe() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("lrc-client-linux");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let out = Command::new("which")
        .arg("lrc-client-linux")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_client_stats_line() {
        let line = "fps=27 recv_kbps=4591.4 decoded_blocks=349 mode=blocks video_fps=0.0 \
rtt_ms=0.00 path=relay_udp udp_rtt=74.7 udp_loss=31 window=960x540 decode_ms=0.00 \
render_ms=0.37 reconnects=0 acks=25 stalled=false";
        let info = App::parse_viewer_stats(line).expect("应能解析 stats 行");
        assert_eq!(info.path, "relay_udp");
        assert!((info.fps - 27.0).abs() < 0.01);
        assert!((info.udp_rtt_ms - 74.7).abs() < 0.01);
        assert_eq!(info.mode, "blocks");
        assert!(info.summary().contains("P2P 中继"), "{}", info.summary());
    }

    #[test]
    fn ignores_non_stats_lines() {
        assert!(App::parse_viewer_stats("").is_none());
        assert!(App::parse_viewer_stats("2026-11-27T01:00:00Z INFO lrc_client_linux 已连接").is_none());
    }

    #[test]
    fn tcp_path_is_reported_as_not_p2p() {
        let info = App::parse_viewer_stats("fps=24 path=tcp mode=video udp_rtt=0.0").unwrap();
        assert!(info.summary().contains("TCP（未走 P2P）"), "{}", info.summary());
    }
}
