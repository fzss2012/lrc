//! 登录后自启动（A 档：不装系统服务）。
//!
//! - Windows：用当前用户的 Run 注册表项（登录即启动、只在该用户会话里、不需要管理员）。
//! - Linux：写 XDG 自启动目录里的 .desktop 文件（~/.config/autostart/），
//!   由桌面环境在登录后拉起面板（带 --hidden，直接缩到后台）。
//!
//! 采集和输入注入都必须在交互式会话里跑，所以「登录后可用」正好够用。

use std::path::Path;

/// 注册表位置（当前用户）。
#[cfg(windows)]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
/// 启动项名称。
pub const VALUE_NAME: &str = "lrc-panel";
/// Linux 自启动文件名（放在 XDG 的 autostart 目录下）。
pub const LINUX_DESKTOP_FILE: &str = "lrc-panel-linux.desktop";
/// Linux 自启动项在桌面环境里显示的名字。
pub const LINUX_DISPLAY_NAME: &str = "远程控制服务";

// Desktop Entry 的 Exec 转义需要的字符。用常量而不是字面量，
// 免得源码里出现一堆反斜杠/反引号，读写都容易错。
#[cfg(not(windows))]
const BACKSLASH: char = '\\';
#[cfg(not(windows))]
const DQUOTE: char = '"';
#[cfg(not(windows))]
const BACKTICK: char = '\u{60}';
#[cfg(not(windows))]
const DOLLAR: char = '$';

/// 自启动状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Autostart {
    /// 已登记，且指向这个路径
    Enabled { command: String },
    /// 没登记
    Disabled,
    /// 登记了别的东西（目前只有 Windows 注册表路径会返回它）
    Other { command: String },
}

/// 查询当前自启动配置。
pub fn query() -> Autostart {
    #[cfg(windows)]
    {
        match read_run_value() {
            Some(cmd) if cmd.contains("lrc-panel") => Autostart::Enabled { command: cmd },
            Some(cmd) => Autostart::Other { command: cmd },
            None => Autostart::Disabled,
        }
    }
    #[cfg(not(windows))]
    {
        linux_query()
    }
}

/// 生成要写进注册表的命令行。
///
/// 注意：不能带 --config —— 那是「打开配置文件夹」的意思（见面板 CLI），
/// 会把自启动变成每次登录弹一个资源管理器窗口。配置固定在 %APPDATA%\lrc，
/// 所以自启动只需要直接运行 exe。
pub fn command_line(exe: &Path, _config: &Path) -> String {
    format!("\"{}\"", exe.display())
}

