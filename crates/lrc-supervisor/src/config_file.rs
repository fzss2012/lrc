//! 配置持久化：手写 key=value 文件（和 IPC 同一套格式，零依赖）。
//!
//! 位置：Windows 是 %APPDATA%\lrc\config.txt；Linux 是 XDG 配置目录
//! （$XDG_CONFIG_HOME/lrc，未设则 ~/.config/lrc）。第一次运行自动生成一个带
//! 注释的默认文件，用户改完重启面板即可生效。密码不写进命令行（不出现在进程
//! 列表里），Linux 上默认配置文件权限收紧到 0600。

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::config::{Config, TunnelConfig};

/// 配置文件名。
pub const FILE_NAME: &str = "config.txt";

/// 默认配置内容（面向普通用户的中文说明）。
///
/// Windows 模板保持产品化以来的内容一字不改：面板逻辑和用户预期都绑着它。
#[cfg(windows)]
pub const DEFAULT_TEMPLATE: &str = concat!(
    "# ============================================", "\n",
    "#  远程控制服务 - 设置", "\n",
    "#  改完请关掉程序再重新打开，设置才会生效", "\n",
    "# ============================================", "\n",
    "", "\n",
    "# 连接密码：对方连接时需要输入这个密码", "\n",
    "# 建议改成你自己记得住的密码，不要用默认的 1234", "\n",
    "password=1234", "\n",
    "", "\n",
    "# 本机端口，一般不用改", "\n",
    "listen_port=7805", "\n",
    "", "\n",
    "# 采集哪块屏幕（多显示器时：主屏填 0，第二块填 1）", "\n",
    "display=0", "\n",
    "", "\n",
    "# 远程中转服务器的 SSH 主机名", "\n",
    "# 也就是「对方通过哪台服务器找到这台电脑」", "\n",
    "# 不需要远程连接就留空", "\n",
    "ssh_host=yanfa2", "\n",
    "", "\n",
    "# SSH 配置文件路径", "\n",
    "# 留空 = 自动使用 ~/.ssh/config", "\n",
    "ssh_config=", "\n",
    "", "\n",
    "# 远程服务器上使用的端口，一般不用改", "\n",
    "remote_port=17800", "\n",
    "", "\n",
    "# P2P（UDP 直连/中继）：两端都填同一个信令服务器和房间号才会走 P2P", "\n",
    "# 留空 = 不启用，只走 TCP；服务器是 VPS 上的 lrc-relay", "\n",
    "signal=", "\n",
    "room=1", "\n",
    "p2p=auto", "\n",
    "", "\n",
    "# 程序内部通信用，不要修改", "\n",
    "ipc_port=17899", "\n",
);

