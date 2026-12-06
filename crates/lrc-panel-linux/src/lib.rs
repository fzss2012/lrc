//! Linux 控制面板（X11）。
//!
//! 与 Windows 的 `lrc-panel` 对应：普通用户双击即可管理本机被控端
//! （启动/暂停/重启、允许远程接入隧道、设置），以及打开远程画面去看别的电脑。
//!
//! 平台差异全部收敛在本 crate：X11 窗口/事件、中文字体、开机自启、进程与端口
//! 探测的系统差异。监督逻辑（lrc-supervisor）保持跨平台。
//!
//! 模块分工：
//! - `window`：X11 窗口、事件（键鼠/关闭/焦点）、DPI、present
//! - `draw`：纯像素绘制原语（矩形/圆角/半透明合成）
//! - `text`：内嵌中文字体 + 字形缓存 + 单行/换行排版
//! - `panel`：控件布局、状态文案（面向普通用户）、交互状态机
//! - `app`：事件循环、监督器 IPC 轮询、远程视口进程
#![cfg(target_os = "linux")]

pub mod app;
pub mod draw;
pub mod panel;
pub mod text;
pub mod window;

pub mod personal;
