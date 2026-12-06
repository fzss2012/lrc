//! GTK handles text input (including IMEs), masking, and native window focus.
//! The UI and the account supervisor communicate only through inherited pipes.
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use lrc_directory::{display_name, DeviceStatus};
use lrc_supervisor::panel_status::{path_name, PanelStatus};
use lrc_supervisor::personal::{PersonalHandle, PersonalSnapshot};
use lrc_supervisor::viewer::{Phase, Viewer};
use lrc_supervisor::{Config, Daemon};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Action {
    Login {
        account: String,
        password: String,
        allow: bool,
    },
    Allow {
        on: bool,
    },
    Ssh {
        on: bool,
    },
    Rename {
        name: String,
    },
    EndIncoming,
    Connect {
        id: String,
    },
    SelectDisplay {
        target: String,
        generation: u64,
        index: u8,
    },
    Cancel,
    Logout,
    Quit,
}

fn snapshot(
    s: &PersonalSnapshot,
    viewer: Option<&Viewer>,
    busy: bool,
    message: &str,
    display_message: &str,
    legacy: Option<&str>,
) -> Value {
    let devices: Vec<_> = s
        .devices
        .iter()
        .filter(|d| d.id != s.device_id)
        .map(|d| {
            let state = match d.status {
                DeviceStatus::Available => "可连接",
                DeviceStatus::Preparing => "正在准备",
                DeviceStatus::Disabled => "被控已关闭",
                DeviceStatus::Busy => "使用中",
                DeviceStatus::Offline => "离线",
            };
            json!([
                d.id,
                display_name(&d.id, &d.name, &s.devices),
                state,
                d.last_seen
            ])
        })
        .collect();
    let path = viewer.and_then(|v| match &v.phase {
        Phase::Connected(path) => Some(path.as_str()),
        _ => None,
    });
    let status = PanelStatus::new(s, path);
    let metrics = viewer.and_then(Viewer::metrics_text);
    let display_generation = viewer.and_then(Viewer::display_generation);
    let displays: Vec<_> = viewer
        .filter(|v| matches!(v.phase, Phase::Connected(_)))
        .into_iter()
        .flat_map(Viewer::displays)
        .map(|display| json!([display.index, display.width, display.height]))
        .collect();
    let viewer = viewer.map(|v| {
        let (state, message) = match &v.phase {
            Phase::Connecting => ("connecting", format!("正在连接 {}", v.name)),
            Phase::Connected(path) => (
                "connected",
                format!("正在控制 {} · {}", v.name, path_name(path)),
            ),
            Phase::Cancelling => ("cancelling", String::new()),
            Phase::Reconnecting => ("reconnecting", format!("正在重新连接 {}", v.name)),
            Phase::Finished(message) => ("finished", message.clone()),
        };
        json!([state, message, v.target])
    });
    json!({
        "account": s.account, "name": s.name, "allow": s.allow,
        "identity": display_name(&s.device_id, &s.name, &s.devices),
        "fresh": s.directory_fresh, "updated": s.updated_at, "devices": devices,
        "host": status.local, "end_incoming": status.end_incoming,
        "paths": status.paths, "services": status.services, "metrics": metrics, "viewer": viewer,
        "displays": displays, "display_generation": display_generation,
        "display_message": display_message,
        "ssh_configured": s.ssh_configured, "ssh": s.ssh_enabled,
        "busy": busy, "error": if message.is_empty() { s.error.as_deref().unwrap_or("") } else { message },
        "legacy": legacy
    })
}

pub fn run(cfg: Config, hidden: bool, listener: UnixListener) -> Result<(), String> {
    let unit = cfg.systemd_unit.clone();
    let viewer_p2p = cfg.p2p.clone();
    let (mut daemon, handle) = Daemon::personal(cfg)?;
    let backend = thread::spawn(move || daemon.run());
    let result = run_ui(&handle, hidden, listener, &unit, &viewer_p2p);
    let shutdown = handle.shutdown();
    let joined = backend.join().map_err(|_| "账号后台意外退出")?;
    result.and(shutdown).and(joined)
}

