//! Quick settings: what the status island grows into.
use super::bar::{battery_glyph, net_glyph, percent, volume_glyph};
use crate::state::*;
use crate::ui::*;
use smooth_core::color::Color;
use smooth_core::config::Tile;
use smooth_core::i18n::tr;
use smooth_core::{rect, Rect};
use smooth_platform::power::Mode;
use std::rc::Rc;

const W: f32 = 384.0;
const PAD: f32 = 16.0;
const TRAY_COLS: usize = 8;

fn tray(st: &State) -> Vec<usize> {
    st.tray.iter().enumerate().filter(|(_, i)| i.available()).map(|(i, _)| i).collect()
}

fn tray_label(st: &State, i: usize) -> String {
    let tip = &st.tray[i].tip;
    if tip.is_empty() {
        tr("App in the background").to_string()
    } else {
        tip.replace(['\r', '\n'], " ")
    }
}

pub(super) fn toggle_pin(key: String) -> Act {
    Act::Set(Rc::new(move |cfg| cfg.bar.toggle_tray_pin(&key)))
}

pub(super) fn tray_icon(ui: &mut Ui, i: usize, q: Rect) {
    let tip = tray_label(ui.st, i);
    let s = ui.spot(q, &tip, 11.0, Act::Tray(i));
    s.alt = Act::TrayMenu(i);
    s.tip = Some(tip);
    ui.picture(&IconRef::File(format!("tray:{i}")), q.center(16.0, 16.0));
}
fn brightness(st: &State, ctx: Ctx) -> Option<&smooth_platform::power::Screen> {
    st.screens.iter().find(|s| s.monitor == ctx.monitor)
}

#[test]
fn brightness_never_controls_a_different_screen() {
    let look = smooth_platform::util::SystemLook { dark: true, transparency: true, animations: true, h24: true, language: "en", accent: None };
    let mut st = State::new(Default::default(), look);
    let ctx = Ctx { apps: 10, monitor: 1, w: 1920.0, h: 1080.0 };
    st.screens.push(smooth_platform::power::Screen { monitor: 2, level: 0.5 });
    assert!(brightness(&st, ctx).is_none());
    st.screens.push(smooth_platform::power::Screen { monitor: 1, level: 0.3 });
    assert_eq!(brightness(&st, ctx).unwrap().level, 0.3);
}

const SLIDER_HEADER: f32 = 16.0;

pub fn size(st: &State, ctx: Ctx, q: Quick) -> (f32, f32) {
    let h = match q {
        Quick::Main => {
            let sliders = 1.0 + brightness(st, ctx).is_some() as u8 as f32;
            let n = tray(st).len().div_ceil(TRAY_COLS) as f32;
            PAD * 2.0 + 2.0 * 62.0 + 8.0 + 12.0 + sliders * (48.0 + SLIDER_HEADER) + 2.0 * 66.0 + 8.0 + 12.0 + if n > 0.0 { 28.0 + n * 42.0 + 8.0 } else { 0.0 } + 36.0
        }
        Quick::Wifi => 440.0,
        Quick::Bluetooth => {
            let rows = st.net.devices.len().clamp(2, 6) as f32;
            (PAD * 2.0 + 48.0 + rows * 56.0 + 46.0).clamp(270.0, 480.0)
        }
        Quick::Tray => (PAD * 2.0 + 48.0 + tray(st).len().max(1) as f32 * 46.0).min(500.0),
        Quick::Sound => (PAD * 2.0 + 48.0 + 28.0 + st.sound.devices.len() as f32 * 44.0).min(620.0),
        Quick::Power => PAD * 2.0 + 48.0 + if st.battery.is_some() { 76.0 } else { 0.0 } + if st.mode.is_some() { 28.0 + 40.0 + 12.0 } else { 0.0 } + 28.0 + st.plans.len() as f32 * 42.0 + 44.0,
    };
    (W, h.min(ctx.h - 24.0))
}

pub fn draw(ui: &mut Ui, q: Quick) {
    let a = ui.p.area().inset(PAD, PAD);
    match q {
        Quick::Main => main(ui, a),
        Quick::Tray => {
            let mut a = a;
            head(ui, &mut a, tr("Show on the bar"), None);
            let n = tray(ui.st).len();
            if n == 0 {
                ui.center(tr("No tray icons"), a, 13.0, 400, ui.c.dim);
            } else {
                ui.out.body = Some((a, n as f32 * 46.0));
            }
        }
        Quick::Wifi => wifi(ui, a),
        Quick::Bluetooth => bluetooth(ui, a),
        Quick::Sound => {
            let mut a = a;
            head(ui, &mut a, tr("Sound"), None);
            let st = ui.st;
            ui.out.body = Some((a, 28.0 + st.sound.devices.len() as f32 * 44.0));
        }
        Quick::Power => power(ui, a),
    }
}

fn head(ui: &mut Ui, a: &mut Rect, title: &str, switch: Option<(bool, Act)>) {
    let mut h = a.cut_top(36.0);
    a.cut_top(12.0);
    ui.icon_button(h.cut_left(34.0).center(32.0, 32.0), g::BACK, tr("Back"), Act::Open(What::Quick(Quick::Main)));
    h.cut_left(8.0);
    if let Some((on, act)) = switch {
        ui.toggle(h.cut_right(66.0).inset(8.0, 0.0), 0.0, 12.0, on, title, act);
    }
    ui.text(title, h, 15.0, 600, ui.c.text);
}

