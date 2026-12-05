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
