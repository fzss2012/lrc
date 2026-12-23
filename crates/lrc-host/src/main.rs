//! 被控端：采集 → 差分 → 编码 → 发送；回放输入。
//!
//! 用法（手写 CLI，见 cli.rs）：
//! lrc-host --listen 0.0.0.0:7800 --password 1234 [--display 0] [--fps 30] [--quality 85] [--stats]
//!
//! 线程模型（std 线程，不用 tokio）：
//! - 主线程：TcpListener::accept → 握手鉴权 → Conn::split() → 采集/差分/编码/发送循环
//! - 接收线程：阻塞读 Input / VideoAck / RequestFull / Ping（Ping 走共享写端回 Pong）
//!
//! 单流点对点：同一时刻只服务一个观看者，断开后再接受下一条连接。

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod auth;
#[cfg(windows)]
mod cli;
#[cfg(windows)]
mod integrity;
#[cfg(windows)]
mod input;
#[cfg(windows)]
mod path;

#[cfg(windows)]
use lrc_transport::managed;

/// v2 媒体纯逻辑已抽到 `lrc-media`，这里保留 `crate::media::…` 的旧路径。
#[cfg(windows)]
pub use lrc_media as media;

#[cfg(windows)]
mod session;
#[cfg(windows)]
mod stats;
#[cfg(any(windows, test))]
mod text;
#[cfg(windows)]
mod video;
#[cfg(windows)]
mod window;

#[cfg(windows)]
use std::net::TcpListener;
#[cfg(windows)]
use std::process::ExitCode;
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use crate::cli::{Args, Cli};

#[cfg(windows)]
fn main() -> ExitCode {
    // 必须最先做：之后所有坐标都当物理像素处理，否则 GetCursorPos / SendInput 会被缩放
    enable_dpi_awareness();
    init_logger();
    // 线上问题追溯：commit/构建时间由 crates/lrc-host/build.rs 在编译期注入（LRC-011）。
    log::info!(
        "lrc-host v{} commit={} state={} built={}",
        env!("CARGO_PKG_VERSION"),
        env!("LRC_GIT_COMMIT"),
        env!("LRC_GIT_DIRTY"),
        env!("LRC_BUILD_TIME")
    );

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let env_password = std::env::var("LRC_PASSWORD").ok();
    let args = match cli::parse_with(&argv, env_password.as_deref()) {
        Ok(Cli::Run(a)) => a,
        Ok(Cli::Help) => {
            println!("{}", cli::HELP);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("lrc-host: {e}");
            eprintln!();
            eprintln!("{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    match serve(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lrc-host: {e}");
            ExitCode::from(1)
        }
    }
}

/// PER_MONITOR_AWARE_V2；失败（例如宿主进程已经设置过）就忽略。
///
/// 采集和光标坐标都要求物理像素：不设的话 GetCursorInfo 拿到的是 DPI 虚拟化坐标，
/// 多屏时 CursorPos 会错位。统一走 lrc-capture 的实现，保证全进程只设一次同一口径。
#[cfg(windows)]
fn enable_dpi_awareness() {
    lrc_capture::set_dpi_aware();
}

#[cfg(windows)]
fn init_logger() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
}

/// 接入链路并逐条服务会话（永不返回，除非配置要求失败即退出）。
///
/// 路径优先级：P2P 直连 → relay → TCP（具体取舍见 crate::path）。
#[cfg(windows)]
fn serve(args: &Args) -> Result<(), String> {
    // 进程完整性级别（UIPI 边界）：只读一次，进 --stats 也进日志。
    // medium = 普通用户启动 → 任务管理器/UAC 窗口点不动；high = 已提权。
    let integrity = integrity::current();
    if integrity.is_elevated() {
        log::info!("进程完整性：{}（已提权，可以操作高完整性窗口）", integrity.label());
    } else {
        log::warn!(
            "进程完整性：{}（未提权：任务管理器 / UAC 等窗口会拒绝输入，需要时请以管理员身份运行）",
            integrity.label()
        );
    }
    // direct/relay 模式失败即报错，不需要 TCP 监听；auto/off 需要 TCP 兜底
    let need_tcp = path::need_tcp_listener(args.p2p, args.signal);
    let listener = if need_tcp {
        Some(
            TcpListener::bind(args.listen.as_str())
                .map_err(|e| format!("绑定 {} 失败：{e}", args.listen))?,
        )
    } else {
        None
    };
    if let Some(l) = listener.as_ref() {
        let local = match l.local_addr() {
            Ok(addr) => addr.to_string(),
            Err(_) => args.listen.clone(),
        };
        log::info!(
            "lrc-host 监听 TCP {local}（display={} fps={} quality={} stats={}，P2P 失败时的兜底）",
            args.display,
            args.fps,
            args.quality,
            args.stats
        );
    } else {
        log::info!(
            "lrc-host 不监听 TCP（--p2p {}）display={} fps={} quality={} stats={}",
            args.p2p.label(),
            args.display,
            args.fps,
            args.quality,
            args.stats
        );
    }
    match (args.signal, args.p2p) {
        (Some(sig), mode) if mode != cli::P2pMode::Off => {
            log::info!("P2P 打开：信令 {sig}，房间 {}，模式 {}", args.room, mode.label())
        }
        (Some(sig), _) => log::info!("给了 --signal {sig} 但 --p2p off：只走 TCP"),
        (None, _) => log::info!("未配置 --signal：只走 TCP"),
    }

    let managed = args.managed.then(managed::Managed::start);
    let managed_links = if managed.is_some() {
        Some(managed::managed_links(
            listener.as_ref(),
            args.signal.filter(|_| args.p2p != cli::P2pMode::Off),
            args.room,
            path::PEER_WAIT,
            path::punch_timeout(args.p2p),
            args.p2p == cli::P2pMode::Direct,
        )?)
    } else {
        None
    };
    let mut nonce_seq: u64 = 0;
    let mut accepted: u64 = 0;
    loop {
        let incoming = if let Some(links) = &managed_links {
            links.recv().map_err(|_| String::from("接入线程已退出"))
        } else {
            path::acquire_link(&path::LinkConfig {
                listener: listener.as_ref(),
                signal: args.signal,
                room: args.room,
                p2p: args.p2p,
            })
            .map(|link| (link, None))
        };
        let (link, slot) = match incoming {
            Ok(l) => l,
            Err(e) => {
                if path::can_retry(args.p2p) && listener.is_some() {
                    log::warn!("接入失败（{e}），200ms 后重试");
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                return Err(e);
            }
        };
        accepted += 1;
        nonce_seq = nonce_seq.wrapping_add(1);
        let path_name = link.path;
        log::info!("第 {accepted} 条链路接入：path={path_name}");

        if let Err(e) = session::run(link, args, nonce_seq, integrity, managed.as_deref()) {
            log::error!("会话异常结束：{e}");
        }
        drop(slot);
        log::info!("第 {accepted} 条链路结束（path={path_name}），继续接入");
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("lrc-host 仅支持 Windows");
    std::process::exit(1);
}
