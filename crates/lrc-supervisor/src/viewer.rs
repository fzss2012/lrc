//! A viewer owns one directory reservation, from selection through cancellation or exit.
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use crate::personal::PersonalHandle;
use lrc_directory::Grant;

const WAIT: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Connected(String),
    Reconnecting,
    Cancelling,
    Finished(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerDisplay {
    pub index: u8,
    pub width: u32,
    pub height: u32,
}

struct DisplayList {
    generation: u64,
    outputs: Vec<ViewerDisplay>,
}

struct DisplaySelection {
    generation: u64,
    index: u8,
}

enum Update {
    Phase(Phase),
    Metrics(String),
    Displays(DisplayList),
}

pub struct Viewer {
    pub target: String,
    pub name: String,
    pub phase: Phase,
    cancel: Arc<AtomicBool>,
    updates: mpsc::Receiver<Update>,
    metrics: Option<String>,
    display_list: Option<DisplayList>,
    select_display: mpsc::SyncSender<DisplaySelection>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Viewer {
    pub fn connect(handle: PersonalHandle, target: String, name: String) -> Self {
        Self::connect_with_p2p(handle, target, name, String::from("auto"))
    }

    /// 同 [`Viewer::connect`]，但把 P2P 策略通过 `LRC_VIEWER_P2P` 下发给视口进程。
    ///
    /// `direct` = 只允许 P2P 直连：打洞失败视口会报错并重试，不回退 UDP 中继/TCP。
    pub fn connect_with_p2p(
        handle: PersonalHandle,
        target: String,
        name: String,
        p2p: String,
    ) -> Self {
        let (tx, updates) = mpsc::channel();
        let (select_display, selections) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let id = target.clone();
        let label = name.clone();
        let started = Instant::now();
        let worker = thread::spawn(move || {
            let result = match request_grant(&handle, id, &stop, started + WAIT) {
                Ok(grant) => {
                    let result = supervise(
                        &handle,
                        &grant,
                        &stop,
                        &tx,
                        &selections,
                        started + WAIT,
                        &label,
                        &p2p,
                    );
                    let ended = handle.end_outgoing(grant.id);
                    match (result, ended) {
                        (Ok(message), Err(e)) => Ok(format!("{message}（{e}）")),
                        (result, _) => result,
                    }
                }
                Err(e) => Err(e),
            };
            let message = if stop.load(Ordering::Acquire) {
                format!("已断开与{label}的连接")
            } else {
                result.unwrap_or_else(|e| format!("暂时连不上{label}。{e}"))
            };
            let _ = tx.send(Update::Phase(Phase::Finished(message)));
        });
        Self {
            target,
            name,
            phase: Phase::Connecting,
            cancel,
            updates,
            metrics: None,
            display_list: None,
            select_display,
            worker: Some(worker),
        }
    }

    pub fn poll(&mut self) {
        for next in self.updates.try_iter() {
            match next {
                Update::Phase(phase)
                    if self.phase != Phase::Cancelling || matches!(phase, Phase::Finished(_)) =>
                {
                    self.metrics = None;
                    self.display_list = None;
                    self.phase = phase;
                }
                Update::Metrics(text) if matches!(self.phase, Phase::Connected(_)) => {
                    self.metrics = Some(text);
                }
                Update::Displays(list) if matches!(self.phase, Phase::Connected(_)) => {
                    self.display_list = Some(list);
                }
                _ => {}
            }
        }
    }

    pub fn metrics_text(&self) -> Option<&str> {
        self.metrics.as_deref()
    }

    pub fn displays(&self) -> &[ViewerDisplay] {
        self.display_list.as_ref().map_or(&[], |list| &list.outputs)
    }

    pub fn display_generation(&self) -> Option<u64> {
        self.display_list.as_ref().map(|list| list.generation)
    }

    pub fn select_display(&self, index: u8) -> Result<(), String> {
        if !matches!(self.phase, Phase::Connected(_)) {
            return Err("远程画面尚未连接".into());
        }
        let list = self
            .display_list
            .as_ref()
            .filter(|list| list.outputs.iter().any(|display| display.index == index))
            .ok_or("远端显示器已不可选")?;
        let selection = DisplaySelection {
            generation: list.generation,
            index,
        };
        self.select_display
            .try_send(selection)
            .map_err(|err| match err {
                mpsc::TrySendError::Full(_) => "上一条切屏请求正在处理".into(),
                mpsc::TrySendError::Disconnected(_) => "远程画面已关闭".into(),
            })
    }

    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.phase = Phase::Cancelling;
        self.metrics = None;
        self.display_list = None;
    }

    pub fn running(&self) -> bool {
        !matches!(self.phase, Phase::Finished(_))
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn request_grant(
    handle: &PersonalHandle,
    target: String,
    stop: &AtomicBool,
    deadline: Instant,
) -> Result<Grant, String> {
    let handle = handle.clone();
    let (tx, rx) = mpsc::sync_channel(0);
    thread::spawn(move || {
        // Cancellation can win while the allocation is still in flight.
        if let Err(mpsc::SendError(Ok(grant))) = tx.send(handle.connect(target)) {
            let _ = handle.end_outgoing(grant.id);
        }
    });
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err("后台已退出".into()),
        }
    }
    Err("等待连接超时".into())
}

fn supervise(
    handle: &PersonalHandle,
    grant: &Grant,
    stop: &AtomicBool,
    updates: &mpsc::Sender<Update>,
    selections: &mpsc::Receiver<DisplaySelection>,
    mut deadline: Instant,
    label: &str,
    p2p: &str,
) -> Result<String, String> {
    if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
        return Err("连接已取消或超时".into());
    }
    #[cfg(windows)]
    let filename = "lrc-client.exe";
    #[cfg(not(windows))]
    let filename = "lrc-client-linux";
    let viewer = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(filename);
    let mut command = Command::new(viewer);
    command
        .args(["--managed", "--title", label])
        .env_remove("LRC_PASSWORD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    if p2p != "auto" {
        command.env("LRC_VIEWER_P2P", p2p);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("启动远程画面失败（{e}）"))?;

    let result = (|| {
        // The first line carries the short-lived grant. All six fields have
        // directory-defined ASCII formats. Never print them in diagnostics.
        let stdin = child.stdin.as_mut().ok_or("视口输入管道未打开")?;
        writeln!(
            stdin,
            "{} {} {} {} {} {}",
            grant.id,
            grant.secret,
            grant.signal,
            grant.room,
            grant.tcp.as_deref().unwrap_or("-"),
            grant.tunnel.as_deref().unwrap_or("-")
        )
        .map_err(|_| "无法向视口交付本次授权")?;
        let stdout = child.stdout.take().ok_or("视口状态管道未打开")?;
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut waiting = true;
        let mut ended = false;
        let mut display_generation = None;
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok(format!("已断开与{label}的连接"));
            }
            if !ended && waiting && Instant::now() >= deadline {
                return Err("等待连接超时".into());
            }
            if !ended {
                let snapshot = handle.snapshot();
                if snapshot.account.is_none() {
                    return Ok("已退出账号".into());
                }
                if snapshot.directory_fresh && !snapshot.sessions.iter().any(|s| s.id == grant.id) {
                    let _ = writeln!(stdin, "ended");
                    ended = true;
                    let _ = updates.send(Update::Phase(Phase::Finished("对方已结束会话".into())));
                }
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(line) if line == "ended" => {
                    if !ended {
                        let _ = handle.end_outgoing(grant.id.clone());
                        let _ =
                            updates.send(Update::Phase(Phase::Finished("对方已结束会话".into())));
                        ended = true;
                    }
                }
                Ok(line) if ended && line == "closed" => return Ok("对方已结束会话".into()),
                Err(mpsc::RecvTimeoutError::Disconnected) if ended => {
                    return Ok("对方已结束会话".into())
                }
                _ if ended => {}
                Ok(line) if line == "closed" => return Ok(format!("已关闭{label}的画面")),
                Ok(line) if line == "disconnected" => {
                    display_generation = None;
                    if !waiting {
                        waiting = true;
                        deadline = Instant::now() + WAIT;
                        let _ = updates.send(Update::Phase(Phase::Reconnecting));
                    }
                }
                Ok(line) if line.starts_with("connected ") => {
                    display_generation = None;
                    waiting = false;
                    let _ = updates.send(Update::Phase(Phase::Connected(line[10..].to_string())));
                }
                Ok(line) if line.starts_with("failed ") => return Err(line[7..].into()),
                Ok(line) if !waiting && line.starts_with("displays ") => {
                    if let Some(list) = parse_displays(&line) {
                        display_generation = Some(list.generation);
                        let _ = updates.send(Update::Displays(list));
                    }
                }
                Ok(line) if !waiting && line.starts_with("fps=") => {
                    if let Some(text) = metrics_text(&line) {
                        let _ = updates.send(Update::Metrics(text));
                    }
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("视口已退出".into()),
            }
            if let Ok(selection) = selections.try_recv() {
                if !ended && display_generation == Some(selection.generation) {
                    let _ = writeln!(
                        stdin,
                        "select-display {} {}",
                        selection.generation, selection.index,
                    );
                }
            }
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}

fn parse_displays(line: &str) -> Option<DisplayList> {
    let mut fields = line.strip_prefix("displays ")?.split_ascii_whitespace();
    let generation = fields.next()?.parse().ok()?;
    let mut outputs = Vec::<ViewerDisplay>::new();
    for entry in fields {
        let (index, size) = entry.split_once(':')?;
        let (width, height) = size.split_once('x')?;
        let index = index.parse().ok()?;
        let width = width.parse().ok()?;
        let height = height.parse().ok()?;
        if width == 0 || height == 0 || outputs.iter().any(|output| output.index == index) {
            return None;
        }
        outputs.push(ViewerDisplay {
            index,
            width,
            height,
        });
    }
    Some(DisplayList {
        generation,
        outputs,
    })
}

fn metrics_text(line: &str) -> Option<String> {
    let field = |name: &str| {
        line.split_ascii_whitespace()
            .filter_map(|entry| entry.split_once('='))
            .find_map(|(key, value)| (key == name).then_some(value))
    };
    let fps: u32 = field("render_fps")?.parse().ok()?;
    let path = field("path")?;
    let number = |name| field(name).and_then(|value| value.parse::<f32>().ok());
    // 视频模式同时显示渲染帧率与远端视频帧率；没有有效视频帧率时保留纯模式标记。
    let mut text = match field("mode")? {
        "blocks" => format!("画面刷新 {fps} FPS · 分块"),
        "video" => match number("video_fps").filter(|fps| fps.is_finite() && *fps > 0.0) {
            Some(video) => format!("画面刷新 {fps} FPS · 视频 {video:.0} FPS"),
            None => format!("画面刷新 {fps} FPS · 视频"),
        },
        _ => return None,
    };
    let udp = matches!(path, "direct_udp" | "relay_udp");
    let rtt = number(if udp { "udp_rtt" } else { "rtt_ms" });
    if let Some(ms) = rtt.filter(|ms| ms.is_finite() && *ms > 0.0) {
        text.push_str(&format!(" · 往返 {ms:.0} ms"));
    }
    if udp {
        if let Some(loss) = field("udp_loss").and_then(|value| value.parse::<u16>().ok()) {
            text.push_str(&format!(" · UDP 丢包 {loss}‰"));
        }
    }
    // 本机解码/渲染耗时：只有客户端确实统计到正数时才显示。
    for (key, label) in [("decode_ms", "解码"), ("render_ms", "渲染")] {
        if let Some(ms) = number(key).filter(|ms| ms.is_finite() && *ms > 0.0) {
            text.push_str(&format!(" · {label} {ms:.1} ms"));
        }
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_window_refreshes_and_the_current_path_metrics() {
        let sample =
            "fps=80 render_fps=24 mode=blocks rtt_ms=110 path=relay_udp udp_rtt=92 udp_loss=7";
        assert_eq!(
            metrics_text(sample).as_deref(),
            Some("画面刷新 24 FPS · 分块 · 往返 92 ms · UDP 丢包 7‰")
        );
        let sample = "fps=30 render_fps=28 mode=video video_fps=29.6 decode_ms=6.30 render_ms=1.80 rtt_ms=5 path=tcp udp_rtt=90 udp_loss=30";
        assert_eq!(
            metrics_text(sample).as_deref(),
            Some("画面刷新 28 FPS · 视频 30 FPS · 往返 5 ms · 解码 6.3 ms · 渲染 1.8 ms")
        );
        assert_eq!(metrics_text("fps=80"), None);
    }

    #[test]
    fn video_fps_and_timings_only_appear_when_the_client_reports_them() {
        let sample = "fps=30 render_fps=26 mode=video video_fps=0.0 decode_ms=0.00 render_ms=0.00 rtt_ms=5 path=tcp udp_loss=30";
        assert_eq!(
            metrics_text(sample).as_deref(),
            Some("画面刷新 26 FPS · 视频 · 往返 5 ms")
        );
        let sample = "fps=30 render_fps=25 mode=blocks rtt_ms=5 path=tcp decode_ms=0.00 render_ms=0.90";
        assert_eq!(
            metrics_text(sample).as_deref(),
            Some("画面刷新 25 FPS · 分块 · 往返 5 ms · 渲染 0.9 ms")
        );
    }

    #[test]
    fn display_choice_tracks_the_current_viewer_connection() {
        let (updates, receiver) = mpsc::channel();
        let (select_display, selections) = mpsc::sync_channel(1);
        let mut viewer = Viewer {
            target: "host".into(),
            name: "Windows".into(),
            phase: Phase::Connecting,
            cancel: Arc::new(AtomicBool::new(false)),
            updates: receiver,
            metrics: None,
            display_list: None,
            select_display,
            worker: None,
        };
        let connect = || {
            updates
                .send(Update::Phase(Phase::Connected("tcp".into())))
                .unwrap();
        };
        let advertise = |line| {
            updates
                .send(Update::Displays(parse_displays(line).unwrap()))
                .unwrap();
        };
        connect();
        advertise("displays 4 0:1920x1080 2:2560x1440");
        viewer.poll();
        assert_eq!(viewer.display_generation(), Some(4));
        assert_eq!(
            viewer.displays()[1],
            ViewerDisplay {
                index: 2,
                width: 2560,
                height: 1440
            }
        );
        assert!(viewer.select_display(1).is_err());
        viewer.select_display(2).unwrap();
        let selection = selections.try_recv().unwrap();
        assert_eq!((selection.generation, selection.index), (4, 2));

        updates.send(Update::Phase(Phase::Reconnecting)).unwrap();
        viewer.poll();
        assert!(viewer.displays().is_empty());
        assert_eq!(viewer.display_generation(), None);
        assert!(viewer.select_display(2).is_err());

        connect();
        advertise("displays 5 2:2560x1440");
        viewer.poll();
        viewer.select_display(2).unwrap();
        assert_eq!(selections.try_recv().unwrap().generation, 5);
        advertise("displays 6");
        viewer.poll();
        assert!(viewer.select_display(2).is_err());
    }
}
