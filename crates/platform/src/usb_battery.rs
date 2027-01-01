//! BatteryHub device polling with native AZOTH, BlackShark V2 Pro and Logitech HID++ fallbacks.
use hidapi::{HidApi, HidDevice};
use std::time::{Duration, Instant};

fn query<T>(dev: &HidDevice, request: &[u8], timeout_ms: u64, parse: impl Fn(&[u8]) -> Option<T>) -> Option<T> {
    if dev.write(request).ok()? < request.len() {
        return None;
    }
    let end = Instant::now() + Duration::from_millis(timeout_ms);
    let mut buf = [0; 65];
    while Instant::now() < end {
        let n = dev.read_timeout(&mut buf, 50).ok()?;
        if let Some(value) = parse(&buf[..n]) {
            return Some(value);
        }
    }
    None
}

fn azoth(dev: &HidDevice, wireless: bool) -> Option<u8> {
    let mut request = [0; 65];
    request[..3].copy_from_slice(&[if wireless { 2 } else { 0 }, 0x12, 1]);
    query(dev, &request[..if wireless { 64 } else { 65 }], 300, |r| azoth_level(r, wireless))
}

fn azoth_level(r: &[u8], wireless: bool) -> Option<u8> {
    // Some HID backends pad the write and strip the report ID from the reply.
    let data = r.strip_prefix(&[if wireless { 2 } else { 0 }]).unwrap_or(r);
    let level = *data.get(5)?;
    (data.starts_with(&[0x12, 1]) && level <= 100 && (!wireless || level != 0 || *data.get(8)? != 0)).then_some(level)
}

fn headset_level(r: &[u8]) -> Option<u8> {
    let data = r.strip_prefix(&[2]).unwrap_or(r);
    match data.get(11..15)? {
        [0x21, 1, 1, level] if *level <= 100 => Some(*level),
        _ => None,
    }
}

fn blackshark(dev: &HidDevice) -> Option<(u8, bool)> {
    let mut mode = [0; 64];
    mode[..12].copy_from_slice(&[2, 0x80, 7, 0, 0, 0x50, 0x41, 14, 0, 2, 0xe1, 1]);
    let mut request = [0; 64];
    request[..11].copy_from_slice(&[2, 0x80, 8, 0, 0, 0x50, 0x41, 8, 0, 3, 0x21]);
    // The first frame can be lost after idle. Keep retries inside the radio's ~300 ms sleep window.
    let wake = || {
        dev.write(&mode).ok()?;
        std::thread::sleep(Duration::from_millis(35));
        Some(())
    };
    let level = wake().and_then(|_| {
        let mut pending = [0; 64];
        for _ in 0..32 {
            if !matches!(dev.read_timeout(&mut pending, 5), Ok(1..)) {
                break;
            }
        }
        wake()?;
        (0..3).find_map(|_| {
            wake()?;
            query(dev, &request, 150, headset_level)
        })
    });
    use batteryhub::drivers::blackshark_v2pro::{parse, query_frame, CMD_CHARGING};
    let charging = level.is_some() && query(dev, &query_frame(CMD_CHARGING), 150, |r| parse(r, CMD_CHARGING)).is_some_and(|v| v != 0);
    mode[11] = 0;
    dev.write(&mode).ok()?;
    level.map(|v| (v, charging))
}

fn logitech(dev: &HidDevice, address: u8) -> Option<(String, u8, bool)> {
    // Discover feature indexes each time. C547 can be paired to a different mouse.
    let ask = |index, function: u8, feature: u16| {
        let mut request = [0; 20];
        request[..4].copy_from_slice(&[0x11, address, index, function | 0x0b]);
        request[4..6].copy_from_slice(&feature.to_be_bytes());
        query(dev, &request, 300, |r| {
            let mut payload = [0; 16];
            payload.copy_from_slice(r.strip_prefix(&request[..4])?.get(..16)?);
            Some(payload)
        })
    };
    let index = |feature| Some(ask(0, 0, feature)?[0]).filter(|i| *i != 0);
    let report = ask(index(0x1004)?, 0x10, 0)?;
    let level = report[0];
    if level > 100 {
        return None;
    }
    let bytes = ask(index(5)?, 0x10, 0)?;
    let name = std::str::from_utf8(&bytes).ok()?.trim_end_matches(char::from(0));
    if name.is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    Some((name.into(), level, matches!(report[2], 1 | 2)))
}

fn fallback(mouse_needed: bool, keyboard_needed: bool, headset_needed: bool) -> Vec<(String, u8, bool, &'static str)> {
    let mut rows = Vec::new();
    let Ok(api) = HidApi::new() else { return rows };
    let open = |vid, pid, usage| api.device_list().find(|d| d.vendor_id() == vid && d.product_id() == pid && d.usage_page() == 0xff00 && d.usage() == usage)?.open_device(&api).ok();
    if mouse_needed {
        for (pid, address, via) in [(0xc095, 0xff, "USB cable"), (0xc547, 1, "USB receiver")] {
            if let Some((name, level, charging)) = open(0x046d, pid, 2).and_then(|d| logitech(&d, address)) {
                rows.push((name, level, charging, via));
                break;
            }
        }
    }
    if keyboard_needed {
        let keyboard = open(0x0b05, 0x1a83, 1).and_then(|d| azoth(&d, false)).or_else(|| open(0x0b05, 0x1a85, 1).and_then(|d| azoth(&d, true)));
        if let Some(level) = keyboard {
            rows.push(("ROG AZOTH".into(), level, api.device_list().any(|d| d.vendor_id() == 0x0b05 && d.product_id() == 0x1a83 && level < 100), "USB"));
        }
    }
    if headset_needed {
        if let Some((level, charging)) = open(0x1532, 0x0555, 1).and_then(|d| blackshark(&d)) {
            rows.push(("Razer BlackShark V2 Pro".into(), level, charging, "USB receiver"));
        }
    }
    rows
}

