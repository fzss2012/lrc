// 共享构建信息注入（被 crates/lrc-host/build.rs 与 crates/lrc-linux/build.rs include!）。
//
// 目标：让二进制启动日志带上 git commit 与构建时间，线上问题可追溯到具体提交（LRC-011）。
// 可用 SOURCE_DATE_EPOCH 固定构建时间，便于可复现构建对比。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn emit_build_info() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");

    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest
        .parent()
        .and_then(Path::parent)
        .unwrap_or(&manifest)
        .to_path_buf();

    // 提交变化时让 cargo 重跑本脚本；否则 env 会停留在上次构建的值。
    if let Some(git_dir) = git_dir(&root) {
        for p in [git_dir.join("HEAD"), git_dir.join("index"), git_dir.join("packed-refs")] {
            if p.exists() {
                println!("cargo:rerun-if-changed={}", p.display());
            }
        }
        let refs = git_dir.join("refs");
        if refs.exists() {
            println!("cargo:rerun-if-changed={}", refs.display());
        }
    }

    let commit = git(&root, &["rev-parse", "--verify", "HEAD"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("unknown"));
    let dirty = match git(&root, &["status", "--porcelain", "--untracked-files=no"]) {
        Some(s) if s.trim().is_empty() => "clean",
        Some(_) => "dirty",
        None => "unknown",
    };

    let epoch = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });

    println!("cargo:rustc-env=LRC_GIT_COMMIT={commit}");
    println!("cargo:rustc-env=LRC_GIT_DIRTY={dirty}");
    println!("cargo:rustc-env=LRC_BUILD_TIME={}", utc_rfc3339(epoch));
    println!("cargo:rustc-env=LRC_BUILD_EPOCH={epoch}");
}

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

// 支持普通 clone（.git 目录）与 git worktree（.git 文件指向 gitdir）。
fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    let p = PathBuf::from(target);
    Some(if p.is_absolute() { p } else { root.join(p) })
}

// Unix 秒 → UTC RFC3339（不引第三方依赖）。
fn utc_rfc3339(epoch: u64) -> String {
    let days = (epoch / 86_400) as i64;
    let secs = epoch % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

// Howard Hinnant 的 days → (year, month, day)；epoch 1970-01-01 为 0。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    if m <= 2 {
        y += 1;
    }
    (y, m, d)
}

#[cfg(test)]
mod tests {
    #[test]
    fn utc_epoch_zero_is_1970() {
        assert_eq!(super::utc_rfc3339(0), "1970-01-01T00:00:00Z");
    }

    #[test]
    fn utc_known_timestamp() {
        assert_eq!(super::utc_rfc3339(1_797_000_000), "2026-12-11T17:20:00Z");
    }
}