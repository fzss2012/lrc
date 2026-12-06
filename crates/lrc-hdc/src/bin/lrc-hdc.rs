//! lrc-hdc 命令行：设备/组件/链路的诊断与验收入口。
//!
//! 用法：
//!   lrc-hdc list [--json]
//!   lrc-hdc probe [--sn SN] [--seconds N] [--save-frame PATH] [--tap X,Y] [--accept-license]
//!
//! probe 会完整走 Discovering→Preparing→Streaming（规范 §3.2），用于真机验收与排障。

use std::process::ExitCode;
use std::time::{Duration, Instant};

use lrc_hdc::assets::{self, HdcAssets};
use lrc_hdc::error::{ErrorCode, HdcError};
use lrc_hdc::hdc::Hdc;
use lrc_hdc::license;
use lrc_hdc::session::{ControlChannel, HdcConfig, HdcEvent, HdcSession};
use lrc_hdc::state::SessionState;
use lrc_hdc::version::compat_for;

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        usage();
        return if args.is_empty() {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        };
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("lrc-hdc {} (HDC 远控规范 {})", env!("CARGO_PKG_VERSION"), lrc_hdc::HDC_SPEC_VERSION);
        return ExitCode::SUCCESS;
    }
    let result = match args[0].as_str() {
        "list" => cmd_list(&args[1..]),
        "probe" => cmd_probe(&args[1..]),
        "control" => cmd_control(&args[1..]),
        other => {
            eprintln!("未知命令：{other}");
            usage();
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("失败：{e}");
            ExitCode::FAILURE
        }
    }
}

fn usage() {
    println!("lrc-hdc {}", env!("CARGO_PKG_VERSION"));
    println!("  list [--json]                     列出在线 HarmonyOS 设备与兼容性");
    println!("  probe [--sn SN] [options]         起一条完整 HDC 远控链路并验证首帧");
    println!("  control [--sn SN] [options]       只建控制通道并注入一次操作（真机验收输入）");
    println!("        --tap X,Y                   注入点击（同时记录输入焦点锚点）");
    println!("        --key home|back|power|vol+|vol-|recent|enter|backspace|tab|up|down|left|right");
    println!("        --text TEXT                 向最后点击位置注入文本（需先 --tap）");
    println!("        --seconds N                 首帧后保持 N 秒（默认 3）");
    println!("        --save-frame PATH           把首帧 BGRA 原始像素写到 PATH（配合 scripts/bgra2png.py）");
    println!("        --tap X,Y                   首帧后注入一次点击（验证控制通道）");
    println!("        --accept-license            接受使用提示（HDC 远控需要开发者模式，华为组件仅限个人研究）");
    println!("        --assets PATH               指定 hosScrcpy jar / 资源目录");
    println!("        --hdc PATH                  指定 hdc 可执行文件");
}

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(|s| s.as_str())
}

fn cmd_list(args: &[String]) -> Result<(), HdcError> {
    let hdc = Hdc::locate(opt(args, "--hdc").map(std::path::Path::new))?;
    let targets = hdc.list_targets()?;
    let json = args.iter().any(|a| a == "--json");
    if targets.is_empty() {
        if json {
            println!("[]");
        } else {
            println!("(未发现设备：请检查 USB/无线调试与手机上的授权)");
        }
        return Ok(());
    }
    let mut rows = Vec::new();
    for sn in &targets {
        let info = hdc.device_info(sn).ok();
        let version = hdc.uitest_version(sn).ok();
        let compat = version.and_then(|v| compat_for(v).ok());
        let emulator = hdc.is_emulator(sn);
        rows.push((sn.clone(), info, version, compat, emulator));
    }
    if json {
        let mut out = String::from("[");
        for (i, (sn, info, version, compat, emulator)) in rows.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"sn\":\"{}\",\"model\":\"{}\",\"os_version\":\"{}\",\"wireless\":{},\"uitest\":\"{}\",\"server_family\":\"{:?}\",\"emulator\":{},\"supported\":{}}}",
                escape(sn),
                escape(info.as_ref().map(|d| d.model.as_str()).unwrap_or("")),
                escape(info.as_ref().map(|d| d.os_version.as_str()).unwrap_or("")),
                sn.contains(':'),
                version.map(|v| v.to_string()).unwrap_or_default(),
                compat.map(|c| c.server_family),
                emulator,
                compat.is_some() && !emulator
            ));
        }
        out.push(']');
        println!("{out}");
        return Ok(());
    }
    for (sn, info, version, compat, emulator) in rows {
        let model = info.as_ref().map(|d| d.model.as_str()).unwrap_or("?");
        let os = info.as_ref().map(|d| d.os_version.as_str()).unwrap_or("?");
        let support = if emulator {
            "不支持（模拟器）".to_string()
        } else if let Some(c) = compat {
            format!("支持（uitest {}，server {:?}）", c.version, c.server_family)
        } else {
            format!(
                "不支持（uitest {}，最低 {}）",
                version.map(|v| v.to_string()).unwrap_or_else(|| "未知".into()),
                lrc_hdc::MIN_SUPPORTED_UITEST
            )
        };
        println!(
            "{sn}\t{model}\t{os}\t{}\t{support}",
            if sn.contains(':') { "无线" } else { "USB" }
        );
    }
    Ok(())
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 许可门禁（规范 §6：首次连接必须展示提示，未接受阻止启动）。
fn ensure_license(args: &[String]) -> Result<(), HdcError> {
    if license::is_accepted() {
        return Ok(());
    }
    if args.iter().any(|a| a == "--accept-license") {
        return license::accept().map_err(|e| {
            HdcError::new(ErrorCode::License, format!("写入许可标记失败：{e}"))
        });
    }
    eprintln!("{}", license::NOTICE);
    Err(HdcError::new(
        ErrorCode::License,
        "未接受使用提示；加 --accept-license 后重试",
    ))
}

