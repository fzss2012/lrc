//! HDC 远控通道（Windows → HarmonyOS），按 `spec/HDC-REMOTE.md` 实现。
//!
//! 三层职责与规范 §2.1 对齐：
//! - [`hdc`]：hdc 子进程封装（发现设备 / shell / file send / fport / md5）。
//! - [`assets`]：hosScrcpy 组件（server .so / uitest agent .so）的定位与提取。
//! - [`grpc`]：VideoClient——gRPC over hdc forward，H.264 Annex-B。
//! - [`uitest`] / [`input`]：InputClient——uitest agent JSON-RPC + uinput。
//! - [`session`]：状态机与生命周期编排（Discovering→Preparing→Streaming→…）。
//!
//! 本通道独立于 lrc-proto：不改变 `PROTO_VERSION`，也不新增协议消息。

pub mod assets;
pub mod decoder;
pub mod error;
pub mod grpc;
pub mod h264;
pub mod hdc;
pub mod input;
pub mod license;
pub mod ports;
pub mod proto;
pub mod session;
pub mod state;
pub mod uitest;
pub mod version;

pub use error::{ErrorCode, HdcError, HdcResult};
pub use hdc::{DeviceInfo, Hdc, ScreenInfo};
pub use session::{HdcConfig, HdcEvent, HdcSession};
pub use state::SessionState;
pub use version::{UitestVersion, MIN_SUPPORTED_UITEST};

/// 本通道规范版本（与 spec/HDC-REMOTE.md 对齐；不是 lrc-proto 版本）。
pub const HDC_SPEC_VERSION: &str = "v1";

/// gRPC 入站消息上限：规范 §3.2 要求 100MB（一帧 IDR 可到数十 MB）。
pub const GRPC_MAX_INBOUND_MESSAGE: usize = 100 * 1024 * 1024;

/// 默认本地端口分配区间（规范 §3.3）。
pub const PORT_RANGE: std::ops::RangeInclusive<u16> = 36_000..=36_999;