/// A wide tile: the left part switches, the arrow leads further.
#[allow(clippy::too_many_arguments)]
fn wide(ui: &mut Ui, r: Rect, glyph: char, title: &str, sub: &str, on: bool, act: Act, more: Option<Act>) {
    let c = ui.c;
    ui.p.fill(r, 17.0, if on { c.accent.alpha(0.24) } else { c.card });
    let sound = matches!(act, Act::Mute);
    let s = ui.spot(r, &format!("{title}: {sub}"), 17.0, act);
    s.role = Role::Toggle(on);
    if sound {
        s.tip = Some(sub.to_owned());
    }
    let mut a = r.inset(11.0, 0.0);
    let i = a.cut_left(36.0).center(36.0, 36.0);
    ui.p.circle(i.cx(), i.cy(), 18.0, if on { c.accent } else { c.track });
    ui.p.icon(glyph, i, 16.0, if on { c.on_accent } else { c.text });
    a.cut_left(10.0);
    if let Some(m) = more {
        let b = a.cut_right(22.0);
        ui.p.icon(g::RIGHT, b, 11.0, c.dim);
        ui.spot(rect(b.x - 6.0, r.y, r.right() - b.x + 6.0, r.h), &format!("{title}: {}", tr("more")), 17.0, m);
    }
    ui.text(title, rect(a.x, a.cy() - 18.0, a.w, 18.0), 13.0, 600, c.text);
    let mut label = sub;
    if sound && ui.p.measure(sub, 11.5, 400) > a.w {
        if let Some((kind, _)) = sub.split_once(" (").filter(|(kind, _)| !kind.is_empty()) {
            label = kind;
        }
    }
    ui.text(label, rect(a.x, a.cy() + 1.0, a.w, 16.0), 11.5, 400, c.dim);
}

fn small(ui: &mut Ui, r: Rect, glyph: char, label: &str, on: Option<bool>, act: Act) {
    let c = ui.c;
    let lit = on == Some(true);
    ui.p.fill(r, 15.0, if lit { c.accent } else { c.card });
    ui.p.icon(glyph, rect(r.x, r.y + 9.0, r.w, 24.0), 17.0, if lit { c.on_accent } else { c.text });
    ui.center(label, rect(r.x + 3.0, r.bottom() - 25.0, r.w - 6.0, 16.0), 10.8, 400, if lit { c.on_accent } else { c.dim });
    let s = ui.spot(r, label, 15.0, act);
    if let Some(v) = on {
        s.role = Role::Toggle(v);
    }
}

pub fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Efficiency => tr("Efficiency"),
        Mode::Balanced => tr("Balanced"),
        Mode::Performance => tr("Performance"),
    }
}

// RangeSlider proportions from bilalgursen/liquid-glass, scaled to the native row heights.
fn slider_unit(r: Rect) -> f32 {
    if r.h <= 26.0 {
        0.135
    } else if r.h <= 30.0 {
        0.20
    } else {
        9.0 / 32.0
    }
}

fn thumb_rect(r: Rect, v: f32, press: f32, velocity: f32) -> Rect {
    let u = slider_unit(r);
    let p = press.clamp(-0.12, 1.15);
    let clear = p.clamp(0.0, 1.0);
    let length = r.w - r.h;
    let stretch = (velocity * length / u * 0.00009).clamp(-0.04, 0.04);
    let w = (132.0 + 113.0 * p) * u * (1.0 + stretch.abs());
    let h = (68.0 + 52.0 * p) * u * (1.0 - stretch.abs() * 0.45);
    let x = r.x + r.h * 0.5 + length * v - u * (22.0 * clear + stretch * 60.0);
    let inset = (w * 0.5 * (1.0 - 0.44 * clear)).max(w * 0.5 - 6.0);
    let center = if r.w <= 2.0 * inset { r.cx() } else { x.clamp(r.x + inset, r.right() - inset) };
    rect(center - w * 0.5, r.cy() - h * 0.5, w, h)
}

pub fn grab_offset(r: Rect, v: f32, x: f32) -> Option<f32> {
    let thumb = thumb_rect(r, v, 0.0, 0.0);
    let dx = x - thumb.cx();
    (dx.abs() <= thumb.w * 0.5 + slider_unit(r) * 8.0).then_some(dx)
}

