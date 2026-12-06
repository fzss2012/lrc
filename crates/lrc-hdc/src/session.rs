//! 会话编排：Discovering → Preparing → Streaming → Degraded/Reconnecting → Closing（规范 §3）。
//!
//! 线程模型：
//! - 会话线程：prepare（hdc 推送/daemon/fport/gRPC）+ 视频事件循环（解码/看门狗/重连）；
//! - 控制线程：uitest agent RPC + uinput 按键，串行执行（规范 §5.4）；
//! - 解码器在会话线程内（ffmpeg 子进程），UI 线程只读最新帧槽位。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::assets::{self, HdcAssets};
use crate::decoder::{DecodePipeline, Frame, FrameSlot};
use crate::error::{ErrorCode, HdcError, HdcResult};
use crate::grpc::{self, GrpcEvent, GrpcHandle, VideoStream};
use crate::hdc::{DeviceInfo, Hdc, ScreenInfo};
use crate::input::{self, MouseButton};
use crate::state::{self, SessionState, SilenceAction};
use crate::uitest::AgentClient;
use crate::version::{agent_variant_for, compat_for, AgentVariant, Compat, UitestVersion};

/// 视频参数默认值（规范 §4.3）。
pub const DEFAULT_FPS: u32 = 30;
pub const DEFAULT_BITRATE_BPS: u32 = 8_000_000;
pub const DEFAULT_IFRAME_INTERVAL_MS: u32 = 2000;
pub const DEFAULT_SCALE: u32 = 1;

/// 建会话参数。
#[derive(Debug, Clone, Default)]
pub struct HdcConfig {
    /// 目标设备 SN；空表示自动选择唯一在线设备。
    pub sn: String,
    /// hdc 可执行文件（None = 自动定位）。
    pub hdc_exe: Option<PathBuf>,
    /// 组件 jar / 资源目录（None = 自动发现）。
    pub assets: Option<PathBuf>,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub iframe_interval_ms: u32,
    pub scale: u32,
}

impl HdcConfig {
    pub fn new(sn: impl Into<String>) -> Self {
        Self {
            sn: sn.into(),
            ..Default::default()
        }
    }

    pub fn with_defaults(mut self) -> Self {
        if self.fps == 0 {
            self.fps = DEFAULT_FPS;
        }
        if self.bitrate_bps == 0 {
            self.bitrate_bps = DEFAULT_BITRATE_BPS;
        }
        if self.iframe_interval_ms == 0 {
            self.iframe_interval_ms = DEFAULT_IFRAME_INTERVAL_MS;
        }
        if self.scale == 0 {
            self.scale = DEFAULT_SCALE;
        }
        self.fps = self.fps.clamp(1, 60);
        self.bitrate_bps = self.bitrate_bps.clamp(1_000_000, 50_000_000);
        self.iframe_interval_ms = self.iframe_interval_ms.clamp(500, 5000);
        self.scale = self.scale.clamp(1, 5);
        self
    }
}

/// 会话事件（后台线程 → UI 线程）。
#[derive(Debug)]
pub enum HdcEvent {
    State(SessionState),
    /// 视频尺寸/旋转变化（SPS 驱动）。
    VideoSize { width: u32, height: u32 },
    FirstFrame,
    /// 进入 Degraded 的原因（无帧时长）。
    Degraded { silent_ms: u64 },
    Reconnecting { attempt: u32, reason: String },
    /// 用户提示（锁屏/静止等非错误信息）。
    Notice(String),
    /// 终态错误：会话即将结束。
    Error(HdcError),
}

/// 输入命令（UI 线程 → 控制线程，串行发送）。
#[derive(Debug, Clone)]
pub enum InputCommand {
    TouchDown { x: i32, y: i32 },
    TouchMove { x: i32, y: i32 },
    TouchUp { x: i32, y: i32 },
    MouseDown { button: MouseButton, x: i32, y: i32 },
    MouseMove { button: MouseButton, x: i32, y: i32 },
    MouseUp { button: MouseButton, x: i32, y: i32 },
    Wheel { delta: i32, x: i32, y: i32 },
    Key { code: u16 },
    Text { text: String },
    Rotate { landscape: bool, source: RotateSource },
    RequestIdr,
}

/// 旋转来源：设备自身的自动旋转（硬件/系统设置）不会被客户端覆盖；
/// 这种区分用于 UI 展示与后续扩展。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotateSource {
    User,
    Device,
}

struct IdrSlot {
    handle: Option<GrpcHandle>,
    last: Option<Instant>,
}

/// 输入句柄：克隆后可在 UI 线程非阻塞投递。
#[derive(Clone)]
pub struct InputHandle {
    control: Sender<InputCommand>,
    idr: Arc<Mutex<IdrSlot>>,
}

impl InputHandle {
    pub fn send(&self, cmd: InputCommand) -> bool {
        if let InputCommand::RequestIdr = cmd {
            return self.request_idr();
        }
        self.control.send(cmd).is_ok()
    }

    /// 请求关键帧（规范 §4.1：≤1 次/2s）。
    pub fn request_idr(&self) -> bool {
        let mut slot = self.idr.lock().unwrap_or_else(|e| e.into_inner());
        let Some(handle) = slot.handle.clone() else {
            return false;
        };
        if let Some(last) = slot.last {
            if last.elapsed() < state::timeouts::IDR_MIN_INTERVAL {
                return false;
            }
        }
    slot.last = Some(Instant::now());
        drop(slot);
        handle.request_idr().is_ok()
    }

    pub fn touch_down(&self, x: i32, y: i32) -> bool {
        self.send(InputCommand::TouchDown { x, y })
    }

    pub fn touch_move(&self, x: i32, y: i32) -> bool {
        self.send(InputCommand::TouchMove { x, y })
    }

    pub fn touch_up(&self, x: i32, y: i32) -> bool {
        self.send(InputCommand::TouchUp { x, y })
    }

    pub fn mouse_down(&self, button: MouseButton, x: i32, y: i32) -> bool {
        self.send(InputCommand::MouseDown { button, x, y })
    }

    pub fn mouse_move(&self, button: MouseButton, x: i32, y: i32) -> bool {
        self.send(InputCommand::MouseMove { button, x, y })
    }

    pub fn mouse_up(&self, button: MouseButton, x: i32, y: i32) -> bool {
        self.send(InputCommand::MouseUp { button, x, y })
    }

    pub fn wheel(&self, delta: i32, x: i32, y: i32) -> bool {
        self.send(InputCommand::Wheel { delta, x, y })
    }

    pub fn key(&self, code: u16) -> bool {
        self.send(InputCommand::Key { code })
    }

    pub fn text(&self, text: impl Into<String>) -> bool {
        self.send(InputCommand::Text { text: text.into() })
    }

    pub fn rotate(&self, landscape: bool) -> bool {
        self.send(InputCommand::Rotate {
            landscape,
            source: RotateSource::User,
        })
    }
}

/// HDC 会话。
pub struct HdcSession {
    events: Receiver<HdcEvent>,
    slot: FrameSlot,
    input: InputHandle,
    device_info: Arc<Mutex<Option<DeviceInfo>>>,
    screen_info: Arc<Mutex<Option<ScreenInfo>>>,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    sn: String,
}

