//! 剪贴板文本读写与变化监听（Windows 用 Win32；其它平台是空实现）。
//!
//! 设计：
//! - **watcher 线程**持有唯一一个消息窗口，`WM_CLIPBOARDUPDATE` 到了才读，避免轮询抢剪贴板；
//! - 写剪贴板也在同一个线程里做（`set_text` 只是投递一条消息），不会跟读取互相踩 `OpenClipboard`；
//! - `last` 记录“本端最近一次见到的文本”，对端推来的、自己写的都记进去，用来抑制回声。

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{read_text, write_text, Watcher, spawn};

#[cfg(not(windows))]
mod stub;
#[cfg(not(windows))]
pub use stub::{read_text, write_text, Watcher, spawn};