pub(crate) fn glass_slider(ui: &mut Ui, mut r: Rect, value: f32, glyph: Option<char>, label: &str, slide: Slide) {
    let c = ui.c;
    let v = value.clamp(0.0, 1.0);
    if let Some(gl) = glyph {
        let mut header = r.cut_top(SLIDER_HEADER).inset(7.0, 0.0);
        ui.right(&super::bar::percent(v), header.cut_right(56.0), 12.0, 600, c.dim);
        ui.text(label, header, 12.0, 600, c.text);
        ui.p.icon(gl, r.cut_left(32.0), 17.0, c.text);
    }
    let (press, position, velocity) = if ui.st.held_slider.as_ref() == Some(&slide) {
        let now = std::time::Instant::now();
        let x = ui.st.slider_position.value(now);
        (ui.st.slider_press.value(now), x.clamp(0.0, 1.0), ui.st.slider_velocity)
    } else {
        (0.0, v, 0.0)
    };
    if !ui.st.cfg.look.liquid_controls {
        let radius = r.h * 0.5;
        ui.p.fill(r, radius, c.track);
        ui.p.fill(rect(r.x, r.y, r.h + (r.w - r.h) * position, r.h), radius, c.accent);
    } else {
        let thumb = thumb_rect(r, position, press, velocity);
        let h = 32.0 * slider_unit(r);
        let track = r.center(r.w - r.h + h, h);
        let end = r.x + r.h * 0.5 + (r.w - r.h) * position;
        let clear = press.clamp(0.0, 1.0);
        let radius = thumb.h * 0.5;
        let rest = c.text.alpha(0.15);
        ui.p.fill(thumb.offset(0.0, 1.2), radius, Color::BLACK.alpha(0.14));
        ui.p.fill(track, h * 0.5, rest);
        if position > 0.0 {
            ui.p.fill(rect(track.x, track.y, end - track.x, h), h * 0.5, c.accent);
        }
        if clear > 0.0 {
            ui.p.lens_edges(thumb, track, end, c.accent, rest);
            ui.p.fill_gradient(thumb, radius, &[(0.0, Color::WHITE.alpha(0.025)), (0.42, Color::WHITE.alpha(0.115)), (1.0, Color::WHITE.alpha(0.035))], true);
            ui.p.stroke(thumb, radius, 0.95, Color::WHITE.alpha(clear * 0.22));
        }
        if clear < 1.0 {
            let edge = smooth_core::color::rgb(0xe9ebef).alpha(1.0 - clear);
            ui.p.fill_gradient(thumb, radius, &[(0.0, edge), (0.28, Color::WHITE.alpha(1.0 - clear)), (0.7, Color::WHITE.alpha(1.0 - clear)), (1.0, edge)], false);
        }
    }
    let s = ui.spot(r, label, r.h / 2.0, Act::Slide(slide));
    s.role = Role::Slider;
    s.glow = None;
    s.value = v;
}

#[test]
fn slider_grab_preserves_value_and_lens_fits() {
    let main = rect(0.0, 0.0, 272.0, 38.0);
    assert_eq!(thumb_rect(rect(0.0,0.0,40.0,38.0),0.5,1.0,0.0).cx(),20.0);
    let lens = thumb_rect(main, 0.56, 1.0, 0.0);
    assert_eq!(lens.h, 33.75);
    assert!((main.x + 19.0 + 234.0 * 0.56 - lens.cx() - 6.1875).abs() < 0.001);
    for (w, h) in [(272.0, 18.0), (132.0, 28.0), (220.0, 30.0), (272.0, 38.0)] {
        let row = rect(5.0, 0.0, w, h);
        for v in [0.0, 0.25, 0.5, 1.0] {
            let idle = thumb_rect(row, v, 0.0, 0.0);
            let held = thumb_rect(row, v, 1.0, 0.0);
            assert!(held.w > idle.w && held.h <= h);
            let x = idle.cx() + 5.0;
            let offset = grab_offset(row, v, x).unwrap();
            assert_eq!((x - offset - row.x - h / 2.0) / (row.w - h), v);
            assert!(grab_offset(row, v, idle.cx() + 30.0).is_none());
        }
    }
}

pub fn slider_rows(ui: &mut Ui, a: &mut Rect) {
    let top = a.y;
    let first = ui.out.spots.len();
    let st = ui.st;
    if let Some(s) = brightness(st, ui.ctx) {
        glass_slider(ui, a.cut_top(38.0 + SLIDER_HEADER), s.level, Some(g::SUN), tr("Brightness"), Slide::Brightness(s.monitor));
        a.cut_top(10.0);
    }
    let mut volume = a.cut_top(38.0 + SLIDER_HEADER);
    let mut button = volume.cut_right(38.0);
    button.cut_top(SLIDER_HEADER);
    volume.cut_right(6.0);
    glass_slider(ui, volume, if st.sound.muted { 0.0 } else { st.sound.volume }, Some(volume_glyph(st)), tr("Volume"), Slide::Volume);
    a.cut_top(10.0);

    let label = tr("Volume mixer");
    let toggle = ui.icon_button(button, if st.mixer { g::UP } else { g::DOWN }, label, Act::Mixer);
    toggle.role = Role::Toggle(st.mixer);
    toggle.tip = Some(label.into());

    ui.out.slider_rows = Some((rect(a.x, top, a.w, a.y - top), first));
}

