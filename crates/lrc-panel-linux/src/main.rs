//! lrc-panel-linux：Linux（X11）控制面板。
//!
//! 用法：
//!   lrc-panel-linux                  个人账号面板（关窗缩到后台）
//!   lrc-panel-linux --legacy         旧版密码与地址面板
//!   lrc-panel-linux --hidden         启动时先不显示窗口（自启动用）
//!   lrc-panel-linux --config         打开配置文件所在目录
//!   lrc-panel-linux --reset-config   删除配置，下次运行重建默认模板
//!   lrc-panel-linux --demo           演示模式（不连监督器，渲染假状态）
//!
//! 与 Windows 面板一致：面板进程内跑监督器，配置在 XDG 配置目录
//! （~/.config/lrc/config.txt），单实例，关窗不退出。

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("lrc-panel-linux 只支持 Linux（X11）");
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::process::ExitCode;
    use std::thread;
    use std::time::Duration;

    use lrc_supervisor::{config_file, ipc, Daemon};

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let argv: Vec<String> = std::env::args().skip(1).collect();

    // 安装脚本/文档用：把默认配置模板打到 stdout（不连 X、不建配置文件）。
    // 例：lrc-panel-linux --print-default-config > ~/.config/lrc/config.txt
    if argv.iter().any(|a| a == "--print-default-config") {
        print!("{}", config_file::DEFAULT_TEMPLATE);
        return ExitCode::SUCCESS;
    }

    // 验收/自动化用：把控件逻辑坐标打出来（脚本据此算点击位置），不连 X/监督器。
    if argv.iter().any(|a| a == "--dump-layout") {
        println!("window {} {}", lrc_panel_linux::panel::WINDOW_W, lrc_panel_linux::panel::WINDOW_H);
        for (name, r) in lrc_panel_linux::panel::layout_regions() {
            println!("{name} {:.0} {:.0} {:.0} {:.0}", r.x, r.y, r.w, r.h);
        }
        return ExitCode::SUCCESS;
    }

    if argv.iter().any(|a| a == "--reset-config") {
        let p = config_file::config_path();
        if p.exists() {
            if let Err(e) = std::fs::remove_file(&p) {
                eprintln!("删除配置失败: {e}");
                return ExitCode::FAILURE;
            }
        }
        println!("已删除配置 {}，下次运行会重建默认模板", p.display());
        return ExitCode::SUCCESS;
    }
    if argv.iter().any(|a| a == "--config") {
        let dir = config_file::config_dir();
        let _ = std::process::Command::new("xdg-open").arg(&dir).spawn();
        println!("配置目录: {}", dir.display());
        return ExitCode::SUCCESS;
    }
    let hidden = argv.iter().any(|a| a == "--hidden");
    let demo = argv.iter().any(|a| a == "--demo");

    // 0) 单实例：已有面板在跑就把它的窗口叫出来，然后退出。
    let sock = instance_socket_path();
    let listener = match bind_instance(&sock) {
        Ok(l) => l,
        Err(InstanceError::AlreadyRunning) => {
            println!("远程控制服务已在运行（已把窗口叫到前台）");
            return ExitCode::SUCCESS;
        }
        Err(InstanceError::Failed(e)) => {
            eprintln!("单实例初始化失败：{e}");
            return ExitCode::FAILURE;
        }
    };

    // 1) 配置（第一次自动生成带注释的模板）
    let cfg = if demo {
        lrc_supervisor::Config::default()
    } else {
        match config_file::load_or_create() {
            Ok(c) => c,
            Err(e) => {
                let p = config_file::config_path();
                eprintln!("配置有误：{e}");
                eprintln!("请编辑：{}", p.display());
                let _ = std::process::Command::new("xdg-open").arg(&p).spawn();
                return ExitCode::FAILURE;
            }
        }
    };
    if !demo && !argv.iter().any(|arg| arg == "--legacy") {
        let result = lrc_panel_linux::personal::run(cfg, hidden, listener);
        let _ = std::fs::remove_file(&sock);
        if let Err(e) = result {
            eprintln!("个人账号面板启动失败：{e}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    let ipc_addr = cfg.ipc_addr();

    // 2) 监督器：优先连已有实例；连不上就在本进程里起一个后台线程
    let mut owns_daemon = false;
    if !demo && ipc::call(ipc_addr, "ping", Duration::from_millis(600)).is_err() {
        owns_daemon = true;
        let daemon_cfg = cfg.clone();
        thread::Builder::new()
            .name("lrc-supervisor".to_string())
            .spawn(move || {
                let mut daemon = Daemon::new(daemon_cfg);
                if let Err(e) = daemon.run() {
                    log::error!("监督器退出：{e}");
                }
            })
            .expect("启动监督线程失败");
        for _ in 0..50 {
            if ipc::call(ipc_addr, "ping", Duration::from_millis(200)).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    // 3) UI
    let config_path = config_file::config_path();
    let result = lrc_panel_linux::app::run(lrc_panel_linux::app::AppOptions {
        ipc_addr,
        config_path,
        config: cfg,
        hidden,
        demo,
        owns_daemon,
        instance_listener: listener,
    });
    // 退出收尾：清理单实例 socket；UI 起不来时也要把本进程拉起的监督器停掉，
    // 否则 host 会变成孤儿进程占着端口。
    let _ = std::fs::remove_file(&sock);
    if result.is_err() && owns_daemon {
        // UI 起不来（例如没有 DISPLAY）时也要把监督器和 host 收干净
        lrc_panel_linux::app::shutdown_daemon(ipc_addr);
    }
    if let Err(e) = result {
        eprintln!("lrc-panel-linux 失败：{e}");
        return ExitCode::FAILURE;
    }
    return ExitCode::SUCCESS;

    // ---- 单实例 ----
    enum InstanceError {
        AlreadyRunning,
        Failed(String),
    }

    /// 单实例 socket 路径：优先 XDG_RUNTIME_DIR，回退 /tmp。
    fn instance_socket_path() -> std::path::PathBuf {
        let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| String::from("/tmp"));
        let user = std::env::var("USER").unwrap_or_else(|_| String::from("user"));
        std::path::PathBuf::from(dir).join(format!("lrc-panel-{user}.sock"))
    }

    /// 绑定单实例 socket；已存在实例时通知它显示窗口。
    fn bind_instance(path: &std::path::Path) -> Result<UnixListener, InstanceError> {
        match UnixListener::bind(path) {
            Ok(l) => {
                let _ = l.set_nonblocking(true);
                Ok(l)
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                // 已有实例：让它把窗口叫出来
                if let Ok(mut s) = UnixStream::connect(path) {
                    use std::io::Write;
                    let _ = s.write_all(b"show\n");
                    let _ = s.flush();
                    return Err(InstanceError::AlreadyRunning);
                }
                // 连不上 = 上次异常退出留下的死 socket
                let _ = std::fs::remove_file(path);
                match UnixListener::bind(path) {
                    Ok(l) => {
                        let _ = l.set_nonblocking(true);
                        Ok(l)
                    }
                    Err(e) => Err(InstanceError::Failed(e.to_string())),
                }
            }
            Err(e) => Err(InstanceError::Failed(e.to_string())),
        }
    }
}
