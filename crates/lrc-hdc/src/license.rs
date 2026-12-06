//! 许可提示（规范 §6/§10、错误码 E_LICENSE）。

use std::path::PathBuf;

/// 首次连接必须展示的提示文案（规范 §6 最后一条）。
pub const NOTICE: &str = "HDC 远控需要开发者模式，且内置华为组件（hosScrcpy/hdc）仅限个人研究，不得商用或再分发。";

/// 许可接受标记文件路径（%APPDATA%/lrc/hdc-license-accepted.txt）。
pub fn marker_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("lrc").join("hdc-license-accepted.txt")
}

/// 是否已接受。
pub fn is_accepted() -> bool {
    marker_path().is_file()
}

/// 记录接受（写标记文件）。
pub fn accept() -> std::io::Result<()> {
    let path = marker_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, "accepted\n")
}