#[test]
fn ignores_receiver_status_and_invalid_capacity() {
    let mut reply = [2, 14, 80, 73, 8, 204, 234, 32, 0, 0, 4, 0, 33, 1, 1, 45];
    assert_eq!(headset_level(&reply), Some(45));
    assert_eq!(headset_level(&reply[1..]), Some(45));
    assert_eq!(headset_level(&[2, 13, 80, 73, 1, 192, 0, 0, 0, 0, 3, 0, 14, 128, 0, 28]), None);
    reply[15] = 255;
    assert_eq!(headset_level(&reply), None);
    reply[12] = 14;
    reply[15] = 50;
    assert_eq!(headset_level(&reply), None);
    assert_eq!(headset_level(&[]), None);
}

#[test]
fn azoth_reports_with_and_without_id() {
    let report = [2, 0x12, 1, 0, 0, 0, 97, 2, 1, 0];
    assert_eq!(azoth_level(&report, true), Some(97));
    assert_eq!(azoth_level(&report[1..], true), Some(97));
    assert_eq!(azoth_level(&[0x12, 1, 0, 0, 0, 0, 0, 0, 0], true), None);
    assert_eq!(azoth_level(&[0x12, 1, 0, 0, 0, 101], true), None);
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub via: String,
    pub key: String,
    pub name: String,
    pub level: Option<u8>,
    pub charging: bool,
    pub status: &'static str,
}

fn from_hub(s: &batteryhub::DeviceStatus, since: u64) -> Reading {
    let status = if !s.connected {
        "Disconnected"
    } else if s.asleep {
        "Sleeping"
    } else if s.awaiting_report || s.measured_at.is_some_and(|at| at.saturating_add(1) < since) {
        "Waiting for update"
    } else if !s.level_text.is_empty() || s.levels > 0 || s.millivolts > 0 {
        "Approximate"
    } else {
        ""
    };
    let level = (status.is_empty() && (0..=100).contains(&s.percent)).then_some(s.percent as u8);
    Reading { via: s.via.clone(), key: s.key.clone(), name: s.name.clone(), level, charging: level.is_some() && s.is_charging(), status }
}

pub fn read(quick: bool) -> Vec<Reading> {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
    let devices = if quick { batteryhub::device::poll_hardware(&[(0x046d, 0xc095), (0x046d, 0xc547), (0x0b05, 0x1a83), (0x0b05, 0x1a85), (0x1532, 0x0555)]) } else { batteryhub::poll_all_devices() };
    let mut rows = Vec::new();
    let mut needed = [true; 3];
    for d in &devices {
        if d.is_system() || d.name.trim().is_empty() {
            continue;
        }
        let mut row = from_hub(d, since);
        let known = match d.hw {
            Some((0x046d, 0xc095 | 0xc547)) if d.kind == batteryhub::DeviceKind::Mouse => Some(0),
            Some((0x0b05, 0x1a83 | 0x1a85)) => Some(1),
            Some((0x1532, 0x0555)) => Some(2),
            _ => None,
        };
        if let Some(i) = known {
            row.key = ["flux:logitech", "flux:azoth", "flux:blackshark"][i].into();
            needed[i] = row.level.is_none();
        }
        rows.push(row);
    }
    if needed.contains(&true) {
        for (name, level, charging, via) in fallback(needed[0], needed[1], needed[2]) {
            let key = match name.as_str() {
                "ROG AZOTH" => "flux:azoth",
                "Razer BlackShark V2 Pro" => "flux:blackshark",
                _ => "flux:logitech",
            };
            if let Some(r) = rows.iter_mut().find(|r| r.key == key || r.name.eq_ignore_ascii_case(&name)) {
                r.via = via.into();
                r.level = Some(level);
                r.charging = charging;
                r.status = "";
            } else {
                rows.push(Reading { via: via.into(), key: key.into(), name, level: Some(level), charging, status: "" });
            }
        }
    }
    rows
}

#[test]
fn invalid_and_cached_reports_are_not_live() {
    let mut s = batteryhub::DeviceStatus { percent: 0, connected: true, ..Default::default() };
    assert_eq!(from_hub(&s, 100).level, Some(0));
    s.percent = 101;
    assert_eq!(from_hub(&s, 100).level, None);
    s.percent = 60;
    s.asleep = true;
    assert_eq!(from_hub(&s, 100).level, None);
    s.asleep = false;
    s.measured_at = Some(10);
    assert_eq!(from_hub(&s, 100).level, None);
}

#[test]
#[ignore = "reads connected hardware"]
fn probe_connected_devices() {
    for quick in [false, true] {
        let start = Instant::now();
        for row in read(quick) {
            println!("{} {:?} charging={} {} {}", row.name, row.level, row.charging, row.status, row.via);
        }
        println!("elapsed {:?}", start.elapsed());
        std::thread::sleep(Duration::from_secs(3));
    }
    println!("Flux comparison {:?}", fallback(true, true, true));
}