impl HdcSession {
    /// 启动会话：后台线程执行 Discovering→Preparing→Streaming；事件通过 [Self::try_recv] /
    /// [Self::recv_timeout] 取，画面通过 [Self::latest_frame] 取最新帧。
    pub fn start(cfg: HdcConfig) -> HdcResult<Self> {
        let cfg = cfg.with_defaults();
        let sn = cfg.sn.clone();
        let (event_tx, event_rx) = mpsc::channel();
        let (control_tx, control_rx) = mpsc::channel();
        let slot: FrameSlot = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let idr = Arc::new(Mutex::new(IdrSlot {
            handle: None,
            last: None,
        }));
        let device_info = Arc::new(Mutex::new(None));
        let screen_info = Arc::new(Mutex::new(None));
        let input = InputHandle {
            control: control_tx,
            idr: Arc::clone(&idr),
        };
        let worker = {
            let stop = Arc::clone(&stop);
            let slot = Arc::clone(&slot);
            let device_info = Arc::clone(&device_info);
            let screen_info = Arc::clone(&screen_info);
            thread::Builder::new()
                .name("lrc-hdc-session".into())
                .spawn(move || {
                    session_main(cfg, event_tx, slot, stop, control_rx, idr, device_info, screen_info);
                })
                .map_err(|e| {
                    HdcError::new(ErrorCode::Internal, format!("启动会话线程失败：{e}"))
                })?
        };
        Ok(Self {
            events: event_rx,
            slot,
            input,
            device_info,
            screen_info,
            stop,
            worker: Some(worker),
            sn,
        })
    }

