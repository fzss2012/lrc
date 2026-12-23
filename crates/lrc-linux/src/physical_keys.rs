//! 用 XKB 物理键名解析 PC set 1 扫描码，让 X 服务器按当前布局和锁定键解释事件。

use std::collections::HashMap;
use x11rb::protocol::xkb::{ConnectionExt as _, KeyAlias, KeyName, NameDetail, ID};
use x11rb::rust_connection::RustConnection;

#[derive(Default)]
pub(crate) struct PhysicalKeys {
    by_name: HashMap<[u8; 4], u8>,
}

impl PhysicalKeys {
    fn from_names(first_key: u8, names: &[KeyName], aliases: &[KeyAlias]) -> Self {
        let mut by_name = HashMap::new();
        for (keycode, name) in (first_key..=u8::MAX).zip(names) {
            if name.name != [0; 4] {
                by_name.insert(name.name, keycode);
            }
        }
        for alias in aliases {
            if let Some(&keycode) = by_name.get(&alias.real) {
                by_name.entry(alias.alias).or_insert(keycode);
            }
        }
        Self { by_name }
    }

    pub(crate) fn keycode(&self, scancode: u16, extended: bool) -> Option<u8> {
        self.by_name.get(&key_name(scancode, extended)?).copied()
    }
}

pub(crate) fn load_physical_keys(conn: &RustConnection) -> Result<PhysicalKeys, String> {
    let version = conn
        .xkb_use_extension(1, 0)
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    if !version.supported {
        return Err("XKB 1.0 不可用".to_string());
    }
    let reply = conn
        .xkb_get_names(
            ID::USE_CORE_KBD.into(),
            NameDetail::KEY_NAMES | NameDetail::KEY_ALIASES,
        )
        .map_err(|e| e.to_string())?
        .reply()
        .map_err(|e| e.to_string())?;
    let names = reply
        .value_list
        .key_names
        .as_deref()
        .ok_or("缺少 XKB 物理键名")?;
    Ok(PhysicalKeys::from_names(
        reply.first_key,
        names,
        reply.value_list.key_aliases.as_deref().unwrap_or_default(),
    ))
}

/// XKB 键盘几何以行和从左至右的位置命名，如 AD01 在 QWERTY 为 Q，在 AZERTY 为 A。
fn numbered(row: &[u8; 2], column: u8) -> [u8; 4] {
    [row[0], row[1], b'0' + column / 10, b'0' + column % 10]
}

fn key_name(scancode: u16, extended: bool) -> Option<[u8; 4]> {
    let code = u8::try_from(scancode).ok()?;
    if extended {
        return Some(*match code {
            0x1c => b"KPEN",
            0x1d => b"RCTL",
            0x35 => b"KPDV",
            0x37 => b"PRSC",
            0x38 => b"RALT",
            0x45 => b"NMLK",
            0x46 => b"PAUS", // Ctrl+Pause（Break）
            0x47 => b"HOME",
            0x48 => b"UP\0\0",
            0x49 => b"PGUP",
            0x4b => b"LEFT",
            0x4d => b"RGHT",
            0x4f => b"END\0",
            0x50 => b"DOWN",
            0x51 => b"PGDN",
            0x52 => b"INS\0",
            0x53 => b"DELE",
            0x5b => b"LWIN",
            0x5c => b"RWIN",
            0x5d => b"MENU",
            _ => return None,
        });
    }
    Some(match code {
        0x01 => *b"ESC\0",
        0x02..=0x0d => numbered(b"AE", code - 0x01),
        0x0e => *b"BKSP",
        0x0f => *b"TAB\0",
        0x10..=0x1b => numbered(b"AD", code - 0x0f),
        0x1c => *b"RTRN",
        0x1d => *b"LCTL",
        0x1e..=0x28 => numbered(b"AC", code - 0x1d),
        0x29 => *b"TLDE",
        0x2a => *b"LFSH",
        0x2b => *b"BKSL",
        0x2c..=0x35 => numbered(b"AB", code - 0x2b),
        0x36 => *b"RTSH",
        0x37 => *b"KPMU",
        0x38 => *b"LALT",
        0x39 => *b"SPCE",
        0x3a => *b"CAPS",
        0x3b..=0x44 => numbered(b"FK", code - 0x3a),
        0x45 => *b"NMLK",
        0x46 => *b"SCLK",
        0x47 => *b"KP7\0",
        0x48 => *b"KP8\0",
        0x49 => *b"KP9\0",
        0x4a => *b"KPSU",
        0x4b => *b"KP4\0",
        0x4c => *b"KP5\0",
        0x4d => *b"KP6\0",
        0x4e => *b"KPAD",
        0x4f => *b"KP1\0",
        0x50 => *b"KP2\0",
        0x51 => *b"KP3\0",
        0x52 => *b"KP0\0",
        0x53 => *b"KPDL",
        0x54 => *b"PRSC", // Alt+Print Screen（SysRq）
        0x56 => *b"LSGT",
        0x57 => *b"FK11",
        0x58 => *b"FK12",
        _ => return None,
    })
}