fn key_code(name: &str) -> Option<u16> {
    use lrc_hdc::input::key;
    Some(match name {
        "home" => key::HOME,
        "back" => key::BACK,
        "power" => key::POWER,
        "vol+" | "volume+" => key::VOLUME_UP,
        "vol-" | "volume-" => key::VOLUME_DOWN,
        "recent" => key::RECENT,
        "enter" => key::ENTER,
        "backspace" | "del" => key::BACKSPACE,
        "tab" => key::TAB,
        "up" => key::DPAD_UP,
        "down" => key::DPAD_DOWN,
        "left" => key::DPAD_LEFT,
        "right" => key::DPAD_RIGHT,
        _ => return None,
    })
}

fn cmd_control(args: &[String]) -> Result<(), HdcError> {
    ensure_license(args)?;
    let mut cfg = HdcConfig::new(opt(args, "--sn").unwrap_or(""));
    if let Some(p) = opt(args, "--assets") {
        cfg.assets = Some(std::path::PathBuf::from(p));
    }
    if let Some(p) = opt(args, "--hdc") {
        cfg.hdc_exe = Some(std::path::PathBuf::from(p));
    }
    let mut channel = ControlChannel::open(&cfg)?;
    println!(
        "控制通道已建立：{} {} agent {}（{}）",
        channel.device.sn,
        channel.device.model,
        channel.variant.file_name(),
        channel.remote
    );
    let mut anchor = None;
    if let Some((x, y)) = opt(args, "--tap").and_then(parse_point) {
        let down = channel.gesture("touchDown", x, y)?;
        println!("touchDown({x},{y}) → {down}");
        std::thread::sleep(std::time::Duration::from_millis(80));
        let up = channel.gesture("touchUp", x, y)?;
        println!("touchUp({x},{y}) → {up}");
        anchor = Some((x, y));
    }
    if let Some(mode) = opt(args, "--rotate") {
        let landscape = match mode {
            "landscape" | "horizontal" => true,
            "portrait" | "vertical" => false,
            other => {
                return Err(HdcError::new(
                    ErrorCode::Input,
                    format!("未知旋转方向：{other}（landscape/portrait）"),
                ))
            }
        };
        channel.rotate(landscape)?;
        println!("已请求旋转：{}", if landscape { "横屏" } else { "竖屏" });
        std::thread::sleep(std::time::Duration::from_millis(800));
    }
    if let Some(name) = opt(args, "--key") {
        let code = key_code(name).ok_or_else(|| {
            HdcError::new(ErrorCode::Input, format!("未知按键：{name}"))
        })?;
        channel.key(code)?;
        println!("uinput key {name}（code={code}）已发送");
    }
    if let Some(text) = opt(args, "--text") {
        let (x, y) = anchor.ok_or_else(|| {
            HdcError::new(ErrorCode::Input, "文本注入需要先用 --tap 指定输入焦点坐标")
        })?;
        for command in lrc_hdc::input::build_text_commands(x, y, text) {
            channel
                .hdc
                .shell(&channel.sn, &command, std::time::Duration::from_secs(15))?;
        }
        println!("文本注入完成（{} 字符）", text.chars().count());
    }
    channel.close();
    println!("OK");
    Ok(())
}