fn run_ui(
    handle: &PersonalHandle,
    hidden: bool,
    listener: UnixListener,
    unit: &str,
    viewer_p2p: &str,
) -> Result<(), String> {
    let mut ui = Command::new("/usr/bin/python3")
        .args(["-I", "-u", "-c", include_str!("personal_ui.py")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动 GTK 面板：{e}"))?;
    let mut input = ui.stdin.take().unwrap();
    let output = ui.stdout.take().unwrap();
    let (tx, actions) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Ok(action) = serde_json::from_str::<Action>(&line) else {
                break;
            };
            if tx.send(action).is_err() {
                break;
            }
        }
    });
    let (replies, completed) = mpsc::channel::<Result<(), String>>();
    let mut viewer: Option<Viewer> = None;
    let mut previous = Value::Null;
    let mut busy = false;
    let mut message = String::new();
    let mut display_message = String::new();
    let mut previous_display_generation = None;
    let mut show = !hidden;
    let mut last_unit_check = None;
    let mut legacy = None;
    let result = (|| loop {
        if let Some(v) = &mut viewer {
            v.poll();
        }
        if let Ok(result) = completed.try_recv() {
            busy = false;
            previous = Value::Null;
            message = result.err().unwrap_or_default();
        }
        if last_unit_check.is_none_or(|t: std::time::Instant| t.elapsed().as_secs() >= 10) {
            legacy = lrc_supervisor::sys::systemd_unit_status(unit)
                .filter(|s| s.active)
                .map(|_| unit);
            last_unit_check = Some(std::time::Instant::now());
        }
        let state = handle.snapshot();
        if state.account.is_none() {
            viewer = None;
        }
        let display_generation = viewer.as_ref().and_then(Viewer::display_generation);
        if display_generation != previous_display_generation {
            display_message.clear();
            previous_display_generation = display_generation;
        }
        let next = snapshot(
            &state,
            viewer.as_ref(),
            busy,
            &message,
            &display_message,
            legacy,
        );
        if previous != next || show {
            writeln!(input, "{}", json!({"state": next, "show": show}))
                .map_err(|e| e.to_string())?;
            previous = next;
            show = false;
        }
        while let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
            let mut command = [0; 5];
            if stream.read_exact(&mut command).is_ok() && &command == b"show\n" {
                show = true;
            }
        }
        let action = match actions.recv_timeout(Duration::from_millis(150)) {
            Ok(action) => action,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break Err("GTK 面板已退出，请检查 Python 3、GTK 3 和 X11 桌面".into())
            }
        };
        match action {
            Action::Quit => break Ok(()),
            Action::Cancel => {
                if let Some(v) = &mut viewer {
                    v.stop();
                }
            }
            _ if busy => {}
            Action::SelectDisplay {
                target,
                generation,
                index,
            } => {
                if let Some(v) = viewer.as_ref().filter(|v| {
                    v.target == target
                        && v.display_generation() == Some(generation)
                        && v.displays().len() > 1
                }) {
                    display_message = match v.select_display(index) {
                        Ok(()) => format!("已请求切换到显示器 {}", u16::from(index) + 1),
                        Err(e) => e,
                    };
                }
            }
            Action::Connect { id } => {
                if !state.directory_fresh || viewer.as_ref().is_some_and(Viewer::running) {
                    continue;
                }
                if let Some(d) = state.devices.iter().find(|d| {
                    d.id == id && d.id != state.device_id && d.status == DeviceStatus::Available
                }) {
                    message.clear();
                    // Viewer P2P policy: direct = P2P only, never fall back to relay.
                    viewer = Some(Viewer::connect_with_p2p(
                        handle.clone(),
                        id,
                        display_name(&d.id, &d.name, &state.devices),
                        viewer_p2p.to_string(),
                    ));
                }
            }
            command => {
                if matches!(command, Action::Logout) {
                    viewer = None;
                }
                busy = true;
                message.clear();
                let handle = handle.clone();
                let reply = replies.clone();
                thread::spawn(move || {
                    let result = match command {
                        Action::Login {
                            account,
                            password,
                            allow,
                        } => handle.login(account, password, allow),
                        Action::Allow { on } => handle.set_allow(on),
                        Action::Ssh { on } => handle.set_ssh(on),
                        Action::Rename { name } => handle.rename(name),
                        Action::EndIncoming => handle.end_incoming(),
                        Action::Logout => handle.logout(),
                        _ => unreachable!(),
                    };
                    let _ = reply.send(result);
                });
            }
        }
    })();
    drop(input);
    let _ = ui.kill();
    let _ = ui.wait();
    result
}
