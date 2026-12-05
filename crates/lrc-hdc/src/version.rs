//! uitest 版本解析与兼容矩阵（规范 §8）。
//!
//! 版本判断 MUST 以设备实际 `uitest --version` 输出为准，不依赖系统版本号。
//! 低于 4.1.4.6 拒绝连接（E_UNSUPPORTED）。

use crate::error::{ErrorCode, HdcError, HdcResult};

/// `uitest --version` 的四段版本号（缺失段按 0 处理）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UitestVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
    pub build: u32,
}

impl UitestVersion {
    pub const fn new(major: u32, minor: u32, patch: u32, build: u32) -> Self {
        Self {
            major,
            minor,
            patch,
            build,
        }
    }

    /// 至少三段（如 6.0.2.3）；也接受两段（4.1）。数字间用 '.' 或 ':' 分隔。
    pub fn parse(text: &str) -> Option<Self> {
        // 先截出第一个版本形状的 token：连续的数字/点/冒号，至少两个数字段。
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let c = bytes[i] as char;
            if c.is_ascii_digit() {
                let start = i;
                while i < bytes.len() {
                    let ch = bytes[i] as char;
                    if ch.is_ascii_digit() || ch == '.' || ch == ':' {
                        i += 1;
                    } else {
                        break;
                    }
                }
                let token = &text[start..i];
                if let Some(v) = Self::parse_token(token) {
                    return Some(v);
                }
            } else {
                i += 1;
            }
        }
        None
    }

    fn parse_token(token: &str) -> Option<Self> {
        let mut parts: Vec<u32> = Vec::new();
        for part in token.split(['.', ':']) {
            if part.is_empty() {
                return None;
            }
            parts.push(part.parse().ok()?);
        }
        if parts.len() < 2 {
            return None;
        }
        Some(Self {
            major: parts[0],
            minor: *parts.get(1).unwrap_or(&0),
            patch: *parts.get(2).unwrap_or(&0),
            build: *parts.get(3).unwrap_or(&0),
        })
    }
}

impl std::fmt::Display for UitestVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}.{}", self.major, self.minor, self.patch, self.build)
    }
}

/// 规范 §2.2 第 4 条：最低支持版本。
pub const MIN_SUPPORTED_UITEST: UitestVersion = UitestVersion::new(4, 1, 4, 6);

/// 视频 server 的启动/转发方式（规范 §8 兼容矩阵）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoTransport {
    /// 老版本：server 监听 tcp:5000
    Tcp5000,
    /// uitest ≥ 6.0.2.1：unix abstract `scrcpy_grpc_socket`
    LocalAbstractScrcpy,
}

impl VideoTransport {
    /// `hdc fport tcp:<D> <remote>` 的远端部分。
    pub fn remote(self) -> &'static str {
        match self {
            VideoTransport::Tcp5000 => "tcp:5000",
            VideoTransport::LocalAbstractScrcpy => "localabstract:scrcpy_grpc_socket",
        }
    }
}

/// uitest agent 的传输方式（规范 §5.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlTransport {
    /// agent < 1.2.0：裸 TCP 8012
    Tcp8012,
    /// agent ≥ 1.2.0：unix abstract `uitest_socket`
    LocalAbstractUitest,
}

impl ControlTransport {
    pub fn remote(self) -> &'static str {
        match self {
            ControlTransport::Tcp8012 => "tcp:8012",
            ControlTransport::LocalAbstractUitest => "localabstract:uitest_socket",
        }
    }

    /// agent 自身监听的「老式」设备端口（layout/截图通道同样用它）。
    pub fn device_tcp_port(self) -> u16 {
        8012
    }
}

/// server/agent 变体族：用来在资源目录里按文件名挑 .so。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VariantFamily {
    /// < 5.1.1.2：libscrcpy_server1/2/3.z.so
    ServerLegacy1,
    /// 5.1.1.2–5.1.1.3：libscrcpy_server_5.10-*.z.so
    ServerLegacy510,
    /// ≥ 6.0.2.1：libscrcpy_server_unix_6.3.1/6.4/6.5-*.z.so
    ServerUnix6,
    /// 模拟器/云手机：libscrcpy_server_emulator.z.so（本通道明确拒绝）
    ServerEmulator,
}

/// uitest agent 变体（与 hosScrcpy jar 反编译逻辑一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentVariant {
    V1_1_3,
    V1_1_5,
    V1_1_12,
    V1_2_3,
    /// x86_64 设备专用变体
    X86,
}