/// XKB 未提供对应的物理键名时，沿用 keysym 映射。
pub fn scancode_to_keysym(scancode: u16, extended: bool) -> Option<u32> {
    const XK_BACKSPACE: u32 = 0xff08;
    const XK_TAB: u32 = 0xff09;
    const XK_RETURN: u32 = 0xff0d;
    const XK_ESCAPE: u32 = 0xff1b;
    const XK_HOME: u32 = 0xff50;
    const XK_LEFT: u32 = 0xff51;
    const XK_UP: u32 = 0xff52;
    const XK_RIGHT: u32 = 0xff53;
    const XK_DOWN: u32 = 0xff54;
    const XK_PAGE_UP: u32 = 0xff55;
    const XK_PAGE_DOWN: u32 = 0xff56;
    const XK_END: u32 = 0xff57;
    const XK_INSERT: u32 = 0xff63;
    const XK_DELETE: u32 = 0xffff;
    const XK_SHIFT_L: u32 = 0xffe1;
    const XK_SHIFT_R: u32 = 0xffe2;
    const XK_CONTROL_L: u32 = 0xffe3;
    const XK_CONTROL_R: u32 = 0xffe4;
    const XK_CAPS_LOCK: u32 = 0xffe5;
    const XK_META_L: u32 = 0xffe7;
    const XK_ALT_L: u32 = 0xffe9;
    const XK_ALT_R: u32 = 0xffea;
    const XK_SUPER_L: u32 = 0xffeb;
    const XK_SUPER_R: u32 = 0xffec;
    const XK_MENU: u32 = 0xff67;
    const XK_PRINT: u32 = 0xff61;
    const XK_NUM_LOCK: u32 = 0xff7f;
    const XK_SCROLL_LOCK: u32 = 0xff14;
    const XK_KP_ENTER: u32 = 0xff8d;
    const XK_KP_MULTIPLY: u32 = 0xffaa;
    const XK_KP_ADD: u32 = 0xffab;
    const XK_KP_SUBTRACT: u32 = 0xffad;
    const XK_KP_DIVIDE: u32 = 0xffaf;
    const XK_KP_DECIMAL: u32 = 0xffae;
    const XK_KP_0: u32 = 0xffb0;
    /// 反引号/波浪号键（0x60）
    const ASCII_GRAVE: u32 = 0x60;

    if extended {
        return Some(match scancode {
            0x1c => XK_KP_ENTER,
            0x1d => XK_CONTROL_R,
            0x35 => XK_KP_DIVIDE,
            0x37 => XK_PRINT,
            0x38 => XK_ALT_R,
            0x45 => XK_NUM_LOCK,
            0x47 => XK_HOME,
            0x48 => XK_UP,
            0x49 => XK_PAGE_UP,
            0x4b => XK_LEFT,
            0x4d => XK_RIGHT,
            0x4f => XK_END,
            0x50 => XK_DOWN,
            0x51 => XK_PAGE_DOWN,
            0x52 => XK_INSERT,
            0x53 => XK_DELETE,
            0x5b => XK_SUPER_L,
            0x5c => XK_SUPER_R,
            0x5d => XK_MENU,
            _ => return None,
        });
    }

    Some(match scancode {
        0x01 => XK_ESCAPE,
        0x0e => XK_BACKSPACE,
        0x0f => XK_TAB,
        0x1c => XK_RETURN,
        0x1d => XK_CONTROL_L,
        0x2a => XK_SHIFT_L,
        0x36 => XK_SHIFT_R,
        0x37 => XK_KP_MULTIPLY,
        0x38 => XK_ALT_L,
        0x39 => 0x20,
        0x3a => XK_CAPS_LOCK,
        0x3b..=0x44 => 0xffbe + u32::from(scancode - 0x3b),
        0x45 => XK_NUM_LOCK,
        0x46 => XK_SCROLL_LOCK,
        0x47 => XK_KP_0 + 7,
        0x48 => XK_KP_0 + 8,
        0x49 => XK_KP_0 + 9,
        0x4a => XK_KP_SUBTRACT,
        0x4b => XK_KP_0 + 4,
        0x4c => XK_KP_0 + 5,
        0x4d => XK_KP_0 + 6,
        0x4e => XK_KP_ADD,
        0x4f => XK_KP_0 + 1,
        0x50 => XK_KP_0 + 2,
        0x51 => XK_KP_0 + 3,
        0x52 => XK_KP_0,
        0x53 => XK_KP_DECIMAL,
        0x57 => 0xffc8,
        0x58 => 0xffc9,
        0x5b => XK_META_L,
        0x02..=0x0b => u32::from(b"1234567890"[usize::from(scancode - 0x02)]),
        0x0c => u32::from(b'-'),
        0x0d => u32::from(b'='),
        0x10 => u32::from(b'q'),
        0x11 => u32::from(b'w'),
        0x12 => u32::from(b'e'),
        0x13 => u32::from(b'r'),
        0x14 => u32::from(b't'),
        0x15 => u32::from(b'y'),
        0x16 => u32::from(b'u'),
        0x17 => u32::from(b'i'),
        0x18 => u32::from(b'o'),
        0x19 => u32::from(b'p'),
        0x1a => u32::from(b'['),
        0x1b => u32::from(b']'),
        0x1e => u32::from(b'a'),
        0x1f => u32::from(b's'),
        0x20 => u32::from(b'd'),
        0x21 => u32::from(b'f'),
        0x22 => u32::from(b'g'),
        0x23 => u32::from(b'h'),
        0x24 => u32::from(b'j'),
        0x25 => u32::from(b'k'),
        0x26 => u32::from(b'l'),
        0x27 => u32::from(b';'),
        0x28 => u32::from(b'\''),
        0x29 => ASCII_GRAVE,
        0x2b => u32::from(b'\\'),
        0x2c => u32::from(b'z'),
        0x2d => u32::from(b'x'),
        0x2e => u32::from(b'c'),
        0x2f => u32::from(b'v'),
        0x30 => u32::from(b'b'),
        0x31 => u32::from(b'n'),
        0x32 => u32::from(b'm'),
        0x33 => u32::from(b','),
        0x34 => u32::from(b'.'),
        0x35 => u32::from(b'/'),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn french_layout_uses_the_positions_reported_by_the_server() {
        // AZERTY 的 A 位于 AD01，Q 位于 AC01。X 服务器也可以分配非 evdev 键码。
        let names = [KeyName { name: *b"AC01" }, KeyName { name: *b"AD01" }];
        let keys = PhysicalKeys::from_names(143, &names, &[]);
        assert_eq!(keys.keycode(0x10, false), Some(144));
        assert_eq!(keys.keycode(0x1e, false), Some(143));
        assert_eq!(keys.keycode(0x10, true), None);
        assert_eq!(keys.keycode(0x56, false), None);
    }

    #[test]
    fn keypad_is_distinct_from_navigation_print_and_main_enter() {
        for (scancode, regular, extended) in [
            (0x1c, b"RTRN", b"KPEN"),
            (0x35, b"AB10", b"KPDV"),
            (0x37, b"KPMU", b"PRSC"),
            (0x47, b"KP7\0", b"HOME"),
            (0x48, b"KP8\0", b"UP\0\0"),
            (0x52, b"KP0\0", b"INS\0"),
            (0x53, b"KPDL", b"DELE"),
        ] {
            let names = [KeyName { name: *regular }, KeyName { name: *extended }];
            let keys = PhysicalKeys::from_names(70, &names, &[]);
            assert_eq!(keys.keycode(scancode, false), Some(70));
            assert_eq!(keys.keycode(scancode, true), Some(71));
        }
    }

    #[test]
    fn menu_accepts_the_xkb_alias() {
        let names = [KeyName { name: *b"COMP" }];
        let aliases = [KeyAlias {
            real: *b"COMP",
            alias: *b"MENU",
        }];
        let keys = PhysicalKeys::from_names(135, &names, &aliases);
        assert_eq!(keys.keycode(0x5d, true), Some(135));
    }
}
