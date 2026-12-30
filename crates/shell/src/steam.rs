//! Steam's local content log identifies the active download; library manifests hold byte counts.
use crate::jobs::{Link, Msg};
use crate::state::Act;
use crate::ui::{g, Ui};
use smooth_core::{feeds::vdf, rect};
use smooth_platform::{
    apps,
    image::{self, Pixels},
    util,
};
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq)]
pub struct Download {
    pub id: u32,
    pub name: String,
    pub fraction: f32,
    pub speed: f32,
    pub remaining: u64,
    pub done: bool,
}

pub fn images(root: &Path, id: u32) -> (Option<Pixels>, Option<Pixels>) {
    let cache = root.join("appcache/librarycache");
    let folder = cache.join(id.to_string());
    let art = fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join("library_header.jpg"))
        .chain([folder.join("library_header.jpg"), cache.join(format!("{id}_header.jpg"))])
        .find_map(|p| image::load(&p.to_string_lossy(), 240).ok());
    (art, apps::icon(&root.join("steam.exe").to_string_lossy().replace('/', "\\"), 48, false))
}

#[derive(Default)]
struct Transfer {
    id: u32,
    start: u64,
    total: u64,
    rate: f32,
    done: bool,
}

fn activity(log: &str) -> Transfer {
    let mut a = Transfer::default();
    for line in log.lines() {
        let Some((_, event)) = line.split_once("] ") else { continue };
        if event.starts_with("Client version:") {
            a = Transfer::default();
        }
        if let Some(rate) = event.strip_prefix("Current download rate: ").and_then(|r| r.strip_suffix(" Mbps")).and_then(|r| r.parse::<f32>().ok()) {
            a.rate = rate / 8.0;
        }
        let Some((id, msg)) = event.strip_prefix("AppID ").and_then(|s| s.split_once(' ')) else { continue };
        let Ok(id) = id.parse::<u32>() else { continue };
        if let Some((start, total)) = msg.strip_prefix("update started : download ").and_then(|s| s.split_once(',')).and_then(|(s, _)| s.split_once('/')) {
            if let (Ok(start), Ok(total)) = (start.parse(), total.parse()) {
                if total > 0 {
                    a = Transfer { id, start, total, ..Default::default() };
                }
            }
        } else if msg.contains("Running Update,Downloading") && !msg.contains("Stopping") && a.id != id {
            a = Transfer { id, ..Default::default() };
        } else if a.id == id {
            if msg.starts_with("finished update,") || msg.contains("scheduler finished : removed from schedule (result No Error") {
                a.done = true;
            } else if !a.done && (msg.contains("update canceled") || msg.contains("Paused") || msg.contains("Canceled") || msg.starts_with("scheduler finished") || msg.ends_with("changed : None")) {
                a = Transfer::default();
            }
        }
    }
    a
}

fn read_log(path: &Path) -> std::io::Result<Transfer> {
    let mut file = fs::File::open(path)?;
    let offset = file.metadata()?.len().saturating_sub(256 * 1024);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(256 * 1024).read_to_end(&mut bytes)?;
    Ok(activity(&String::from_utf8_lossy(&bytes)))
}

fn value(text: &str, key: &str) -> u64 {
    vdf(text, key).first().and_then(|v| v.parse().ok()).unwrap_or(0)
}

#[derive(Default)]
struct Meter {
    last: Option<(Instant, u64, u64)>,
    checkpoint: u64,
    estimate: u64,
    speed: f32,
}

impl Meter {
    fn sample(&mut self, now: Instant, counters: Option<(u64, u64)>, bytes: u64, total: u64) -> (f32, f32, u64) {
        let previous = self.last.take();
        self.last = counters.map(|(rx, io)| (now, rx, io));
        // Steam checkpoints its manifest intermittently. Never add an interval twice when it catches up.
        let delta = match (previous, self.last) {
            (Some((then, rx, io)), Some((_, new_rx, new_io))) if now.duration_since(then).as_secs_f32() <= 5.0 => {
                let seconds = now.duration_since(then).as_secs_f32().max(0.1);
                // Neither counter alone identifies game payload. Bound the estimate by both.
                let received = new_rx.saturating_sub(rx).min(new_io.saturating_sub(io));
                let rate = received as f32 / seconds / 1e6;
                self.speed = if rate < 0.01 {
                    0.0
                } else if self.speed == 0.0 {
                    rate
                } else {
                    0.7 * self.speed + 0.3 * rate
                };
                received
            }
            _ => {
                self.speed = 0.0;
                0
            }
        };
        if bytes != self.checkpoint || previous.is_none() {
            self.estimate = bytes;
            self.checkpoint = bytes;
        } else {
            self.estimate = self.estimate.saturating_add(delta).min(total);
        }
        let fraction = (self.estimate as f32 / total.max(1) as f32).min(0.99);
        let eta = if self.speed > 0.0 { (total.saturating_sub(self.estimate) as f32 / (self.speed * 1e6)).ceil() as u64 } else { 0 };
        (fraction, self.speed, eta)
    }
}

