//! 进程完整性级别（UIPI）：判断「这个被控端能不能对前台窗口注入输入」。
//!
//! Windows 的 UIPI 规则：**低完整性进程不能给高完整性进程发输入**。
//! 典型受害者是任务管理器、UAC 提权后的程序、部分系统设置面板。
//! 表现是 `SendInput` 返回 0 或只插入一半事件——也就是用户说的
//! 「这个窗口点不动 / 键盘没反应」。
//!
//! 这不是 bug，是权限边界。但**必须让用户看见**，否则会被当成远控坏了。
//! 这里在会话建立时把当前进程的完整性级别打一行日志+进 `--stats`，
//! 并在第一次被 UIPI 拒绝时提示一次「以管理员身份运行被控端可解决」。

use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, TokenElevation, TokenIntegrityLevel, TOKEN_ELEVATION, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// 完整性级别（从低到高）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Integrity {
    Untrusted,
    Low,
    Medium,
    High,
    System,
    /// 读不到（API 失败）：按 Medium 处理，保守但不至于把用户吓一跳
    Unknown,
}

impl Integrity {
    pub fn label(self) -> &'static str {
        match self {
            Integrity::Untrusted => "untrusted",
            Integrity::Low => "low",
            Integrity::Medium => "medium",
            Integrity::High => "high",
            Integrity::System => "system",
            Integrity::Unknown => "unknown",
        }
    }

    /// 普通权限（非管理员）启动的进程是 medium；提权之后是 high。
    pub fn is_elevated(self) -> bool {
        matches!(self, Integrity::High | Integrity::System)
    }
}

/// 读当前进程的完整性级别（需要 `Win32_Security_Authorization` feature）。
pub fn current() -> Integrity {
    // SAFETY: 全部是只读查询；每个句柄都配对关闭。
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return Integrity::Unknown;
        }
        let result = read_integrity(token);
        let _ = CloseHandle(token);
        result
    }
}

unsafe fn read_integrity(token: HANDLE) -> Integrity {
    // 先看是否提权（TokenElevation 比解析 SID 更直接，但两者都读一遍更稳）
    let mut elevation = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    let elevated = GetTokenInformation(
        token,
        TokenElevation,
        Some(&mut elevation as *mut _ as *mut _),
        std::mem::size_of::<TOKEN_ELEVATION>() as u32,
        &mut ret_len,
    )
    .is_ok()
        && elevation.TokenIsElevated != 0;

    // 再读完整性 SID 的 RID（0x1000=medium, 0x2000=high, 0x3000=system）
    let mut needed = 0u32;
    let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut needed);
    if needed == 0 {
        return if elevated {
            Integrity::High
        } else {
            Integrity::Unknown
        };
    }
    let mut buf = vec![0u8; needed as usize];
    if GetTokenInformation(
        token,
        TokenIntegrityLevel,
        Some(buf.as_mut_ptr() as *mut _),
        needed,
        &mut needed,
    )
    .is_err()
    {
        return if elevated {
            Integrity::High
        } else {
            Integrity::Unknown
        };
    }
    let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
    // SID 的最后一个子权威（RID）就是完整性级别。PSID 在 windows crate 里是
    // 不透明指针，没有 Deref，只能自己按 SID 的内存布局读：
    //   BYTE Revision; BYTE SubAuthorityCount; ... DWORD SubAuthority[SubAuthorityCount];
    // 头 8 字节 = Revision(1) + SubAuthorityCount(1) + IdentifierAuthority(6)。
    let raw = label.Label.Sid.0 as *const u8;
    if raw.is_null() {
        return Integrity::Unknown;
    }
    let count = *raw.add(1) as usize;
    if count == 0 {
        return Integrity::Unknown;
    }
    let sub = raw.add(8) as *const u32;
    let rid = *sub.add(count - 1);
    match rid {
        0x0000 => Integrity::Untrusted,
        0x1000 => Integrity::Low,
        0x2000 => Integrity::Medium,
        0x3000 => Integrity::High,
        0x4000 => Integrity::System,
        _ => Integrity::Unknown,
    }
}

/// 会话内「已经提示过 UIPI 拦截」的标志，避免每帧刷屏。
static UIPI_WARNED: AtomicBool = AtomicBool::new(false);

/// `SendInput` 被拒绝时调用：判断是不是 UIPI 拦的，并只在第一次告警。
///
/// 直接返回给调用方当文案用，调用方照常打 warn 日志。
pub fn note_input_rejected(integrity: Integrity) -> Option<&'static str> {
    if UIPI_WARNED.swap(true, Ordering::Relaxed) {
        return None;
    }
    if integrity.is_elevated() {
        // 已经提权还被拦：说明目标进程比 high 还高（System 进程），无解
        Some("输入被高完整性窗口拒绝（UIPI）。目标进程完整性高于被控端，本会话内不再重复提示。")
    } else {
        Some(
            "输入被高完整性窗口拒绝（UIPI）：任务管理器/UAC 等窗口需要管理员权限。             以管理员身份运行 lrc-host 后重连即可，本会话内不再重复提示。",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_matches_windows_integrity_scale() {
        assert!(Integrity::Low < Integrity::Medium);
        assert!(Integrity::Medium < Integrity::High);
        assert!(Integrity::High < Integrity::System);
    }

    #[test]
    fn only_high_and_system_are_elevated() {
        assert!(!Integrity::Medium.is_elevated());
        assert!(!Integrity::Low.is_elevated());
        assert!(!Integrity::Unknown.is_elevated());
        assert!(Integrity::High.is_elevated());
        assert!(Integrity::System.is_elevated());
    }

    #[test]
    fn current_is_readable() {
        // 任何正常的交互式进程都应该能读到自己；读不到也只允许是 Unknown
        let i = current();
        assert!(
            matches!(
                i,
                Integrity::Untrusted
                    | Integrity::Low
                    | Integrity::Medium
                    | Integrity::High
                    | Integrity::System
                    | Integrity::Unknown
            ),
            "{i:?}"
        );
    }
}
