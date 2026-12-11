//! 非 Windows 平台空实现：被控端/控制端都是 Windows 专属，这里只为让 workspace 在 Linux 上能编译。

pub struct Watcher {
    _priv: (),
}

impl Watcher {
    pub fn set_text(&self, _text: &str) {}

    pub fn stop(&self) {}
}

pub fn read_text() -> Option<String> {
    None
}

pub fn write_text(_text: &str) -> bool {
    false
}

pub fn spawn(_sink: impl Fn(String) + Send + 'static) -> Option<Watcher> {
    None
}
