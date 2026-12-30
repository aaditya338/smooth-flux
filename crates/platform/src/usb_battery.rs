//! Battery-only queries for the AZOTH, BlackShark V2 Pro 2.4 and Logitech HID++.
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

fn blackshark(dev: &HidDevice) -> Option<u8> {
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
            if !matches!(dev.read_timeout(&mut pending, 5), Ok(1..)) { break; }
        }
        wake()?;
        (0..3).find_map(|_| {
            wake()?;
            query(dev, &request, 150, headset_level)
        })
    });
    mode[11] = 0;
    dev.write(&mode).ok()?;
    level
}

fn logitech(dev: &HidDevice, address: u8) -> Option<(String, u8)> {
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
    let level = ask(index(0x1004)?, 0x10, 0)?[0];
    if level > 100 {
        return None;
    }
    let bytes = ask(index(5)?, 0x10, 0)?;
    let name = std::str::from_utf8(&bytes).ok()?.trim_end_matches(char::from(0));
    if name.is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    Some((name.into(), level))
}

pub fn read() -> Vec<(String, u8)> {
    let mut rows = Vec::new();
    let Ok(api) = HidApi::new() else { return rows };
    let open = |vid, pid, usage| api.device_list().find(|d| d.vendor_id() == vid && d.product_id() == pid && d.usage_page() == 0xff00 && d.usage() == usage)?.open_device(&api).ok();
    if let Some(mouse) = open(0x046d, 0xc095, 2).and_then(|d| logitech(&d, 0xff))
        .or_else(|| open(0x046d, 0xc547, 2).and_then(|d| logitech(&d, 1))) {
        rows.push(mouse);
    }
    let keyboard = open(0x0b05, 0x1a83, 1).and_then(|d| azoth(&d, false)).or_else(|| open(0x0b05, 0x1a85, 1).and_then(|d| azoth(&d, true)));
    if let Some(level) = keyboard {
        rows.push(("ROG AZOTH".into(), level));
    }
    if let Some(level) = open(0x1532, 0x0555, 1).and_then(|d| blackshark(&d)) {
        rows.push(("Razer BlackShark V2 Pro".into(), level));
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