fn main(ui: &mut Ui, mut a: Rect) {
    let (st, c) = (ui.st, ui.c);
    let n = &st.net;
    let row = a.cut_top(62.0).columns(2, 8.0);
    let name = if n.name.is_empty() { tr("Not connected") } else { &n.name };
    match n.wifi {
        Some(on) if n.wireless || n.name.is_empty() => {
            wide(ui, row[0], if on { net_glyph(st) } else { g::WIFI[0] }, "Wi-Fi", if on { name } else { tr("Off") }, on, Act::Wifi(!on), Some(Act::Open(What::Quick(Quick::Wifi))))
        }
        w => wide(
            ui,
            row[0],
            net_glyph(st),
            tr("Network"),
            name,
            n.online,
            if w.is_some() { Act::Open(What::Quick(Quick::Wifi)) } else { Act::Url("ms-settings:network".into()) },
            w.map(|_| Act::Open(What::Quick(Quick::Wifi))),
        ),
    }
    let bt = n.bluetooth.unwrap_or(false);
    let sub = match n.devices.iter().find(|d| d.connected) {
        _ if n.bluetooth.is_none() => tr("Not available"),
        _ if !bt => tr("Off"),
        Some(d) => &d.name,
        None => tr("On"),
    };
    wide(ui, row[1], g::BLUETOOTH, "Bluetooth", sub, bt, Act::Bluetooth(!bt), n.bluetooth.map(|_| Act::Open(What::Quick(Quick::Bluetooth))));
    a.cut_top(8.0);
    let row = a.cut_top(62.0).columns(2, 8.0);
    let out = st.sound.devices.iter().find(|d| d.id == st.sound.device);
    wide(
        ui,
        row[0],
        if out.is_some_and(|d| d.headphones) { g::HEADPHONES } else { g::SPEAKER },
        tr("Sound"),
        out.map_or(tr("No output"), |d| &d.name),
        !st.sound.muted && out.is_some(),
        Act::Mute,
        Some(Act::Open(What::Quick(Quick::Sound))),
    );
    let plan = st.mode.map(mode_name).or(st.plans.iter().find(|p| p.active).map(|p| p.name.as_str())).unwrap_or("");
    let saver = st.battery.is_some_and(|b| b.saver) || st.mode == Some(Mode::Efficiency);
    wide(ui, row[1], if saver { g::LEAF } else { g::SPEED }, tr("Power"), plan, saver, Act::Open(What::Quick(Quick::Power)), Some(Act::Open(What::Quick(Quick::Power))));
    a.cut_top(12.0);
    slider_rows(ui, &mut a);
    shortcuts(ui, a.cut_top(152.0));
    let icons = tray(st);
    if !icons.is_empty() {
        let mut heading = a.cut_top(28.0).inset(4.0, 0.0);
        let label = tr("Pin icons");
        let width = ui.p.measure(label, 13.0, 600) + 40.0;
        ui.button(heading.cut_right(width), Some(g::PIN), label, Kind::Normal, Act::Open(What::Quick(Quick::Tray)));
        ui.text(tr("In the background"), heading, 12.5, 600, c.dim);
        for row in icons.chunks(TRAY_COLS) {
            for (i, r) in row.iter().zip(a.cut_top(42.0).columns(TRAY_COLS, 0.0)) {
                tray_icon(ui, *i, r.center(38.0, 38.0));
            }
        }
        a.cut_top(8.0);
    }
    let mut foot = a.cut_top(36.0);
    ui.icon_button(foot.cut_right(36.0), g::POWER, tr("Power"), Act::Open(What::Menu(Menu::Power)));
    ui.icon_button(foot.cut_right(36.0), g::SETTINGS, tr("Settings"), Act::Open(What::Settings(Page::General)));
    ui.icon_button(foot.cut_right(36.0), g::LOCK, tr("Lock"), Act::Session(Session::Lock));
    if let Some(b) = &st.battery {
        ui.p.icon(battery_glyph(b), foot.cut_left(24.0), 18.0, c.text);
        foot.cut_left(6.0);
        let left = b.minutes.map(|m| format!(" · {}", smooth_core::i18n::span(m as i64 * 60))).unwrap_or_default();
        ui.text(&(smooth_core::i18n::percent(b.percent) + &left), foot, 12.5, 400, c.dim);
    } else if let Some(m) = st.in_use.microphone.first() {
        ui.p.icon(g::MIC, foot.cut_left(20.0), 14.0, c.warn);
        foot.cut_left(6.0);
        ui.text(&tr("{} is listening").replace("{}", &st.app_name(m)), foot, 12.5, 400, c.dim);
    }
}

fn shortcuts(ui: &mut Ui, mut a: Rect) {
    let (st, c) = (ui.st, ui.c);
    let focus = st.timer.as_ref().is_some_and(|t| t.focus);
    let tiles: [(char, &str, Option<bool>, Act); 8] = [
        (g::BELL, tr("Quiet"), Some(st.cfg.alerts.do_not_disturb), Act::Set(Rc::new(|c| c.alerts.do_not_disturb ^= true))),
        (g::FOCUS, tr("Focus"), Some(focus), if focus { Act::TimerStop } else { Act::Focus }),
        (g::BRUSH, if c.dark { tr("Dark") } else { tr("Light") }, Some(c.dark), {
            let dark = c.dark;
            Act::Set(Rc::new(move |c| c.look.theme = if dark { smooth_core::config::Theme::Light } else { smooth_core::config::Theme::Dark }))
        }),
        (g::PICTURE, tr("Screenshot"), None, Act::Url("ms-screenclip:".into())),
        (g::PICKER, tr("Colour picker"), None, Act::ColorPicker),
        (g::NIGHT, tr("Night light"), None, Act::Url("ms-settings:nightlight".into())),
        (g::CAST, tr("Cast"), None, Act::Url("ms-settings-connectabledevices:devicediscovery".into())),
        (g::ACCESS, tr("Accessibility"), None, Act::Url("ms-settings:easeofaccess".into())),
    ];
    let mut it = tiles.into_iter();
    for _ in 0..2 {
        for r in a.cut_top(66.0).columns(4, 8.0) {
            if let Some((gl, l, on, act)) = it.next() {
                small(ui, r, gl, l, on, act);
            }
        }
        a.cut_top(8.0);
    }
}