/// 默认配置内容（Linux：X11 被控端 + 可选 systemd 用户服务托管）。
#[cfg(not(windows))]
pub const DEFAULT_TEMPLATE: &str = concat!(
    "# ============================================", "\n",
    "#  远程控制服务 - 设置（Linux 版）", "\n",
    "#  改完请关掉面板再重新打开，设置才会生效", "\n",
    "# ============================================", "\n",
    "", "\n",
    "# 连接密码：对方连你时要输入它", "\n",
    "# 建议改成自己记得住的，不要一直用默认的 1234", "\n",
    "password=1234", "\n",
    "", "\n",
    "# 本机监听端口，一般不用改", "\n",
    "listen_port=7800", "\n",
    "", "\n",
    "# X11 显示（图形界面的编号），一般桌面是 :0，多屏/远程登录可能是 :1", "\n",
    "display=:1", "\n",
    "", "\n",
    "# 只推一台显示器时填显示器名（用 xrandr 查看，例如 DP-1）", "\n",
    "# 留空 = 推整张 X root（双屏会被合成一张宽画面）", "\n",
    "monitor=", "\n",
    "", "\n",
    "# 也可以直接给一块区域，例如 1920x1080+0+0", "\n",
    "# 和 monitor 二选一（都填时以 monitor 为准；都留空 = 整屏）", "\n",
    "region=", "\n",
    "", "\n",
    "# 视频通道：off = 只用块模式；auto = 有可用编码器就用；h264 = 强制 H.264", "\n",
    "video=auto", "\n",
    "", "\n",
    "# 视频码率（bit/s，4000000 = 4 Mbps）和最大帧率", "\n",
    "video_bitrate=4000000", "\n",
    "video_max_fps=30", "\n",
    "", "\n",
    "# 远程中转服务器的 SSH 主机名（反向隧道的目标，和 Windows 版一样）", "\n",
    "# 不需要远程连接就留空（留空 = 不开反向隧道）", "\n",
    "ssh_host=", "\n",
    "", "\n",
    "# SSH 配置文件路径，留空 = 自动找 ~/.ssh/lrc-ssh-config 或 ~/.ssh/config", "\n",
    "ssh_config=", "\n",
    "", "\n",
    "# 远程服务器上使用的端口，一般不用改", "\n",
    "remote_port=17800", "\n",
    "", "\n",
    "# P2P（UDP 直连/中继）：两端都填同一个信令服务器和房间号才会走 P2P", "\n",
    "# 留空 = 不启用，只走 TCP；服务器是 VPS 上的 lrc-relay", "\n",
    "signal=", "\n",
    "room=1", "\n",
    "p2p=auto", "\n", "
",
    "# P2P 模式下 host 等对端登记的秒数；调小可以更快回退 TCP（等待期间不 accept）", "\n",
    "peer_wait=3", "\n",
    "", "\n",
    "# host 交给 systemd 用户服务托管时填服务名（例如 lrc-host-linux）", "\n",
    "# 填了就改为启停该 systemd 用户服务；留空 = 面板直接拉起 host", "\n",
    "systemd_unit=lrc-host-linux", "\n",
    "", "\n",
    "# 面板内部通信用，不要修改", "\n",
    "ipc_port=17899", "\n",
);

/// 自动找 ssh 配置文件：优先 lrc 专用配置，其次系统默认。
///
/// 用户在自己电脑上跑 ssh 时，配置文件名五花八门（config / lrc-ssh-config …），
/// 与其让用户去填绝对路径，不如按常见顺序试一遍。
fn detect_ssh_config() -> Option<PathBuf> {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    let ssh_dir = PathBuf::from(home).join(".ssh");
    for name in ["lrc-ssh-config", "config"] {
        let p = ssh_dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 取配置目录：
/// - Linux：$XDG_CONFIG_HOME/lrc（未设则 $HOME/.config/lrc）；
/// - Windows：%APPDATA%\lrc；
/// - 都拿不到时退回当前目录（老行为）。
pub fn config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("lrc");
        }
        PathBuf::from(".")
    }
    #[cfg(not(windows))]
    {
        if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(dir).join("lrc");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join(".config").join("lrc");
        }
        PathBuf::from(".")
    }
}

pub fn config_path() -> PathBuf {
    config_dir().join(FILE_NAME)
}

/// 读配置；文件不存在时创建默认模板并返回默认值。
pub fn load_or_create() -> Result<Config, String> {
    let path = config_path();
    if !path.exists() {
        create_default(&path)?;
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("读取配置 {} 失败: {e}", path.display()))?;
    parse(&text)
}

/// 创建默认配置文件（含注释）。
pub fn create_default(path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建配置目录 {} 失败: {e}", parent.display()))?;
    }
    std::fs::write(path, DEFAULT_TEMPLATE)
        .map_err(|e| format!("写默认配置 {} 失败: {e}", path.display()))?;
    // Linux 上配置文件里有明文密码，权限收紧到仅本人可读写（0600）。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("设置配置权限 {} 失败: {e}", path.display()))?;
    }
    Ok(())
}

fn parse_port(v: &str, line_no: usize, name: &str) -> Result<u16, String> {
    v.parse().map_err(|_| format!("第 {line_no} 行 {name} 非法"))
}

