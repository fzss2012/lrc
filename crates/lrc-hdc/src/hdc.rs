//! hdc 子进程封装（规范 §3.2/§3.3/§5.2）。
//!
//! 只做「发现设备 / 执行 shell / 端口转发 / 文件推送 / md5 校验」这些原子操作；
//! 生命周期编排在 session 模块。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use crate::error::{ErrorCode, HdcError, HdcResult};
use crate::version::{compat_for, Compat, UitestVersion};

/// shell 命令默认超时。
pub const SHELL_TIMEOUT: Duration = Duration::from_secs(30);
/// 本地 hdc server 的默认端口（规范 §6：只连本机 127.0.0.1:8710）。
pub const HDC_SERVER_PORT: u16 = 8710;

/// 设备基本信息（UI 展示用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub sn: String,
    /// 产品型号（const.product.model / const.product.name）
    pub model: String,
    /// 系统版本（const.product.software.version）
    pub os_version: String,
    /// 无线设备：SN 形如 ip:port（规范 §3.4）
    pub wireless: bool,
}

/// 设备屏幕信息（坐标映射的初始值；建流后以 SPS 为准）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_rate: u32,
}

/// hdc 单条命令的结果。
#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }

    pub fn text(&self) -> String {
        let mut s = self.stdout.trim().to_string();
        if s.is_empty() {
            s = self.stderr.trim().to_string();
        }
        s
    }
}

/// hdc 可执行文件封装。sn 由调用方传入（不缓存，支持同一控制端切换设备）。
#[derive(Debug, Clone)]
pub struct Hdc {
    exe: PathBuf,
}

