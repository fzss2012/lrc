//! 平台差异：进程/端口探测 + systemd 用户服务托管。
//!
//! daemon 的逻辑（接管、退避重启、systemd 托管）是跨平台一致的，只有
//! "怎么问操作系统"不一样，全部收敛在这里：
//! - Windows：沿用旧的 netstat / tasklist / powershell / taskkill（行为一字不变）；
//! - Linux：纯 /proc 实现（不引依赖、不调 ss/netstat），systemd 走 systemctl --user。
//!
//! 所有函数都允许失败并返回 Option / false / Err：监督进程不能因为一次查询失败就崩。

/// 一个 systemd 用户单元的状态快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitStatus {
    /// ActiveState == active
    pub active: bool,
    /// MainPID（0 / 空 = 没有主进程）
    pub pid: Option<u32>,
    /// SubState，例如 running / dead / failed
    pub sub: String,
}

#[cfg(windows)]
mod imp {
    use super::UnitStatus;
    use std::process::{Command, Stdio};

    /// 从 netstat -ano 里找监听某端口的 PID（接管外部已启动实例用）。
    pub fn find_pid_on_port(addr: &str) -> Option<u32> {
        let port = addr.rsplit(':').next()?;
        let out = Command::new("netstat").args(["-ano"]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if !line.contains("LISTENING") {
                continue;
            }
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 5 {
                continue;
            }
            let local = cols[1];
            if local.rsplit(':').next() == Some(port) {
                if let Ok(pid) = cols[4].parse::<u32>() {
                    return Some(pid);
                }
            }
        }
        None
    }

    /// PID 对应的进程是否还活着。
    pub fn pid_running(pid: u32) -> bool {
        let out = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
            Err(_) => false,
        }
    }

    /// 查某个 PID 的可执行文件路径（接管外部实例时用）。
    pub fn process_image_path(pid: u32) -> Option<String> {
        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!("(Get-Process -Id {pid} -ErrorAction SilentlyContinue).Path"),
            ])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    }

    pub fn kill_pid(pid: u32) {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// 某端口上是否存在 ESTABLISHED 连接（说明有客户端正连着）。
    pub fn port_has_established(addr: &str) -> bool {
        let Some(port) = addr.rsplit(':').next() else {
            return false;
        };
        let Ok(out) = Command::new("netstat").args(["-ano"]).output() else {
            return false;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if !line.contains("ESTABLISHED") {
                continue;
            }
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 4 {
                continue;
            }
            if cols[1].rsplit(':').next() == Some(port) {
                return true;
            }
        }
        false
    }

    pub fn systemd_unit_available(_unit: &str) -> bool {
        false
    }

    pub fn systemd_unit_status(_unit: &str) -> Option<UnitStatus> {
        None
    }

    pub fn systemd_unit_start(_unit: &str) -> Result<(), String> {
        Err(String::from("systemd 托管仅 Linux 支持"))
    }

    pub fn systemd_unit_stop(_unit: &str) -> Result<(), String> {
        Err(String::from("systemd 托管仅 Linux 支持"))
    }

    pub fn systemd_unit_restart(_unit: &str) -> Result<(), String> {
        Err(String::from("systemd 托管仅 Linux 支持"))
    }
}

#[cfg(not(windows))]
mod imp {
    use super::UnitStatus;
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::process::{Command, Stdio};

    /// /proc/net/tcp 里的 TCP_LISTEN。
    pub(crate) const TCP_LISTEN: u8 = 0x0A;
    /// /proc/net/tcp 里的 TCP_ESTABLISHED。
    pub(crate) const TCP_ESTABLISHED: u8 = 0x01;

    /// /proc/net/tcp{,6} 里的一行连接表项。
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct NetTcpEntry {
        pub local_ip: IpAddr,
        pub local_port: u16,
        pub state: u8,
        pub inode: u64,
    }

