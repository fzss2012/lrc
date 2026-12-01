use lrc_directory::{Device, DeviceStatus};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

pub fn display_name(id: &str, name: &str, devices: &[Device]) -> String {
    let mut others = devices
        .iter()
        .filter(|d| d.name == name && d.id != id)
        .peekable();
    if others.peek().is_none() {
        return name.into();
    }
    // Use the shortest unambiguous suffix (at least six characters). Device IDs
    // are ASCII, but char iteration also handles names/IDs from older caches.
    let reversed: Vec<char> = id.chars().rev().collect();
    let common = others
        .map(|d| {
            d.id.chars()
                .rev()
                .zip(reversed.iter())
                .take_while(|(a, b)| a == *b)
                .count()
        })
        .max()
        .unwrap_or(0);
    let suffix: String = reversed.iter().take((common + 1).max(6)).rev().collect();
    format!("{name} · {suffix}")
}

pub fn row(device: &Device, devices: &[Device]) -> String {
    let state = match device.status {
        DeviceStatus::Available => "可连接".into(),
        DeviceStatus::Preparing => "正在准备".into(),
        DeviceStatus::Disabled => "被控已关闭".into(),
        DeviceStatus::Busy => "使用中".into(),
        DeviceStatus::Offline => format!("离线 · 最后在线 {}", local_time(device.last_seen)),
    };
    format!(
        "{}    {state}",
        display_name(&device.id, &device.name, devices)
    )
}

pub fn local_time(unix_seconds: u64) -> String {
    if unix_seconds == 0 {
        return "未知".into();
    }
    let Some(ticks) = unix_seconds
        .checked_add(11_644_473_600)
        .and_then(|s| s.checked_mul(10_000_000))
    else {
        return "未知".into();
    };
    let filetime = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&filetime, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return "未知".into();
        }
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

pub fn path_name(path: &str) -> &str {
    match path {
        "direct_udp" => "UDP 直连",
        "relay_udp" => "UDP 中继",
        "tcp" | "direct_tcp" => "TCP 直连",
        "tunnel" | "tunnel_tcp" | "ssh" | "ssh_tunnel" => "SSH 隧道",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_names_are_selectable_even_when_short_ids_collide() {
        let devices: Vec<_> = ["11000000", "22000000"]
            .into_iter()
            .map(|id| Device {
                id: id.into(),
                name: "工作电脑".into(),
                status: DeviceStatus::Available,
                last_seen: 0,
                room: 1,
            })
            .collect();
        assert_ne!(row(&devices[0], &devices), row(&devices[1], &devices));
        assert_eq!(
            display_name(&devices[0].id, "独立名称", &devices),
            "独立名称"
        );
    }
}
