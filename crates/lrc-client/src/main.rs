//! 主控端：窗口 + 收流 → 解码 → 呈现；采集本地输入回传。
//!
//! 用法：
//! ```text
//! lrc-client --connect 127.0.0.1:7800 --password 1234 [--title "lrc viewer"] [--stats]
//! ```

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod cli;
#[cfg(windows)]
mod mapping;
#[cfg(windows)]
mod net;
#[cfg(windows)]
mod state;
#[cfg(windows)]
mod window;

/// v2 客户端媒体纯逻辑已抽到 lrc-media，这里保留 crate::media::… 的旧路径。
pub use lrc_media::client as media;

#[cfg(windows)]
use std::process::ExitCode;

#[cfg(windows)]
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

#[cfg(windows)]
fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // DPI 感知必须在创建任何窗口之前设置，否则窗口客户区坐标会被系统按 96 DPI 虚化，
    // 映射到被控端就会"点不准"。老系统上调用失败不影响功能，只记录一条日志。
    unsafe {
        if let Err(e) = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
            log::warn!("SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2) 失败: {e}");
        }
    }

    let args: Vec<_> = std::env::args().skip(1).collect();
    let parsed = if args.first().is_some_and(|arg| arg == "--managed") {
        let title = match &args[1..] {
            [flag, name] if flag == "--title" => name.as_str(),
            _ => return ExitCode::from(2),
        };
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).is_err() {
            return ExitCode::FAILURE;
        }
        cli::managed_config(title, &line).map(cli::Parsed::Run)
    } else {
        cli::Config::parse_with(args, std::env::var("LRC_PASSWORD").ok().as_deref())
    };
    let cfg = match parsed {
        Ok(cli::Parsed::Run(cfg)) => cfg,
        Ok(cli::Parsed::Help) => {
            print!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("参数错误：{e}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    match window::run(&cfg) {
        Ok(()) => {
            if cfg.grant.is_some() {
                println!("closed");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("lrc-client 失败：{e:#}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("lrc-client 仅支持 Windows");
    std::process::exit(1);
}