    /// 解析 /proc/net/tcp 或 /proc/net/tcp6 的文本（表头行自动跳过）。
    ///
    /// 行格式（空白分隔，inode 是第 10 个字段）：
    /// sl local_address rem_address st tx_queue:rx_queue tr:tm->when retrnsmt uid timeout inode ...
    /// local_address 是"小端 hex IP:hex 端口"，例如 0100007F:1E78 = 127.0.0.1:7800。
    pub(crate) fn parse_net_tcp(text: &str) -> Vec<NetTcpEntry> {
        let mut out = Vec::new();
        for line in text.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 10 {
                continue; // 表头 / 空行 / 残行
            }
            let Some((ip_hex, port_hex)) = cols[1].split_once(':') else {
                continue;
            };
            let Ok(local_port) = u16::from_str_radix(port_hex, 16) else {
                continue;
            };
            let Some(local_ip) = decode_proc_ip(ip_hex) else {
                continue;
            };
            let Ok(state) = u8::from_str_radix(cols[3], 16) else {
                continue;
            };
            let Ok(inode) = cols[9].parse::<u64>() else {
                continue;
            };
            out.push(NetTcpEntry {
                local_ip,
                local_port,
                state,
                inode,
            });
        }
        out
    }

    /// 还原 /proc 里的地址：IPv4 是一个小端 u32 的 8 位 hex；
    /// IPv6 是 4 个小端 u32 拼起来的 32 位 hex。
    fn decode_proc_ip(hex: &str) -> Option<IpAddr> {
        match hex.len() {
            8 => {
                let raw = u32::from_str_radix(hex, 16).ok()?;
                Some(IpAddr::V4(Ipv4Addr::from(raw.swap_bytes())))
            }
            32 => {
                let mut bytes = [0u8; 16];
                for (i, chunk) in hex.as_bytes().chunks(8).enumerate() {
                    let raw = u32::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
                    bytes[i * 4..i * 4 + 4].copy_from_slice(&raw.swap_bytes().to_be_bytes());
                }
                Some(IpAddr::V6(Ipv6Addr::from(bytes)))
            }
            _ => None,
        }
    }

    fn read_net_tcp() -> Vec<NetTcpEntry> {
        let mut out = Vec::new();
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            if let Ok(text) = fs::read_to_string(path) {
                out.extend(parse_net_tcp(&text));
            }
        }
        out
    }

    fn port_of(addr: &str) -> Option<u16> {
        addr.rsplit(':').next()?.trim().parse().ok()
    }

    /// 从 /proc 的 socket inode 反查持有它的进程 PID。
    fn find_pid_by_socket_inodes(inodes: &[u64]) -> Option<u32> {
        let want: Vec<String> = inodes.iter().map(|i| format!("socket:[{i}]")).collect();
        let proc_dir = fs::read_dir("/proc").ok()?;
        for entry in proc_dir.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let Ok(fd_dir) = fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            for fd in fd_dir.flatten() {
                let Ok(target) = fs::read_link(fd.path()) else {
                    continue;
                };
                let Some(target) = target.to_str() else {
                    continue;
                };
                if want.iter().any(|w| w == target) {
                    return Some(pid);
                }
            }
        }
        None
    }

    pub fn find_pid_on_port(addr: &str) -> Option<u32> {
        let Some(port) = port_of(addr) else {
            return None;
        };
        let inodes: Vec<u64> = read_net_tcp()
            .iter()
            .filter(|e| e.state == TCP_LISTEN && e.local_port == port && e.inode != 0)
            .map(|e| e.inode)
            .collect();
        if inodes.is_empty() {
            return None;
        }
        find_pid_by_socket_inodes(&inodes)
    }

    pub fn pid_running(pid: u32) -> bool {
        fs::metadata(format!("/proc/{pid}")).is_ok()
    }

    pub fn process_image_path(pid: u32) -> Option<String> {
        let p = fs::read_link(format!("/proc/{pid}/exe")).ok()?;
        let s = p.to_string_lossy();
        // 二进制被替换/删除后 readlink 会带 " (deleted)" 后缀，去掉它才是可比较的路径
        let s = s.strip_suffix(" (deleted)").unwrap_or(&s);
        Some(s.to_string())
    }

    pub fn kill_pid(pid: u32) {
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn port_has_established(addr: &str) -> bool {
        let Some(port) = port_of(addr) else {
            return false;
        };
        read_net_tcp()
            .iter()
            .any(|e| e.state == TCP_ESTABLISHED && e.local_port == port)
    }

    /// systemctl --user show 的输出（纯解析，便于单测）。
    #[derive(Debug, Clone, PartialEq, Eq, Default)]
    pub(crate) struct SystemdShow {
        pub load_state: String,
        pub active_state: String,
        pub sub_state: String,
        pub main_pid: Option<u32>,
    }

    /// 解析 systemctl --user show 的 key=value 输出。
    pub(crate) fn parse_systemd_show(text: &str) -> SystemdShow {
        let mut show = SystemdShow::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim();
            match k.trim() {
                "LoadState" => show.load_state = v.to_string(),
                "ActiveState" => show.active_state = v.to_string(),
                "SubState" => show.sub_state = v.to_string(),
                "MainPID" => show.main_pid = v.parse::<u32>().ok().filter(|p| *p != 0),
                _ => {}
            }
        }
        show
    }

    /// 把 show 输出映射成对外状态：只有 LoadState=loaded 的单元才算存在。
    pub(crate) fn unit_status_from_show(show: &SystemdShow) -> Option<UnitStatus> {
        if show.load_state != "loaded" {
            return None;
        }
        Some(UnitStatus {
            active: show.active_state == "active",
            pid: show.main_pid,
            sub: show.sub_state.clone(),
        })
    }

    fn systemctl_show(unit: &str) -> Option<SystemdShow> {
        let out = Command::new("systemctl")
            .args([
                "--user",
                "show",
                unit,
                "--property=LoadState,ActiveState,SubState,MainPID",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        // 单元不存在时 systemctl 仍可能返回 0（LoadState=not-found），所以按输出判断
        Some(parse_systemd_show(&text))
    }

    pub fn systemd_unit_status(unit: &str) -> Option<UnitStatus> {
        if unit.trim().is_empty() {
            return None;
        }
        unit_status_from_show(&systemctl_show(unit)?)
    }

    pub fn systemd_unit_available(unit: &str) -> bool {
        systemd_unit_status(unit).is_some()
    }

    fn systemctl_action(action: &str, unit: &str) -> Result<(), String> {
        let out = Command::new("systemctl")
            .args(["--user", action, unit])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| format!("调用 systemctl 失败: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if err.is_empty() {
            Err(format!(
                "systemctl --user {action} {unit} 退出码异常: {:?}",
                out.status.code()
            ))
        } else {
            Err(err)
        }
    }

    pub fn systemd_unit_start(unit: &str) -> Result<(), String> {
        systemctl_action("start", unit)
    }

    pub fn systemd_unit_stop(unit: &str) -> Result<(), String> {
        systemctl_action("stop", unit)
    }

    pub fn systemd_unit_restart(unit: &str) -> Result<(), String> {
        systemctl_action("restart", unit)
    }
}

pub use imp::{
    find_pid_on_port, kill_pid, pid_running, port_has_established, process_image_path,
    systemd_unit_available, systemd_unit_restart, systemd_unit_start, systemd_unit_status,
    systemd_unit_stop,
};

#[cfg(all(test, not(windows)))]
mod linux_tests {
    use super::imp::{
        parse_net_tcp, parse_systemd_show, unit_status_from_show, TCP_ESTABLISHED, TCP_LISTEN,
    };
    use super::*;
    use std::net::{IpAddr, TcpListener, TcpStream};

    #[test]
    fn parses_proc_net_tcp_sample() {
        // 第一行是表头；后两行分别是 LISTEN 和 ESTABLISHED（inode 在第 10 列）
        let text = concat!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
            "   0: 0100007F:1E78 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111111 1 0000000000000000 100 0 0 10 0\n",
            "   1: 0100007F:1E78 0100007F:C350 01 00000000:00000000 00:00000000 00000000  1000        0 222222 1 0000000000000000 20 4 30 10 -1\n",
        );
        let entries = parse_net_tcp(text);
        assert_eq!(entries.len(), 2, "{entries:?}");
        assert_eq!(entries[0].local_ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(entries[0].local_port, 0x1E78); // 7800
        assert_eq!(entries[0].state, TCP_LISTEN);
        assert_eq!(entries[0].inode, 111111);
        assert_eq!(entries[1].state, TCP_ESTABLISHED);
        assert_eq!(entries[1].inode, 222222);
    }

    #[test]
    fn parses_proc_net_tcp6_sample() {
        let text = concat!(
            "  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
            "  12: 00000000000000000000000000000000:0050 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 333333 1 0000000000000000 100 0 0 10 0\n",
        );
        let entries = parse_net_tcp(text);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].local_port, 80);
        assert!(matches!(entries[0].local_ip, IpAddr::V6(_)));
        assert_eq!(entries[0].state, TCP_LISTEN);
        assert_eq!(entries[0].inode, 333333);
    }

    #[test]
    fn find_pid_on_port_finds_our_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let addr = format!("127.0.0.1:{port}");
        assert_eq!(
            find_pid_on_port(&addr),
            Some(std::process::id()),
            "本进程的监听 socket 必须能反查到自己的 pid"
        );
        drop(listener);
    }

    #[test]
    fn pid_running_knows_itself() {
        assert!(pid_running(std::process::id()));
        assert!(!pid_running(u32::MAX), "不存在的 pid 不能算运行中");
    }

    #[test]
    fn process_image_path_of_self_is_some() {
        let p = process_image_path(std::process::id()).expect("本进程 exe 路径应该能读到");
        assert!(!p.is_empty());
        assert!(!p.ends_with(" (deleted)"), "应去掉 deleted 后缀: {p}");
    }

    #[test]
    fn port_has_established_sees_live_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        assert!(!port_has_established(&addr), "还没有连接时不能报 ESTABLISHED");
        let client = TcpStream::connect(&addr).unwrap();
        let (server, _) = listener.accept().unwrap();
        assert!(port_has_established(&addr), "有客户端连着时必须能看出来");
        drop(client);
        drop(server);
    }

    #[test]
    fn parses_systemctl_show_output() {
        let text = "MainPID=1794264\nLoadState=loaded\nActiveState=active\nSubState=running\n";
        let show = parse_systemd_show(text);
        assert_eq!(show.load_state, "loaded");
        assert_eq!(show.active_state, "active");
        assert_eq!(show.sub_state, "running");
        assert_eq!(show.main_pid, Some(1794264));
        let st = unit_status_from_show(&show).expect("loaded 单元应可用");
        assert!(st.active);
        assert_eq!(st.pid, Some(1794264));
        assert_eq!(st.sub, "running");
    }

    #[test]
    fn missing_unit_maps_to_none_and_stopped_unit_is_fine() {
        let not_found = "MainPID=0\nLoadState=not-found\nActiveState=inactive\nSubState=dead\n";
        assert!(
            unit_status_from_show(&parse_systemd_show(not_found)).is_none(),
            "not-found 不能算可用"
        );
        let stopped = "MainPID=0\nLoadState=loaded\nActiveState=inactive\nSubState=dead\n";
        let st = unit_status_from_show(&parse_systemd_show(stopped)).expect("loaded 应可用");
        assert!(!st.active);
        assert_eq!(st.pid, None, "MainPID=0 应对应 None");
        assert_eq!(st.sub, "dead");
    }

    #[test]
    fn empty_or_fake_unit_is_not_available() {
        assert!(!systemd_unit_available(""));
        assert!(!systemd_unit_available("   "));
        assert!(systemd_unit_status("lrc-supervisor-definitely-missing-xyz.service").is_none());
    }
}