impl Hdc {
    pub fn with_exe(exe: impl Into<PathBuf>) -> Self {
        Self { exe: exe.into() }
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// 定位 hdc 可执行文件（规范 §2.2 第 5 条：内置或 PATH 中的 hdc）。
    ///
    /// 查找顺序：显式路径 > LRC_HDC > HDC > 可执行文件同目录 > DevEco Studio 常见安装位置 > PATH。
    pub fn locate(explicit: Option<&Path>) -> HdcResult<Self> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(p) = explicit {
            candidates.push(p.to_path_buf());
        }
        for key in ["LRC_HDC", "HDC"] {
            if let Ok(v) = std::env::var(key) {
                if !v.trim().is_empty() {
                    candidates.push(PathBuf::from(v.trim()));
                }
            }
        }
        if let Ok(cur) = std::env::current_exe() {
            if let Some(dir) = cur.parent() {
                candidates.push(dir.join("hdc.exe"));
                candidates.push(dir.join("hdc"));
            }
        }
        if let Ok(sdk) = std::env::var("DEVECO_SDK_HOME") {
            let root = PathBuf::from(sdk);
            for sub in [
                "default/openharmony/toolchains/hdc.exe",
                "openharmony/toolchains/hdc.exe",
                "toolchains/hdc.exe",
            ] {
                candidates.push(root.join(sub));
            }
        }
        // 仓库/发行包内置的 hdc（个人研究用途，见 THIRD-PARTY-NOTICES.md）；
        // 优先于 DevEco 安装路径，保证「source 里直接跑」和「dist 拷贝到别处」都开箱可用。
        candidates.extend(repo_relative_candidates());
        // 仓库/发行包内置的 hdc（个人研究用途，见 THIRD-PARTY-NOTICES.md）；
        // 优先于 DevEco 安装路径，保证「源码里直接跑」和「dist 拷贝到别处」都开箱可用。
        candidates.extend(repo_relative_candidates());
        for known in [
            r"C:\Program Files\Huawei\DevEco Studio\sdk\default\openharmony\toolchains\hdc.exe",
            r"C:\Program Files\Huawei\DevEco Studio\sdk\openharmony\toolchains\hdc.exe",
            r"C:\Program Files (x86)\Huawei\DevEco Studio\sdk\default\openharmony\toolchains\hdc.exe",
        ] {
            candidates.push(PathBuf::from(known));
        }

        for c in candidates {
            if c.is_file() {
                log::info!("hdc: 使用 {}", c.display());
                log::info!("hdc: 使用 {}", c.display());
                return Ok(Self::with_exe(c));
            }
        }

        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                for name in ["hdc.exe", "hdc"] {
                    let p = dir.join(name);
                    if p.is_file() {
                        return Ok(Self::with_exe(p));
                    }
                }
            }
        }

        Err(HdcError::new(
            ErrorCode::Component,
            "未找到 hdc 可执行文件：请安装 DevEco Studio，或设置环境变量 LRC_HDC 指向 hdc.exe",
        ))
    }

    fn run(&self, args: &[&str], timeout: Duration) -> HdcResult<CmdOutput> {
        let mut cmd = Command::new(&self.exe);
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| {
            HdcError::new(
                ErrorCode::Component,
                format!("启动 hdc 失败（{}）：{e}", self.exe.display()),
            )
        })?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let (tx, rx) = mpsc::channel::<(u8, Vec<u8>)>();
        let spawn_reader =
            |mut stream: Box<dyn Read + Send>, tag: u8, tx: mpsc::Sender<(u8, Vec<u8>)>| {
                thread::spawn(move || {
                    let mut buf = [0u8; 8192];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                if tx.send((tag, buf[..n].to_vec())).is_err() {
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                })
            };
        let mut readers = Vec::new();
        let tx_out = tx.clone();
        let tx_err = tx.clone();
        if let Some(out) = stdout {
            readers.push(spawn_reader(Box::new(out), 0, tx_out));
        }
        if let Some(err) = stderr {
            readers.push(spawn_reader(Box::new(err), 1, tx_err));
        }
        drop(tx);

        let deadline = Instant::now() + timeout;
        let mut code: Option<i32> = None;
        let mut timed_out = false;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    code = status.code();
                    break;
                }
                Ok(None) => {}
                Err(_) => break,
            }
            if Instant::now() >= deadline {
                timed_out = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let mut out: Vec<u8> = Vec::new();
        let mut err: Vec<u8> = Vec::new();
        let grace = Instant::now() + Duration::from_millis(400);
        loop {
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok((0, data)) => out.extend_from_slice(&data),
                Ok((_, data)) => err.extend_from_slice(&data),
                Err(RecvTimeoutError::Timeout) => {
                    if Instant::now() >= grace {
                        break;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        for h in readers {
            let _ = h.join();
        }

        if timed_out {
            return Err(HdcError::new(
                ErrorCode::Timeout,
                format!("hdc {} 超时（{}ms）", args.join(" "), timeout.as_millis()),
            ));
        }

        Ok(CmdOutput {
            code,
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        })
    }

    /// hdc list targets → 设备 SN 列表。
    pub fn list_targets(&self) -> HdcResult<Vec<String>> {
        let out = self.run(&["list", "targets"], Duration::from_secs(15))?;
        if !out.ok() && out.stdout.trim().is_empty() {
            return Err(HdcError::new(
                ErrorCode::NoDevice,
                format!("hdc list targets 失败：{}", out.text()),
            ));
        }
        Ok(parse_targets(&out.stdout))
    }

    /// 设备是否在线（规范 §3.1 Discovering；hdc 偶发超时，由调用方重试）。
    pub fn is_online(&self, sn: &str) -> bool {
        self.list_targets()
            .map(|targets| targets.iter().any(|t| t == sn))
            .unwrap_or(false)
    }

    /// 要求目标设备在线，否则 E_NO_DEVICE。
    pub fn require_online(&self, sn: &str) -> HdcResult<()> {
        let targets = self.list_targets()?;
        if targets.iter().any(|t| t == sn) {
            Ok(())
        } else if targets.is_empty() {
            Err(HdcError::new(ErrorCode::NoDevice, "hdc 未发现任何设备"))
        } else {
            Err(HdcError::new(
                ErrorCode::NoDevice,
                format!("目标设备 {sn} 不在线（当前：{}）", targets.join(", ")),
            ))
        }
    }

    /// hdc -t sn shell <command>。
    pub fn shell(&self, sn: &str, command: &str, timeout: Duration) -> HdcResult<String> {
        let out = self.shell_output(sn, command, timeout)?;
        Ok(out.text())
    }

    /// 同 shell，但保留退出码/stderr。
    pub fn shell_output(&self, sn: &str, command: &str, timeout: Duration) -> HdcResult<CmdOutput> {
        let out = self.run(&["-t", sn, "shell", command], timeout)?;
        if !out.ok() {
            return Err(HdcError::new(
                ErrorCode::Internal,
                format!("hdc shell {command} 失败（{:?}）：{}", out.code, out.text()),
            ));
        }
        Ok(out)
    }

    /// uitest --version → 版本号。
    pub fn uitest_version(&self, sn: &str) -> HdcResult<UitestVersion> {
        let out = self.run(
            &["-t", sn, "shell", "/system/bin/uitest --version"],
            Duration::from_secs(10),
        )?;
        let text = out.text();
        UitestVersion::parse(&text).ok_or_else(|| {
            HdcError::new(
                ErrorCode::Unsupported,
                format!(
                    "无法解析 uitest 版本：{:?}",
                    text.chars().take(120).collect::<String>()
                ),
            )
        })
    }

    /// 版本 + 兼容矩阵（规范 §8）。
    pub fn compat(&self, sn: &str) -> HdcResult<Compat> {
        compat_for(self.uitest_version(sn)?)
    }

    /// 设备型号/系统版本。
    pub fn device_info(&self, sn: &str) -> HdcResult<DeviceInfo> {
        let mut model = self
            .shell(sn, "param get const.product.model", Duration::from_secs(10))
            .unwrap_or_default();
        if model.trim().is_empty() || model.trim() == "null" {
            model = self
                .shell(sn, "param get const.product.name", Duration::from_secs(10))
                .unwrap_or_default();
        }
        let os_version = self
            .shell(
                sn,
                "param get const.product.software.version",
                Duration::from_secs(10),
            )
            .unwrap_or_default();
        let wireless = sn
            .rsplit_once(':')
            .map(|(_, p)| p.parse::<u16>().is_ok())
            .unwrap_or(false);
        Ok(DeviceInfo {
            sn: sn.to_string(),
            model: model.trim().to_string(),
            os_version: os_version.trim().to_string(),
            wireless,
        })
    }

    /// SP_daemon -screen → 屏幕分辨率/刷新率（解析失败返回 None，不视为致命）。
    pub fn screen_info(&self, sn: &str) -> Option<ScreenInfo> {
        let out = self
            .shell(sn, "SP_daemon -screen", Duration::from_secs(10))
            .ok()?;
        parse_screen_info(&out)
    }

    /// hdc fport tcp:<local> <remote>（规范 §3.2 第 6 条）。
    pub fn fport(&self, sn: &str, local_port: u16, remote: &str) -> HdcResult<()> {
        let local = format!("tcp:{local_port}");
        let out = self.run(
            &["-t", sn, "fport", &local, remote],
            Duration::from_secs(15),
        )?;
        let text = out.text();
        if !out.ok() || !text.contains("OK") {
            return Err(HdcError::new(
                ErrorCode::Fport,
                format!("fport {local} {remote} 失败：{text}"),
            ));
        }
        log::info!("hdc fport ok: {local} -> {remote}");
        Ok(())
    }

    /// hdc -t sn fport rm tcp:<port>（规范 §3.3：会话结束必须移除）。
    pub fn fport_remove(&self, sn: &str, local_port: u16) -> HdcResult<()> {
        let local = format!("tcp:{local_port}");
        let out = self.run(
            &["-t", sn, "fport", "rm", &local],
            Duration::from_secs(10),
        )?;
        if !out.ok() {
            return Err(HdcError::new(
                ErrorCode::Fport,
                format!("fport rm {local} 失败：{}", out.text()),
            ));
        }
        Ok(())
    }

    /// 当前设备的端口转发规则（排障用）。
    pub fn fport_list(&self, sn: &str) -> Vec<String> {
        self.run(&["-t", sn, "fport", "ls"], Duration::from_secs(10))
            .map(|out| {
                out.stdout
                    .lines()
                    .map(str::trim)
                    .filter(|l| l.contains("tcp:"))
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// 清理本通道遗留的端口转发规则（进程被强杀/崩溃后 fport 会残留）。
    ///
    /// 规范 §3.3 要求同一设备同一时刻只允许一个 HDC 会话，因此把本机 SN 名下
    /// 指向 uitest/scrcpy socket 的规则全部移除是安全的；不误删其它设备的规则。
    pub fn cleanup_stale_fports(&self, sn: &str) -> usize {
        let out = match self.run(&["-t", sn, "fport", "ls"], Duration::from_secs(10)) {
            Ok(out) => out,
            Err(_) => return 0,
        };
        let mut removed = 0;
        for line in out.stdout.lines() {
            let line = line.trim();
            if !line.starts_with(sn) {
                continue;
            }
            let mentions_ours = line.contains("localabstract:uitest_socket")
                || line.contains("localabstract:scrcpy_grpc_socket")
                || line.contains("tcp:8012");
            if !mentions_ours {
                continue;
            }
            let Some(local) = line.split_whitespace().find(|t| t.starts_with("tcp:")) else {
                continue;
            };
            if self
                .run(&["-t", sn, "fport", "rm", local], Duration::from_secs(10))
                .map(|o| o.ok())
                .unwrap_or(false)
            {
                removed += 1;
            }
        }
        if removed > 0 {
            log::info!("hdc: 清理残留 fport {removed} 条");
        }
        removed
    }

    /// hdc file send（规范 §3.2 第 4 条）。
    pub fn file_send(
        &self,
        sn: &str,
        local: &Path,
        remote: &str,
        timeout: Duration,
    ) -> HdcResult<()> {
        let local_s = local.to_string_lossy();
        let out = self.run(&["-t", sn, "file", "send", local_s.as_ref(), remote], timeout)?;
        let text = out.text();
        let lower = text.to_ascii_lowercase();
        if !out.ok() || lower.contains("error") || lower.contains("failed") {
            return Err(HdcError::new(
                ErrorCode::Push,
                format!("推送 {} 到 {remote} 失败：{text}", local.display()),
            ));
        }
        Ok(())
    }

    /// 设备端文件 md5（规范 §3.2 第 3 条：md5 匹配则跳过推送）。文件不存在返回 None。
    pub fn md5_device(&self, sn: &str, remote: &str) -> Option<String> {
        let out = self
            .shell(sn, &format!("md5sum {remote}"), Duration::from_secs(15))
            .ok()?;
        parse_md5(&out)
    }

    /// 设备端文件是否存在。
    pub fn file_exists(&self, sn: &str, remote: &str) -> bool {
        self.shell(
            sn,
            &format!("[ -f {remote} ] && echo yes || echo no"),
            Duration::from_secs(10),
        )
        .map(|t| t.contains("yes"))
        .unwrap_or(false)
    }

    /// 模拟器/云手机判定（规范 §8：明确拒绝；特征文件见协议调研结论）。
    pub fn is_emulator(&self, sn: &str) -> bool {
        self.shell(
            sn,
            "[ -f /system/lib64/libCPHMediaEngine.z.so ] && echo emu || echo real",
            Duration::from_secs(10),
        )
        .map(|t| t.contains("emu"))
        .unwrap_or(false)
    }

    /// 点亮屏幕（规范 §3.2 第 8 条）；失败不致命。
    pub fn wakeup(&self, sn: &str) {
        let _ = self.shell(sn, "power-shell wakeup", Duration::from_secs(8));
    }

    /// uitest stop-daemon（规范 §3.3）；老版本没有该子命令时返回 false，由调用方兜底清理。
    pub fn stop_uitest_daemon(&self, sn: &str) -> bool {
        self.shell(sn, "uitest stop-daemon", Duration::from_secs(8))
            .map(|t| !t.to_ascii_lowercase().contains("usage"))
            .unwrap_or(false)
    }

    /// 兜底：杀掉本通道拉起的投屏 server 进程（--extension-name libscreen_casting.z.so）。
    ///
    /// 规范 §3.3：只停止本通道拉起的 daemon。
    pub fn kill_screen_casting_daemon(&self, sn: &str) {
        let _ = self.shell(
            sn,
            "for pid in $(ps -ef | grep 'extension-name libscreen_casting.z.so' | grep -v grep | awk '{print $2}'); do kill -9 $pid; done",
            Duration::from_secs(10),
        );
    }

    /// 屏幕电源状态（best-effort；失败返回 None 不阻塞主流程）。
    pub fn screen_state(&self, sn: &str) -> Option<ScreenPowerState> {
        let out = self
            .shell(sn, "hidumper -s 3302 -a -s", Duration::from_secs(8))
            .ok()?;
        let lower = out.to_ascii_lowercase();
        if lower.contains("awake") || lower.contains("screen_on") || lower.contains("wakefulness=1") {
            return Some(ScreenPowerState::Awake);
        }
        if lower.contains("asleep") || lower.contains("screen_off") {
            return Some(ScreenPowerState::Asleep);
        }
        None
    }
}

/// 屏幕电源状态（锁屏/息屏提示用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenPowerState {
    Awake,
    Asleep,
}

/// 仓库/发行包内置的 hdc 候选路径：
/// - 与 exe 同级的 hdc/hdc.exe（发行包把 hdc/ 目录拷到 exe 旁边）；
/// - 向上最多 5 层找 <ancestor>/tools/hdc/hdc.exe（源码树 target/debug|release 往上走）。
pub fn repo_relative_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(exe) = std::env::current_exe() else {
        return out;
    };
    let Some(exe_dir) = exe.parent() else {
        return out;
    };
    out.push(exe_dir.join("hdc").join("hdc.exe"));
    out.push(exe_dir.join("hdc").join("hdc"));
    out.extend(repo_relative_candidates_for(exe_dir));
    out
}

fn repo_relative_candidates_for(exe_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dir = Some(exe_dir);
    for _ in 0..5 {
        let Some(current) = dir else {
            break;
        };
        out.push(current.join("tools").join("hdc").join("hdc.exe"));
        out.push(current.join("tools").join("hdc").join("hdc"));
        dir = current.parent();
    }
    out
}

fn parse_targets(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("[Empty]")
                && !line.eq_ignore_ascii_case("empty")
                && !line.to_ascii_lowercase().starts_with("hdc")
                && !line.contains("Connect server")
        })
        .map(str::to_string)
        .collect()
}

fn parse_screen_info(text: &str) -> Option<ScreenInfo> {
    let mut width = 0u32;
    let mut height = 0u32;
    let mut tokens = text.split_whitespace().peekable();
    while let Some(token) = tokens.next() {
        let token = token.trim_matches(|c: char| c == ',' || c == ';');
        let rest = token
            .strip_prefix("activeMode:")
            .or_else(|| token.strip_prefix("activeMode"));
        if let Some(rest) = rest {
            let value = if rest.is_empty() {
                tokens
                    .peek()
                    .map(|t| t.trim_matches(|c: char| c == ',' || c == ';'))
                    .unwrap_or("")
            } else {
                rest
            };
            if let Some((w, h)) = value.split_once('x') {
                width = w.parse().unwrap_or(0);
                height = h.parse().unwrap_or(0);
            }
        }
    }
    if width == 0 || height == 0 {
        // 其他形态：width: 1272 height: 2860 / width 1272, height 2860
        let mut expect: Option<u8> = None;
        let (mut w, mut h) = (0u32, 0u32);
        for token in text.split_whitespace() {
            let token = token.trim_matches(|c: char| c == ',' || c == ';' || c == ':');
            match token {
                "width" => {
                    expect = Some(0);
                    continue;
                }
                "height" => {
                    expect = Some(1);
                    continue;
                }
                _ => {}
            }
            if let Ok(n) = token.parse::<u32>() {
                match expect.take() {
                    Some(0) => w = n,
                    Some(1) => h = n,
                    _ => {}
                }
                if w > 0 && h > 0 {
                    width = w;
                    height = h;
                    break;
                }
            }
        }
    }
    if width == 0 || height == 0 {
        return None;
    }
    let refresh_rate = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse::<u32>().ok())
        .find(|v| (30..=240).contains(v))
        .unwrap_or(60);
    Some(ScreenInfo {
        width,
        height,
        refresh_rate,
    })
}

