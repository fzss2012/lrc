//! A viewer owns one directory reservation, from selection through cancellation or exit.
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use lrc_directory::Grant;
use lrc_supervisor::personal::PersonalHandle;

const WAIT: Duration = Duration::from_secs(30);

/// 被控端上报的一路显示输出（面板切屏下拉框用）。
///
/// 序号的含义由被控端定义：Windows 被控端是 DXGI 输出序号，
/// Linux 被控端 0 = 整屏（X root）、1.. = 每台 RandR 显示器。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Display {
    pub index: u8,
    pub width: u32,
    pub height: u32,
    pub x: i32,
    pub y: i32,
    pub primary: bool,
}

impl Display {
    /// 解析视口 stdout 的一行：`0:3840x1080:0:0:1`。
    fn parse(token: &str) -> Option<Self> {
        let mut parts = token.split(':');
        let index = parts.next()?.parse().ok()?;
        let (w, h) = parts.next()?.split_once('x')?;
        Some(Self {
            index,
            width: w.parse().ok()?,
            height: h.parse().ok()?,
            x: parts.next()?.parse().ok()?,
            y: parts.next()?.parse().ok()?,
            primary: parts.next()? == "1",
        })
    }
}

/// 视口上报的显示状态（显示线程写、UI 线程读）。
#[derive(Default)]
struct Share {
    displays: Vec<Display>,
    active: Option<u8>,
}

fn lock(share: &Arc<Mutex<Share>>) -> std::sync::MutexGuard<'_, Share> {
    share.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Connected(String),
    Reconnecting,
    Cancelling,
    Finished(String),
}

pub struct Viewer {
    pub target: String,
    pub name: String,
    pub phase: Phase,
    cancel: Arc<AtomicBool>,
    updates: mpsc::Receiver<Phase>,
    /// 面板 → 视口的控制命令（每行一条，写进视口 stdin）
    control: mpsc::Sender<String>,
    /// 视口回报的显示列表 / 当前屏
    share: Arc<Mutex<Share>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Viewer {
    pub fn connect(handle: PersonalHandle, target: String, name: String) -> Self {
        let (tx, updates) = mpsc::channel();
        let (control, commands) = mpsc::channel();
        let share = Arc::new(Mutex::new(Share::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let worker_share = Arc::clone(&share);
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
                        started + WAIT,
                        &label,
                        commands,
                        &worker_share,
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
            let _ = tx.send(Phase::Finished(message));
        });
        Self {
            target,
            name,
            phase: Phase::Connecting,
            cancel,
            updates,
            control,
            share,
            worker: Some(worker),
        }
    }

    pub fn poll(&mut self) {
        for next in self.updates.try_iter() {
            if self.phase != Phase::Cancelling || matches!(next, Phase::Finished(_)) {
                self.phase = next;
            }
        }
    }

    pub fn stop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.phase = Phase::Cancelling;
    }

    pub fn running(&self) -> bool {
        !matches!(self.phase, Phase::Finished(_))
    }

    /// 被控端上报的显示输出（连接后才有）。
    pub fn displays(&self) -> Vec<Display> {
        lock(&self.share).displays.clone()
    }

    /// 当前选中的显示输出（面板请求过的最后一屏）。
    pub fn active(&self) -> Option<u8> {
        lock(&self.share).active
    }

    /// 请求视口切换到第 index 路显示输出。
    ///
    /// 这里先乐观地把 active 记下来：视口回 "display N" 之前，300ms 的界面刷新
    /// 不能把用户刚选中的项弹回旧值。
    pub fn switch(&self, index: u8) -> bool {
        if self.control.send(format!("display {index}")).is_err() {
            return false;
        }
        lock(&self.share).active = Some(index);
        true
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_line_round_trips() {
        let d = Display::parse("0:3840x1080:0:0:1").expect("整屏");
        assert_eq!(
            (d.index, d.width, d.height, d.x, d.y, d.primary),
            (0, 3840, 1080, 0, 0, true)
        );
        let d = Display::parse("2:1920x1080:1920:0:0").expect("第二块");
        assert_eq!((d.index, d.x, d.primary), (2, 1920, false));
    }

    #[test]
    fn malformed_display_tokens_are_ignored() {
        for token in ["", "x", "1:1920", "1:1920x1080:0:0"] {
            assert!(Display::parse(token).is_none(), "token={token}");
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
    updates: &mpsc::Sender<Phase>,
    mut deadline: Instant,
    label: &str,
    control: mpsc::Receiver<String>,
    share: &Arc<Mutex<Share>>,
) -> Result<String, String> {
    if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
        return Err("连接已取消或超时".into());
    }
    let viewer = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name("lrc-client.exe");
    let mut child = Command::new(viewer)
        .args(["--managed", "--title", label])
        .env_remove("LRC_PASSWORD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动远程画面失败（{e}）"))?;

    let result = (|| {
        // The private pipe carries only the short-lived grant. All six fields have
        // directory-defined ASCII formats. Never print its contents in diagnostics.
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
        loop {
            // 面板下发的切屏命令：转成视口 stdin 的一行
            while let Ok(command) = control.try_recv() {
                if writeln!(stdin, "{command}").is_err() {
                    return Err("无法向视口发送切屏命令".into());
                }
            }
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
                    let _ = updates.send(Phase::Finished("对方已结束会话".into()));
                }
            }
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(line) if line == "ended" => {
                    if !ended {
                        let _ = handle.end_outgoing(grant.id.clone());
                        let _ = updates.send(Phase::Finished("对方已结束会话".into()));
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
                    if !waiting {
                        waiting = true;
                        deadline = Instant::now() + WAIT;
                        let _ = updates.send(Phase::Reconnecting);
                    }
                }
                Ok(line) if line.starts_with("connected ") => {
                    waiting = false;
                    let _ = updates.send(Phase::Connected(line[10..].to_string()));
                }
                Ok(line) if line.starts_with("failed ") => return Err(line[7..].into()),
                Ok(line) if line.starts_with("displays ") => {
                    lock(share).displays = line
                        .split_whitespace()
                        .skip(1)
                        .filter_map(Display::parse)
                        .collect();
                }
                Ok(line) if line.starts_with("display ") => {
                    if let Ok(index) = line[8..].trim().parse::<u8>() {
                        lock(share).active = Some(index);
                    }
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("视口已退出".into()),
            }
        }
    })();
    let _ = child.kill();
    let _ = child.wait();
    result
}
