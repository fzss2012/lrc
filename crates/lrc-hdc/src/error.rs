//! 错误码（规范 §7）。`ErrorCode` 对应规范表格；`Component`/`Timeout`/`Internal`
//! 是实现内部的扩展码，文档里注明。

use std::fmt;

/// 规范 §7 定义的错误码 + 实现扩展码。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ErrorCode {
    /// E_NO_DEVICE：hdc 未发现设备
    NoDevice,
    /// E_UNSUPPORTED：uitest < 4.1.4.6 或变体不匹配
    Unsupported,
    /// E_PUSH：server/agent 推送失败
    Push,
    /// E_DAEMON：uitest start-daemon 失败
    Daemon,
    /// E_FPORT：端口转发失败
    Fport,
    /// E_GRPC：gRPC 建流失败
    Grpc,
    /// E_NO_VIDEO：首帧超时
    NoVideo,
    /// E_INPUT：控制 RPC 连续失败
    Input,
    /// E_LOCKED：锁屏
    Locked,
    /// E_LICENSE：未接受许可提示
    License,
    /// E_COMPONENT（扩展）：找不到 hosScrcpy 组件（server/agent 资源）
    Component,
    /// E_TIMEOUT（扩展）：子步骤超时（Discovering/Preparing 等）
    Timeout,
    /// E_INTERNAL（扩展）：内部错误（IO/协议解析等）
    Internal,
}

impl ErrorCode {
    /// 规范里的错误码字符串（日志、UI、验收脚本共用）。
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::NoDevice => "E_NO_DEVICE",
            ErrorCode::Unsupported => "E_UNSUPPORTED",
            ErrorCode::Push => "E_PUSH",
            ErrorCode::Daemon => "E_DAEMON",
            ErrorCode::Fport => "E_FPORT",
            ErrorCode::Grpc => "E_GRPC",
            ErrorCode::NoVideo => "E_NO_VIDEO",
            ErrorCode::Input => "E_INPUT",
            ErrorCode::Locked => "E_LOCKED",
            ErrorCode::License => "E_LICENSE",
            ErrorCode::Component => "E_COMPONENT",
            ErrorCode::Timeout => "E_TIMEOUT",
            ErrorCode::Internal => "E_INTERNAL",
        }
    }

    /// 给用户看的中文提示（规范 §7「处理」列的落地）。
    pub fn hint(self) -> &'static str {
        match self {
            ErrorCode::NoDevice => "未发现 HarmonyOS 设备：请检查 USB/无线调试是否开启并已在手机上授权",
            ErrorCode::Unsupported => "设备 uitest 版本过低或 server 变体不匹配：请升级系统或换设备",
            ErrorCode::Push => "向设备推送投屏组件失败：请检查存储空间与调试授权后重试",
            ErrorCode::Daemon => "设备投屏服务启动失败：请重启设备后重试（可用 hilog 排查）",
            ErrorCode::Fport => "端口转发失败：已尝试重新分配端口，请重试",
            ErrorCode::Grpc => "画面通道建立失败：已尝试重建投屏服务，请重试",
            ErrorCode::NoVideo => "10 秒内没有收到画面：请确认手机已解锁并保持前台",
            ErrorCode::Input => "控制通道连续失败：请重新连接",
            ErrorCode::Locked => "手机已锁屏：请先解锁手机",
            ErrorCode::License => "未接受使用提示：HDC 远控需要开发者模式，内置华为组件仅限个人研究",
            ErrorCode::Component => "未找到 hosScrcpy 组件：请安装 DevEco Testing 插件或设置 LRC_HOS_SCRCPY_JAR",
            ErrorCode::Timeout => "操作超时：请检查设备连接状态后重试",
            ErrorCode::Internal => "内部错误：请查看日志后重试",
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 本通道统一错误：`code` 给程序/验收脚本，`message` 给人看。
#[derive(Debug, Clone)]
pub struct HdcError {
    pub code: ErrorCode,
    pub message: String,
}

impl HdcError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// 用规范里的默认提示作 message。
    pub fn code_only(code: ErrorCode) -> Self {
        Self::new(code, code.hint())
    }

    pub fn with_context(mut self, context: impl AsRef<str>) -> Self {
        self.message = format!("{}（{}）", context.as_ref(), self.message);
        self
    }
}

impl fmt::Display for HdcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for HdcError {}

impl From<std::io::Error> for HdcError {
    fn from(e: std::io::Error) -> Self {
        HdcError::new(ErrorCode::Internal, format!("IO 错误：{e}"))
    }
}

pub type HdcResult<T> = Result<T, HdcError>;

/// 把任意错误统一包成 E_INTERNAL。
pub fn internal(e: impl fmt::Display) -> HdcError {
    HdcError::new(ErrorCode::Internal, e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_error_codes_are_stable() {
        // 规范 §7 的码是对外契约（验收脚本/UI 会引用），不许改字面量
        assert_eq!(ErrorCode::NoDevice.as_str(), "E_NO_DEVICE");
        assert_eq!(ErrorCode::Unsupported.as_str(), "E_UNSUPPORTED");
        assert_eq!(ErrorCode::Push.as_str(), "E_PUSH");
        assert_eq!(ErrorCode::Daemon.as_str(), "E_DAEMON");
        assert_eq!(ErrorCode::Fport.as_str(), "E_FPORT");
        assert_eq!(ErrorCode::Grpc.as_str(), "E_GRPC");
        assert_eq!(ErrorCode::NoVideo.as_str(), "E_NO_VIDEO");
        assert_eq!(ErrorCode::Input.as_str(), "E_INPUT");
        assert_eq!(ErrorCode::Locked.as_str(), "E_LOCKED");
        assert_eq!(ErrorCode::License.as_str(), "E_LICENSE");
    }

    #[test]
    fn display_contains_code_and_message() {
        let e = HdcError::new(ErrorCode::Push, "file send 失败");
        assert!(e.to_string().contains("E_PUSH"));
        assert!(e.to_string().contains("file send 失败"));
    }

    #[test]
    fn hints_are_not_empty() {
        for code in [
            ErrorCode::NoDevice,
            ErrorCode::Unsupported,
            ErrorCode::Push,
            ErrorCode::Daemon,
            ErrorCode::Fport,
            ErrorCode::Grpc,
            ErrorCode::NoVideo,
            ErrorCode::Input,
            ErrorCode::Locked,
            ErrorCode::License,
            ErrorCode::Component,
            ErrorCode::Timeout,
            ErrorCode::Internal,
        ] {
            assert!(!code.hint().is_empty(), "{code:?} 缺提示");
        }
    }
}