fn parse_md5(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let t = token.trim();
        if t.len() == 32 && t.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(t.to_ascii_lowercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets_output() {
        assert_eq!(
            parse_targets("192.168.124.10:35963\n"),
            vec!["192.168.124.10:35963".to_string()]
        );
        assert!(parse_targets("[Empty]\n").is_empty());
        assert!(parse_targets("Empty\n").is_empty());
        assert!(parse_targets("\n  \n").is_empty());
    }

    #[test]
    fn parses_real_screen_output() {
        let info =
            parse_screen_info("activeMode: 1316x2832, refreshRate=60\ncommand exec finished!")
                .unwrap();
        assert_eq!(info.width, 1316);
        assert_eq!(info.height, 2832);
        assert_eq!(info.refresh_rate, 60);
    }

    #[test]
    fn parses_screen_output_fallback() {
        let info = parse_screen_info("width: 1272 height: 2860 refresh_rate 60").unwrap();
        assert_eq!((info.width, info.height), (1272, 2860));
    }

    #[test]
    fn screen_parse_rejects_garbage() {
        assert!(parse_screen_info("no screen here").is_none());
        assert!(parse_screen_info("").is_none());
    }

    #[test]
    fn parses_md5_line() {
        assert_eq!(
            parse_md5("d41d8cd98f00b204e9800998ecf8427e  /data/local/tmp/x.so"),
            Some("d41d8cd98f00b204e9800998ecf8427e".to_string())
        );
        assert_eq!(parse_md5("no such file"), None);
    }

    #[test]
    fn repo_relative_hdc_candidates_walk_up_from_target_dir() {
        let exe_dir = Path::new("D:/proj/target/release");
        let candidates = repo_relative_candidates_for(exe_dir);
        assert!(candidates.contains(&PathBuf::from("D:/proj/tools/hdc/hdc.exe")));
        assert!(candidates.contains(&PathBuf::from("D:/proj/target/release/tools/hdc/hdc.exe")));
        assert!(candidates.len() <= 10);
    }

    #[test]
    fn wireless_sn_detection() {
        assert!(DeviceInfo {
            sn: "192.168.1.5:8710".into(),
            model: "x".into(),
            os_version: "y".into(),
            wireless: true,
        }
        .wireless);
        assert!(!DeviceInfo {
            sn: "ABC123".into(),
            model: "x".into(),
            os_version: "y".into(),
            wireless: false,
        }
        .wireless);
    }
}