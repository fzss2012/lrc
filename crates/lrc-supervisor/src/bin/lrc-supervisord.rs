//! 常驻监督进程入口。
//!
//! 平台差异只在参数语义上：
//! - Windows：--display <N> 是采集的显示输出序号，host 默认叫 lrc-host.exe；
//! - Linux：--display <:1> 是 X11 display 名，另有 monitor/region/video 和
//!   --systemd-unit（把 host 交给 systemd 用户服务托管）。

use std::path::PathBuf;
use std::process::ExitCode;

use lrc_supervisor::config::TunnelConfig;
use lrc_supervisor::{Config, Daemon};

#[cfg(windows)]
const USAGE: &str = "\
用法: lrc-supervisord --password <PASS> [选项]

必填:
  --password <PASS>      共享密码（也可用环境变量 LRC_PASSWORD）

选项:
  --host-exe <PATH>      lrc-host 可执行文件，默认 lrc-host.exe（同目录）
  --listen <IP:PORT>     host 监听地址，默认 127.0.0.1:7805
  --display <N>          采集显示输出序号，默认 0
  --ipc-port <PORT>      IPC 监听端口（固定 127.0.0.1），默认 17899
  --no-supervise         只启动 host，退出后不自动重启
  --ssh-host <HOST>      启用反向隧道，并给出 ssh 目标主机名
  --ssh-config <PATH>    可选，ssh -F 使用的配置文件
  --remote-port <PORT>   隧道在远端的监听端口，默认 17800
  --local-port <PORT>    隧道转发的本地端口，默认等于 host 端口
  --signal <IP:PORT>     P2P 信令/中继服务器（VPS 上的 lrc-relay）；留空 = 只走 TCP
  --room <N>             P2P 房间号（host/client 一致），默认 1
  --p2p <MODE>           auto|off|direct|relay，默认 auto
  --peer-wait <SECS>     P2P 等对端登记的秒数（仅 Linux host），默认 60
  --install-autostart    把自己登记到当前用户登录启动项
  --uninstall-autostart  取消登录自启动
  -h, --help             显示本帮助
";

#[cfg(not(windows))]
const USAGE: &str = "\
用法: lrc-supervisord --password <PASS> [选项]

必填:
  --password <PASS>      共享密码（也可用环境变量 LRC_PASSWORD）

选项:
  --host-exe <PATH>      lrc-host 可执行文件，默认 lrc-host-linux（同目录）
  --listen <IP:PORT>     host 监听地址，默认 127.0.0.1:7800
  --display <:1>         X11 display 名，默认 :0（一般桌面是 :0，多屏/远程登录可能是 :1）
  --monitor <NAME>       只推一台显示器（RandR 输出名，例如 DP-1）
  --region <WxH+X+Y>     只推一块区域（例如 1920x1080+0+0；和 --monitor 二选一）
  --video <MODE>         视频通道 off|auto|h264，默认 auto
  --video-bitrate <N>    视频码率 bit/s，默认 4000000
  --video-max-fps <N>    视频最大帧率，默认 30
  --systemd-unit <UNIT>  交给该 systemd 用户服务托管（留空 = 直接拉起 host）
  --ipc-port <PORT>      IPC 监听端口（固定 127.0.0.1），默认 17899
  --no-supervise         只启动 host，退出后不自动重启
  --ssh-host <HOST>      启用反向隧道，并给出 ssh 目标主机名
  --ssh-config <PATH>    可选，ssh -F 使用的配置文件
  --remote-port <PORT>   隧道在远端的监听端口，默认 17800
  --local-port <PORT>    隧道转发的本地端口，默认等于 host 端口
  --signal <IP:PORT>     P2P 信令/中继服务器（VPS 上的 lrc-relay）；留空 = 只走 TCP
  --room <N>             P2P 房间号（host/client 一致），默认 1
  --p2p <MODE>           auto|off|direct|relay，默认 auto
  --peer-wait <SECS>     P2P 等对端登记的秒数（仅 Linux host），默认 60
  --install-autostart    把面板登记到当前用户登录启动项
  --uninstall-autostart  取消登录自启动
  -h, --help             显示本帮助
";

struct Args {
    cfg: Config,
    install_autostart: bool,
    uninstall_autostart: bool,
}