fn wifi(ui: &mut Ui, mut a: Rect) {
    let st = ui.st;
    let on = st.net.wifi.unwrap_or(false);
    head(ui, &mut a, "Wi-Fi", st.net.wifi.map(|on| (on, Act::Wifi(!on))));
    let mut foot = a.cut_bottom(36.0);
    if on {
        let refresh = foot.cut_left(132.0);
        foot.cut_left(8.0);
        if st.net.scanning {
            ui.button(refresh, None, tr("Refreshing…"), Kind::Quiet, Act::None).glow = None;
        } else {
            ui.button(refresh, Some(g::REFRESH), tr("Refresh"), Kind::Normal, Act::RefreshWifi);
        }
    }
    ui.button(foot, None, tr("Network settings"), Kind::Normal, Act::Url("ms-settings:network-wifi".into()));
    a.cut_bottom(10.0);
    if !on {
        ui.empty(a, g::WIFI[0], tr("Wi-Fi is off"), "");
    } else if st.net.blocked {
        ui.empty(rect(a.x, a.y, a.w, a.h - 40.0), g::PLACE, tr("Windows hides the network list"), tr("Allow location access for desktop apps"));
        ui.button(rect(a.cx() - 90.0, a.bottom() - 110.0, 180.0, 34.0), None, tr("Open settings"), Kind::Normal, Act::Url("ms-settings:privacy-location".into()));
    } else if st.net.networks.is_empty() {
        ui.empty(a, g::WIFI[4], tr("Looking for networks…"), "");
    } else {
        let ask = st.wifi_ask.is_some() as u8 as f32 * 46.0;
        ui.out.body = Some((a, st.net.networks.len() as f32 * 56.0 + ask));
    }
}

pub(super) fn bluetooth_glyph(name: &str) -> char {
    let n = name.to_ascii_lowercase();
    if ["mouse", "mx master", "viper", "deathadder", "g502", "superlight"].iter().any(|k| n.contains(k)) {
        '\u{E962}'
    } else if n.contains("controller") || n.contains("gamepad") {
        '\u{E7FC}'
    } else if ["blackshark", "bud", "airpod", "headphone", "headset", "pod", "ear", "wh-", "wf-", "qc35", "qc45"].iter().any(|k| n.contains(k)) {
        g::HEADPHONES
    } else if ["echo", "speaker", "jbl", "bose", "sonos", "homepod", "soundbar"].iter().any(|k| n.contains(k)) {
        g::SPEAKER
    } else if ["azoth", "keyboard", "keychron", "k380", "mx keys"].iter().any(|k| n.contains(k)) {
        g::KEYBOARD
    } else if ["s24", "iphone", "pixel", "galaxy", "phone", "oneplus"].iter().any(|k| n.contains(k)) {
        '\u{E8EA}'
    } else {
        g::BLUETOOTH
    }
}

fn bluetooth(ui: &mut Ui, mut a: Rect) {
    let st = ui.st;
    let on = st.net.bluetooth.unwrap_or(false);
    head(ui, &mut a, "Bluetooth", st.net.bluetooth.map(|on| (on, Act::Bluetooth(!on))));
    let mut foot = a.cut_bottom(36.0);
    if on {
        let refresh = foot.cut_left(124.0);
        foot.cut_left(8.0);
        ui.button(refresh, Some(g::REFRESH), tr("Refresh"), Kind::Normal, Act::RefreshBluetooth);
    }
    ui.button(foot, Some(g::ADD), tr("Devices"), Kind::Normal, Act::Url("ms-settings:bluetooth".into()));
    a.cut_bottom(10.0);
    if !on {
        ui.empty(a, g::BLUETOOTH, tr("Bluetooth is off"), "");
    } else if st.net.devices.is_empty() {
        ui.empty(a, g::BLUETOOTH, tr("No paired devices"), "");
    } else {
        ui.out.body = Some((a, st.net.devices.len() as f32 * 56.0));
    }
}

fn power(ui: &mut Ui, mut a: Rect) {
    let (st, c) = (ui.st, ui.c);
    head(ui, &mut a, tr("Power"), None);
    if let Some(b) = &st.battery {
        let mut r = a.cut_top(64.0);
        a.cut_top(12.0);
        ui.card(r);
        r = r.inset(16.0, 0.0);
        let ring = r.cut_left(44.0);
        let col = if b.percent <= 15 && !b.plugged { c.bad } else { c.good };
        ui.p.ring(ring.cx(), ring.cy(), 18.0, 4.5, b.percent as f32 / 100.0, col, c.track);
        r.cut_left(12.0);
        ui.text(&smooth_core::i18n::percent(b.percent), rect(r.x, r.cy() - 21.0, r.w, 22.0), 17.0, 600, c.text);
        let sub = if b.charging {
            tr("Charging").to_string()
        } else if b.plugged {
            tr("Plugged in").to_string()
        } else {
            b.minutes.map_or(tr("On battery").to_string(), |m| tr("{} left").replace("{}", &smooth_core::i18n::span(m as i64 * 60)))
        };
        ui.text(&sub, rect(r.x, r.cy() + 2.0, r.w, 18.0), 12.5, 400, c.dim);
    }
    if let Some(m) = st.mode {
        ui.text(tr("Mode"), a.cut_top(28.0).inset(4.0, 0.0), 12.5, 600, c.dim);
        let items: Vec<_> = [Mode::Efficiency, Mode::Balanced, Mode::Performance].into_iter().map(|x| (mode_name(x).to_string(), x == m, Act::Mode(x))).collect();
        ui.segments(a.cut_top(40.0), &items);
        a.cut_top(12.0);
    }
    ui.text(tr("Plan"), a.cut_top(28.0).inset(4.0, 0.0), 12.5, 600, c.dim);
    for p in &st.plans {
        let r = a.cut_top(42.0).inset(0.0, 2.0);
        choice(ui, r, &p.name, p.active, Act::Plan(p.id));
    }
    a.cut_top(8.0);
    ui.button(a.cut_top(36.0), None, tr("Power settings"), Kind::Normal, Act::Url("ms-settings:powersleep".into()));
}

