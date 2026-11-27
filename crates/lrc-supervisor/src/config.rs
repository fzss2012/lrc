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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// lrc-host 可执行文件
    pub host_exe: PathBuf,
    /// host 监听地址
    pub listen: String,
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
    /// 视频通道："off" | "auto" | "h264"
    #[cfg_attr(windows, allow(dead_code))]
    pub video: String,
    /// 视频通道码率（bit/s）
    #[cfg_attr(windows, allow(dead_code))]
    pub video_bitrate: u32,
    /// 视频通道最大帧率
    #[cfg_attr(windows, allow(dead_code))]
    pub video_max_fps: u32,
    /// 交给哪个 systemd 用户服务托管（Linux；空 = 面板直接拉起 host）
    #[cfg_attr(windows, allow(dead_code))]
    pub systemd_unit: String,
    /// P2P 信令/中继服务器（VPS 上的 lrc-relay，例如 "118.24.79.47:7801"）。
    /// 空 = 不启用 P2P（只走 TCP）；host 和 client 必须填同一个。
    pub signal: String,
    /// P2P 房间号（host/client 相同），默认 1。
    pub room: u32,
    /// P2P 模式："auto" | "off" | "direct" | "relay"（默认 auto）。
    pub p2p: String,
    /// P2P 模式下 host 等对端登记的秒数（Linux host 的 --peer-wait；
    /// Windows host 没有这个参数）。调小可以更快回退 TCP。
    #[cfg_attr(windows, allow(dead_code))]
    pub peer_wait: u32,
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

impl Config {
    pub fn ipc_addr(&self) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), self.ipc_port)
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

impl Default for Config {
    fn default() -> Self {
        Self {
            host_exe: PathBuf::from(DEFAULT_HOST_EXE),
            listen: format!("127.0.0.1:{DEFAULT_HOST_PORT}"),
            password: String::new(),
            display: 0,
            // yanfa2 这类开发机的 Xorg 通常在 :1；普通桌面是 :0。Linux 上真正生效的
            // 是配置文件里的 display=，这里只是给「不读配置文件的命令行模式」一个默认值。
            display_name: String::from(":0"),
            monitor: String::new(),
            region: String::new(),
            video: String::from("auto"),
            video_bitrate: 4_000_000,
            video_max_fps: 30,
            systemd_unit: String::from(DEFAULT_SYSTEMD_UNIT),
            signal: String::new(),
            room: 1,
            p2p: String::from("auto"),
            peer_wait: 60,
            supervise_host: true,
            tunnel: None,
            ipc_port: DEFAULT_IPC_PORT,
            probe_interval: Duration::from_secs(2),
            restart_backoff: Duration::from_secs(2),
        }
    }
}