impl AgentVariant {
    /// jar 内的资源文件名。
    pub fn file_name(self) -> &'static str {
        match self {
            AgentVariant::V1_1_3 => "uitest_agent_1.1.3.so",
            AgentVariant::V1_1_5 => "uitest_agent_1.1.5.so",
            AgentVariant::V1_1_12 => "uitest_agent_1.1.12.so",
            AgentVariant::V1_2_3 => "uitest_agent_1.2.3.so",
            AgentVariant::X86 => "uitest_agent_x86_1.1.12.so",
        }
    }

    /// agent 版本（x86 变体是 1.1.12）。
    pub fn version(self) -> (u32, u32, u32) {
        match self {
            AgentVariant::V1_1_3 => (1, 1, 3),
            AgentVariant::V1_1_5 => (1, 1, 5),
            AgentVariant::V1_1_12 => (1, 1, 12),
            AgentVariant::V1_2_3 => (1, 2, 3),
            AgentVariant::X86 => (1, 1, 12),
        }
    }

    /// agent ≥ 1.2.0 时走 unix abstract uitest_socket（规范 §5.1）。
    pub fn uses_unix_socket(self) -> bool {
        let (major, minor, _) = self.version();
        (major, minor) >= (1, 2)
    }
}

/// 按 uitest 版本 + CPU 架构选 agent 变体（与 jar 反编译逻辑逐条对齐）：
/// x86_64 → x86 变体；≤5.1.1.2 → 1.1.3；==5.1.1.3 → 1.1.5；≤6.0.2.1 → 1.1.12；否则 1.2.3。
pub fn agent_variant_for(uitest: UitestVersion, arch_x86: bool) -> AgentVariant {
    if arch_x86 {
        return AgentVariant::X86;
    }
    if uitest <= UitestVersion::new(5, 1, 1, 2) {
        AgentVariant::V1_1_3
    } else if uitest == UitestVersion::new(5, 1, 1, 3) {
        AgentVariant::V1_1_5
    } else if uitest <= UitestVersion::new(6, 0, 2, 1) {
        AgentVariant::V1_1_12
    } else {
        AgentVariant::V1_2_3
    }
}

/// 一台设备对应的兼容性结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Compat {
    pub version: UitestVersion,
    pub video_transport: VideoTransport,
    pub control_transport: ControlTransport,
    pub server_family: VariantFamily,
}