pub fn watch(link: Link) {
    util::thread("Steam downloads", move || {
        let mut libs = apps::steam_libs();
        let Some(root) = libs.first().cloned() else { return };
        let log = root.join("logs/content_log.txt");
        let mut stamp = None;
        let mut current = Transfer::default();
        let mut last: Option<Download> = None;
        let mut completed = None;
        let mut meter = Meter::default();
        loop {
            let meta = fs::metadata(&log).ok();
            let next = meta.as_ref().and_then(|m| Some((m.modified().ok()?, m.len())));
            if stamp != next {
                if let Ok(info) = read_log(&log) {
                    if info.id != current.id && info.id != 0 {
                        libs = apps::steam_libs();
                    }
                    current = info;
                    stamp = next;
                }
            }
            let mut update = None;
            let id = current.id;
            let fresh = next.is_some_and(|(time, _)| time.elapsed().unwrap_or_default().as_secs() < 180);
            let changed = last.as_ref().is_none_or(|d| d.id != id);
            if fresh && id != 0 && !current.done {
                completed = None;
                let path = format!("steamapps/appmanifest_{id}.acf");
                let text = libs.iter().find_map(|dir| fs::read_to_string(dir.join(&path)).ok()).unwrap_or_default();
                let total = value(&text, "BytesToDownload");
                let bytes = value(&text, "BytesDownloaded");
                let (bytes, total) = if total == 0 || (bytes >= total && current.total > 0 && current.total != total) { (current.start, current.total.max(1)) } else { (bytes.min(total), total) };
                if changed {
                    meter = Meter::default();
                }
                let (fraction, speed, remaining) = meter.sample(Instant::now(), smooth_platform::stats::steam_counters(), bytes.max(current.start), total);
                let name = vdf(&text, "name").first().map_or_else(|| format!("Steam · {id}"), |s| s.to_string());
                update = Some(Download { id, name, fraction, speed, remaining, done: false });
            } else if current.done && !changed && fresh {
                let since = completed.get_or_insert_with(Instant::now);
                if since.elapsed().as_secs() < 4 {
                    update = last.clone();
                    if let Some(d) = &mut update {
                        d.done = true;
                    }
                }
            }
            if update != last {
                let (art, logo) = if changed && update.is_some() { images(&root, id) } else { (None, None) };
                link.send(Msg::Steam(update.clone(), art, logo));
                last = update;
            }
            std::thread::sleep(Duration::from_secs(if last.is_some() { 1 } else { 3 }));
        }
    });
}

pub fn open() -> Act {
    Act::Url("steam://open/downloads".into())
}

fn rate(mbps: f32) -> String {
    if mbps >= 1000. {
        format!("{:.2} Gbps", mbps / 1000.)
    } else if mbps >= 1. {
        format!("{mbps:.1} Mbps")
    } else if mbps > 0. {
        format!("{:.0} Kbps", mbps * 1000.)
    } else {
        "Measuring…".into()
    }
}

fn eta(seconds: u64) -> String {
    match seconds {
        0 => "Estimating…".into(),
        1..=59 => format!("{seconds}s left"),
        60..=3599 => format!("{} min left", seconds.div_ceil(60)),
        s => format!("{}h {:02}m left", s / 3600, s % 3600 / 60),
    }
}

