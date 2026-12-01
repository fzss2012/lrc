//! 监督进程的配置：纯数据 + 手写解析，方便单测，也方便以后接前端。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

/// 默认 IPC 地址：只绑回环，外部扫不到。
pub const DEFAULT_IPC_PORT: u16 = 17899;
/// 默认 host 监听端口。
pub const DEFAULT_HOST_PORT: u16 = 7805;
/// 默认反向隧道远端端口。
pub const DEFAULT_REMOTE_PORT: u16 = 17800;
/// 默认 relay 房间号。
pub const DEFAULT_ROOM: u32 = 1;
/// 默认 host 视频码率（bit/s），与 lrc-host 的 --video-bitrate 默认值一致。
pub const DEFAULT_VIDEO_BITRATE: u32 = 4_000_000;

/// host 的 `--p2p` 取值（与 lrc-host 的 P2pMode 一一对应）。
pub const P2P_MODES: [&str; 4] = ["auto", "off", "direct", "relay"];
/// host 的 `--video` 取值（与 lrc-host 的 VideoChoice 一一对应）。
pub const VIDEO_MODES: [&str; 4] = ["auto", "off", "hevc", "h264"];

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
    /// 采集的显示输出序号
    pub display: usize,
    /// 是否常驻（false = 只启动 host，不守）
    pub supervise_host: bool,
    /// 隧道配置；None = 不启用隧道
    pub tunnel: Option<TunnelConfig>,
    /// relay 信令地址（`IP:PORT`）；None = 不启用 P2P，只走 TCP/隧道
    pub signal: Option<String>,
    /// relay 房间号（host 与 client 必须一致）
    pub room: u32,
    /// host 的 `--p2p` 策略：auto | off | direct | relay
    pub p2p: String,
    /// host 的 `--video` 策略：auto | off | hevc | h264
    pub video: String,
    /// host 视频码率（bit/s）
    pub video_bitrate: u32,
    /// host 音频开关（WASAPI 回环 → Opus）
    pub audio: bool,
    /// 链路预算（bit/s）；0 = 关闭自适应
    pub budget_bps: u32,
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
            host_exe: PathBuf::from("lrc-host.exe"),
            listen: format!("127.0.0.1:{DEFAULT_HOST_PORT}"),
            public_tcp: None,
            public_tunnel: None,
            password: String::new(),
            display: 0,
            supervise_host: true,
            tunnel: None,
            signal: None,
            room: DEFAULT_ROOM,
            p2p: String::from("auto"),
            video: String::from("auto"),
            video_bitrate: DEFAULT_VIDEO_BITRATE,
            audio: true,
            budget_bps: 0,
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
        let mut a: Vec<String> = vec![
            String::from("--listen"),
            self.listen.clone(),
            String::from("--display"),
            self.display.to_string(),
            String::from("--stats"),
            String::from("--video"),
            self.video.clone(),
            String::from("--video-bitrate"),
            self.video_bitrate.to_string(),
            String::from("--audio"),
            String::from(if self.audio { "on" } else { "off" }),
        ];
        if managed {
            a.push("--managed".into());
        } else {
            a.extend(["--password".into(), self.password.clone()]);
        }
        if let Some(sig) = self.signal.as_ref().filter(|s| !s.is_empty()) {
            a.push(String::from("--signal"));
            a.push(sig.clone());
            a.push(String::from("--room"));
            a.push(self.room.to_string());
            a.push(String::from("--p2p"));
            a.push(self.p2p.clone());
        }
        if self.budget_bps > 0 {
            a.push(String::from("--budget-bps"));
            a.push(self.budget_bps.to_string());
        }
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
}