fn choice(ui: &mut Ui, r: Rect, label: &str, on: bool, act: Act) {
    let c = ui.c;
    ui.p.fill(r, 12.0, if on { c.accent.alpha(0.22) } else { c.card });
    let mut a = r.inset(14.0, 0.0);
    if on {
        ui.p.icon(g::CHECK, a.cut_right(20.0), 13.0, c.accent);
    }
    ui.text(label, a, 13.0, if on { 600 } else { 400 }, c.text);
    ui.spot(r, label, 12.0, act).role = Role::Radio(on);
}

fn connection_row(ui: &mut Ui, card: Rect, name: &str, connected: bool, glyph: char, act: &Act) -> Rect {
    let c = ui.c;
    if connected {
        ui.p.fill(card, 14.0, c.accent.alpha(0.09));
    }
    let spot = ui.spot(card, name, 14.0, act.clone());
    spot.role = Role::Radio(connected);
    if matches!(act, Act::None) {
        spot.glow = None;
    }
    let mut r = card.inset(10.0, 0.0);
    let icon = r.cut_left(32.0);
    ui.p.circle(icon.cx(), icon.cy(), 16.0, if connected { c.accent.alpha(0.16) } else { c.text.alpha(0.07) });
    ui.p.icon(glyph, icon, 15.0, if connected { c.accent } else { c.text });
    r.cut_left(10.0);
    r
}

fn connection_button(ui: &mut Ui, row: &mut Rect, name: &str, label: &str, primary: bool, busy: bool, act: Act) {
    let c = ui.c;
    let width = (ui.p.measure(label, 12.0, 600) + 28.0).clamp(82.0, 144.0);
    let pill = row.cut_right(width).center(width, 30.0);
    row.cut_right(10.0);
    ui.text(name, rect(row.x, row.cy() - 18.0, row.w, 19.0), 13.0, 600, c.text);
    if busy {
        ui.out.busy_pill = Some(pill);
    }
    let disabled = matches!(act, Act::None);
    let ink = if disabled { c.dim } else if primary { c.accent } else { c.text };
    let bg = if primary && !disabled { c.accent.alpha(0.15) } else { c.text.alpha(0.07) };
    ui.p.fill(pill, 15.0, bg);
    ui.p.stroke(pill, 15.0, 0.8, ink.alpha(if primary { 0.24 } else { 0.12 }));
    ui.center(label, pill.inset(6.0, 0.0), 12.0, 600, ink);
    if !disabled {
        ui.spot(pill, label, 15.0, act).detail = name.into();
    }
}

