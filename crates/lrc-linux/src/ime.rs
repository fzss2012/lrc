//! IBus 输入法守卫：中文引擎会把 XTEST 注入的按键当成拼音组合吃掉。
//!
//! 现象（docs/LINUX.md「排障：鼠标正常，但键盘没有输入」）：被控端 IBus 引擎是
//! libpinyin 时，远程打 `?`、`/`、字母都出不来——不是没收到，而是被解释成拼音/标点
//! 组合吃掉了；ToDesk 同样如此。注入层绕不开输入法，只能从引擎状态解决：
//! 会话期间临时切到 ASCII（XKB）引擎，断开时还原成连接前的引擎。
//!
//! 依赖 `ibus` 命令行（GNOME/Ubuntu 自带 IBus 就有）。任何一步失败都安静放弃，
//! 不影响会话本身；`--ime-guard off` 可以整体关掉。

use std::path::Path;
use std::process::Command;

/// 会话期间接管 IBus 引擎；Drop 时还原。
pub struct ImeGuard {
    original: String,
}

impl Drop for ImeGuard {
    fn drop(&mut self) {
        match ibus(&["engine", &self.original]).status() {
            Ok(status) if status.success() => log::info!("输入法已还原为 {}", self.original),
            Ok(status) => log::warn!("还原输入法 {} 失败（ibus 退出码 {status}）", self.original),
            Err(e) => log::warn!("还原输入法 {} 失败：{e}", self.original),
        }
    }
}

/// 会话开始时调用：引擎已经是 ASCII 布局就什么都不做。
///
/// 返回 None 表示不需要/做不到（没装 ibus、连不上会话总线、已经是英文引擎）。
pub fn engage() -> Option<ImeGuard> {
    let current = engine()?;
    if is_ascii_engine(&current) {
        log::debug!("输入法守卫：当前引擎 {current} 已是 ASCII 布局，无需切换");
        return None;
    }
    let engines = list_engines()?;
    let target = pick_ascii_engine(&engines)?;
    if let Err(e) = std::process::Command::new("ibus")
        .args(["engine", &target])
        .status()
    {
        log::warn!("切换输入法到 {target} 失败：{e}");
        return None;
    }
    log::info!("输入法守卫：{current} → {target}（会话结束后还原；--ime-guard off 可关闭）");
    Some(ImeGuard { original: current })
}

/// 当前引擎名（`ibus engine` 只打印名字）。
fn engine() -> Option<String> {
    let out = ibus(&["engine"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let name = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

fn list_engines() -> Option<Vec<String>> {
    let out = ibus(&["list-engine"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_engine_list(&String::from_utf8(out.stdout).ok()?))
}

/// 一条 ibus 命令。环境里缺会话总线时退回 /run/user/<uid>/bus（SSH 手启常见）。
fn ibus(args: &[&str]) -> Command {
    let mut cmd = Command::new("ibus");
    cmd.args(args);
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        if let Some(bus) = discover_bus() {
            cmd.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={bus}"));
        }
    }
    cmd
}

/// 桌面会话的总线地址：/run/user/<uid>/bus。
fn discover_bus() -> Option<String> {
    for entry in std::fs::read_dir("/run/user").ok()?.flatten() {
        let path = entry.path().join("bus");
        if Path::new(&path).exists() {
            return Some(path.display().to_string());
        }
    }
    None
}

/// `ibus list-engine` 每行形如 `xkb:us::eng - English (US)`，当前引擎可能带 `*`。
fn parse_engine_list(raw: &str) -> Vec<String> {
    raw.lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(|name| name.trim_start_matches('*').to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

/// IBus 的 XKB 引擎都是纯键盘布局，不做拼音/日文转换。
fn is_ascii_engine(name: &str) -> bool {
    name.starts_with("xkb:")
}

/// 只切英文 XKB 引擎：xkb:us::eng 优先，其次任何 *::eng。
///
/// 不拿 fr/ru 这类布局将就——它们只是"不做拼音组合"，却会让 `?`、`/` 这些符号换位置，
/// 对中文用户来说比拼音吞键更难用。实在没有英文引擎就放弃切换。
fn pick_ascii_engine(engines: &[String]) -> Option<String> {
    engines
        .iter()
        .find(|e| e.as_str() == "xkb:us::eng")
        .or_else(|| engines.iter().find(|e| e.ends_with("::eng")))
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_list_parsing() {
        let raw = "xkb:us::eng - English (US)\nlibpinyin - Intelligent Pinyin\n";
        assert_eq!(parse_engine_list(raw), vec!["xkb:us::eng", "libpinyin"]);
        assert_eq!(
            parse_engine_list("  *xkb:us::eng - English (US)\n"),
            vec!["xkb:us::eng"]
        );
        assert!(parse_engine_list("").is_empty());
    }

    #[test]
    fn picks_english_layout_first() {
        let list = vec![
            "libpinyin".to_string(),
            "xkb:fr::fra".to_string(),
            "xkb:us::eng".to_string(),
        ];
        assert_eq!(pick_ascii_engine(&list).as_deref(), Some("xkb:us::eng"));
        // 没有美式时退而求其次：任何英文布局
        let list = vec!["libpinyin".to_string(), "xkb:gb::eng".to_string()];
        assert_eq!(pick_ascii_engine(&list).as_deref(), Some("xkb:gb::eng"));
        // 只有非英文布局 / 只有中文引擎：不动，免得把符号位置也换了
        let list = vec!["libpinyin".to_string(), "xkb:fr::fra".to_string()];
        assert_eq!(pick_ascii_engine(&list), None);
        let list = vec!["libpinyin".to_string()];
        assert_eq!(pick_ascii_engine(&list), None);
    }

    #[test]
    fn ascii_engine_detection() {
        assert!(is_ascii_engine("xkb:us::eng"));
        assert!(!is_ascii_engine("libpinyin"));
        assert!(!is_ascii_engine("mozc-jp"));
    }
}