#[cfg(windows)]
fn read_run_value() -> Option<String> {
    // 用 reg.exe 而不是 windows crate：这里只需要读一个字符串，
    // 引一个 feature 不划算（和仓库其它部分「能不引就不引」的取舍一致）。
    let out = std::process::Command::new("reg")
        .args(["query", RUN_KEY, "/v", VALUE_NAME])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // 输出形如：    lrc-panel    REG_SZ    "C:\path\lrc-panel.exe"
    text.lines()
        .find(|l| l.contains(VALUE_NAME))
        .and_then(|l| l.split("REG_SZ").nth(1))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 登记自启动。
#[cfg(windows)]
pub fn enable(exe: &Path, config: &Path) -> Result<(), String> {
    let cmd = command_line(exe, config);
    let out = std::process::Command::new("reg")
        .args([
            "add",
            RUN_KEY,
            "/v",
            VALUE_NAME,
            "/t",
            "REG_SZ",
            "/d",
            &cmd,
            "/f",
        ])
        .output()
        .map_err(|e| format!("调用 reg.exe 失败: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "写注册表失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// 取消自启动。
#[cfg(windows)]
pub fn disable() -> Result<(), String> {
    let out = std::process::Command::new("reg")
        .args(["delete", RUN_KEY, "/v", VALUE_NAME, "/f"])
        .output()
        .map_err(|e| format!("调用 reg.exe 失败: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        // 本来就没有 = 已经是目标状态
        if err.contains("unable to find") || err.contains("找不到") {
            return Ok(());
        }
        return Err(format!("删除注册表项失败: {}", err.trim()));
    }
    Ok(())
}

/// Linux 自启动文件路径：优先 $XDG_CONFIG_HOME/autostart/，回退 ~/.config/autostart/。
#[cfg(not(windows))]
pub fn autostart_path() -> std::path::PathBuf {
    let xdg = std::env::var_os("XDG_CONFIG_HOME");
    let home = std::env::var_os("HOME");
    autostart_path_from(xdg.as_deref(), home.as_deref())
}

/// 纯函数版本（不碰环境变量，便于单测）。
#[cfg(not(windows))]
fn autostart_path_from(
    xdg_config_home: Option<&std::ffi::OsStr>,
    home: Option<&std::ffi::OsStr>,
) -> std::path::PathBuf {
    let base = match (
        xdg_config_home.filter(|v| !v.is_empty()),
        home.filter(|v| !v.is_empty()),
    ) {
        (Some(xdg), _) => std::path::PathBuf::from(xdg),
        (None, Some(home)) => std::path::PathBuf::from(home).join(".config"),
        (None, None) => std::path::PathBuf::from(".config"),
    };
    base.join("autostart").join(LINUX_DESKTOP_FILE)
}

/// 纯函数：生成 .desktop 文件内容（不碰文件系统，便于单测）。
#[cfg(not(windows))]
pub fn desktop_entry(exe: &Path) -> String {
    desktop_entry_with_args(exe, "--hidden")
}

#[cfg(not(windows))]
fn desktop_entry_with_args(exe: &Path, args: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={name}\nComment=lrc 远程控制服务（登录后自动在后台启动）\nExec={cmd} {args}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        name = LINUX_DISPLAY_NAME,
        cmd = exec_command(exe),
    )
}

/// 按 Desktop Entry 规范把可执行文件路径编码成 Exec 的第一个参数。
///
/// 含空白或保留字符（引号/反引号/美元符/反斜杠）时整体加双引号，
/// 引号内的保留字符用反斜杠转义。
#[cfg(not(windows))]
fn exec_command(exe: &Path) -> String {
    let raw = exe.to_string_lossy();
    let needs_quote = raw.is_empty()
        || raw.chars().any(|c| {
            c.is_whitespace() || c == DQUOTE || c == BACKTICK || c == DOLLAR || c == BACKSLASH
        });
    if !needs_quote {
        return raw.into_owned();
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push(DQUOTE);
    for c in raw.chars() {
        if c == DQUOTE || c == BACKTICK || c == DOLLAR || c == BACKSLASH {
            out.push(BACKSLASH);
        }
        out.push(c);
    }
    out.push(DQUOTE);
    out
}

#[cfg(not(windows))]
fn linux_query() -> Autostart {
    let path = autostart_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Autostart::Disabled;
    };
    // 有些桌面环境不认这个键，但 GNOME 系认；写成 false 时按「未启用」处理。
    let disabled = text.lines().any(|line| {
        line.trim()
            .strip_prefix("X-GNOME-Autostart-enabled=")
            .map(|v| v.trim().eq_ignore_ascii_case("false"))
            .unwrap_or(false)
    });
    if disabled {
        return Autostart::Disabled;
    }
    let command = text
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("Exec=")
                .map(|v| v.trim().to_string())
        })
        .unwrap_or_default();
    Autostart::Enabled { command }
}

/// 登记自启动（Linux：写 .desktop 文件）。
#[cfg(not(windows))]
pub fn enable(exe: &Path, _config: &Path) -> Result<(), String> {
    install_desktop_entry(desktop_entry(exe))
}

#[cfg(not(windows))]
pub fn enable_legacy(exe: &Path) -> Result<(), String> {
    install_desktop_entry(desktop_entry_with_args(exe, "--hidden --legacy"))
}

#[cfg(not(windows))]
fn install_desktop_entry(entry: String) -> Result<(), String> {
    let path = autostart_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建自启动目录 {} 失败: {e}", parent.display()))?;
    }
    std::fs::write(&path, entry)
        .map_err(|e| format!("写自启动文件 {} 失败: {e}", path.display()))
}

/// 取消自启动（Linux：删 .desktop 文件，本来没有也算成功）。
#[cfg(not(windows))]
pub fn disable() -> Result<(), String> {
    match std::fs::remove_file(autostart_path()) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("删除自启动文件失败: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line_quotes_paths_with_spaces() {
        let cmd = command_line(
            Path::new(r"C:\Program Files\lrc\lrc-panel.exe"),
            Path::new(r"C:\Users\me\lrc.toml"),
        );
        assert!(cmd.starts_with('"'), "带空格的路径必须加引号: {cmd}");
        assert!(!cmd.contains("--config"), "自启动不能带 --config（那会打开文件夹）: {cmd}");
    }

    #[test]
    fn query_never_panics() {
        // 只是确认能在任何环境下安全调用（无注册表/无桌面环境时返回 Disabled 也可以）
        let _ = query();
    }

    #[cfg(not(windows))]
    #[test]
    fn desktop_entry_has_required_keys_and_plain_exec() {
        let text = desktop_entry(Path::new("/home/me/lrc/lrc-panel-linux"));
        for key in [
            "[Desktop Entry]",
            "Type=Application",
            "Name=远程控制服务",
            "Terminal=false",
            "X-GNOME-Autostart-enabled=true",
        ] {
            assert!(text.contains(key), "缺少 {key}:\n{text}");
        }
        assert!(
            text.contains("Exec=/home/me/lrc/lrc-panel-linux --hidden"),
            "不带空格的路径不该加引号: {text}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn desktop_entry_quotes_paths_with_spaces() {
        let text = desktop_entry(Path::new("/home/me/My Apps/lrc-panel-linux"));
        assert!(
            text.contains("Exec=\"/home/me/My Apps/lrc-panel-linux\" --hidden"),
            "带空格的路径必须整体加引号: {text}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn desktop_entry_escapes_special_chars() {
        let raw = format!("/tmp/a{DQUOTE}b/c");
        let text = desktop_entry(Path::new(&raw));
        let escaped_quote = format!("{BACKSLASH}{DQUOTE}");
        assert!(text.contains(&escaped_quote), "路径里的双引号必须转义: {text}");

        let raw = format!("/tmp/back{BACKSLASH}slash");
        let text = desktop_entry(Path::new(&raw));
        let doubled = format!("{BACKSLASH}{BACKSLASH}");
        assert!(
            text.contains(&format!("/tmp/back{doubled}slash")),
            "路径里的反斜杠必须成对转义: {text}"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn autostart_path_follows_xdg() {
        use std::ffi::OsStr;
        use std::path::PathBuf;
        assert_eq!(
            autostart_path_from(Some(OsStr::new("/tmp/xdg")), None),
            PathBuf::from("/tmp/xdg/autostart/lrc-panel-linux.desktop")
        );
        assert_eq!(
            autostart_path_from(None, Some(OsStr::new("/home/me"))),
            PathBuf::from("/home/me/.config/autostart/lrc-panel-linux.desktop")
        );
        assert_eq!(
            autostart_path_from(Some(OsStr::new("")), Some(OsStr::new("/home/me"))),
            PathBuf::from("/home/me/.config/autostart/lrc-panel-linux.desktop"),
            "空的 XDG_CONFIG_HOME 必须回退 HOME"
        );
    }
}