pub fn body(ui: &mut Ui, q: Quick) {
    let (st, c) = (ui.st, ui.c);
    let mut a = ui.p.area();
    match q {
        Quick::Tray => {
            for i in tray(st) {
                let r = a.cut_top(46.0).inset(0.0, 2.0);
                let key = st.tray[i].pin_key.clone();
                let label = tray_label(st, i);
                let on = st.cfg.bar.tray_pins.contains(&key);
                ui.p.fill(r, 13.0, c.card);
                ui.toggle(r, 12.0, 13.0, on, &label, toggle_pin(key));
                let mut row = r.inset(12.0, 0.0);
                ui.picture(&IconRef::File(format!("tray:{i}")), row.cut_left(22.0).center(16.0, 16.0));
                row.cut_left(10.0);
                row.cut_right(64.0);
                ui.text(&label, row, 13.0, 500, c.text);
            }
        }
        Quick::Wifi => {
            for w in &st.net.networks {
                let card = a.cut_top(56.0).inset(0.0, 3.0);
                let asking = st.wifi_ask.as_deref() == Some(&w.ssid);
                let busy = st.net.wifi_busy.as_deref() == Some(&w.ssid);
                let failed = st.net.failed.as_deref() == Some(&w.ssid);
                let (label, act) = if busy {
                    (tr("Connecting…"), Act::None)
                } else if asking {
                    (tr("Cancel"), Act::CancelWifi)
                } else if failed && w.personal && !w.connected {
                    (tr("Change password"), Act::Connect(w.ssid.clone(), true))
                } else if w.connected {
                    (tr("Disconnect"), Act::Disconnect)
                } else {
                    (tr("Connect"), Act::Connect(w.ssid.clone(), w.secure && !w.known))
                };
                let act = if st.net.wifi_busy.is_some() { Act::None } else { act };
                let first = ui.out.spots.len();
                let mut r = connection_row(ui, card, &w.ssid, w.connected, g::WIFI[(w.signal as usize / 25).clamp(1, 4)], &act);
                connection_button(ui, &mut r, &w.ssid, label, !w.connected && !asking, busy, act);
                if w.known && !w.profile.is_empty() && st.net.wifi_busy.is_none() {
                    for spot in &mut ui.out.spots[first..] {
                        spot.alt = Act::Open(What::Menu(Menu::WifiOptions(w.ssid.clone(), w.profile.clone(), w.personal)));
                    }
                }
                let (status, ink) = if st.net.forget_failed.as_ref() == Some(&w.ssid) && !asking {
                    (tr("Could not forget network"), c.warn)
                } else if w.connected && st.net.save_failed.as_ref() == Some(&w.ssid) {
                    (tr("Password not saved"), c.warn)
                } else if w.connected {
                    (tr("Connected"), c.accent)
                } else if failed && !asking && !busy {
                    (tr("Could not connect"), c.warn)
                } else if w.secure {
                    (tr("Secured"), c.dim)
                } else {
                    (tr("Open network"), c.dim)
                };
                if w.secure {
                    ui.p.icon(g::LOCK, r.cut_left(14.0).offset(-2.0, 10.0), 10.0, ink);
                }
                ui.text(status, rect(r.x, r.cy() + 2.0, r.w, 16.0), 11.5, 400, ink);
                if asking {
                    let mut f = a.cut_top(46.0).inset(0.0, 4.0);
                    ui.button(f.cut_right(90.0), None, tr("Connect"), Kind::Primary, Act::Submit(Field::WifiPassword));
                    f.cut_right(8.0);
                    ui.field(f, Field::WifiPassword, tr("Password"), Some(g::KEY), 13.0);
                }
            }
        }
        Quick::Bluetooth => {
            for d in &st.net.devices {
                let busy = st.net.bt_busy.as_deref() == Some(d.id.as_str());
                let failed = !busy && st.net.bt_failed.as_deref() == Some(d.id.as_str());
                let any_busy = st.net.bt_busy.is_some();
                let card = a.cut_top(56.0).inset(0.0, 3.0);
                let want = !d.connected;
                let act = if any_busy { Act::None } else { Act::BluetoothDevice(d.clone(), want) };
                let mut r = connection_row(ui, card, &d.name, d.connected, bluetooth_glyph(&d.name), &act);
                let label = match (busy, want) {
                    (true, true) => tr("Connecting…"),
                    (true, false) => tr("Disconnecting…"),
                    (false, true) => tr("Connect"),
                    (false, false) => tr("Disconnect"),
                };
                connection_button(ui, &mut r, &d.name, label, want, busy, act);
                let (status_text, status_color) = if failed {
                    (if d.connected { tr("Could not disconnect").into() } else { tr("Could not connect").into() }, c.warn)
                } else if d.connected {
                    match d.battery {
                        Some(b) => (format!("{} · {}", tr("Connected"), smooth_core::i18n::percent(b)), c.accent),
                        None => (tr("Connected").into(), c.accent),
                    }
                } else {
                    (tr("Paired").into(), c.dim)
                };
                ui.text(&status_text, rect(r.x, r.cy() + 2.0, r.w, 16.0), 11.5, 400, status_color);
            }
        }
        Quick::Sound => {
            ui.text(tr("Play through"), a.cut_top(28.0).inset(4.0, 0.0), 12.5, 600, c.dim);
            for d in &st.sound.devices {
                let r = a.cut_top(44.0).inset(0.0, 2.0);
                choice(ui, r, &d.name, d.id == st.sound.device, Act::Output(d.id.clone()));
            }
        }

        _ => {}
    }
}

fn session_height(st: &State) -> f32 {
    st.sound.sessions.len().max(1) as f32 * 56.0
}

const MIXER_HEADER: f32 = 42.0;
const MIXER_PAD: f32 = 10.0;
pub const MIXER_MIN: f32 = MIXER_HEADER + 56.0 + MIXER_PAD;

pub fn mixer_size(st: &State) -> (f32, f32) {
    (W - 2.0 * PAD, MIXER_HEADER + session_height(st).min(3.0 * 56.0) + MIXER_PAD)
}

pub fn mixer(ui: &mut Ui) {
    let mut a = ui.p.area().inset(MIXER_PAD, 0.0);
    let mut head = a.cut_top(MIXER_HEADER).inset(6.0, 0.0);
    ui.p.icon(g::SPEAKER, head.cut_left(18.0), 14.0, ui.c.accent);
    head.cut_left(8.0);
    ui.text(tr("Volume mixer"), head, 13.0, 600, ui.c.text);
    ui.p.fill(rect(a.x + 6.0, a.y - 1.0, a.w - 12.0, 1.0), 0.0, ui.c.line);
    a.cut_bottom(MIXER_PAD);
    ui.out.body = Some((a, session_height(ui.st)));
}

