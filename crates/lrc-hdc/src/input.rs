//! InputClient：坐标映射、节流、串行化；uitest RPC + uinput 按键（规范 §5）。
//!
//! 纯函数集中在这里（可单测）；真正的 RPC 发送在 session 的控制线程里串行执行。

/// 鼠标键。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    /// uitest agent 的按钮名（规范 §5.1 / jar 反编译确认）。
    pub fn api_name(self) -> &'static str {
        match self {
            MouseButton::Left => "mouseLeft",
            MouseButton::Right => "mouseRight",
            MouseButton::Middle => "mouseMiddle",
        }
    }
}

/// 设备键码（规范 §5.2 + 真机标定）。
pub mod key {
    pub const HOME: u16 = 1;
    pub const BACK: u16 = 2;
    pub const POWER: u16 = 18;
    pub const VOLUME_UP: u16 = 16;
    pub const VOLUME_DOWN: u16 = 17;
    pub const ENTER: u16 = 2054;
    pub const BACKSPACE: u16 = 2055;
    pub const TAB: u16 = 2049;
    pub const DPAD_UP: u16 = 2012;
    pub const DPAD_DOWN: u16 = 2013;
    pub const DPAD_LEFT: u16 = 2014;
    pub const DPAD_RIGHT: u16 = 2015;
    pub const RECENT: u16 = 2720;
}

/// uinput 按键命令（规范 §5.2）。
pub fn uinput_key_command(code: u16) -> String {
    format!("uinput -K -d {code} -u {code}")
}

/// 规范 §5.3 坐标映射：帧坐标 (px,py) → 设备屏幕坐标。
///
/// frame = 视频帧尺寸（SPS 上报，旋转后随之变化）；device = 设备当前屏幕尺寸。
pub fn frame_to_device(px: i32, py: i32, frame: (u32, u32), device: (u32, u32)) -> (i32, i32) {
    if frame.0 == 0 || frame.1 == 0 || device.0 == 0 || device.1 == 0 {
        return (0, 0);
    }
    let x = i64::from(px) * i64::from(device.0) / i64::from(frame.0);
    let y = i64::from(py) * i64::from(device.1) / i64::from(frame.1);
    let max_x = i64::from(device.0 - 1);
    let max_y = i64::from(device.1 - 1);
    (
        x.clamp(0, max_x) as i32,
        y.clamp(0, max_y) as i32,
    )
}

/// 主控端窗口客户区坐标 → 视频帧坐标（铺满拉伸，与 lrc-client 同口径）。
pub fn client_to_frame(cx: i32, cy: i32, client: (u32, u32), frame: (u32, u32)) -> (i32, i32) {
    if client.0 == 0 || client.1 == 0 || frame.0 == 0 || frame.1 == 0 {
        return (0, 0);
    }
    let x = i64::from(cx) * i64::from(frame.0) / i64::from(client.0);
    let y = i64::from(cy) * i64::from(frame.1) / i64::from(client.1);
    let max_x = i64::from(frame.0 - 1);
    let max_y = i64::from(frame.1 - 1);
    (
        x.clamp(0, max_x) as i32,
        y.clamp(0, max_y) as i32,
    )
}

/// 移动事件节流器（规范 §5.4：指针 ≤120 次/秒、触摸 ≤60 次/秒）。
pub struct Throttle {
    min_interval: std::time::Duration,
    last: Option<std::time::Instant>,
}

impl Throttle {
    pub fn new(per_second: u32) -> Self {
        let hz = per_second.max(1);
        Self {
            min_interval: std::time::Duration::from_micros(1_000_000 / u64::from(hz)),
            last: None,
        }
    }

    /// true = 允许发送（否则应合并/丢弃）。
    pub fn allow(&mut self, now: std::time::Instant) -> bool {
        match self.last {
            Some(last) if now.duration_since(last) < self.min_interval => false,
            _ => {
                self.last = Some(now);
                true
            }
        }
    }

    pub fn reset(&mut self) {
        self.last = None;
    }
}