pub fn draw(ui: &mut Ui, expanded: bool) {
    let Some(d) = &ui.st.steam else { return };
    let c = ui.c;
    let area = ui.p.area();
    let progress = ui.st.steam_progress.value(Instant::now()).clamp(0., 1.);
    let pct = format!("{:.0}%", progress * 100.);
    let speed = rate(d.speed * 8.);
    let logo = |r| {
        if let Some(b) = &ui.st.steam_logo {
            ui.p.image_fit(b, r, 1.);
        } else {
            ui.p.icon(g::DOWNLOAD, r, r.h * 0.85, c.text);
        }
    };
    if !expanded {
        let cy = area.cy();
        let badge = rect(8., cy - 13., 26., 26.);
        if d.done {
            ui.p.circle(badge.cx(), cy, 12., c.good.alpha(0.16));
            ui.p.icon(g::CHECK, badge, 14., c.good);
            ui.text("Download complete", rect(42., 0., area.w - 50., area.h), 12.5, 600, c.text);
        } else {
            ui.p.ring(badge.cx(), cy, 12., 2.25, progress, c.accent, c.track);
            logo(badge.center(17., 17.));
            let chip = rect(area.w - 54., cy - 12., 46., 24.);
            ui.p.fill(chip, 12., c.accent.alpha(0.16));
            ui.center(&pct, chip, 12., 650, c.text);
            ui.center(&speed, rect(34., 0., chip.x - 34., area.h), 13., 600, c.text);
        }
        return;
    }
    let mut a = area.inset(16., 14.);
    let mut head = a.cut_top(46.);
    if let Some(b) = &ui.st.steam_art {
        let cover = head.cut_left(96.);
        ui.p.image(b, cover, 9., 1.);
        ui.p.stroke(cover, 9., 1., c.rim.0);
    } else {
        let tile = head.cut_left(46.);
        ui.p.fill_gradient(tile, 13., &[(0., c.accent.alpha(0.32)), (1., c.accent.alpha(0.08))], false);
        ui.p.stroke(tile, 13., 1., c.rim.0);
        logo(tile.center(27., 27.));
    }
    head.cut_left(12.);
    ui.text("Steam Downloads", head.cut_top(19.), 12., 500, c.dim);
    ui.text(&d.name, head, 17., 650, c.text);
    let mut line = a.cut_top(32.);
    ui.right(&pct, line.cut_right(46.), 13., 650, c.text);
    let rail = line.center(line.w, 6.);
    ui.p.fill(rail, 3., c.track);
    if progress > 0. {
        let fill = rect(rail.x, rail.y, (rail.w * progress).max(6.), rail.h);
        ui.p.fill_gradient(fill, 3., &[(0., c.accent), (1., c.accent.mix(c.text, 0.24))], true);
    }
    ui.p.icon(g::DOWNLOAD, a.cut_left(15.), 13., c.accent);
    a.cut_left(6.);
    ui.text(&speed, a.cut_left(100.), 13., 550, c.text);
    ui.right(&eta(d.remaining), a, 13., 500, c.dim);
    ui.spot(area, "Open Steam Downloads", 24., open()).glow = None;
}

#[test]
fn compact_download_labels() {
    assert_eq!(rate(0.), "Measuring…");
    assert_eq!(rate(0.5), "500 Kbps");
    assert_eq!(rate(1250.), "1.25 Gbps");
    assert_eq!(eta(0), "Estimating…");
    assert_eq!(eta(1380), "23 min left");
    assert_eq!(eta(3900), "1h 05m left");
}

#[test]
fn steam_log_lifecycle() {
    let start = "[time] AppID 42 update started : download 80/100, store 0/0\n[time] Current download rate: 80.000 Mbps";
    let a = activity(start);
    assert_eq!((a.id, a.start, a.total, a.rate), (42, 80, 100, 10.0));
    assert!(activity(&format!("{start}\n[time] AppID 42 finished update, 1 mounted depot")).done);
    assert_eq!(activity(&format!("{start}\n[time] AppID 42 App update changed : None")).id, 0);
    assert_eq!(activity(&format!("{start}\n[time] Client version: 42")).id, 0);
}

#[test]
fn steam_between_checkpoints() {
    let mut m = Meter::default();
    let t = Instant::now();
    let total = 71_069_725_968;
    m.sample(t, Some((0, 0)), 1_100_000_000, total);
    let (fraction, speed, eta) = m.sample(t + Duration::from_secs(1), Some((26_350_000, 30_000_000)), 1_100_000_000, total);
    assert!(fraction > 0.015 && (speed * 8.0 - 210.8).abs() < 0.01 && (2600..2700).contains(&eta));
    m.sample(t + Duration::from_secs(2), Some((52_700_000, 60_000_000)), 1_150_000_000, total);
    assert_eq!(m.estimate, 1_150_000_000);
    let (_, speed, eta) = m.sample(t + Duration::from_secs(3), Some((90_000_000, 60_000_000)), 1_150_000_000, total);
    assert_eq!((speed, eta), (0.0, 0));
    assert_eq!(m.estimate, 1_150_000_000);
}
