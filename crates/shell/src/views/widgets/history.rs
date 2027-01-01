use super::*;

fn last_charge(samples: &[(i64, Option<u8>, bool)]) -> Option<i64> {
    samples.windows(2).rev().find(|w| !w[0].2 && w[1].2 && w[1].0 - w[0].0 <= 900).map(|w| w[1].0)
}

pub(super) fn draw(ui: &mut Ui, mut a: Rect, key: &str) {
    let (st, c) = (ui.st, ui.c);
    let mut head = a.cut_top(30.);
    ui.icon_button(head.cut_left(30.), g::LEFT, "All devices", Act::BatteryDetail(None));
    head.cut_left(6.);
    ui.text("Device batteries", head, 15., 600, c.text);
    let d = devices(st, true).into_iter().find(|d| d.key == key);
    if let Some(d) = &d {
        let via = st.usb_batteries.iter().find(|r| r.key == key && (r.level.is_some() || r.charging)).map_or("Bluetooth", |r| r.via.as_str());
        if d.level.is_some() || d.charging {
            ui.right(via, head.cut_right(155.), 12., 400, c.dim);
        }
    }
    a.cut_top(9.);
    ui.p.fill(a.cut_top(1.), 0., c.track);
    let mut hero = a.cut_top(72.);
    if let Some(d) = d {
        ui.p.icon(super::super::quick::bluetooth_glyph(d.original), hero.cut_left(32.), 24., c.text);
        hero.cut_left(10.);
        let col = if d.charging {
            c.good
        } else if d.level.is_some_and(|l| l <= 20) {
            warning(&c)
        } else {
            c.text
        };
        if let Some(level) = d.level {
            ui.right(&d.percentage(level), hero.cut_right(if d.estimated() { 112. } else { 86. }), 28., 600, col);
        }
        hero.cut_top(12.);
        ui.text(d.name, hero.cut_top(25.), 15., 600, c.text);
        let mut status = hero.cut_top(20.);
        if d.charging {
            ui.p.icon(g::BOLT, status.cut_left(16.), 13., c.good);
        }
        let label = if d.charging {
            "Charging"
        } else if d.level.is_some() {
            "Connected"
        } else if d.status.is_empty() {
            "Unavailable"
        } else {
            d.status
        };
        ui.text(label, status, 12., 400, if d.charging { c.good } else { c.dim });
    } else {
        ui.text("Device disconnected", hero, 14., 600, c.dim);
    }
    let week = st.battery_week;
    let mut title = a.cut_top(30.);
    ui.segments(title.cut_right(118.), &[("24 h".into(), !week, Act::BatteryWeek(false)), ("7 d".into(), week, Act::BatteryWeek(true))]);
    ui.text("Battery history", title, 14., 600, c.text);
    let now = smooth_platform::util::now();
    let span = if week { 604800 } else { 86400 };
    let all = st.battery_history.get(key).map_or(&[][..], Vec::as_slice);
    let samples = &all[all.partition_point(|s| s.0 < now - span)..];
    let mut footer = a.cut_bottom(46.);
    ui.p.fill(footer.cut_top(1.), 0., c.track);
    footer.cut_top(5.);
    let low = samples.iter().filter_map(|s| s.1).min().map_or("-".into(), |v| format!("{v}%"));
    let last = last_charge(all).map_or("Not recorded".into(), |t| {
        let m = (now - t).max(0) / 60;
        if m < 60 {
            format!("{m} min ago")
        } else if m < 1440 {
            format!("{} h ago", m / 60)
        } else {
            format!("{} d ago", m / 1440)
        }
    });
    for (mut r, (label, value)) in footer.columns(2, 12.).into_iter().zip([("Lowest level", low), ("Last charge started", last)]) {
        ui.text(label, r.cut_top(19.), 11.5, 400, c.dim);
        ui.text(&value, r, 13., 600, c.text);
    }
    a.cut_top(18.);
    a.cut_bottom(30.);
    a.cut_left(30.);
    a.cut_right(14.);
    for i in 0..5 {
        let y = a.bottom() - a.h * i as f32 / 4.;
        ui.right(&format!("{}", 25 * i), rect(a.x - 32., y - 8., 25., 16.), 10., 400, c.dim);
        ui.p.fill(rect(a.x, y, a.w, 1.), 0., c.track);
        let labels = if week { ["7d", "5d", "3d", "1d", "Now"] } else { ["24h", "18h", "12h", "6h", "Now"] };
        let x = if week { [0., 2., 4., 6., 7.][i] / 7. } else { i as f32 / 4. };
        ui.center(labels[i], rect(a.x + x * a.w - 15., a.bottom() + 5., 30., 18.), 10., 400, c.dim);
    }
    let fade = st.battery_start.map_or(1., |t| 1. - (1. - (t.elapsed().as_secs_f32() / 0.32).min(1.)).powi(3));
    // A daily column spans 450s to accommodate 5-minute samples plus poll jitter.
    let mut bins = [None; 193];
    for &(t, v, charging) in samples {
        let Some(v) = v else { continue };
        let x = ((t - (now - span)) * 192 / span).clamp(0, 192) as usize;
        bins[x] = Some((v as f32 / 100., charging));
    }
    let dx = a.w / 192.;
    let mut start = 0;
    let mut values = Vec::new();
    for (i, bin) in bins.iter().enumerate() {
        let Some((v, charging)) = *bin else { continue };
        if values.is_empty() {
            start = i;
        }
        values.push(v);
        let next = bins.get(i + 1).copied().flatten();
        if next.map(|b| b.1) != Some(charging) {
            let color = if charging { c.good } else { c.accent }.alpha(fade);
            if let Some((v, _)) = next {
                values.push(v);
            }
            ui.p.chart(rect(a.x + dx * start as f32, a.y, dx * (values.len() - 1) as f32, a.h), &values, 2., color, true);
            if next.is_none() {
                ui.p.circle(a.x + dx * i as f32, a.bottom() - a.h * v, 2.6, color);
            }
            values.clear();
        }
    }
    if samples.iter().filter(|s| s.1.is_some()).take(2).count() < 2 {
        ui.center("Collecting history", a, 12., 400, c.dim);
    }
}

#[test]
fn charge_needs_a_recent_transition() {
    assert_eq!(last_charge(&[(1, Some(10), true)]), None);
    assert_eq!(last_charge(&[(1, Some(10), false), (4000, Some(15), true)]), None);
    assert_eq!(last_charge(&[(1, Some(10), false), (61, Some(10), true), (121, Some(14), true)]), Some(61));
}