/// display 的平台语义不同：Windows 是数字序号，Linux 是 ":1" 这样的 X11 display 名。
fn set_display(cfg: &mut Config, v: &str, line_no: usize) -> Result<(), String> {
    #[cfg(windows)]
    {
        cfg.display = v
            .parse()
            .map_err(|_| format!("第 {line_no} 行 display 非法"))?;
    }
    #[cfg(not(windows))]
    {
        let _ = line_no;
        cfg.display_name = v.to_string();
    }
    Ok(())
}

/// 解析配置文本：跳过 # 注释和空行，key=value。
pub fn parse(text: &str) -> Result<Config, String> {
    let mut cfg = Config::default();
    let mut password = String::new();
    let mut ssh_host = String::new();
    let mut ssh_config = String::new();
    let mut listen_port = crate::config::DEFAULT_HOST_PORT;
    let mut remote_port = crate::config::DEFAULT_REMOTE_PORT;
    let mut ipc_port = crate::config::DEFAULT_IPC_PORT;

    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("#") {
            continue;
        }
        let Some((k, v)) = line.split_once("=") else {
            return Err(format!("第 {} 行不是 key=value: {line}", i + 1));
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "password" => password = v.to_string(),
            "listen_port" => listen_port = parse_port(v, i + 1, "listen_port")?,
            "remote_port" => remote_port = parse_port(v, i + 1, "remote_port")?,
            "ipc_port" => ipc_port = parse_port(v, i + 1, "ipc_port")?,
            "display" => set_display(&mut cfg, v, i + 1)?,
            "monitor" => cfg.monitor = v.to_string(),
            "region" => cfg.region = v.to_string(),
            "video" => match v {
                "off" | "auto" | "h264" => cfg.video = v.to_string(),
                _ => {
                    return Err(format!(
                        "第 {} 行 video 非法：只支持 off|auto|h264，收到 {v}",
                        i + 1
                    ))
                }
            },
            "video_bitrate" => {
                let n: u32 = v
                    .parse()
                    .map_err(|_| format!("第 {} 行 video_bitrate 非法", i + 1))?;
                if !(100_000..=100_000_000).contains(&n) {
                    return Err(format!(
                        "第 {} 行 video_bitrate 非法（应在 100000..=100000000）",
                        i + 1
                    ));
                }
                cfg.video_bitrate = n;
            }
            "video_max_fps" => {
                let n: u32 = v
                    .parse()
                    .map_err(|_| format!("第 {} 行 video_max_fps 非法", i + 1))?;
                if n == 0 || n > 240 {
                    return Err(format!(
                        "第 {} 行 video_max_fps 非法（应在 1..=240）",
                        i + 1
                    ));
                }
                cfg.video_max_fps = n;
            }
            "systemd_unit" => cfg.systemd_unit = v.to_string(),
            "signal" => {
                if !v.is_empty() && v.parse::<SocketAddr>().is_err() {
                    return Err(format!(
                        "第 {} 行 signal 非法：应形如 118.24.79.47:7801，收到 {v}",
                        i + 1
                    ));
                }
                cfg.signal = v.to_string();
            }
            "room" => {
                cfg.room = v
                    .parse()
                    .map_err(|_| format!("第 {} 行 room 非法（应为非负整数）", i + 1))?;
            }
            "p2p" => match v {
                "auto" | "off" | "direct" | "relay" => cfg.p2p = v.to_string(),
                _ => {
                    return Err(format!(
                        "第 {} 行 p2p 非法：只支持 auto|off|direct|relay，收到 {v}",
                        i + 1
                    ))
                }
            },
            "peer_wait" => {
                let n: u32 = v
                    .parse()
                    .map_err(|_| format!("第 {} 行 peer_wait 非法（应为秒数）", i + 1))?;
                if n > 600 {
                    return Err(format!("第 {} 行 peer_wait 非法（0..=600）", i + 1));
                }
                cfg.peer_wait = n;
            }
            "ssh_host" => ssh_host = v.to_string(),
            "ssh_config" => ssh_config = v.to_string(),
            other => return Err(format!("第 {} 行未知配置项 {other}", i + 1)),
        }
    }
    if password.is_empty() {
        return Err(String::from("配置里 password 不能为空"));
    }
    cfg.password = password;

    // 单 exe 模式下没有 --host-exe 参数：默认取面板/监督进程自己所在目录的 host。
    // 必须是绝对路径，否则 identify() 会拿相对路径去读、拿不到身份，
    // 面板上「版本状态」就永远显示「未知」，旧 exe 检测形同虚设。
    if cfg.host_exe == PathBuf::from(crate::config::DEFAULT_HOST_EXE) {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                cfg.host_exe = dir.join(crate::config::DEFAULT_HOST_EXE);
            }
        }
    }
    cfg.listen = format!("127.0.0.1:{listen_port}");
    cfg.ipc_port = ipc_port;

    if !ssh_host.is_empty() {
        // ssh_config 留空时自动探测：先找 lrc 专用配置，再退回系统默认。
        // 注意顺序：必须在这里（构造 tunnel 时）决定，不能提前——
        // 提前的话 tunnel 还是 None，探测永远不生效（踩过）。
        let resolved = if ssh_config.is_empty() {
            detect_ssh_config()
        } else {
            Some(PathBuf::from(&ssh_config))
        };
        cfg.tunnel = Some(TunnelConfig {
            ssh_host,
            remote_port,
            local_port: listen_port,
            ssh_config: resolved,
        });
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_into_defaults() {
        let cfg = parse(DEFAULT_TEMPLATE).expect("默认模板必须能解析");
        assert_eq!(cfg.password, "1234");
        assert_eq!(cfg.ipc_port, 17899);
        #[cfg(windows)]
        {
            assert_eq!(cfg.listen, "127.0.0.1:7805");
            let t = cfg.tunnel.expect("模板里有 ssh_host");
            assert_eq!(t.ssh_host, "yanfa2");
            assert_eq!(t.remote_port, 17800);
            assert_eq!(t.local_port, 7805);
        }
        #[cfg(not(windows))]
        {
            assert_eq!(cfg.listen, "127.0.0.1:7800");
            assert_eq!(cfg.display_name, ":1");
            assert_eq!(cfg.systemd_unit, "lrc-host-linux");
            assert!(cfg.tunnel.is_none(), "Linux 模板默认不开隧道");
            assert!(cfg.monitor.is_empty());
            assert!(cfg.region.is_empty());
            assert_eq!(cfg.video, "auto");
            assert_eq!(cfg.video_bitrate, 4_000_000);
            assert_eq!(cfg.video_max_fps, 30);
            assert_eq!(cfg.peer_wait, 3, "Linux 模板默认 peer_wait=3");
        }
        // 两个平台模板默认都不启用 P2P（signal 留空 = 只走 TCP）
        assert!(cfg.signal.is_empty(), "模板默认不启用 P2P");
        assert_eq!(cfg.room, 1);
        assert_eq!(cfg.p2p, "auto");
    }

    #[test]
    fn empty_ssh_host_disables_tunnel() {
        let text = "password=p\nssh_host=\n";
        let cfg = parse(text).unwrap();
        assert!(cfg.tunnel.is_none());
    }

    #[test]
    fn comments_and_blanks_are_ignored() {
        let text = "# hello\n\npassword=abc\n# tail\n";
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.password, "abc");
    }

    #[test]
    fn empty_ssh_config_gets_auto_detected() {
        // 本机有 ~/.ssh/lrc-ssh-config 或 ~/.ssh/config 时，留空应被自动填上
        let text = "password=p\nssh_host=yanfa2\nssh_config=\n";
        let cfg = parse(text).unwrap();
        let t = cfg.tunnel.expect("应启用隧道");
        // 探测不到时允许为 None（干净环境），但探测到了就必须真实存在
        if let Some(p) = t.ssh_config.as_ref() {
            assert!(!p.as_os_str().is_empty(), "不能是空路径");
            assert!(p.is_file(), "探测到的路径必须真实存在: {}", p.display());
        }
    }

    #[test]
    fn explicit_ssh_config_is_respected() {
        let text = "password=p\nssh_host=x\nssh_config=/tmp/custom_ssh\n";
        let cfg = parse(text).unwrap();
        assert_eq!(
            cfg.tunnel.unwrap().ssh_config,
            Some(PathBuf::from("/tmp/custom_ssh"))
        );
    }

    #[test]
    fn empty_password_is_rejected() {
        assert!(parse("password=\n").is_err());
    }

    #[test]
    fn unknown_key_is_rejected() {
        let err = parse("password=p\nbogus=1\n").unwrap_err();
        assert!(err.contains("未知配置项"), "{err}");
    }

    #[test]
    fn new_linux_keys_are_parsed() {
        let text = concat!(
            "password=p\n",
            "monitor=DP-1\n",
            "region=1920x1080+0+0\n",
            "video=h264\n",
            "video_bitrate=6000000\n",
            "video_max_fps=60\n",
            "systemd_unit=lrc-test.service\n",
        );
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.monitor, "DP-1");
        assert_eq!(cfg.region, "1920x1080+0+0");
        assert_eq!(cfg.video, "h264");
        assert_eq!(cfg.video_bitrate, 6_000_000);
        assert_eq!(cfg.video_max_fps, 60);
        assert_eq!(cfg.systemd_unit, "lrc-test.service");
    }

    #[test]
    fn empty_systemd_unit_means_direct_spawn() {
        let cfg = parse("password=p\nsystemd_unit=\n").unwrap();
        assert_eq!(cfg.systemd_unit, "");
    }

    #[test]
    fn invalid_new_values_are_rejected() {
        assert!(parse("password=p\nvideo=mpeg4\n").is_err());
        assert!(parse("password=p\nvideo_bitrate=abc\n").is_err());
        assert!(parse("password=p\nvideo_bitrate=0\n").is_err());
        assert!(parse("password=p\nvideo_max_fps=0\n").is_err());
        assert!(parse("password=p\nvideo_max_fps=999\n").is_err());
    }

    #[test]
    fn p2p_keys_are_parsed() {
        let text = concat!(
            "password=p
",
            "signal=118.24.79.47:7801
",
            "room=42
",
            "p2p=relay
",
            "peer_wait=5
",
        );
        let cfg = parse(text).unwrap();
        assert_eq!(cfg.signal, "118.24.79.47:7801");
        assert_eq!(cfg.room, 42);
        assert_eq!(cfg.p2p, "relay");
        assert_eq!(cfg.peer_wait, 5);
    }

    #[test]
    fn p2p_invalid_values_are_rejected() {
        assert!(parse("password=p
signal=not-an-addr
").is_err());
        assert!(parse("password=p
p2p=turbo
").is_err());
        assert!(parse("password=p
room=-1
").is_err());
        assert!(parse("password=p
peer_wait=9999
").is_err());
    }

    #[test]
    fn p2p_defaults_are_off() {
        let cfg = parse("password=p
").unwrap();
        assert!(cfg.signal.is_empty(), "默认不启用 P2P（只走 TCP）");
        assert_eq!(cfg.room, 1);
        assert_eq!(cfg.p2p, "auto");
        assert_eq!(cfg.peer_wait, 60);
    }

    #[cfg(windows)]
    #[test]
    fn windows_display_is_a_number() {
        let cfg = parse("password=p\ndisplay=1\n").unwrap();
        assert_eq!(cfg.display, 1);
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_display_is_a_string() {
        let cfg = parse("password=p\ndisplay=:0\n").unwrap();
        assert_eq!(cfg.display_name, ":0");
        assert_eq!(cfg.display, 0, "Linux 不再使用数字序号");
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_default_host_exe_sits_next_to_panel() {
        let cfg = parse("password=p\n").unwrap();
        assert!(cfg.host_exe.is_absolute(), "host_exe 必须是绝对路径");
        assert_eq!(
            cfg.host_exe.file_name().unwrap().to_string_lossy(),
            "lrc-host-linux"
        );
    }

    #[cfg(unix)]
    #[test]
    fn default_config_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("lrc-cfg-test-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.txt");
        create_default(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "含密码的默认配置必须只有本人可读写");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
