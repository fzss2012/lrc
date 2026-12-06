//! 监督进程的配置：纯数据 + 手写解析，方便单测，也方便以后接前端。
//!
//! 平台差异（默认端口、display 语义、host 可执行文件名、systemd 托管单元）都
//! 收敛在这里：Windows 面板沿用「display 序号 + lrc-host.exe」，Linux 用
//! 「X11 display 名 + lrc-host-linux」，并且可以选择交给 systemd 用户服务托管。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

/// 默认 IPC 地址：只绑回环，外部扫不到。
pub const DEFAULT_IPC_PORT: u16 = 17899;

/// 默认 host 监听端口（Windows 面板一直用 7805；Linux 被控端约定 7800）。
#[cfg(windows)]
pub const DEFAULT_HOST_PORT: u16 = 7805;
/// 默认 host 监听端口（Windows 面板一直用 7805；Linux 被控端约定 7800）。
#[cfg(not(windows))]
pub const DEFAULT_HOST_PORT: u16 = 7800;

/// 默认 host 可执行文件名（就在监督进程/面板旁边）。
#[cfg(windows)]
pub const DEFAULT_HOST_EXE: &str = "lrc-host.exe";
/// 默认 host 可执行文件名（就在监督进程/面板旁边）。
#[cfg(not(windows))]
pub const DEFAULT_HOST_EXE: &str = "lrc-host-linux";

/// 默认反向隧道远端端口。
pub const DEFAULT_REMOTE_PORT: u16 = 17800;

/// 默认交给这个 systemd 用户服务托管（Windows 没有 systemd，留空）。
#[cfg(windows)]
pub const DEFAULT_SYSTEMD_UNIT: &str = "";
/// 默认交给这个 systemd 用户服务托管（Windows 没有 systemd，留空）。
#[cfg(not(windows))]
pub const DEFAULT_SYSTEMD_UNIT: &str = "lrc-host-linux";

/// 默认 relay 房间号。
pub const DEFAULT_ROOM: u32 = 1;
/// 默认 host 视频码率（bit/s），与 lrc-host 的 --video-bitrate 默认值一致。
pub const DEFAULT_VIDEO_BITRATE: u32 = 4_000_000;
const LEGACY_VIDEO_FPS: u32 = 30;
const ACCOUNT_FPS: u32 = 60;