fn parse_args(argv: Vec<String>) -> Result<Option<Args>, String> {
    let mut cfg = Config::default();
    let mut host_exe: Option<PathBuf> = None;
    let mut ssh_host: Option<String> = None;
    let mut ssh_config: Option<PathBuf> = None;
    let mut remote_port = lrc_supervisor::config::DEFAULT_REMOTE_PORT;
    let mut local_port: Option<u16> = None;
    let mut install_autostart = false;
    let mut uninstall_autostart = false;
    let mut password: Option<String> = None;

    let mut it = argv.into_iter();
    while let Some(arg) = it.next() {
        let (name, inline) = match arg.split_once("=") {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (arg.clone(), None),
        };
        let mut take = |what: &str| -> Result<String, String> {
            if let Some(v) = inline.clone() {
                return Ok(v);
            }
            it.next().ok_or_else(|| format!("{what} 缺少取值"))
        };
        match name.as_str() {
            "-h" | "--help" => return Ok(None),
            "--password" => password = Some(take("--password")?),
            "--host-exe" => host_exe = Some(PathBuf::from(take("--host-exe")?)),
            "--listen" => cfg.listen = take("--listen")?,
            "--display" => {
                let v = take("--display")?;
                #[cfg(windows)]
                {
                    cfg.display = v
                        .parse()
                        .map_err(|_| String::from("--display 需要非负整数"))?;
                }
                #[cfg(not(windows))]
                {
                    if v.trim().is_empty() {
                        return Err(String::from("--display 不能为空（例如 :1）"));
                    }
                    cfg.display_name = v;
                }
            }
            #[cfg(not(windows))]
            "--monitor" => cfg.monitor = take("--monitor")?,
            #[cfg(not(windows))]
            "--region" => cfg.region = take("--region")?,
            #[cfg(not(windows))]
            "--video" => {
                let v = take("--video")?;
                match v.as_str() {
                    "off" | "auto" | "h264" => cfg.video = v,
                    other => {
                        return Err(format!("--video 只支持 off|auto|h264，收到 {other}"));
                    }
                }
            }
            #[cfg(not(windows))]
            "--video-bitrate" => {
                cfg.video_bitrate = take("--video-bitrate")?
                    .parse()
                    .map_err(|_| String::from("--video-bitrate 需要整数（bit/s）"))?;
            }
            #[cfg(not(windows))]
            "--video-max-fps" => {
                cfg.video_max_fps = take("--video-max-fps")?
                    .parse()
                    .map_err(|_| String::from("--video-max-fps 需要整数"))?;
            }
            #[cfg(not(windows))]
            "--systemd-unit" => cfg.systemd_unit = take("--systemd-unit")?,
            "--signal" => {
                let v = take("--signal")?;
                if !v.trim().is_empty() && v.parse::<std::net::SocketAddr>().is_err() {
                    return Err(format!("--signal 需要 IP:PORT（例如 118.24.79.47:7801），收到 {v}"));
                }
                cfg.signal = (!v.trim().is_empty()).then_some(v);
            }
            "--room" => {
                cfg.room = take("--room")?
                    .parse()
                    .map_err(|_| String::from("--room 需要非负整数"))?
            }
            "--p2p" => {
                let v = take("--p2p")?;
                match v.as_str() {
                    "auto" | "off" | "direct" | "relay" => cfg.p2p = v,
                    other => {
                        return Err(format!("--p2p 只支持 auto|off|direct|relay，收到 {other}"));
                    }
                }
            }
            "--peer-wait" => {
                cfg.peer_wait = take("--peer-wait")?
                    .parse()
                    .map_err(|_| String::from("--peer-wait 需要整数秒"))?
            }
            "--ipc-port" => {
                cfg.ipc_port = take("--ipc-port")?
                    .parse()
                    .map_err(|_| String::from("--ipc-port 需要 1..=65535"))?
            }
            "--no-supervise" => cfg.supervise_host = false,
            "--ssh-host" => ssh_host = Some(take("--ssh-host")?),
            "--ssh-config" => ssh_config = Some(PathBuf::from(take("--ssh-config")?)),
            "--remote-port" => {
                remote_port = take("--remote-port")?
                    .parse()
                    .map_err(|_| String::from("--remote-port 需要 1..=65535"))?
            }
            "--local-port" => {
                local_port = Some(
                    take("--local-port")?
                        .parse()
                        .map_err(|_| String::from("--local-port 需要 1..=65535"))?,
                )
            }
            "--install-autostart" => install_autostart = true,
            "--uninstall-autostart" => uninstall_autostart = true,
            other => return Err(format!("未知选项 {other}")),
        }
    }

    let password = password
        .or_else(|| std::env::var("LRC_PASSWORD").ok())
        .filter(|p| !p.is_empty())
        .ok_or_else(|| String::from("缺少 --password（或环境变量 LRC_PASSWORD）"))?;
    cfg.password = password;

    // 默认：host 可执行文件放在监督进程自己旁边
    if host_exe.is_none() {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                host_exe = Some(dir.join(lrc_supervisor::config::DEFAULT_HOST_EXE));
            }
        }
    }
    if let Some(p) = host_exe {
        cfg.host_exe = p;
    }

    let local_port = local_port.unwrap_or_else(|| {
        cfg.listen
            .rsplit_once(":")
            .and_then(|(_, p)| p.parse().ok())
            .unwrap_or(lrc_supervisor::config::DEFAULT_HOST_PORT)
    });
    if let Some(host) = ssh_host {
        cfg.tunnel = Some(TunnelConfig {
            ssh_host: host,
            remote_port,
            local_port,
            ssh_config,
        });
    }

    Ok(Some(Args {
        cfg,
        install_autostart,
        uninstall_autostart,
    }))
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match parse_args(argv) {
        Ok(Some(a)) => a,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("lrc-supervisord: {e}");
            eprintln!();
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };

    #[cfg(windows)]
    if args.uninstall_autostart {
        match lrc_supervisor::autostart::disable() {
            Ok(()) => log::info!("已取消登录自启动"),
            Err(e) => {
                eprintln!("取消自启动失败：{e}");
                return ExitCode::FAILURE;
            }
        }
    }
    #[cfg(not(windows))]
    if args.install_autostart || args.uninstall_autostart {
        // Linux 的自启动项是给 lrc-panel-linux 写的（Exec=面板 --hidden），
        // 把 lrc-supervisord 自己登记进去会被 --hidden 参数弄挂；由面板 UI 调
        // lrc_supervisor::autostart::enable 才是正确入口。
        eprintln!("Linux 请用 lrc-panel-linux 面板里的「开机自动启动」开关（写 XDG autostart），");
        eprintln!("lrc-supervisord 的 --install-autostart 只支持 Windows。");
        return ExitCode::from(2);
    }
    #[cfg(windows)]
    if args.install_autostart {
        let exe = std::env::current_exe().unwrap_or_else(|_| {
            PathBuf::from(if cfg!(windows) { "lrc-supervisord.exe" } else { "lrc-supervisord" })
        });
        let cfg_path = PathBuf::from("lrc-supervisor.cfg");
        match lrc_supervisor::autostart::enable(&exe, &cfg_path) {
            Ok(()) => log::info!("已登记登录自启动：{}", exe.display()),
            Err(e) => {
                eprintln!("登记自启动失败：{e}");
                return ExitCode::FAILURE;
            }
        }
    }

    let mut daemon = Daemon::new(args.cfg);
    match daemon.run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lrc-supervisord 失败：{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn defaults_are_sane() {
        let a = parse_args(argv(&["--password", "p"])).unwrap().unwrap();
        #[cfg(windows)]
        assert_eq!(a.cfg.listen, "127.0.0.1:7805");
        #[cfg(not(windows))]
        assert_eq!(a.cfg.listen, "127.0.0.1:7800");
        assert_eq!(a.cfg.ipc_port, 17899);
        assert!(a.cfg.tunnel.is_none());
        assert!(a.cfg.supervise_host);
    }

    #[test]
    fn tunnel_flags_build_config() {
        let a = parse_args(argv(&[
            "--password", "p", "--ssh-host", "yanfa2", "--remote-port", "17800",
            "--local-port", "7805",
        ]))
        .unwrap()
        .unwrap();
        let t = a.cfg.tunnel.expect("应启用隧道");
        assert_eq!(t.ssh_host, "yanfa2");
        assert_eq!(t.remote_port, 17800);
        assert_eq!(t.local_port, 7805);
    }

    #[test]
    fn missing_password_is_an_error() {
        assert!(parse_args(argv(&[])).is_err());
    }

    #[test]
    fn help_returns_none() {
        assert!(parse_args(argv(&["--help"])).unwrap().is_none());
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_display_and_video_flags_build_config() {
        let a = parse_args(argv(&[
            "--password", "p", "--display", ":1", "--monitor", "DP-1", "--region",
            "1920x1080+0+0", "--video", "h264", "--video-bitrate", "6000000",
            "--video-max-fps", "60", "--systemd-unit", "lrc-test.service",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(a.cfg.display_name, ":1");
        assert_eq!(a.cfg.monitor, "DP-1");
        assert_eq!(a.cfg.region, "1920x1080+0+0");
        assert_eq!(a.cfg.video, "h264");
        assert_eq!(a.cfg.video_bitrate, 6_000_000);
        assert_eq!(a.cfg.video_max_fps, 60);
        assert_eq!(a.cfg.systemd_unit, "lrc-test.service");
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_bad_video_mode_is_rejected() {
        assert!(parse_args(argv(&["--password", "p", "--video", "mpeg4"])).is_err());
        assert!(parse_args(argv(&["--password", "p", "--display", ""])).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_display_is_a_number() {
        let a = parse_args(argv(&["--password", "p", "--display", "2"]))
            .unwrap()
            .unwrap();
        assert_eq!(a.cfg.display, 2);
    }
}