pub fn sessions(ui: &mut Ui, mut a: Rect) {
    let (st, c) = (ui.st, ui.c);
    if st.sound.sessions.is_empty() {
        ui.text(tr("Nothing is playing"), a.cut_top(40.0).inset(4.0, 0.0), 13.0, 400, c.faint);
    }
    for s in &st.sound.sessions {
        let mut r = a.cut_top(56.0).inset(4.0, 2.0);
        let name = if s.exe.is_empty() { tr("System sounds").to_string() } else { st.app_name(&s.exe) };
        let i = r.cut_left(32.0).center(30.0, 30.0);
        if s.exe.is_empty() {
            ui.p.icon(g::SPEAKER, i, 18.0, c.dim);
        } else {
            ui.picture(&IconRef::App(s.exe.clone()), i);
        }
        ui.spot(i, &format!("{} {name}", if s.muted { tr("Unmute") } else { tr("Mute") }), 9.0, Act::MuteApp(s.exe.clone(), !s.muted)).role = Role::Toggle(s.muted);
        r.cut_left(12.0);
        let mut top = r.cut_top(24.0);
        ui.right(&if s.muted { tr("Muted").to_string() } else { percent(s.volume) }, top.cut_right(64.0), 11.5, 400, c.dim);
        ui.text(&name, top, 12.5, 600, c.text);
        let line = r.cut_top(18.0);
        let v = if s.muted { 0.0 } else { s.volume };
        glass_slider(ui, line, v, None, &name, Slide::App(s.exe.clone()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_keeps_volume_and_tray_in_place() {
        let look = smooth_platform::util::SystemLook { dark: true, transparency: true, animations: true, h24: true, language: "en", accent: None };
        let mut st = State::new(Default::default(), look);
        let ctx = Ctx { apps: 10, monitor: 1, w: 1920.0, h: 1080.0 };
        let closed = size(&st, ctx, Quick::Main);
        let sound = size(&st, ctx, Quick::Sound);
        st.mixer = true;
        assert_eq!(size(&st, ctx, Quick::Main), closed);
        assert_eq!(session_height(&st), 56.0);
        assert_eq!(mixer_size(&st), (352.0, 108.0));
        st.sound.sessions = vec![smooth_platform::audio::Session { exe: String::new(), volume: 0.5, muted: false, playing: true }; 10];
        assert_eq!(size(&st, ctx, Quick::Main), closed);
        assert_eq!(size(&st, ctx, Quick::Sound), sound);
        assert_eq!(session_height(&st), 560.0);
        assert_eq!(mixer_size(&st), (352.0, 220.0));
    }
}

pub fn tray_size(st: &State, ctx: Ctx) -> (f32, f32) {
    let n = super::bar::other_tray(st, ctx).len().max(1);
    (across(n) as f32 * 42.0 + 14.0, n.div_ceil(across(n)) as f32 * 42.0 + 14.0)
}

pub fn tray_panel(ui: &mut Ui) {
    let icons = super::bar::other_tray(ui.st, ui.ctx);
    let mut a = ui.p.area().inset(7.0, 7.0);
    tray_rows(ui, &mut a, &icons, across(icons.len()));
}

fn across(n: usize) -> usize {
    if n <= 5 {
        return n.max(1);
    }
    (3..=6usize).filter(|c| (2..*c).contains(&n.div_ceil(*c))).min_by_key(|c| (n.next_multiple_of(*c) - n, n.div_ceil(*c))).unwrap_or(6)
}

fn every_tray(st: &State) -> Vec<usize> {
    let hidden = |i: &usize| st.tray[*i].available() && st.cfg.bar.tray_hidden.contains(&st.tray[*i].pin_key);
    st.tray_icons().into_iter().chain((0..st.tray.len()).filter(hidden)).collect()
}

pub(super) fn toggle_hidden(key: String) -> Act {
    Act::Set(Rc::new(move |cfg| cfg.bar.toggle_tray_hidden(&key)))
}

pub fn battery(b: &smooth_platform::power::Battery) -> String {
    if b.charging {
        tr("Charging").to_string()
    } else if b.plugged {
        tr("Plugged in").to_string()
    } else {
        b.minutes.map_or(tr("On battery").to_string(), |m| tr("{} left").replace("{}", &smooth_core::i18n::span(m as i64 * 60)))
    }
}

pub fn useful(st: &State, t: Tile) -> bool {
    t != Tile::BatterySaver || st.battery.is_some()
}

pub fn tile(t: Tile) -> (char, &'static str) {
    match t {
        Tile::Network => (g::WIFI[4], tr("Network")),
        Tile::Bluetooth => (g::BLUETOOTH, "Bluetooth"),
        Tile::Sound => (g::SPEAKER, tr("Sound")),
        Tile::Power => (g::SPEED, tr("Power")),
        Tile::Vpn => (g::VPN, "VPN"),
        Tile::Quiet => (g::BELL, tr("Do not disturb")),
        Tile::Focus => (g::FOCUS, tr("Focus")),
        Tile::Theme => (g::BRUSH, tr("Theme")),
        Tile::Screenshot => (g::PICTURE, tr("Screenshot")),
        Tile::ColourPicker => (g::PICKER, tr("Colour picker")),
        Tile::NightLight => (g::NIGHT, tr("Night light")),
        Tile::DarkMode => (g::CONTRAST, tr("Dark mode")),
        Tile::Airplane => (g::AIRPLANE, tr("Airplane mode")),
        Tile::Hotspot => (g::HOTSPOT, tr("Hotspot")),
        Tile::BatterySaver => (g::LEAF, tr("Battery saver")),
        Tile::Microphones => (g::MIC_OFF, tr("Mute microphones")),
        Tile::Cast => (g::CAST, tr("Cast")),
        Tile::Project => (g::SCREEN, tr("Project")),
        Tile::Accessibility => (g::ACCESS, tr("Accessibility")),
    }
}

fn tray_rows(ui: &mut Ui, a: &mut Rect, icons: &[usize], cols: usize) {
    for row in icons.chunks(cols) {
        for (i, r) in row.iter().zip(a.cut_top(42.0).columns(cols, 0.0)) {
            tray_icon(ui, *i, r.center(38.0, 38.0));
        }
    }
}