/// host 的 `--p2p` 取值（与 lrc-host 的 P2pMode 一一对应）。
pub const P2P_MODES: [&str; 4] = ["auto", "off", "direct", "relay"];
/// host 的 `--video` 取值（与 lrc-host 的 VideoChoice 一一对应）。
/// Linux 被控端只有 off/auto/h264（没有 hevc），所以按平台收敛可选值。
#[cfg(windows)]
pub const VIDEO_MODES: [&str; 4] = ["auto", "off", "hevc", "h264"];
/// host 的 `--video` 取值（与 lrc-host 的 VideoChoice 一一对应）。
/// Linux 被控端只有 off/auto/h264（没有 hevc），所以按平台收敛可选值。
#[cfg(not(windows))]
pub const VIDEO_MODES: [&str; 3] = ["auto", "off", "h264"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// lrc-host 可执行文件
    pub host_exe: PathBuf,
    /// host 监听地址
    pub listen: String,
    /// Explicit dialable addresses advertised by this computer in account mode.
    pub public_tcp: Option<String>,
    pub public_tunnel: Option<String>,
    /// 共享密码
    pub password: String,
    /// 采集的显示输出序号（Windows 语义；Linux 用 display_name）
    #[cfg_attr(not(windows), allow(dead_code))]
    pub display: usize,
    /// X11 display 名（Linux 语义，例如 ":1"；Windows 上留空）
    #[cfg_attr(windows, allow(dead_code))]
    pub display_name: String,
    /// 只推一台显示器时的 RandR 输出名（例如 "DP-1"；空 = 整张 X root）
    #[cfg_attr(windows, allow(dead_code))]
    pub monitor: String,
    /// 只推一块区域时的 "WxH+X+Y"（和 monitor 二选一）
    #[cfg_attr(windows, allow(dead_code))]
    pub region: String,
    /// 视频通道："off" | "auto" | "h264"（Windows 另有 "hevc"）
    pub video: String,
    /// 视频通道码率（bit/s）
    pub video_bitrate: u32,
    /// 设置后同时覆盖分块和视频的帧率目标。
    pub fps: Option<u32>,
    /// 视频通道最大帧率
    pub video_max_fps: u32,
    /// 交给哪个 systemd 用户服务托管（Linux；空 = 面板直接拉起 host）
    #[cfg_attr(windows, allow(dead_code))]
    pub systemd_unit: String,
    /// relay 信令地址（`IP:PORT`）；None = 不启用 P2P，只走 TCP/隧道
    pub signal: Option<String>,
    /// relay 房间号（host 与 client 必须一致）
    pub room: u32,
    /// host 的 `--p2p` 策略：auto | off | direct | relay
    pub p2p: String,
    /// P2P 模式下 host 等对端登记的秒数（Linux host 的 --peer-wait）。
    /// 调小可以更快回退 TCP。
    #[cfg_attr(windows, allow(dead_code))]
    pub peer_wait: u32,
    /// host 音频开关（WASAPI 回环 → Opus；仅 Windows 被控端）
    #[cfg_attr(not(windows), allow(dead_code))]
    pub audio: bool,
    /// 链路预算（bit/s）；0 = 关闭自适应（仅 Windows 被控端）
    #[cfg_attr(not(windows), allow(dead_code))]
    pub budget_bps: u32,
    /// 是否常驻（false = 只启动 host，不守）
    pub supervise_host: bool,
    /// 隧道配置；None = 不启用隧道
    pub tunnel: Option<TunnelConfig>,
    /// IPC 监听端口（固定 127.0.0.1）
    pub ipc_port: u16,
    /// 健康探测间隔
    pub probe_interval: Duration,
    /// 子进程异常退出后的重启退避起点
    pub restart_backoff: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelConfig {
    /// SSH 配置里的主机名（例如 yanfa2）
    pub ssh_host: String,
    /// 远端监听端口
    pub remote_port: u16,
    /// 本地被转发端口
    pub local_port: u16,
    /// 可选：ssh -F 指定的配置文件
    pub ssh_config: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            host_exe: PathBuf::from(DEFAULT_HOST_EXE),
            listen: format!("127.0.0.1:{DEFAULT_HOST_PORT}"),
            public_tcp: None,
            public_tunnel: None,
            password: String::new(),
            display: 0,
            // yanfa2 这类开发机的 Xorg 通常在 :1；普通桌面是 :0。Linux 上真正生效的
            // 是配置文件里的 display=，这里只是给「不读配置文件的命令行模式」一个默认值。
            display_name: String::from(":0"),
            monitor: String::new(),
            region: String::new(),
            video: String::from("auto"),
            video_bitrate: DEFAULT_VIDEO_BITRATE,
            fps: None,
            video_max_fps: LEGACY_VIDEO_FPS,
            systemd_unit: String::from(DEFAULT_SYSTEMD_UNIT),
            signal: None,
            room: DEFAULT_ROOM,
            p2p: String::from("auto"),
            peer_wait: 60,
            audio: true,
            budget_bps: 0,
            supervise_host: true,
            tunnel: None,
            ipc_port: DEFAULT_IPC_PORT,
            probe_interval: Duration::from_secs(2),
            restart_backoff: Duration::from_secs(2),
        }
    }
}