/// 文本注入单次分片上限（字符），防命令行参数过长。
pub const MAX_TEXT_SLICE: usize = 2000;

/// 构造设备端文本注入命令：uitest uiInput inputText <x> <y> '<text>'（规范 §5.2）。
///
/// 坐标是「最后触摸点」的输入焦点锚点；换行拆段、单引号按 shell 规则转义，
/// 控制字符剔除。返回多条命令（换行处插入 ENTER 键命令）。
pub fn build_text_commands(x: i32, y: i32, text: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    for (i, line) in lines.iter().enumerate() {
        let mut start = 0usize;
        while start < line.len() {
            let mut end = (start + MAX_TEXT_SLICE).min(line.len());
            while !line.is_char_boundary(end) {
                end -= 1;
            }
            let slice = &line[start..end];
            start = end;
            commands.push(input_text_command(x, y, slice));
        }
        if i + 1 < lines.len() {
            commands.push(uinput_key_command(key::ENTER));
        }
    }
    commands
}

fn input_text_command(x: i32, y: i32, text: &str) -> String {
    let mut escaped = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if c == '\'' {
            escaped.push_str("'\\''");
        } else if c.is_control() {
            continue;
        } else {
            escaped.push(c);
        }
    }
    format!("uitest uiInput inputText {x} {y} '{escaped}'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_to_device_scales_and_clamps() {
        // 规范 §5.3 公式：x = px * deviceWidth / frameWidth
        assert_eq!(frame_to_device(0, 0, (1080, 2400), (1316, 2832)), (0, 0));
        assert_eq!(
            frame_to_device(1080, 2400, (1080, 2400), (1316, 2832)),
            (1315, 2831)
        );
        assert_eq!(
            frame_to_device(540, 1200, (1080, 2400), (1316, 2832)),
            (658, 1416)
        );
        // 越界钳制到 [0, device-1]
        assert_eq!(frame_to_device(-10, -10, (100, 100), (200, 400)), (0, 0));
        assert_eq!(frame_to_device(1000, 1000, (100, 100), (200, 400)), (199, 399));
        // 退化参数安全
        assert_eq!(frame_to_device(10, 10, (0, 0), (100, 100)), (0, 0));
    }

    #[test]
    fn client_to_frame_matches_stretch_mapping() {
        assert_eq!(client_to_frame(640, 360, (1280, 720), (1920, 1080)), (960, 540));
        assert_eq!(client_to_frame(1279, 719, (1280, 720), (1920, 1080)), (1918, 1078));
    }

    #[test]
    fn throttle_limits_rate() {
        use std::time::{Duration, Instant};
        let mut t = Throttle::new(60); // ~16.6ms
        let now = Instant::now();
        assert!(t.allow(now));
        assert!(!t.allow(now + Duration::from_millis(5)));
        assert!(t.allow(now + Duration::from_millis(17)));
        t.reset();
        assert!(t.allow(now));
    }

    #[test]
    fn text_commands_escape_quotes_and_split_newlines() {
        let cmds = build_text_commands(10, 20, "hello");
        assert_eq!(cmds, vec!["uitest uiInput inputText 10 20 'hello'".to_string()]);
        let cmds = build_text_commands(10, 20, "a'b");
        assert_eq!(cmds[0], "uitest uiInput inputText 10 20 'a'\\''b'");
        let cmds = build_text_commands(10, 20, "a\nb");
        assert_eq!(cmds.len(), 3);
        assert_eq!(cmds[1], uinput_key_command(key::ENTER));
    }

    #[test]
    fn long_text_is_sliced() {
        let text = "x".repeat(MAX_TEXT_SLICE + 5);
        let cmds = build_text_commands(0, 0, &text);
        assert_eq!(cmds.len(), 2);
    }

    #[test]
    fn control_characters_are_stripped() {
        let cmds = build_text_commands(0, 0, "a\u{0007}b");
        assert!(cmds[0].contains("ab"));
    }
}