fn cmd_probe(args: &[String]) -> Result<(), HdcError> {
    ensure_license(args)?;
    let sn = opt(args, "--sn").unwrap_or("").to_string();
    let seconds: u64 = opt(args, "--seconds")
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    let save_frame = opt(args, "--save-frame").map(std::path::PathBuf::from);
    let tap = opt(args, "--tap").and_then(parse_point);
    let mut cfg = HdcConfig::new(sn);
    if let Some(p) = opt(args, "--assets") {
        cfg.assets = Some(std::path::PathBuf::from(p));
    }
    if let Some(p) = opt(args, "--hdc") {
        cfg.hdc_exe = Some(std::path::PathBuf::from(p));
    }
    // 先做组件发现（失败信息更直接）
    let assets = HdcAssets::discover(cfg.assets.as_deref())?;
    println!(
        "组件：{}（server {} 个，agent {} 个）",
        assets.source.display(),
        assets.servers.len(),
        assets.agents.len()
    );

    let start = Instant::now();
    let mut session = HdcSession::start_blocking(cfg, Duration::from_secs(40))?;
    println!("会话已建立（{} ms）", start.elapsed().as_millis());
    if let Some(info) = session.device_info() {
        println!("设备：{} {} {}", info.sn, info.model, info.os_version);
    }
    if let Some(screen) = session.screen_info() {
        println!("屏幕：{}x{}@{}", screen.width, screen.height, screen.refresh_rate);
    }

    // 等待首帧（start_blocking 可能因 State(Streaming) 提前返回）
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut first: Option<std::sync::Arc<lrc_hdc::decoder::Frame>> = None;
    while Instant::now() < deadline {
        if let Some(frame) = session.latest_frame() {
            first = Some(frame);
            break;
        }
        match session.recv_timeout(Duration::from_millis(100)) {
            Some(HdcEvent::Error(e)) => return Err(e),
            Some(HdcEvent::Notice(msg)) => println!("提示：{msg}"),
            Some(HdcEvent::State(SessionState::Degraded)) => println!("画面静止…"),
            _ => {}
        }
    }
    let Some(frame) = first else {
        return Err(HdcError::new(ErrorCode::NoVideo, "没有等到首帧"));
    };
    println!(
        "首帧：{}x{} {} 字节（序列 {}，耗时 {} ms）",
        frame.width,
        frame.height,
        frame.bgra.len(),
        frame.seq,
        start.elapsed().as_millis()
    );
    if let Some(path) = &save_frame {
        let dim_path = path.with_extension("dim");
        std::fs::write(path, &frame.bgra)
            .map_err(|e| HdcError::new(ErrorCode::Internal, format!("写首帧失败：{e}")))?;
        std::fs::write(&dim_path, format!("{}x{}\n", frame.width, frame.height)).ok();
        println!("首帧已保存：{}（{}）", path.display(), dim_path.display());
    }
    if let Some((x, y)) = tap {
        println!("注入点击：({x},{y})");
        session.input().touch_down(x, y);
        std::thread::sleep(Duration::from_millis(80));
        session.input().touch_up(x, y);
        std::thread::sleep(Duration::from_millis(300));
    }

    let mut frames = 1u64;
    let mut last_seq = frame.seq;
    let stats_deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < stats_deadline {
        std::thread::sleep(Duration::from_millis(100));
        if let Some(f) = session.latest_frame() {
            if f.seq != last_seq {
                last_seq = f.seq;
                frames += 1;
            }
        }
        match session.try_recv() {
            Some(HdcEvent::Error(e)) => return Err(e),
            Some(HdcEvent::Notice(msg)) => println!("提示：{msg}"),
            Some(HdcEvent::Reconnecting { attempt, reason }) => {
                println!("重连中（第 {attempt} 次）：{reason}");
            }
            Some(HdcEvent::VideoSize { width, height }) => {
                println!("画面尺寸变化：{width}x{height}");
            }
            _ => {}
        }
    }
    println!("统计：首帧后 {frames} 帧 / {seconds}s");
    session.shutdown();
    println!("OK");
    let _ = assets::DEFAULT_EXTENSION_NAME;
    Ok(())
}

fn parse_point(text: &str) -> Option<(i32, i32)> {
    let (x, y) = text.split_once(',')?;
    Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
}