impl Config {
    pub fn ipc_addr(&self) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.ipc_port)
    }

    /// 是否启用 P2P/relay（给了 `--signal` 且 `--p2p` 不是 `off`）。
    pub fn p2p_enabled(&self) -> bool {
        self.signal.is_some() && self.p2p != "off"
    }

    /// 拼 host 的命令行参数（不含 exe 本身）。
    ///
    /// 单独抽出来是为了能单测：面板出来的 host 必须带上 relay / 视频 / 音频 /
    /// 预算这些开关，否则「命令行能用、面板不能用」（B2）。
    pub fn host_args(&self) -> Vec<String> {
        self.build_host_args(false)
    }

    pub fn managed_host_args(&self) -> Vec<String> {
        self.build_host_args(true)
    }

    fn build_host_args(&self, managed: bool) -> Vec<String> {
        let mut a: Vec<String> = vec![String::from("--listen"), self.listen.clone()];
        if managed {
            a.push(String::from("--managed"));
        } else {
            a.extend([String::from("--password"), self.password.clone()]);
        }

        #[cfg(windows)]
        {
            a.extend([String::from("--display"), self.display.to_string()]);
        }
        #[cfg(not(windows))]
        {
            a.extend([String::from("--display"), self.display_name.clone()]);
            // monitor / region 二选一，都空 = 整张 X root；host 自己也会拒绝两个都给的写法。
            if !self.monitor.trim().is_empty() {
                a.extend([String::from("--monitor"), self.monitor.clone()]);
            } else if !self.region.trim().is_empty() {
                a.extend([String::from("--region"), self.region.clone()]);
            }
        }

        let fps = self.fps.or(managed.then_some(ACCOUNT_FPS));
        if let Some(fps) = fps {
            a.extend([String::from("--fps"), fps.to_string()]);
        }
        // Existing templates wrote video_max_fps=30 even for default settings.
        // Apply the account default to those files while retaining other video caps.
        let video_fps = self.fps.unwrap_or_else(|| {
            if managed && self.video_max_fps == LEGACY_VIDEO_FPS {
                ACCOUNT_FPS
            } else {
                self.video_max_fps
            }
        });
        a.extend([
            String::from("--video"),
            self.video.clone(),
            String::from("--video-bitrate"),
            self.video_bitrate.to_string(),
            String::from("--video-max-fps"),
            video_fps.to_string(),
        ]);

        // 音频与链路预算目前只有 Windows 被控端支持。
        #[cfg(windows)]
        {
            a.extend([
                String::from("--audio"),
                String::from(if self.audio { "on" } else { "off" }),
            ]);
            if self.budget_bps > 0 {
                a.extend([String::from("--budget-bps"), self.budget_bps.to_string()]);
            }
        }

        // 面板的 SSH 隧道要把 VPS 端口转发到本机 host 端口；即使 --p2p direct
        // 正常不监听 TCP，也保留一个本机监听，隧道才有目标。
        #[cfg(not(windows))]
        if self.tunnel.is_some() {
            a.push(String::from("--tcp-listen"));
        }

        if let Some(sig) = self.signal.as_ref().filter(|s| !s.is_empty()) {
            // Windows 独立模式（非账号托管）暂时不下发 P2P：lrc-host 在等 peer 期间
            // 不 accept TCP，没有客户端时会长时间不可连；账号托管模式由监督器
            // 建链，不经过这段等待，所以照常下发。
            #[cfg(windows)]
            let allow_p2p = managed;
            #[cfg(not(windows))]
            let allow_p2p = true;
            if allow_p2p {
                a.extend([
                    String::from("--signal"),
                    sig.clone(),
                    String::from("--room"),
                    self.room.to_string(),
                    String::from("--p2p"),
                    self.p2p.clone(),
                ]);
                #[cfg(not(windows))]
                a.extend([String::from("--peer-wait"), self.peer_wait.to_string()]);
            }
        }

        a.push(String::from("--stats"));
        a
    }

    /// 应用层健康探测的目标：host 自己的监听端口。
    pub fn host_addr(&self) -> String {
        // listen 形如 127.0.0.1:7805 或 0.0.0.0:7805；探测时一律连回环。
        match self.listen.rsplit_once(':') {
            Some((_, port)) => format!("127.0.0.1:{port}"),
            None => format!("127.0.0.1:{}", DEFAULT_HOST_PORT),
        }
    }

    /// 给日志/状态展示用的 display 描述（Windows 是序号，Linux 是 X11 display 名）。
    pub fn display_desc(&self) -> String {
        #[cfg(windows)]
        {
            self.display.to_string()
        }
        #[cfg(not(windows))]
        {
            self.display_name.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config::default()
    }

    #[test]
    fn managed_args_carry_p2p_video_audio_and_budget() {
        let mut c = cfg();
        c.signal = Some(String::from("1.2.3.4:7801"));
        c.room = 9;
        c.p2p = String::from("relay");
        c.video = String::from("off");
        c.audio = false;
        c.budget_bps = 3_000_000;
        c.video_bitrate = 2_500_000;
        let args = c.managed_host_args();
        let joined = args.join(" ");
        assert!(args.contains(&String::from("--managed")), "{joined}");
        assert!(
            !joined.contains("--password"),
            "托管模式不该带密码: {joined}"
        );
        for need in [
            "--signal 1.2.3.4:7801",
            "--room 9",
            "--p2p relay",
            "--video off",
            "--fps 60",
            "--video-max-fps 60",
        ] {
            assert!(joined.contains(need), "缺少 {need}\n实际: {joined}");
        }
        assert!(joined.contains("--video-bitrate 2500000"), "{joined}");
        #[cfg(windows)]
        {
            assert!(joined.contains("--audio off"), "{joined}");
            assert!(joined.contains("--budget-bps 3000000"), "{joined}");
        }
    }

    #[test]
    fn standalone_args_include_password_and_stats() {
        let mut c = cfg();
        c.password = String::from("secret");
        let args = c.host_args();
        let joined = args.join(" ");
        assert!(joined.contains("--password secret"), "{joined}");
        assert_eq!(args.last().map(String::as_str), Some("--stats"));
        assert!(!joined.contains("--managed"), "{joined}");
        assert!(joined.contains("--video-max-fps 30"), "{joined}");
        assert!(!args.iter().any(|arg| arg == "--fps"), "{joined}");
    }

    #[test]
    fn explicit_frame_target_applies_to_both_encoding_modes() {
        let mut c = cfg();
        c.video_max_fps = 50;
        let managed = c.managed_host_args().join(" ");
        assert!(managed.contains("--fps 60"), "{managed}");
        assert!(managed.contains("--video-max-fps 50"), "{managed}");

        c.fps = Some(30);
        for args in [c.host_args(), c.managed_host_args()] {
            let joined = args.join(" ");
            assert!(joined.contains("--fps 30"), "{joined}");
            assert!(joined.contains("--video-max-fps 30"), "{joined}");
        }
    }

    #[test]
    fn no_signal_keeps_tcp_only_behaviour() {
        let joined = cfg().host_args().join(" ");
        assert!(!joined.contains("--signal"), "{joined}");
        assert!(!joined.contains("--room"), "{joined}");
        assert!(!joined.contains("--p2p"), "{joined}");
        assert!(!joined.contains("--budget-bps"), "0 预算不该传: {joined}");
    }

    #[cfg(windows)]
    #[test]
    fn standalone_windows_host_never_gets_p2p_but_managed_does() {
        let mut c = cfg();
        c.signal = Some(String::from("1.2.3.4:7801"));
        let joined = c.host_args().join(" ");
        assert!(!joined.contains("--signal"), "{joined}");
        assert!(!joined.contains("--p2p"), "{joined}");
        assert!(c.managed_host_args().join(" ").contains("--signal"));
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_standalone_host_carries_p2p_and_peer_wait() {
        let mut c = cfg();
        c.signal = Some(String::from("1.2.3.4:7801"));
        c.room = 7;
        c.p2p = String::from("relay");
        c.peer_wait = 9;
        let joined = c.host_args().join(" ");
        assert!(joined.contains("--signal 1.2.3.4:7801"), "{joined}");
        assert!(joined.contains("--room 7"), "{joined}");
        assert!(joined.contains("--p2p relay"), "{joined}");
        assert!(joined.contains("--peer-wait 9"), "{joined}");
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_args_use_display_name_and_prefer_monitor_over_region() {
        let mut c = cfg();
        c.display_name = String::from(":1");
        c.region = String::from("1920x1080+0+0");
        c.monitor = String::from("DP-1");
        c.video = String::from("h264");
        c.video_max_fps = 60;
        let joined = c.host_args().join(" ");
        assert!(joined.contains("--display :1"), "{joined}");
        assert!(joined.contains("--monitor DP-1"), "{joined}");
        assert!(!joined.contains("--region"), "monitor 优先: {joined}");
        assert!(joined.contains("--video-max-fps 60"), "{joined}");
    }

    #[test]
    fn host_addr_rewrites_wildcard_to_loopback() {
        let mut c = cfg();
        c.listen = String::from("0.0.0.0:7805");
        assert_eq!(c.host_addr(), "127.0.0.1:7805");
    }
}