/// 规范 §8 兼容矩阵。低于 4.1.4.6 返回 E_UNSUPPORTED。
pub fn compat_for(version: UitestVersion) -> HdcResult<Compat> {
    if version < MIN_SUPPORTED_UITEST {
        return Err(HdcError::new(
            ErrorCode::Unsupported,
            format!("uitest {version} 低于最低支持版本 {MIN_SUPPORTED_UITEST}，请升级系统"),
        ));
    }
    // uitest ≥ 6.0.2.1
    if version >= UitestVersion::new(6, 0, 2, 1) {
        return Ok(Compat {
            version,
            video_transport: VideoTransport::LocalAbstractScrcpy,
            control_transport: ControlTransport::LocalAbstractUitest,
            server_family: VariantFamily::ServerUnix6,
        });
    }
    // uitest ≥ 5.1.1.2（且 < 6.0.2.1）
    if version >= UitestVersion::new(5, 1, 1, 2) {
        return Ok(Compat {
            version,
            video_transport: VideoTransport::Tcp5000,
            control_transport: ControlTransport::Tcp8012,
            server_family: VariantFamily::ServerLegacy510,
        });
    }
    Ok(Compat {
        version,
        video_transport: VideoTransport::Tcp5000,
        control_transport: ControlTransport::Tcp8012,
        server_family: VariantFamily::ServerLegacy1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quad_version_from_device_output() {
        // 真机 PLA-AL10（HarmonyOS 7.0.0.111）实测输出
        assert_eq!(
            UitestVersion::parse("7.0.0.1\n"),
            Some(UitestVersion::new(7, 0, 0, 1))
        );
        assert_eq!(
            UitestVersion::parse("uitest version: 6.0.2.3"),
            Some(UitestVersion::new(6, 0, 2, 3))
        );
        assert_eq!(
            UitestVersion::parse("4.1.4.6"),
            Some(UitestVersion::new(4, 1, 4, 6))
        );
        // 前缀噪声 + 两段
        assert_eq!(
            UitestVersion::parse("Version 5.10"), 
            Some(UitestVersion::new(5, 10, 0, 0))
        );
        assert_eq!(UitestVersion::parse("no version here"), None);
        assert_eq!(UitestVersion::parse(""), None);
    }

    #[test]
    fn ordering_compares_numerically_not_lexically() {
        assert!(UitestVersion::new(4, 1, 4, 6) < UitestVersion::new(5, 1, 1, 2));
        assert!(UitestVersion::new(5, 1, 1, 3) < UitestVersion::new(6, 0, 2, 1));
        assert!(UitestVersion::new(6, 0, 2, 1) < UitestVersion::new(6, 3, 0, 0));
    }

    #[test]
    fn rejects_too_old_and_maps_matrix_rows() {
        let too_old = UitestVersion::new(4, 1, 4, 5);
        let err = compat_for(too_old).expect_err("4.1.4.5 必须拒绝");
        assert_eq!(err.code, ErrorCode::Unsupported);

        let legacy1 = compat_for(UitestVersion::new(4, 2, 0, 0)).unwrap();
        assert_eq!(legacy1.server_family, VariantFamily::ServerLegacy1);
        assert_eq!(legacy1.video_transport, VideoTransport::Tcp5000);
        assert_eq!(legacy1.control_transport, ControlTransport::Tcp8012);

        let v510 = compat_for(UitestVersion::new(5, 1, 1, 2)).unwrap();
        assert_eq!(v510.server_family, VariantFamily::ServerLegacy510);
        assert_eq!(v510.video_transport, VideoTransport::Tcp5000);

        let v6 = compat_for(UitestVersion::new(6, 0, 2, 1)).unwrap();
        assert_eq!(v6.server_family, VariantFamily::ServerUnix6);
        assert_eq!(v6.video_transport, VideoTransport::LocalAbstractScrcpy);
        assert_eq!(v6.control_transport, ControlTransport::LocalAbstractUitest);

        // 真机 7.0.0.1 走 ≥6.0.2.1 分支
        let real = compat_for(UitestVersion::new(7, 0, 0, 1)).unwrap();
        assert_eq!(real.server_family, VariantFamily::ServerUnix6);
    }

    #[test]
    fn agent_variant_selection_matches_decompiled_jar() {
        use AgentVariant::*;
        // 真机 7.0.0.1 → 1.2.3（unix uitest_socket）
        assert_eq!(agent_variant_for(UitestVersion::new(7, 0, 0, 1), false), V1_2_3);
        assert!(V1_2_3.uses_unix_socket());
        assert_eq!(agent_variant_for(UitestVersion::new(6, 0, 2, 3), false), V1_2_3);
        // 边界
        assert_eq!(agent_variant_for(UitestVersion::new(6, 0, 2, 1), false), V1_1_12);
        assert!(!V1_1_12.uses_unix_socket());
        assert_eq!(agent_variant_for(UitestVersion::new(5, 1, 1, 3), false), V1_1_5);
        assert_eq!(agent_variant_for(UitestVersion::new(5, 1, 1, 2), false), V1_1_3);
        assert_eq!(agent_variant_for(UitestVersion::new(4, 2, 0, 0), false), V1_1_3);
        // x86_64 优先
        assert_eq!(agent_variant_for(UitestVersion::new(7, 0, 0, 1), true), X86);
    }

    #[test]
    fn agent_file_names_are_jar_entries() {
        assert_eq!(AgentVariant::V1_2_3.file_name(), "uitest_agent_1.2.3.so");
        assert_eq!(AgentVariant::X86.file_name(), "uitest_agent_x86_1.1.12.so");
        assert_eq!(AgentVariant::V1_1_3.version(), (1, 1, 3));
    }

    #[test]
    fn transport_remote_strings_match_hdc_syntax() {
        assert_eq!(
            VideoTransport::LocalAbstractScrcpy.remote(),
            "localabstract:scrcpy_grpc_socket"
        );
        assert_eq!(VideoTransport::Tcp5000.remote(), "tcp:5000");
        assert_eq!(
            ControlTransport::LocalAbstractUitest.remote(),
            "localabstract:uitest_socket"
        );
        assert_eq!(ControlTransport::Tcp8012.remote(), "tcp:8012");
    }
}