    /// 阻塞等待进入 Streaming（CLI/验收脚本用；超时返回 E_TIMEOUT）。
    pub fn start_blocking(cfg: HdcConfig, timeout: Duration) -> HdcResult<Self> {
        let session = Self::start(cfg)?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(HdcError::new(ErrorCode::Timeout, "等待画面超时"));
            }
            match session.events.recv_timeout(remaining.min(Duration::from_millis(200))) {
                Ok(HdcEvent::State(SessionState::Streaming)) => return Ok(session),
                Ok(HdcEvent::FirstFrame) => return Ok(session),
                Ok(HdcEvent::Error(e)) => return Err(e),
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(HdcError::new(ErrorCode::Internal, "会话线程提前退出"))
                }
            }
        }
    }

    pub fn try_recv(&self) -> Option<HdcEvent> {
        self.events.try_recv().ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Option<HdcEvent> {
        self.events.recv_timeout(timeout).ok()
    }

    /// 最新解码帧（UI 线程读；只保留最新一帧）。
    pub fn latest_frame(&self) -> Option<Arc<Frame>> {
        self.slot.lock().ok().and_then(|g| g.clone())
    }

    pub fn input(&self) -> &InputHandle {
        &self.input
    }

    pub fn sn(&self) -> &str {
        &self.sn
    }

    pub fn device_info(&self) -> Option<DeviceInfo> {
        self.device_info.lock().ok().and_then(|g| g.clone())
    }

    pub fn screen_info(&self) -> Option<ScreenInfo> {
        self.screen_info.lock().ok().and_then(|g| *g)
    }

    /// 请求断开；会话线程会在当前阻塞命令返回后清理。
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// 断开并等待清理（最多等 timeout；超时则不再等待，进程退出时由系统回收）。
    pub fn shutdown(&mut self) {
        self.request_stop();
        if let Some(worker) = self.worker.take() {
            let deadline = Instant::now() + Duration::from_secs(6);
            while !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    }
}

impl Drop for HdcSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[allow(dead_code)]
struct Prepared {
    hdc: Hdc,
    sn: String,
    compat: Compat,
    agent_variant: AgentVariant,
    video_port: u16,
    control_port: u16,
    screen: Option<ScreenInfo>,
    device: DeviceInfo,
    /// 本会话是否拉起了 uitest agent daemon（清理时只停自己拉起的）。
    started_agent_daemon: bool,
    // 重启 server 需要（清理和重连阶段复用）
    cfg: HdcConfig,
    assets: HdcAssets,
    extension_name: String,
}

fn emit(tx: &Sender<HdcEvent>, event: HdcEvent) {
    let _ = tx.send(event);
}

fn emit_state(tx: &Sender<HdcEvent>, state: SessionState) {
    log::info!("hdc: 状态 → {state}");
    emit(tx, HdcEvent::State(state));
}

fn cancelled(stop: &AtomicBool) -> bool {
    stop.load(Ordering::Acquire)
}

fn cancel_error() -> HdcError {
    HdcError::new(ErrorCode::Internal, "会话已取消")
}

fn session_main(
    cfg: HdcConfig,
    tx: Sender<HdcEvent>,
    slot: FrameSlot,
    stop: Arc<AtomicBool>,
    control_rx: Receiver<InputCommand>,
    idr: Arc<Mutex<IdrSlot>>,
    device_info: Arc<Mutex<Option<DeviceInfo>>>,
    screen_info: Arc<Mutex<Option<ScreenInfo>>>,
) {
    let result = match prepare(&cfg, &tx, &stop, &device_info, &screen_info) {
        Ok(prepared) => {
            // 控制线程（agent RPC + uinput）
            let control_stop = Arc::clone(&stop);
            let control_tx = tx.clone();
            let hdc = prepared.hdc.clone();
            let sn = prepared.sn.clone();
            let control_port = prepared.control_port;
            let agent_variant = prepared.agent_variant;
            let control_thread = thread::Builder::new()
                .name("lrc-hdc-control".into())
                .spawn(move || {
                    control_loop(
                        hdc,
                        sn,
                        control_port,
                        agent_variant,
                        control_rx,
                        control_stop,
                        control_tx,
                    );
                });
            let result = if control_thread.is_err() {
                Err(HdcError::new(ErrorCode::Internal, "启动控制线程失败"))
            } else {
                stream_loop(&prepared, &tx, &slot, &stop, &idr)
            };
            // 结束前停掉控制线程并清理设备侧资源
            stop.store(true, Ordering::Release);
            thread::sleep(Duration::from_millis(120));
            cleanup_prepared(&prepared);
            result
        }
        Err(e) => Err(e),
    };

    // 清理（规范 §3.3：fport 必须移除、daemon 尽力停止）
    if let Err(e) = &result {
        log::warn!("hdc: 会话结束：{e}");
        if !cancelled(&stop) {
            emit(&tx, HdcEvent::Error(e.clone()));
        }
    }
    emit_state(&tx, SessionState::Closing);
    emit_state(&tx, SessionState::Idle);
}

// ============================ prepare（规范 §3.2） ============================

struct Partial {
    hdc: Hdc,
    sn: String,
    ports: Vec<u16>,
    started_agent_daemon: bool,
}

impl Partial {
    fn cleanup(&mut self) {
        for port in self.ports.drain(..) {
            let _ = self.hdc.fport_remove(&self.sn, port);
        }
        kill_all_screen_casting(&self.hdc, &self.sn);
        if self.started_agent_daemon {
            stop_agent_daemon(&self.hdc, &self.sn);
        }
        let _ = self.hdc.stop_uitest_daemon(&self.sn);
    }
}

fn prepare(
    cfg: &HdcConfig,
    tx: &Sender<HdcEvent>,
    stop: &Arc<AtomicBool>,
    device_info: &Arc<Mutex<Option<DeviceInfo>>>,
    screen_info: &Arc<Mutex<Option<ScreenInfo>>>,
) -> HdcResult<Prepared> {
    emit_state(tx, SessionState::Discovering);
    let hdc = Hdc::locate(cfg.hdc_exe.as_deref())?;
    let sn = discover_device(&hdc, &cfg.sn, stop)?;
    if cancelled(stop) {
        return Err(cancel_error());
    }
    let version = retry_hdc(3, Duration::from_millis(250), || hdc.uitest_version(&sn))?;
    log::info!("hdc: 设备 {sn} uitest {version}");
    let compat = compat_for(version)?;
    if hdc.is_emulator(&sn) {
        return Err(HdcError::new(
            ErrorCode::Unsupported,
            "HDC 远控不支持鸿蒙模拟器/云手机（server/agent 变体不匹配）",
        ));
    }
    let device = hdc.device_info(&sn).unwrap_or_else(|_| DeviceInfo {
        sn: sn.clone(),
        model: String::new(),
        os_version: String::new(),
        wireless: sn.contains(':'),
    });
    *device_info.lock().unwrap_or_else(|e| e.into_inner()) = Some(device.clone());
    log::info!(
        "hdc: 设备 {}（{} / {}），{} 连接",
        device.sn,
        device.model,
        device.os_version,
        if device.wireless { "无线" } else { "USB" }
    );

    emit_state(tx, SessionState::Preparing);
    let assets = HdcAssets::discover(cfg.assets.as_deref())?;
    log::info!("hdc: 组件来源 {}", assets.source.display());
    let arch_x86 = hdc
        .shell(&sn, "file /system/bin/uitest", Duration::from_secs(8))
        .map(|t| t.contains("x86_64"))
        .unwrap_or(false);
    let agent_variant = agent_variant_for(version, arch_x86);
    let agent_asset = assets.agent_for(agent_variant)?.clone();
    log::info!(
        "hdc: agent 变体 {}（{}，{}）",
        agent_asset.name,
        agent_variant.file_name(),
        if agent_variant.uses_unix_socket() { "unix uitest_socket" } else { "tcp:8012" }
    );

    let mut partial = Partial {
        hdc: hdc.clone(),
        sn: sn.clone(),
        ports: Vec::new(),
        started_agent_daemon: false,
    };
    let result = prepare_inner(
        cfg,
        hdc,
        sn,
        compat,
        agent_variant,
        agent_asset,
        assets,
        device,
        stop,
        screen_info,
        &mut partial,
    );
    if result.is_err() {
        partial.cleanup();
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn prepare_inner(
    cfg: &HdcConfig,
    hdc: Hdc,
    sn: String,
    compat: Compat,
    agent_variant: AgentVariant,
    agent_asset: assets::AssetFile,
    assets: HdcAssets,
    device: DeviceInfo,
    stop: &Arc<AtomicBool>,
    screen_info: &Arc<Mutex<Option<ScreenInfo>>>,
    partial: &mut Partial,
) -> HdcResult<Prepared> {
    // 上一次会话被强杀/崩溃可能留下投屏 server 进程和 fport 规则：
    // 先清理干净，否则新旧 server 会抢 @scrcpy_grpc_socket，表现为 gRPC 建流超时（§3.3/§11）。
    kill_all_screen_casting(&hdc, &sn);
    let _ = hdc.cleanup_stale_fports(&sn);
    // 控制通道：agent 推送 + daemon
    partial.started_agent_daemon = ensure_agent_daemon(&hdc, &sn, &agent_asset, agent_variant, stop)?;
    if cancelled(stop) {
        return Err(cancel_error());
    }
    let screen = hdc.screen_info(&sn);
    *screen_info.lock().unwrap_or_else(|e| e.into_inner()) = screen;
    if let Some(s) = screen {
        log::info!("hdc: 屏幕 {}x{}@{}Hz", s.width, s.height, s.refresh_rate);
    }

    let mut ports = crate::ports::PortAllocator::new();
    let control_port = ports.allocate()?;
    partial.ports.push(control_port);
    let control_remote = if agent_variant.uses_unix_socket() {
        "localabstract:uitest_socket"
    } else {
        "tcp:8012"
    };
    let _ = hdc.fport_remove(&sn, control_port);
    hdc.fport(&sn, control_port, control_remote)
        .map_err(|e| e.with_context("控制通道端口转发失败"))?;
    verify_agent_connection(&hdc, &sn, control_port, control_remote, partial)?;

    // 视频 server（按 md5/变体逐个尝试）
    let extension_name = assets::DEFAULT_EXTENSION_NAME.to_string();
    if cancelled(stop) {
        return Err(cancel_error());
    }
    let chosen_variant = start_screen_server(
        &hdc,
        &sn,
        &assets,
        &compat,
        cfg,
        &extension_name,
        stop,
    )?;
    log::info!("hdc: 投屏 server 变体 {chosen_variant}");

    let video_port = ports.allocate()?;
    partial.ports.push(video_port);
    let _ = hdc.fport_remove(&sn, video_port);
    hdc.fport(&sn, video_port, compat.video_transport.remote())
        .map_err(|e| e.with_context("视频端口转发失败"))?;
    hdc.wakeup(&sn);

    Ok(Prepared {
        hdc,
        sn,
        compat,
        agent_variant,
        video_port,
        control_port,
        screen,
        device,
        started_agent_daemon: partial.started_agent_daemon,
        cfg: cfg.clone(),
        assets,
        extension_name,
    })
}

fn retry_hdc<T, F>(attempts: u32, delay: Duration, mut f: F) -> HdcResult<T>
where
    F: FnMut() -> HdcResult<T>,
{
    let mut last = None;
    for i in 0..attempts.max(1) {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => {
                log::debug!("hdc 命令失败（第 {} 次）：{e}", i + 1);
                last = Some(e);
                if i + 1 < attempts.max(1) {
                    thread::sleep(delay);
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| HdcError::new(ErrorCode::Internal, "未知 hdc 错误")))
}

fn discover_device(hdc: &Hdc, wanted: &str, stop: &Arc<AtomicBool>) -> HdcResult<String> {
    let mut last_err = HdcError::new(ErrorCode::NoDevice, "hdc 未发现设备");
    for attempt in 0..state::timeouts::DISCOVERING_ATTEMPTS {
        if cancelled(stop) {
            return Err(cancel_error());
        }
        match hdc.list_targets() {
            Ok(mut targets) => {
                if !wanted.is_empty() {
                    if targets.iter().any(|t| t == wanted) {
                        return Ok(wanted.to_string());
                    }
                    last_err = HdcError::new(
                        ErrorCode::NoDevice,
                        format!("目标设备 {wanted} 不在线（当前：{}）", targets.join(", ")),
                    );
                } else if targets.len() == 1 {
                    return Ok(targets.remove(0));
                } else if targets.is_empty() {
                    last_err = HdcError::new(
                        ErrorCode::NoDevice,
                        "hdc 未发现设备：请检查 USB/无线调试与手机上的授权",
                    );
                } else {
                    last_err = HdcError::new(
                        ErrorCode::NoDevice,
                        format!("发现多台设备，请指定 SN：{}", targets.join(", ")),
                    );
                    // 多台设备不会自动选中，重试也没用
                    return Err(last_err);
                }
            }
            Err(e) => last_err = e,
        }
        if attempt + 1 < state::timeouts::DISCOVERING_ATTEMPTS {
            thread::sleep(Duration::from_millis(600));
        }
    }
    Err(last_err)
}

// ============================ 设备侧进程/组件管理 ============================

fn ps_lines(hdc: &Hdc, sn: &str) -> Vec<String> {
    hdc.shell(sn, "ps -ef", Duration::from_secs(10))
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn parse_pid(line: &str) -> Option<u32> {
    line.split_whitespace().nth(1).and_then(|p| p.parse().ok())
}

/// 本通道拉起的视频 server 进程（extension-name 匹配）。
fn screen_casting_pids(hdc: &Hdc, sn: &str, extension: &str) -> Vec<u32> {
    ps_lines(hdc, sn)
        .into_iter()
        .filter(|line| {
            // 必须排除 sh -c 包装行（命令文本含 extension-name，会误判成进程还活着）
            line.contains("extension-name")
                && line.contains(extension)
                && line.contains("singleness")
                && !line.contains("grep")
                && !line.contains("sh -c")
        })
        .filter_map(|line| parse_pid(&line))
        .collect()
}

/// 本通道拉起过的所有视频 server 进程（不限 extension 名称，用于清理遗留实例）。
fn all_screen_casting_pids(hdc: &Hdc, sn: &str) -> Vec<u32> {
    ps_lines(hdc, sn)
        .into_iter()
        .filter(|line| {
            line.contains("extension-name")
                && line.contains("singleness")
                && !line.contains("grep")
                && !line.contains("sh -c")
        })
        .filter_map(|line| parse_pid(&line))
        .collect()
}

fn kill_all_screen_casting(hdc: &Hdc, sn: &str) {
    let pids = all_screen_casting_pids(hdc, sn);
    if !pids.is_empty() {
        log::info!("hdc: 清理遗留投屏 server {} 个", pids.len());
        kill_pids(hdc, sn, &pids);
        thread::sleep(Duration::from_millis(400));
    }
}

/// uitest agent daemon 进程（不带 extension-name 的 singleness 进程）。
fn agent_daemon_pids(hdc: &Hdc, sn: &str) -> Vec<u32> {
    ps_lines(hdc, sn)
        .into_iter()
        .filter(|line| {
            line.contains("singleness")
                && line.contains("uitest")
                && !line.contains("extension-name")
                && !line.contains("grep")
                && !line.contains("sh -c")
        })
        .filter_map(|line| parse_pid(&line))
        .collect()
}

fn kill_pids(hdc: &Hdc, sn: &str, pids: &[u32]) {
    if pids.is_empty() {
        return;
    }
    let list = pids
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let _ = hdc.shell(sn, &format!("kill -9 {list}"), Duration::from_secs(8));
}

fn stop_agent_daemon(hdc: &Hdc, sn: &str) {
    let pids = agent_daemon_pids(hdc, sn);
    kill_pids(hdc, sn, &pids);
}

fn device_agent_version(hdc: &Hdc, sn: &str) -> Option<UitestVersion> {
    let out = hdc.shell(
        sn,
        "cat /data/local/tmp/agent.so | grep -a UITEST_AGENT_LIBRARY",
        Duration::from_secs(8),
    )
    .ok()?;
    let text = out.trim();
    if text.is_empty() {
        return None;
    }
    let version_part = text.split('#').nth(1).unwrap_or(text);
    UitestVersion::parse(version_part)
}

/// 确保设备端 agent.so 是当前变体且 uitest daemon 在跑；返回是否由本会话拉起 daemon。
fn ensure_agent_daemon(
    hdc: &Hdc,
    sn: &str,
    agent_asset: &assets::AssetFile,
    agent_variant: AgentVariant,
    stop: &Arc<AtomicBool>,
) -> HdcResult<bool> {
    let local_version = UitestVersion::new(
        agent_variant.version().0,
        agent_variant.version().1,
        agent_variant.version().2,
        0,
    );
    let device_version = device_agent_version(hdc, sn);
    let device_md5 = hdc.md5_device(sn, assets::DEVICE_AGENT_PATH);
    let up_to_date = device_md5.as_deref() == Some(agent_asset.md5.as_str())
        && device_version.map(|v| v >= local_version).unwrap_or(false);
    let mut started = false;
    if !up_to_date {
        log::info!(
            "hdc: 推送 uitest agent {}（设备版本 {:?}）",
            agent_asset.name, device_version
        );
        // 旧 agent 需先停 daemon / 删除旧文件（jar 反编译：major.minor 变化会强制停 uitest）
        stop_agent_daemon(hdc, sn);
        let _ = hdc.shell(sn, "rm -f /data/local/tmp/agent.so", Duration::from_secs(8));
        hdc.file_send(sn, &agent_asset.path, assets::DEVICE_AGENT_PATH, Duration::from_secs(40))
            .map_err(|e| e.with_context("推送 uitest agent 失败"))?;
        if let Some(md5) = hdc.md5_device(sn, assets::DEVICE_AGENT_PATH) {
            if md5 != agent_asset.md5 {
                return Err(HdcError::new(
                    ErrorCode::Push,
                    format!("agent 推送后 md5 不一致（设备 {md5}）"),
                ));
            }
        }
        started = true;
    }
    if cancelled(stop) {
        return Err(cancel_error());
    }
    if agent_daemon_pids(hdc, sn).is_empty() {
        log::info!("hdc: 启动 uitest daemon");
        hdc.shell(
            sn,
            "/system/bin/uitest start-daemon singleness &",
            Duration::from_secs(10),
        )
        .map_err(|e| e.with_context("启动 uitest daemon 失败"))?;
        started = true;
        let mut running = false;
        for _ in 0..10 {
            thread::sleep(Duration::from_millis(250));
            if !agent_daemon_pids(hdc, sn).is_empty() {
                running = true;
                break;
            }
            if cancelled(stop) {
                return Err(cancel_error());
            }
        }
        if !running {
            return Err(HdcError::new(
                ErrorCode::Daemon,
                "uitest daemon 启动失败（agent.so 已推送但进程未起来）",
            ));
        }
    }
    Ok(started)
}

/// 验证控制通道：连上 agent 并发一条无副作用的 RPC（param 查询不经过 agent，所以用旋转？
/// 这里只做 TCP 连接验证，真正的 RPC 由控制线程首次输入时验证）。
fn verify_agent_connection(
    hdc: &Hdc,
    sn: &str,
    port: u16,
    remote: &str,
    partial: &mut Partial,
) -> HdcResult<()> {
    for attempt in 0..3 {
        match AgentClient::connect(port, Duration::from_secs(2)) {
            Ok(_) => return Ok(()),
            Err(e) => {
                log::debug!("hdc: 连接 agent 失败（第 {} 次）：{e}", attempt + 1);
                if attempt + 1 < 3 {
                    thread::sleep(Duration::from_millis(400));
                    continue;
                }
                // 重新 fport 一次（设备侧 socket 可能刚起来）
                let _ = hdc.fport_remove(sn, port);
                thread::sleep(Duration::from_millis(200));
                let _ = hdc.fport(sn, port, remote);
                if let Ok(_) = AgentClient::connect(port, Duration::from_secs(2)) {
                    return Ok(());
                }
            }
        }
    }
    let _ = partial;
    Err(HdcError::new(
        ErrorCode::Input,
        "控制通道建立失败：uitest agent 不可连接（请确认设备已解锁并授权调试）",
    ))
}

fn start_screen_server(
    hdc: &Hdc,
    sn: &str,
    assets: &HdcAssets,
    compat: &Compat,
    cfg: &HdcConfig,
    extension: &str,
    stop: &Arc<AtomicBool>,
) -> HdcResult<String> {
    // 规范 §3.1：Preparing 15s 超时；变体回退也要受这个预算约束。
    let deadline = Instant::now() + state::timeouts::PREPARING;
    let candidates = assets.server_candidates(compat.server_family);
    if candidates.is_empty() {
        return Err(HdcError::new(
            ErrorCode::Component,
            format!("组件里没有匹配 uitest {} 的 server 变体", compat.version),
        ));
    }
    // 停掉旧实例（规范 §3.3：同一设备同一时刻只允许一个 HDC 会话）
    kill_all_screen_casting(hdc, sn);
    thread::sleep(Duration::from_millis(300));
    let device_md5 = hdc.md5_device(sn, assets::DEVICE_SERVER_PATH);
    let mut errors: Vec<String> = Vec::new();

    // 1) 设备上已有文件且 md5 匹配某个变体：直接启动，不重复推送（规范 §3.2 第 3 条）
    let matched = device_md5.as_ref().and_then(|md5| {
        candidates
            .iter()
            .find(|c| &c.md5 == md5)
            .map(|c| (*c).clone())
    });
    let ordered: Vec<assets::AssetFile> = match matched {
        Some(current) => {
            log::info!("hdc: 设备 server md5 已匹配 {}，跳过推送", current.name);
            let mut v = vec![current];
            let taken = v[0].name.clone();
            let rest = candidates
                .iter()
                .filter(|c| c.name != taken)
                .map(|c| (*c).clone())
                .collect::<Vec<_>>();
            v.extend(rest);
            v
        }
        None => candidates.iter().map(|c| (*c).clone()).collect(),
    };

    for candidate in ordered {
        if cancelled(stop) {
            return Err(cancel_error());
        }
        if Instant::now() >= deadline {
            errors.push("Preparing 15s 超时".to_string());
            break;
        }
        let needs_push = hdc
            .md5_device(sn, assets::DEVICE_SERVER_PATH)
            .as_deref()
            != Some(candidate.md5.as_str());
        if needs_push {
            // 设备端旧文件可能仍被已退出的 daemon/mmap 占用；先删再推（jar 同款做法）
            let _ = hdc.shell(
                sn,
                &format!("rm -f {}", assets::DEVICE_SERVER_PATH),
                Duration::from_secs(8),
            );
            thread::sleep(Duration::from_millis(250));
            if let Err(e) = hdc.file_send(
                sn,
                &candidate.path,
                assets::DEVICE_SERVER_PATH,
                Duration::from_secs(40),
            ) {
                errors.push(format!("{}: {e}", candidate.name));
                continue;
            }
            if let Some(md5) = hdc.md5_device(sn, assets::DEVICE_SERVER_PATH) {
                if md5 != candidate.md5 {
                    errors.push(format!("{}: 推送后 md5 不一致 {md5}", candidate.name));
                    continue;
                }
            }
        }
        match start_screen_daemon(hdc, sn, cfg, extension, stop) {
            Ok(true) => return Ok(candidate.name),
            Ok(false) => {
                let reason = screen_daemon_failure_reason(hdc, sn);
                errors.push(format!(
                    "{}{}",
                    candidate.name,
                    if reason.is_empty() {
                        String::new()
                    } else {
                        format!("（{reason}）")
                    }
                ));
                kill_all_screen_casting(hdc, sn);
            }
            Err(e) => errors.push(format!("{}: {e}", candidate.name)),
        }
    }
    Err(HdcError::new(
        ErrorCode::Daemon,
        format!(
            "投屏 server 启动失败（尝试 {} 个变体）：{}",
            errors.len(),
            errors.join("; ")
        ),
    ))
}

fn screen_daemon_command(cfg: &HdcConfig, extension: &str) -> String {
    format!(
        "/system/bin/uitest start-daemon singleness --extension-name {extension} -scale {} -frameRate {} -bitRate {} -p 5000 -iFrameInterval {} -repeatInterval 33 &",
        cfg.scale, cfg.fps, cfg.bitrate_bps, cfg.iframe_interval_ms
    )
}

fn start_screen_daemon(
    hdc: &Hdc,
    sn: &str,
    cfg: &HdcConfig,
    extension: &str,
    stop: &Arc<AtomicBool>,
) -> HdcResult<bool> {
    let command = screen_daemon_command(cfg, extension);
    log::info!("hdc: {command}");
    hdc.shell(sn, &command, Duration::from_secs(10))?;
    // 进程起来后要持续存活（变体不匹配会在 ~100ms 内退出）
    for _ in 0..6 {
        thread::sleep(Duration::from_millis(200));
        if cancelled(stop) {
            return Ok(false);
        }
        if !screen_casting_pids(hdc, sn, extension).is_empty() {
            thread::sleep(Duration::from_millis(200));
            if !screen_casting_pids(hdc, sn, extension).is_empty() {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// 从 hilog 里捞 server 启动失败原因（变体 ABI 不匹配时是 Dlopen 报错）。
fn screen_daemon_failure_reason(hdc: &Hdc, sn: &str) -> String {
    let out = hdc
        .shell(sn, "hilog -x", Duration::from_secs(4))
        .unwrap_or_default();
    let mut hits: Vec<&str> = out
        .lines()
        .filter(|line| {
            line.contains("uitest")
                && (line.contains("Dlopen")
                    || line.contains("Server exit")
                    || line.contains("error")
                    || line.contains("fail"))
        })
        .collect();
    let lines: Vec<&str> = hits.drain(hits.len().saturating_sub(2)..).collect();
    lines
        .iter()
        .map(|l| {
            // 去掉 hilog 前缀，保留可读部分
            l.rsplit_once("/uitest/")
                .map(|(_, rest)| rest.trim().to_string())
                .unwrap_or_else(|| l.trim().to_string())
        })
        .collect::<Vec<_>>()
        .join("；")
}
// ============================ 视频流循环与重连 ============================

fn wait_stop(stop: &Arc<AtomicBool>, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if cancelled(stop) {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    cancelled(stop)
}

fn stream_loop(
    prepared: &Prepared,
    tx: &Sender<HdcEvent>,
    slot: &FrameSlot,
    stop: &Arc<AtomicBool>,
    idr: &Arc<Mutex<IdrSlot>>,
) -> HdcResult<()> {
    let mut grpc_failures: u32 = 0;
    let mut server_restarts: u32 = 0;
    let mut last_reason = String::new();
    let _ = tx;
    let mut first_connection = true;
    loop {
        if cancelled(stop) {
            return Ok(());
        }
        if !first_connection {
            let attempt = grpc_failures.max(1);
            let delay = state::reconnect_backoff(attempt - 1);
            emit(
                tx,
                HdcEvent::Reconnecting {
                    attempt,
                    reason: last_reason.clone(),
                },
            );
            if wait_stop(stop, delay) {
                return Ok(());
            }
        }
        first_connection = false;
        let stream = match grpc::connect_video(prepared.video_port, crate::GRPC_MAX_INBOUND_MESSAGE) {
            Ok(s) => s,
            Err(e) => {
                grpc_failures += 1;
                last_reason = e.to_string();
                log::warn!("hdc: gRPC 建流失败（第 {grpc_failures} 次）：{e}");
                if grpc_failures >= 3 {
                    // 规范 §3.4：失败 3 次后再重建 server
                    server_restarts += 1;
                    if server_restarts > 2 {
                        return Err(HdcError::new(
                            ErrorCode::Grpc,
                            format!("gRPC 建流连续失败：{last_reason}"),
                        ));
                    }
                    emit(tx, HdcEvent::Notice("正在重建投屏服务…".into()));
                    if let Err(e) = restart_video_server(prepared) {
                        return Err(e);
                    }
                    grpc_failures = 0;
                }
                continue;
            }
        };
        {
            let mut guard = idr.lock().unwrap_or_else(|e| e.into_inner());
            guard.handle = Some(stream.handle.clone());
        }
        emit_state(tx, SessionState::Streaming);
        let result = stream_once(prepared, &stream, tx, slot, stop);
        {
            let mut guard = idr.lock().unwrap_or_else(|e| e.into_inner());
            guard.handle = None;
        }
        let _ = stream.handle.stop();
        drop(stream);
        match result {
            Ok(()) => return Ok(()),
            Err(e) => {
                grpc_failures += 1;
                last_reason = e.to_string();
                log::warn!("hdc: 视频流中断（第 {grpc_failures} 次）：{e}");
                if grpc_failures >= 3 {
                    server_restarts += 1;
                    if server_restarts > 2 {
                        return Err(e);
                    }
                    emit(tx, HdcEvent::Notice("正在重建投屏服务…".into()));
                    if let Err(e) = restart_video_server(prepared) {
                        return Err(e);
                    }
                    grpc_failures = 0;
                }
            }
        }
    }
}

fn restart_video_server(prepared: &Prepared) -> HdcResult<()> {
    log::info!("hdc: 重建投屏 server");
    kill_all_screen_casting(&prepared.hdc, &prepared.sn);
    thread::sleep(Duration::from_millis(600));
    let _ = prepared.hdc.fport_remove(&prepared.sn, prepared.video_port);
    let dummy_stop = Arc::new(AtomicBool::new(false));
    start_screen_server(
        &prepared.hdc,
        &prepared.sn,
        &prepared.assets,
        &prepared.compat,
        &prepared.cfg,
        &prepared.extension_name,
        &dummy_stop,
    )?;
    thread::sleep(Duration::from_millis(800));
    prepared
        .hdc
        .fport(
            &prepared.sn,
            prepared.video_port,
            prepared.compat.video_transport.remote(),
        )
        .map_err(|e| e.with_context("重建后视频端口转发失败"))?;
    prepared.hdc.wakeup(&prepared.sn);
    Ok(())
}

fn stream_once(
    prepared: &Prepared,
    stream: &VideoStream,
    tx: &Sender<HdcEvent>,
    slot: &FrameSlot,
    stop: &Arc<AtomicBool>,
) -> HdcResult<()> {
    let mut decode = DecodePipeline::new();
    let mut got_frame = false;
    let mut last_frame = Instant::now();
    let mut first_deadline = Instant::now() + state::timeouts::FIRST_FRAME;
    let mut first_idr_sent = false;
    let mut degraded = false;
    let mut lock_notified = false;
    let mut static_notified = false;
    let mut last_idr: Option<Instant> = None;
    loop {
        if cancelled(stop) {
            return Ok(());
        }
        match stream.events.recv_timeout(Duration::from_millis(50)) {
            Ok(GrpcEvent::Frame(data)) => {
                let decoded = decode.push(&data);
                if let Some((w, h)) = decode.take_size_changed() {
                    emit(tx, HdcEvent::VideoSize { width: w, height: h });
                }
                match decoded {
                    Ok(Some(frame)) => {
                        last_frame = Instant::now();
                        let frame = Arc::new(frame);
                        if let Ok(mut guard) = slot.lock() {
                            *guard = Some(frame);
                        }
                        if !got_frame {
                            got_frame = true;
                            lock_notified = false;
                            emit(tx, HdcEvent::FirstFrame);
                            log::info!("hdc: 收到首帧（{}x{}）", decode.size().map(|s| s.0).unwrap_or(0), decode.size().map(|s| s.1).unwrap_or(0));
                        }
                        if degraded {
                            degraded = false;
                            static_notified = false;
                            emit_state(tx, SessionState::Streaming);
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        log::warn!("hdc: 解码失败：{e}");
                        if e.message.contains("连续") {
                            return Err(HdcError::new(
                                ErrorCode::Internal,
                                format!("解码连续失败：{e}"),
                            ));
                        }
                    }
                }
            }
            Ok(GrpcEvent::Error(message)) => {
                return Err(HdcError::new(ErrorCode::Grpc, message));
            }
            Ok(GrpcEvent::Ended) => {
                return Err(HdcError::new(ErrorCode::Grpc, "设备侧结束视频流"));
            }
            Ok(GrpcEvent::Ready) => {}
            Err(RecvTimeoutError::Timeout) => {
                let now = Instant::now();
                if !got_frame {
                    if now >= first_deadline {
                        if !first_idr_sent {
                            let _ = stream.handle.request_idr();
                            first_idr_sent = true;
                            first_deadline = now + state::timeouts::FIRST_FRAME;
                            log::info!("hdc: 10s 无首帧，请求 IDR");
                        } else {
                            // 锁屏时明确提示并等待解锁（规范 §6 / H5），不判死
                            let asleep = matches!(
                                prepared.hdc.screen_state(&prepared.sn),
                                Some(crate::hdc::ScreenPowerState::Asleep)
                            );
                            if asleep {
                                if !lock_notified {
                                    lock_notified = true;
                                    emit(tx, HdcEvent::Notice("手机已锁屏：请先解锁手机".into()));
                                }
                                first_deadline = now + state::timeouts::FIRST_FRAME;
                                let _ = stream.handle.request_idr();
                                continue;
                            }
                            return Err(HdcError::new(
                                ErrorCode::NoVideo,
                                "10s 内没有收到画面：请确认手机已解锁并保持前台",
                            ));
                        }
                    }
                    continue;
                }
                let silent_ms = last_frame.elapsed().as_millis() as u64;
                // 静态画面：周期性请求 IDR，尽量让设备补一帧（规范 §4.1）
                if silent_ms >= 5_000 {
                    let due = last_idr
                        .map(|t| t.elapsed() >= state::timeouts::IDR_MIN_INTERVAL)
                        .unwrap_or(true);
                    if due {
                        last_idr = Some(now);
                        let _ = stream.handle.request_idr();
                    }
                }
                match state::silence_action(silent_ms) {
                    SilenceAction::Keep => {}
                    SilenceAction::Degraded => {
                        if !degraded {
                            degraded = true;
                            emit(tx, HdcEvent::Degraded { silent_ms });
                            emit_state(tx, SessionState::Degraded);
                        }
                    }
                    SilenceAction::Reconnect => {
                        // 锁屏导致的静默不触发重连：等待用户解锁后自动恢复（H5）
                        let asleep = matches!(
                            prepared.hdc.screen_state(&prepared.sn),
                            Some(crate::hdc::ScreenPowerState::Asleep)
                        );
                        if asleep {
                            if !lock_notified {
                                lock_notified = true;
                                emit(tx, HdcEvent::Notice("手机已锁屏：请先解锁手机".into()));
                            }
                            last_frame = Instant::now();
                            let _ = stream.handle.request_idr();
                            continue;
                        }
                        // 规范 §4.1：设备按屏幕变化推流，静止时无帧属正常，MUST NOT 据此判定断流。
                        // 60s 无帧先探活（设备在线 + 控制 daemon 存活）：健康就保持 Degraded，
                        // 有操作后设备自然会推帧；只有探活失败才重连。
                        let healthy = prepared.hdc.is_online(&prepared.sn)
                            && !agent_daemon_pids(&prepared.hdc, &prepared.sn).is_empty();
                        if healthy {
                            if !static_notified {
                                static_notified = true;
                                emit(
                                    tx,
                                    HdcEvent::Notice("画面静止（设备在线）：操作手机后自动恢复".into()),
                                );
                            }
                            last_frame = Instant::now();
                            let _ = stream.handle.request_idr();
                            continue;
                        }
                        return Err(HdcError::new(
                            ErrorCode::NoVideo,
                            format!("{}s 无帧且设备/守护进程不可用，重连", silent_ms / 1000),
                        ));
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(HdcError::new(ErrorCode::Grpc, "视频线程已退出"));
            }
        }
    }
}

// ============================ 控制线程（规范 §5） ============================

fn connect_agent_retry(port: u16) -> HdcResult<AgentClient> {
    let mut last = HdcError::new(ErrorCode::Input, "控制通道连接失败");
    for attempt in 0..3 {
        match AgentClient::connect(port, Duration::from_secs(2)) {
            Ok(client) => return Ok(client),
            Err(e) => {
                last = e;
                if attempt < 2 {
                    thread::sleep(Duration::from_millis(300));
                }
            }
        }
    }
    Err(last)
}

fn control_loop(
    hdc: Hdc,
    sn: String,
    control_port: u16,
    agent_variant: AgentVariant,
    rx: Receiver<InputCommand>,
    stop: Arc<AtomicBool>,
    tx: Sender<HdcEvent>,
) {
    let remote = if agent_variant.uses_unix_socket() {
        "localabstract:uitest_socket"
    } else {
        "tcp:8012"
    };
    let mut agent = connect_agent_retry(control_port).ok();
    let mut failures = 0u32;
    let mut anchor = (0i32, 0i32);
    loop {
        if cancelled(&stop) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(InputCommand::RequestIdr) => {}
            Ok(command) => {
                let result = execute_control(
                    &hdc, &sn, control_port, &mut agent, &mut anchor, command,
                );
                match result {
                    Ok(()) => failures = 0,
                    Err(e) => {
                        failures += 1;
                        log::warn!("hdc: 控制命令失败（第 {failures} 次）：{e}");
                        if failures >= 3 {
                            log::warn!("hdc: 控制通道连续失败，重连");
                            let _ = hdc.fport_remove(&sn, control_port);
                            thread::sleep(Duration::from_millis(300));
                            let _ = hdc.fport(&sn, control_port, remote);
                            match connect_agent_retry(control_port) {
                                Ok(client) => {
                                    agent = Some(client);
                                    failures = 0;
                                    let _ = tx.send(HdcEvent::Notice("控制通道已重连".into()));
                                }
                                Err(e2) => {
                                    let _ = tx.send(HdcEvent::Error(HdcError::new(
                                        ErrorCode::Input,
                                        format!("控制通道连续失败：{e2}"),
                                    )));
                                    stop.store(true, Ordering::Release);
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn execute_control(
    hdc: &Hdc,
    sn: &str,
    control_port: u16,
    agent: &mut Option<AgentClient>,
    anchor: &mut (i32, i32),
    command: InputCommand,
) -> HdcResult<()> {
    match command {
        InputCommand::TouchDown { x, y } => {
            *anchor = (x, y);
            gesture(agent, control_port, "touchDown", x, y)
        }
        InputCommand::TouchMove { x, y } => gesture(agent, control_port, "touchMove", x, y),
        InputCommand::TouchUp { x, y } => gesture(agent, control_port, "touchUp", x, y),
        InputCommand::MouseDown { button, x, y } => {
            let api = match button {
                MouseButton::Left => "ButtonLeftDown",
                MouseButton::Right => "ButtonRightDown",
                MouseButton::Middle => "ButtonMiddleDown",
            };
            gesture(agent, control_port, api, x, y)
        }
        InputCommand::MouseMove { button, x, y } => {
            let api = match button {
                MouseButton::Left => "ButtonLeftMove",
                MouseButton::Right => "ButtonRightMove",
                MouseButton::Middle => "ButtonMiddleMove",
            };
            gesture(agent, control_port, api, x, y)
        }
        InputCommand::MouseUp { button, x, y } => {
            let api = match button {
                MouseButton::Left => "ButtonLeftUp",
                MouseButton::Right => "ButtonRightUp",
                MouseButton::Middle => "ButtonMiddleUp",
            };
            gesture(agent, control_port, api, x, y)
        }
        InputCommand::Wheel { delta, x, y } => {
            let api = if delta > 0 {
                "AxisUp"
            } else if delta < 0 {
                "AxisDown"
            } else {
                "AxisStop"
            };
            gesture(agent, control_port, api, x, y)
        }
        InputCommand::Key { code } => {
            hdc.shell(sn, &input::uinput_key_command(code), Duration::from_secs(10))
                .map(|_| ())
        }
        InputCommand::Text { text } => {
            if text.is_empty() {
                return Ok(());
            }
            let commands = input::build_text_commands(anchor.0, anchor.1, &text);
            for command in commands {
                hdc.shell(sn, &command, Duration::from_secs(15))?;
            }
            Ok(())
        }
        InputCommand::Rotate { landscape, .. } => {
            let client = ensure_agent(agent, control_port)?;
            client.call(&crate::uitest::rotate_json(landscape)).map(|_| ())
        }
        InputCommand::RequestIdr => Ok(()),
    }
}

fn gesture(
    agent: &mut Option<AgentClient>,
    control_port: u16,
    api: &str,
    x: i32,
    y: i32,
) -> HdcResult<()> {
    let client = ensure_agent(agent, control_port)?;
    client
        .call(&crate::uitest::gesture_json(api, x, y))
        .map(|_| ())
}

fn ensure_agent<'a>(
    agent: &'a mut Option<AgentClient>,
    control_port: u16,
) -> HdcResult<&'a mut AgentClient> {
    if agent.is_none() {
        *agent = Some(AgentClient::connect(control_port, Duration::from_secs(2))?);
    }
    agent
        .as_mut()
        .ok_or_else(|| HdcError::new(ErrorCode::Input, "控制通道未连接"))
}


// ============================ 仅控制通道（CLI/验收用） ============================

/// 只有控制通道的会话（不建视频流）：用于真机验收控制注入、排障。
///
/// 与完整会话共用同一套 agent 推送/daemon/fport 逻辑；Drop 时清理自己拉起的资源。
pub struct ControlChannel {
    pub hdc: Hdc,
    pub sn: String,
    pub port: u16,
    pub remote: &'static str,
    pub variant: AgentVariant,
    pub device: DeviceInfo,
    agent: AgentClient,
    started_agent_daemon: bool,
}

impl ControlChannel {
    pub fn open(cfg: &HdcConfig) -> HdcResult<Self> {
        let cfg = cfg.clone().with_defaults();
        let stop = Arc::new(AtomicBool::new(false));
        let hdc = Hdc::locate(cfg.hdc_exe.as_deref())?;
        let sn = discover_device(&hdc, &cfg.sn, &stop)?;
        let version = retry_hdc(3, Duration::from_millis(250), || hdc.uitest_version(&sn))?;
        let _compat = compat_for(version)?;
        if hdc.is_emulator(&sn) {
            return Err(HdcError::new(
                ErrorCode::Unsupported,
                "HDC 远控不支持鸿蒙模拟器/云手机",
            ));
        }
        let device = hdc.device_info(&sn).unwrap_or_else(|_| DeviceInfo {
            sn: sn.clone(),
            model: String::new(),
            os_version: String::new(),
            wireless: sn.contains(':'),
        });
        let assets = HdcAssets::discover(cfg.assets.as_deref())?;
        let arch_x86 = hdc
            .shell(&sn, "file /system/bin/uitest", Duration::from_secs(8))
            .map(|t| t.contains("x86_64"))
            .unwrap_or(false);
        let variant = agent_variant_for(version, arch_x86);
        let asset = assets.agent_for(variant)?.clone();
        let started = ensure_agent_daemon(&hdc, &sn, &asset, variant, &stop)?;
        let remote = if variant.uses_unix_socket() {
            "localabstract:uitest_socket"
        } else {
            "tcp:8012"
        };
        let mut ports = crate::ports::PortAllocator::new();
        let port = ports.allocate()?;
        let _ = hdc.fport_remove(&sn, port);
        if let Err(e) = hdc.fport(&sn, port, remote) {
            if started {
                stop_agent_daemon(&hdc, &sn);
            }
            return Err(e.with_context("控制通道端口转发失败"));
        }
        let agent = match connect_agent_retry(port) {
            Ok(agent) => agent,
            Err(e) => {
                let _ = hdc.fport_remove(&sn, port);
                if started {
                    stop_agent_daemon(&hdc, &sn);
                }
                return Err(e);
            }
        };
        Ok(Self {
            hdc,
            sn,
            port,
            remote,
            variant,
            device,
            agent,
            started_agent_daemon: started,
        })
    }

    pub fn gesture(&mut self, api: &str, x: i32, y: i32) -> HdcResult<Value> {
        self.agent.call(&crate::uitest::gesture_json(api, x, y))
    }

    /// 旋转屏幕（Driver.setDisplayRotation，规范 §5.1）。
    pub fn rotate(&mut self, landscape: bool) -> HdcResult<()> {
        self.agent
            .call(&crate::uitest::rotate_json(landscape))
            .map(|_| ())
    }

    /// uinput 按键（规范 §5.2）。
    pub fn key(&self, code: u16) -> HdcResult<()> {
        self.hdc
            .shell(&self.sn, &input::uinput_key_command(code), Duration::from_secs(10))
            .map(|_| ())
    }

    pub fn close(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        let _ = self.hdc.fport_remove(&self.sn, self.port);
        if self.started_agent_daemon {
            stop_agent_daemon(&self.hdc, &self.sn);
        }
    }
}

impl Drop for ControlChannel {
    fn drop(&mut self) {
        self.cleanup();
    }
}

// ============================ 清理 ============================

fn cleanup_prepared(prepared: &Prepared) {
    log::info!("hdc: 清理会话（fport/daemon）");
    let _ = prepared.hdc.fport_remove(&prepared.sn, prepared.video_port);
    let _ = prepared.hdc.fport_remove(&prepared.sn, prepared.control_port);
    kill_all_screen_casting(&prepared.hdc, &prepared.sn);
    if prepared.started_agent_daemon {
        stop_agent_daemon(&prepared.hdc, &prepared.sn);
    }
    let _ = prepared.hdc.stop_uitest_daemon(&prepared.sn);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_daemon_command_matches_spec_step_5() {
        let cfg = HdcConfig::new("speaker").with_defaults();
        let cmd = screen_daemon_command(&cfg, "libscreen_casting.z.so");
        assert!(cmd.contains("start-daemon singleness"));
        assert!(cmd.contains("--extension-name libscreen_casting.z.so"));
        assert!(cmd.contains("-scale 1"));
        assert!(cmd.contains("-frameRate 30"));
        assert!(cmd.contains("-bitRate 8000000"));
        assert!(cmd.contains("-iFrameInterval 2000"));
        assert!(cmd.contains("-p 5000"));
        assert!(cmd.ends_with('&'), "后台启动必须有 &");
    }

    #[test]
    fn config_clamps_video_params_to_spec_ranges() {
        let mut cfg = HdcConfig::new("x");
        cfg.fps = 999;
        cfg.bitrate_bps = 1;
        cfg.iframe_interval_ms = 1;
        cfg.scale = 99;
        let cfg = cfg.with_defaults();
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.bitrate_bps, 1_000_000);
        assert_eq!(cfg.iframe_interval_ms, 500);
        assert_eq!(cfg.scale, 5);
    }

    #[test]
    fn input_handle_request_idr_is_rate_limited_without_stream() {
        let (tx, _rx) = mpsc::channel();
        let idr = Arc::new(Mutex::new(IdrSlot {
            handle: None,
            last: None,
        }));
        let handle = InputHandle { control: tx, idr };
        assert!(!handle.request_idr());
    }
}
