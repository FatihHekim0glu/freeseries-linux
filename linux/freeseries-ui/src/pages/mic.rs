//! Page "mic" (views.tsx Mic + the mic toolbar switch of App.tsx). The daemon owns the mic path (Stage 2): this page
//! only edits `settings.mic` through `settings_patch` and reads `list_mics`, `mic_snapshot`, `mic_level`, `mic_spectrum`.
//! No timer runs unless the page is shown AND the mic is on: 50 ms while it runs (meter, analyser), 1 s while on but
//! not running (snapshot), none otherwise.
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, Rgba8Pixel, Timer, TimerMode, VecModel};

use crate::client::Client;
use crate::draw::{Canvas, rgba};
use crate::model::{self, Device};
use crate::{AppWindow, MicBand, MicState, shell};

const F_MIN: f64 = 20.0;
const F_MAX: f64 = 20000.0;
const DB_RANGE: f64 = 18.0;
const FLOOR_DB: f64 = -60.0;
const PAD: (f32, f32, f32, f32) = (36.0, 14.0, 14.0, 24.0); // left right top bottom
const ACCENT: u32 = 0xb48cffff;

#[derive(Clone, Copy, PartialEq, Debug)]
struct Band {
    kind: u8, // 0 low shelf, 1 peak, 2 high shelf
    fc: f64,
    gain: f64,
    q: f64,
}

#[derive(Clone, Debug)]
struct Mic {
    device: Option<String>,
    on: bool,
    strength: f64,
    volume: f64,
    monitor: bool,
    preamp: f64,
    bands: Vec<Band>,
}

#[derive(Clone, Default, PartialEq, Debug)]
struct Snap {
    running: bool,
    error: Option<String>,
    notice: Option<String>,
}

struct St {
    app: Option<slint::Weak<AppWindow>>,
    outs: Vec<Device>,
    mics: Vec<Device>,
    snap: Snap,
    peak: f64,
    held: Vec<f32>,
    // The analyser layer: two canvases used in turn (the one the page shows is shared, the other one is ours to
    // clear and draw into), and the point lists, so a frame allocates nothing.
    cvs: [Option<Canvas>; 2],
    cv_i: usize,
    tops: [u32; 2],
    grad: Vec<Rgba8Pixel>,
    last_y: Vec<f32>,
    seen: bool,
    pts: Vec<(f32, f32)>,
    dense: Vec<(f32, f32)>,
    quiet: u32,
    on: bool,
    last_level: (bool, i32),
    visible: bool,
    analysing: bool,
    spec_drawn: bool,
    drag: Option<usize>,
    selected: Option<usize>,
    creating: bool,
    gw: f32,
    gh: f32,
    tick: u32,
    interval: u64,
    busy_level: bool,
    busy_snap: bool,
    bands_model: Rc<VecModel<MicBand>>,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St {
        app: None, outs: vec![], mics: vec![], snap: Snap::default(), peak: 0.0, held: vec![], visible: false,
        cvs: [None, None], cv_i: 0, tops: [0, 0], grad: vec![], last_y: vec![], seen: true, pts: vec![], dense: vec![], quiet: 0, on: false, last_level: (false, i32::MIN),
        analysing: false, spec_drawn: false, drag: None, selected: None, creating: false, gw: 0.0, gh: 260.0, tick: 0, interval: 0,
        busy_level: false, busy_snap: false, bands_model: Rc::new(VecModel::default()),
    });
    static TIMER: Timer = Timer::default();
    // The meter is drawn 20 ms after the analyser of the same poll: two dirty regions that far apart (the meter at the top of
    // the page, the plot below) are repainted as one bounding box when they change in the same frame.
    static METER: Timer = Timer::default();
}

fn st<R>(f: impl FnOnce(&mut St) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}
fn window() -> Option<AppWindow> {
    st(|s| s.app.as_ref().and_then(|w| w.upgrade()))
}

// ---- settings.mic ----

fn num(v: &Value, k: &str, d: f64) -> f64 {
    v.get(k).and_then(Value::as_f64).unwrap_or(d)
}

fn load() -> Mic {
    let v = Client::get().settings_get("mic").unwrap_or(Value::Null);
    let eq = v.get("eq").cloned().unwrap_or(Value::Null);
    let bands = eq
        .get("bands")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|b| Band {
                    kind: match b.get("kind").and_then(Value::as_str) {
                        Some("lowShelf") => 0,
                        Some("highShelf") => 2,
                        _ => 1,
                    },
                    fc: num(b, "fc", 1000.0),
                    gain: num(b, "gainDb", 0.0),
                    q: num(b, "q", 1.41),
                })
                .collect()
        })
        .unwrap_or_default();
    Mic {
        device: v.get("device").and_then(Value::as_str).map(str::to_string),
        on: v.get("on").and_then(Value::as_bool).unwrap_or(false),
        strength: num(&v, "strength", 1.0).clamp(0.0, 1.0),
        volume: num(&v, "volumeDb", 0.0).clamp(-12.0, 12.0),
        monitor: v.get("monitor").and_then(Value::as_bool).unwrap_or(false),
        preamp: num(&eq, "preampDb", 0.0),
        bands,
    }
}

/// Edits settings.mic: the whole object goes back (the daemon replaces `mic`), unknown keys kept.
fn update(f: impl FnOnce(&mut Mic)) {
    let mut m = load();
    f(&mut m);
    let mut obj = match Client::get().settings_get("mic") {
        Some(Value::Object(o)) => o,
        _ => Default::default(),
    };
    obj.insert("device".into(), m.device.clone().map(Value::from).unwrap_or(Value::Null));
    obj.insert("on".into(), m.on.into());
    obj.insert("strength".into(), m.strength.into());
    obj.insert("volumeDb".into(), m.volume.into());
    obj.insert("monitor".into(), m.monitor.into());
    let bands: Vec<Value> = m
        .bands
        .iter()
        .map(|b| {
            let kind = ["lowShelf", "peak", "highShelf"][b.kind as usize];
            json!({ "kind": kind, "fc": b.fc, "gainDb": b.gain, "q": b.q })
        })
        .collect();
    obj.insert("eq".into(), json!({ "preampDb": m.preamp, "bands": bands }));
    // The patch notifies our own listeners (deferred), which re-renders if the page is shown.
    Client::get().patch(json!({ "mic": Value::Object(obj) }));
}

// ---- formatting and EQ maths (eqmath.ts) ----

fn format_db(db: f64) -> String {
    let r = (db.abs() * 10.0).round() / 10.0;
    format!("{}{:.1} dB", if db > 0.0 && r > 0.0 { "+" } else if db < 0.0 && r > 0.0 { "-" } else { "" }, r)
}
fn format_hz(hz: f64) -> String {
    if hz >= 1000.0 {
        let s = format!("{:.*}", if hz >= 10000.0 { 1 } else { 2 }, hz / 1000.0);
        let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
        format!("{s} kHz")
    } else {
        format!("{} Hz", hz.round())
    }
}
fn raw(v: f64) -> String {
    format!("{}", (v * 100.0).round() / 100.0)
}

fn band_gain_db(b: &Band, freq: f64) -> f64 {
    let a = 10f64.powf(b.gain / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * b.fc / 48000.0;
    let cos = w0.cos();
    let alpha = w0.sin() / (2.0 * b.q);
    let (b0, b1, b2, a0, a1, a2);
    if b.kind == 1 {
        (b0, b1, b2, a0, a1, a2) = (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a);
    } else {
        let s = 2.0 * a.sqrt() * alpha;
        let sign = if b.kind == 0 { 1.0 } else { -1.0 };
        b0 = a * (a + 1.0 - sign * (a - 1.0) * cos + s);
        b1 = sign * 2.0 * a * (a - 1.0 - sign * (a + 1.0) * cos);
        b2 = a * (a + 1.0 - sign * (a - 1.0) * cos - s);
        a0 = a + 1.0 + sign * (a - 1.0) * cos + s;
        a1 = sign * -2.0 * (a - 1.0 + sign * (a + 1.0) * cos);
        a2 = a + 1.0 + sign * (a - 1.0) * cos - s;
    }
    let w = 2.0 * std::f64::consts::PI * freq / 48000.0;
    let (c1, c2) = (w.cos(), (2.0 * w).cos());
    let num = b0 * b0 + b1 * b1 + b2 * b2 + 2.0 * (b0 * b1 + b1 * b2) * c1 + 2.0 * b0 * b2 * c2;
    let den = a0 * a0 + a1 * a1 + a2 * a2 + 2.0 * (a0 * a1 + a1 * a2) * c1 + 2.0 * a0 * a2 * c2;
    10.0 * (num / den).log10()
}
fn total_db(m: &Mic, f: f64) -> f64 {
    m.bands.iter().fold(m.preamp, |s, b| s + band_gain_db(b, f))
}
/// The curve React draws: the bands only (the preamp is not part of it, so every handle sits on it).
fn curve_db(m: &Mic, f: f64) -> f64 {
    m.bands.iter().fold(0.0, |s, b| s + band_gain_db(b, f))
}
fn freqs(n: usize) -> impl Iterator<Item = f64> {
    (0..n).map(move |i| F_MIN * (F_MAX / F_MIN).powf(i as f64 / (n - 1) as f64))
}
fn emptiest(bands: &[Band]) -> f64 {
    let mut marks: Vec<f64> = vec![F_MIN];
    let mut fcs: Vec<f64> = bands.iter().map(|b| b.fc).collect();
    fcs.sort_by(|a, b| a.total_cmp(b));
    marks.extend(fcs);
    marks.push(F_MAX);
    let (mut best, mut fc) = (0.0, 1000.0);
    for w in marks.windows(2) {
        let r = w[1] / w[0];
        if r > best {
            best = r;
            fc = (w[0] * w[1]).sqrt().round();
        }
    }
    if bands.is_empty() { 1000.0 } else { fc }
}

// graph geometry
fn plot_w() -> f32 {
    st(|s| s.gw) - PAD.0 - PAD.1
}
fn plot_h() -> f32 {
    st(|s| s.gh) - PAD.2 - PAD.3
}
fn gx(hz: f64) -> f32 {
    PAD.0 + plot_w() * ((hz / F_MIN).ln() / (F_MAX / F_MIN).ln()) as f32
}
fn gy(db: f64) -> f32 {
    PAD.2 + plot_h() * ((DB_RANGE - db) / (2.0 * DB_RANGE)) as f32
}
fn hz_at(px: f32) -> f64 {
    let t = ((px - PAD.0) / plot_w().max(1.0)).clamp(0.0, 1.0) as f64;
    F_MIN * (F_MAX / F_MIN).powf(t)
}
fn db_at(py: f32) -> f64 {
    let t = ((py - PAD.2) / plot_h().max(1.0)).clamp(0.0, 1.0) as f64;
    DB_RANGE - t * 2.0 * DB_RANGE
}
fn rounded(b: Band) -> Band {
    Band { kind: b.kind, fc: b.fc.round().clamp(F_MIN, F_MAX), gain: (b.gain * 10.0).round() / 10.0, q: (b.q * 100.0).round() / 100.0 }
}
fn hit(m: &Mic, x: f32, y: f32) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (i, b) in m.bands.iter().enumerate() {
        let (dx, dy) = ((gx(b.fc) - x).abs(), (gy(b.gain) - y).abs());
        if dx <= 16.0 && dy <= 16.0 {
            let d = dx * dx + dy * dy;
            if best.is_none_or(|(_, bd)| d <= bd) {
                best = Some((i, d));
            }
        }
    }
    best.map(|(i, _)| i)
}

// ---- rendering ----

fn render_all() {
    render_controls();
    render_eq();
}

fn shown() -> bool {
    st(|s| s.visible)
}

fn render_controls() {
    if !shown() {
        return;
    }
    let Some(app) = window() else { return };
    let m = load();
    let (outs, mics, snap, peak, creating) = st(|s| (s.outs.clone(), s.mics.clone(), s.snap.clone(), s.peak, s.creating));
    let cable = model::find_cable_input(&outs).is_some();
    let listed: Vec<&Device> = mics.iter().filter(|d| !model::is_role(d, &["mic", "micFeed"])).collect();
    let missing = m.device.as_ref().is_some_and(|id| !listed.iter().any(|d| &d.id == id));
    let mut names: Vec<slint::SharedString> = vec!["Choose a microphone".into()];
    names.extend(listed.iter().map(|d| slint::SharedString::from(model::short_name(&d.name))));
    if missing {
        names.push("Not plugged in".into());
    }
    let index = match &m.device {
        None => 0,
        Some(id) => listed.iter().position(|d| &d.id == id).map(|i| i + 1).unwrap_or(names.len() - 1),
    };
    let broadcast = m.device.as_ref().and_then(|id| listed.iter().find(|d| &d.id == id)).is_some_and(|d| d.name.contains("NVIDIA Broadcast"));
    let running = m.on && snap.running && snap.error.is_none();
    st(|s| s.on = m.on);
    let db = FLOOR_DB.max(20.0 * peak.max(1e-6).log10());
    let live = running;
    let ms = app.global::<MicState>();
    ms.set_has_cable(cable);
    ms.set_creating(creating);
    ms.set_show_create(true);
    ms.set_create_text("Create FreeSeries Mic".into());
    ms.set_needs_text("FreeSeries cleans up your microphone and hands the result to Discord and your games as a microphone of its own. The microphone is not set up yet: the button below creates it.".into());
    ms.set_after_text("It takes a moment. If nothing appears, check again.".into());
    ms.set_devices(ModelRc::new(VecModel::from(names)));
    ms.set_device_index(index as i32);
    ms.set_device_set(m.device.is_some());
    ms.set_broadcast(broadcast);
    ms.set_strength(m.strength as f32);
    ms.set_strength_text(if m.strength == 0.0 { "Off".into() } else { format!("{} %", (m.strength * 100.0).round()).into() });
    ms.set_volume_db(m.volume as f32);
    ms.set_volume_text(format_db(m.volume).into());
    ms.set_volume_note("Use this, not the system slider".into());
    ms.set_mic_notice(snap.notice.clone().unwrap_or_default().into());
    ms.set_monitor(m.monitor);
    ms.set_on(m.on);
    ms.set_running(running);
    ms.set_level_text(if running { if db <= FLOOR_DB { "Silent".to_string() } else { format!("{} dBFS", db.round() as i32) } } else { "Off".to_string() }.into());
    ms.set_level_frac(if running { (1.0 + db / 60.0).clamp(0.0, 1.0) as f32 } else { 0.0 });
    st(|s| s.last_level = (running, if running { db.round() as i32 } else { 0 }));
    ms.set_hint(
        if running {
            "In Discord and your games, pick \"FreeSeries Mic\" as the microphone. Never pick \"FreeSeries Mic Feed\"."
        } else if m.device.is_some() {
            "Switch the mic on at the top, then pick FreeSeries Mic as the microphone in Discord and your games."
        } else {
            "Choose the microphone you talk into first."
        }
        .into(),
    );
    ms.set_error(snap.error.clone().unwrap_or_default().into());
    ms.set_credit("Noise removal is RNNoise by Xiph.Org. The virtual microphone is a PipeWire device.".into());
    ms.set_header_live(live);
    ms.set_header_label(if live { "Live in FreeSeries Mic" } else if m.on && snap.error.is_some() { "Mic failed" } else { "Mic off" }.into());
}

/// The meter alone: the only thing that changes 20 times a second. It touches the window only when the shown
/// figure changes, and reads the cached `on` (no settings clone).
fn render_level() {
    if !shown() {
        return;
    }
    let Some(app) = window() else { return };
    let (running, peak, last) = st(|s| (s.on && s.snap.running && s.snap.error.is_none(), s.peak, s.last_level));
    let db = FLOOR_DB.max(20.0 * peak.max(1e-6).log10());
    let key = (running, if running { db.round() as i32 } else { 0 });
    if key == last {
        return;
    }
    st(|s| s.last_level = key);
    let ms = app.global::<MicState>();
    ms.set_level_text(if running { if db <= FLOOR_DB { "Silent".to_string() } else { format!("{} dBFS", db.round() as i32) } } else { "Off".to_string() }.into());
    ms.set_level_frac(if running { (1.0 + db / 60.0).clamp(0.0, 1.0) as f32 } else { 0.0 });
}

fn render_eq() {
    if !shown() {
        return;
    }
    let Some(app) = window() else { return };
    let m = load();
    let (selected, bm) = st(|s| {
        if s.selected.is_some_and(|i| i >= m.bands.len()) {
            s.selected = None;
        }
        (s.selected, s.bands_model.clone())
    });
    let rows: Vec<MicBand> = m
        .bands
        .iter()
        .map(|b| MicBand {
            kind: b.kind as i32,
            fc_shown: format_hz(b.fc).into(),
            fc_raw: raw(b.fc).into(),
            gain_shown: format_db(b.gain).into(),
            gain_raw: raw(b.gain).into(),
            q_shown: format!("{:.2}", b.q).into(),
            q_raw: raw(b.q).into(),
        })
        .collect();
    // Same row count: update in place, so a cell being typed in keeps its focus.
    if bm.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            bm.set_row_data(i, r);
        }
    } else {
        bm.set_vec(rows);
    }
    let ms = app.global::<MicState>();
    ms.set_selected(selected.map(|i| i as i32).unwrap_or(-1));
    ms.set_preamp_shown(format_db(m.preamp).into());
    ms.set_preamp_raw(raw(m.preamp).into());
    let peak = freqs(120).map(|f| total_db(&m, f)).fold(f64::MIN, f64::max);
    if peak > 0.05 {
        ms.set_headroom(format!("Loudest point is {} above full scale. The limiter catches it, but loud passages will sound squashed.", format_db(peak)).into());
        ms.set_lower_text(format!("Lower preamp to {}", format_db(m.preamp - peak)).into());
    } else {
        ms.set_headroom("".into());
    }
    match selected {
        Some(i) if i < m.bands.len() => {
            let b = m.bands[i];
            ms.set_readout(format!("{}   {}   {}   Q {:.2}", i + 1, format_hz(b.fc), format_db(b.gain), b.q).into());
            ms.set_readout_x(gx(b.fc));
            ms.set_readout_y(gy(b.gain));
        }
        _ => ms.set_readout("".into()),
    }
    render_graph(&app, &m);
}

/// Anti-aliased disc: `fill` inside, a 1.5 px `stroke` ring (alpha 0 = none).
fn disc(c: &mut Canvas, cx: f32, cy: f32, r: f32, fill: u32, stroke: u32) {
    let (x0, x1, y0, y1) = ((cx - r - 2.0).floor() as i32, (cx + r + 2.0).ceil() as i32, (cy - r - 2.0).floor() as i32, (cy + r + 2.0).ceil() as i32);
    for y in y0..y1 {
        for x in x0..x1 {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            let outer = (r + 0.5 - d).clamp(0.0, 1.0);
            if outer <= 0.0 {
                continue;
            }
            c.blend(x, y, rgba(fill), outer);
            let ring = ((d - (r - 1.5)).clamp(0.0, 1.0) * outer).clamp(0.0, 1.0);
            if ring > 0.0 && stroke & 0xff != 0 {
                c.blend(x, y, rgba(stroke), ring);
            }
        }
    }
}

/// Fills between a curve (sampled as points) and the 0 dB line.
fn fill_to_zero(c: &mut Canvas, pts: &[(f32, f32)], zero: f32, scale: f32, col: u32) {
    for p in pts.windows(2) {
        let (xa, xb) = ((p[0].0 * scale).ceil() as i32, (p[1].0 * scale).ceil() as i32);
        for x in xa..xb {
            let t = ((x as f32 / scale - p[0].0) / (p[1].0 - p[0].0).max(1e-6)).clamp(0.0, 1.0);
            let y = p[0].1 + (p[1].1 - p[0].1) * t;
            let (a, b) = if y < zero { (y, zero) } else { (zero, y) };
            for yy in (a * scale).round() as i32..(b * scale).round() as i32 {
                c.blend(x, yy, rgba(col), 1.0);
            }
        }
    }
}

/// The static layer (grid, curve, handles): rebuilt on edits and resizes only. The analyser is its own layer below.
fn render_graph(app: &AppWindow, m: &Mic) {
    if !shown() {
        return;
    }
    let (w, h, selected) = st(|s| (s.gw, s.gh, s.selected));
    if w < 10.0 {
        return;
    }
    let scale = app.window().scale_factor().max(1.0);
    let mut c = Canvas::new((w * scale) as u32, (h * scale) as u32);
    let sc = |v: f32| v * scale;
    let line = |c: &mut Canvas, x0: f32, y0: f32, x1: f32, y1: f32, col: u32| c.line(sc(x0), sc(y0), sc(x1), sc(y1), rgba(col));
    let (left, right, top, bottom) = (PAD.0, w - PAD.1, PAD.2, h - PAD.3);
    let _ = bottom;
    for d in [10.0f64, 100.0, 1000.0, 10000.0] {
        for n in 1..=9 {
            let hz = n as f64 * d;
            if hz <= F_MIN || hz >= F_MAX {
                continue;
            }
            let major = hz == 100.0 || hz == 1000.0 || hz == 10000.0;
            line(&mut c, gx(hz), top, gx(hz), h - PAD.3, if major { 0xffffff1c } else { 0xffffff0b });
        }
    }
    for db in [-12.0, -6.0, 0.0, 6.0, 12.0] {
        line(&mut c, left, gy(db), right, gy(db), if db == 0.0 { 0xffffff3a } else { 0xffffff1c });
    }
    let zero = gy(0.0);
    let curve = |f: &dyn Fn(f64) -> f64| -> Vec<(f32, f32)> {
        (0..240)
            .map(|i| {
                let hz = F_MIN * (F_MAX / F_MIN).powf(i as f64 / 239.0);
                (gx(hz), gy(f(hz).clamp(-DB_RANGE, DB_RANGE)))
            })
            .collect()
    };
    // the selected band's own contribution, then the whole curve (bands only: the handles sit on it)
    if let Some(b) = selected.and_then(|i| m.bands.get(i)) {
        let b = *b;
        fill_to_zero(&mut c, &curve(&|f| band_gain_db(&b, f)), zero, scale, ACCENT & 0xffffff00 | 0x29);
    }
    let pts = curve(&|f| curve_db(m, f));
    fill_to_zero(&mut c, &pts, zero, scale, ACCENT & 0xffffff00 | 0x14);
    let scaled: Vec<(f32, f32)> = pts.iter().map(|&(x, y)| (sc(x), sc(y))).collect();
    c.polyline(&scaled, rgba(ACCENT));
    for (dy, a) in [(-1.0f32, 0x99u32), (1.0, 0x99), (-0.5, 0xccu32), (0.5, 0xccu32)] {
        let off: Vec<(f32, f32)> = scaled.iter().map(|&(x, y)| (x, y + dy * scale)).collect();
        c.polyline(&off, rgba(ACCENT & 0xffffff00 | a));
    }
    // handles: a 12 px dot (surface fill, ink stroke); the selected one has a ring and the accent
    for (i, b) in m.bands.iter().enumerate() {
        let (x, y) = (sc(gx(b.fc)), sc(gy(b.gain)));
        if selected == Some(i) {
            disc(&mut c, x, y, sc(11.0), ACCENT & 0xffffff00 | 0x2e, 0);
            disc(&mut c, x, y, sc(6.0), 0x17181bff, ACCENT);
        } else {
            disc(&mut c, x, y, sc(6.0), 0x17181bff, 0xededeeff);
        }
    }
    app.global::<MicState>().set_graph(c.image());
}

/// The analyser layer alone: the plot area only (a transparent image placed over it), one frame per poll, only
/// while something moves and while the graph is on screen. Two canvases in turn and reused point lists: a frame
/// allocates nothing; only the rows the contour reaches are cleared and filled.
/// The fill is a gradient (React: 0.10 at the top of the plot to 0.01 at the bottom), the line is a smooth curve
/// through the midpoints of the bands (quadratic segments) at 0.35.
fn render_spec(app: &AppWindow) {
    if !shown() {
        return;
    }
    let (w, seen) = st(|s| (s.gw, s.seen));
    if w < 10.0 {
        return;
    }
    let live = seen && st(|s| s.held.len() > 1 && s.held.iter().any(|&d| d > -84.0 + 0.5));
    if !live && !st(|s| s.spec_drawn) {
        return; // silent before, silent now: nothing changed
    }
    st(|s| s.spec_drawn = live);
    let ms = app.global::<MicState>();
    if !live {
        ms.set_spec_graph(slint::Image::default());
        st(|s| s.last_y.clear());
        return;
    }
    let scale = app.window().scale_factor().max(1.0);
    let (pw, ph) = (plot_w(), plot_h());
    let (cw, ch) = ((pw * scale).round() as u32, (ph * scale).round() as u32);
    let (mut cv, mut pts, mut dense, held, i, mut grad, mut last_y) = st(|s| {
        let i = s.cv_i ^ 1;
        (
            s.cvs[i].take(),
            std::mem::take(&mut s.pts),
            std::mem::take(&mut s.dense),
            std::mem::take(&mut s.held),
            i,
            std::mem::take(&mut s.grad),
            std::mem::take(&mut s.last_y),
        )
    });
    // band points in canvas pixels (x from the plot's left edge, y down from its top)
    pts.clear();
    let n = held.len();
    for (k, &db) in held.iter().enumerate() {
        let hz = F_MIN * (F_MAX / F_MIN).powf((k as f64 + 0.5) / n as f64);
        let shown = (db as f64 + 4.5 * (hz / 1000.0).log2()).clamp(-84.0, -12.0);
        pts.push(((gx(hz) - PAD.0) * scale, (1.0 - ((shown + 84.0) / 72.0) as f32) * ph * scale));
    }
    // Nothing moved by half a pixel since the last frame drawn: leave the image (and the screen) alone.
    let same = last_y.len() == pts.len() && last_y.iter().zip(&pts).all(|(a, p)| (a - p.1).abs() < 0.5);
    if same && cv.as_ref().is_some_and(|c| c.w == cw && c.h == ch) {
        st(|s| {
            s.cvs[i] = cv;
            s.pts = pts;
            s.dense = dense;
            s.held = held;
            s.grad = grad;
            s.last_y = last_y;
        });
        return;
    }
    last_y.clear();
    last_y.extend(pts.iter().map(|p| p.1));
    let mut c = match cv.take() {
        Some(c) if c.w == cw && c.h == ch => c,
        _ => {
            st(|s| s.tops[i] = 0);
            Canvas::new(cw, ch)
        }
    };
    // the vertical gradient, one pixel per row (rebuilt only when the plot's height changes)
    if grad.len() != ch as usize {
        grad.clear();
        grad.extend((0..ch).map(|y| {
            let alpha = 0.10 + (0.01 - 0.10) * (y as f32 / ch as f32);
            Rgba8Pixel { r: 237, g: 237, b: 238, a: (alpha * 255.0).round() as u8 }
        }));
    }
    // clear only what this canvas had drawn two frames ago: rows from its old top down
    let old_top = st(|s| s.tops[i]).min(ch) as usize;
    c.buf.make_mut_slice()[old_top * cw as usize..].fill(Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 });
    let last_pt_y = pts.last().map_or(0.0, |p| p.1);
    // the contour: from the left edge to the middle of the first pair, then quadratic segments to each midpoint
    dense.clear();
    let mut cur = (0.0f32, pts[0].1);
    dense.push(cur);
    for k in 0..pts.len() - 1 {
        let (p, q) = (pts[k], pts[k + 1]);
        let end = ((p.0 + q.0) / 2.0, (p.1 + q.1) / 2.0);
        let steps = ((end.0 - cur.0) / 4.0).ceil().clamp(2.0, 12.0) as i32;
        for t in 1..=steps {
            let t = t as f32 / steps as f32;
            let u = 1.0 - t;
            dense.push((u * u * cur.0 + 2.0 * u * t * p.0 + t * t * end.0, u * u * cur.1 + 2.0 * u * t * p.1 + t * t * end.1));
        }
        cur = end;
    }
    dense.push((cw as f32, last_pt_y));
    // gradient body: each column from the contour down to the bottom of the plot
    let mut top = ch;
    {
        let hpx = ch as f32;
        let buf = c.buf.make_mut_slice();
        for seg in dense.windows(2) {
            let (a, b) = (seg[0], seg[1]);
            let (xa, xb) = (a.0.ceil().max(0.0) as i32, (b.0.ceil() as i32).min(cw as i32));
            for x in xa..xb {
                let t = ((x as f32 - a.0) / (b.0 - a.0).max(1e-6)).clamp(0.0, 1.0);
                let y0 = ((a.1 + (b.1 - a.1) * t).clamp(0.0, hpx).round() as u32).min(ch);
                top = top.min(y0);
                for yy in y0..ch {
                    buf[(yy * cw) as usize + x as usize] = grad[yy as usize];
                }
            }
        }
    }
    c.polyline(&dense, rgba(0xededee59));
    // the line reaches a pixel or two above the fill
    let top = top.saturating_sub(3);
    ms.set_spec_graph(c.image());
    st(|s| {
        s.tops[i] = top;
        s.cv_i = i;
        s.cvs[i] = Some(c);
        s.pts = pts;
        s.dense = dense;
        s.held = held;
        s.grad = grad;
        s.last_y = last_y;
    });
}

// ---- data ----

fn refresh_lists() {
    let c = Client::get();
    c.call("list_outputs", Value::Null, |r| {
        if let Ok(v) = r {
            st(|s| s.outs = model::parse_devices(&v));
            render_all();
            sync_streams();
        }
    });
    c.call("list_mics", Value::Null, |r| {
        if let Ok(v) = r {
            st(|s| s.mics = model::parse_devices(&v));
            render_controls();
        }
    });
}

fn has_cable() -> bool {
    st(|s| model::find_cable_input(&s.outs).is_some())
}

/// The analyser and the timer follow "page shown && virtual mic exists (&& mic on)".
fn sync_streams() {
    let (vis, on_page_cable) = (st(|s| s.visible), has_cable());
    let want = vis && on_page_cable;
    let was = st(|s| std::mem::replace(&mut s.analysing, want));
    if want != was {
        Client::get().fire("set_mic_analysing", json!({ "on": want }));
    }
    retime();
}

fn retime() {
    let (vis, snap) = st(|s| (s.visible, s.snap.clone()));
    let m = load();
    let running = m.on && snap.running && snap.error.is_none();
    st(|s| s.on = m.on);
    // 50 ms while the voice moves; 200 ms once the analyser has been silent for a second (20 polls); 1 s while on but not running.
    let quiet = st(|s| s.quiet) >= 20;
    let want: u64 = if vis && has_cable() && m.on { if running { if quiet { 200 } else { 50 } } else { 1000 } } else { 0 };
    let cur = st(|s| std::mem::replace(&mut s.interval, want));
    if want == cur {
        return;
    }
    if want == 0 {
        TIMER.with(|t| t.stop());
        METER.with(|t| t.stop());
        st(|s| {
            s.peak = 0.0;
            s.quiet = 0;
            s.held.clear();
        });
        if let Some(app) = window() {
            render_spec(&app);
        }
    } else {
        TIMER.with(|t| t.start(TimerMode::Repeated, Duration::from_millis(want), tick));
    }
}

/// Test rigs only: microseconds spent in the frame handler, printed every 100 frames when FREESERIES_UI_PROF is set.
#[cfg(feature = "shot")]
fn prof(what: &str, t: std::time::Instant) {
    thread_local! { static ACC: RefCell<std::collections::HashMap<String, (u128, u32)>> = RefCell::new(Default::default()); }
    if std::env::var_os("FREESERIES_UI_PROF").is_none() {
        return;
    }
    ACC.with(|a| {
        let mut a = a.borrow_mut();
        let e = a.entry(what.to_string()).or_default();
        e.0 += t.elapsed().as_micros();
        e.1 += 1;
        if e.1 == 100 {
            eprintln!("prof {what}: {} us/frame", e.0 / 100);
            *e = (0, 0);
        }
    });
}
#[cfg(not(feature = "shot"))]
fn prof(_: &str, _: std::time::Instant) {}

fn tick() {
    let n = st(|s| {
        s.tick = s.tick.wrapping_add(1);
        s.tick
    });
    let running = st(|s| s.snap.running && s.snap.error.is_none());
    if running && !st(|s| std::mem::replace(&mut s.busy_level, true)) {
        // One request for the meter and the analyser (ui_mic_frame); its answer is read in place.
        Client::get().call("ui_mic_frame", json!({ "bands": 96 }), |r| {
            let t0 = std::time::Instant::now();
            let was_quiet = st(|s| s.quiet >= 20);
            let level = r.as_ref().ok().and_then(|v| v.get("level")).and_then(Value::as_f64).unwrap_or(0.0);
            st(|s| {
                s.busy_level = false;
                s.peak = level.max(s.peak * 0.8);
                // quiet = at or below -60 dBFS (the page says "Silent") for 20 polls in a row
                s.quiet = if level > 0.001 { 0 } else { (s.quiet + 1).min(20) };
                match r.as_ref().ok().and_then(|v| v.get("spec")).and_then(Value::as_array) {
                    Some(a) => {
                        s.held.resize(a.len(), -84.0);
                        for (h, x) in s.held.iter_mut().zip(a) {
                            *h = (x.as_f64().unwrap_or(-120.0) as f32).max(*h - 1.35);
                        }
                    }
                    None => s.held.clear(),
                }
            });
            METER.with(|t| t.start(TimerMode::SingleShot, Duration::from_millis(20), || {
                let t1 = std::time::Instant::now();
                render_level();
                prof("render_level", t1);
            }));
            let t2 = std::time::Instant::now();
            if let Some(app) = window() {
                render_spec(&app);
            }
            prof("render_spec", t2);
            prof("frame total", t0);
            if was_quiet != st(|s| s.quiet >= 20) {
                retime();
            }
        });
    }
    if !running || n % 20 == 0 {
        snapshot();
    }
}

fn snapshot() {
    if st(|s| std::mem::replace(&mut s.busy_snap, true)) {
        return;
    }
    Client::get().call("mic_snapshot", Value::Null, |r| {
        st(|s| s.busy_snap = false);
        let snap = match r {
            Ok(v) => Snap {
                running: v.get("running").and_then(Value::as_bool).unwrap_or(false),
                error: v.get("error").and_then(Value::as_str).map(str::to_string),
                notice: v.get("notice").and_then(Value::as_str).map(str::to_string),
            },
            // "the mic path is not running": nothing to show.
            Err(_) => Snap::default(),
        };
        let (changed, new_error) = st(|s| {
            let ch = s.snap != snap;
            let ne = snap.error.is_some() && s.snap.error != snap.error;
            s.snap = snap;
            (ch, ne)
        });
        if changed {
            render_controls();
            retime();
        }
        if new_error {
            Client::get().call("list_mics", Value::Null, |r| {
                if let Ok(v) = r {
                    st(|s| s.mics = model::parse_devices(&v));
                    render_controls();
                }
            });
        }
    });
}

fn page_changed(vis: bool) {
    let was = st(|s| std::mem::replace(&mut s.visible, vis));
    if vis == was {
        return;
    }
    if vis {
        render_all();
        refresh_lists();
        snapshot();
    } else if let Some(app) = window() {
        METER.with(|t| t.stop());
        // A hidden page holds no images.
        let ms = app.global::<MicState>();
        ms.set_graph(slint::Image::default());
        ms.set_spec_graph(slint::Image::default());
        st(|s| {
            s.spec_drawn = false;
            s.held.clear();
            s.quiet = 0;
            s.peak = 0.0;
            s.cvs = [None, None];
            s.tops = [0, 0];
            s.last_y = vec![];
            s.grad = vec![];
            s.pts = vec![];
            s.dense = vec![];
        });
    }
    sync_streams();
}

fn parse_num(t: &str) -> Option<f64> {
    let t = t.replace('\u{2212}', "-").replace(',', ".");
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn field_value(m: &Mic, band: i32, field: i32) -> f64 {
    if band < 0 {
        return m.preamp;
    }
    m.bands.get(band as usize).map_or(0.0, |b| match field {
        0 => b.fc,
        1 => b.gain,
        _ => b.q,
    })
}
fn base_step(band: i32, field: i32) -> f64 {
    match (band, field) {
        (-1, _) => 0.1,
        (_, 0) => 1.0,
        (_, 1) => 0.1,
        _ => 0.01,
    }
}
/// Arrow step: move by `step * mult`, then round to the base step (React's NumberCell).
fn step_value(cur: f64, dir: f64, step: f64, mult: f64) -> f64 {
    ((cur + dir * step * mult) / step).round() * step
}

fn set_field(band: i32, field: i32, v: f64) {
    update(|m| match (band, field) {
        (-1, _) => m.preamp = ((v.clamp(-DB_RANGE, DB_RANGE)) * 100.0).round() / 100.0,
        (i, f) if (i as usize) < m.bands.len() => {
            let b = &mut m.bands[i as usize];
            match f {
                0 => b.fc = ((v.clamp(F_MIN, F_MAX)) * 100.0).round() / 100.0,
                1 => b.gain = (v.clamp(-DB_RANGE, DB_RANGE) * 100.0).round() / 100.0,
                _ => b.q = (v.clamp(0.1, 10.0) * 100.0).round() / 100.0,
            }
        }
        _ => {}
    });
}

pub fn init(app: &AppWindow, client: &Client) {
    st(|s| {
        s.app = Some(app.as_weak());
        s.bands_model = Rc::new(VecModel::default());
    });
    let ms = app.global::<MicState>();
    ms.set_bands(ModelRc::from(st(|s| s.bands_model.clone())));
    // Test rigs: scroll the page (screenshots of the lower part).
    #[cfg(feature = "shot")]
    if let Some(y) = std::env::var("FREESERIES_UI_MIC_SCROLL").ok().and_then(|v| v.parse::<f32>().ok()) {
        ms.set_scroll_y(-y);
    }

    ms.on_pick_device(|i| {
        let mics: Vec<Device> = st(|s| s.mics.iter().filter(|d| !model::is_role(d, &["mic", "micFeed"])).cloned().collect());
        let i = i as usize;
        // The daemon writes the device and applies its rule (NVIDIA Broadcast has removed the noise already, so the
        // strength goes to 0: ui_mic_device); its answer is the new `mic` object, taken into the settings cache.
        if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
            eprintln!("trace: mic pick {i} of {} mics", mics.len());
        }
        let id = if i == 0 {
            Value::Null
        } else if i <= mics.len() {
            Value::from(mics[i - 1].id.clone())
        } else {
            return; // "Not plugged in": the saved id stays
        };
        Client::get().call("ui_mic_device", json!({ "device": id }), |r| {
            if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
                eprintln!("trace: ui_mic_device -> {}", r.as_ref().map(|v| v.to_string()).unwrap_or_else(|e| format!("error {e}")));
            }
            match r {
            Ok(mic @ Value::Object(_)) => Client::get().patch(json!({ "mic": mic })),
            Ok(_) => {}
            Err(e) => {
                if e != "disconnected" && e != "reconnecting" {
                    shell::toast(&format!("Could not choose the microphone: {e}"));
                }
            }
            }
        });
    });
    ms.on_set_strength(|v| update(|m| m.strength = ((v as f64) * 20.0).round() / 20.0));
    ms.on_reset_strength(|| update(|m| m.strength = 1.0));
    ms.on_set_volume(|v| update(|m| m.volume = (v as f64).clamp(-12.0, 12.0)));
    ms.on_reset_volume(|| update(|m| m.volume = 0.0));
    ms.on_set_monitor(|v| update(|m| m.monitor = v));
    ms.on_set_on(|v| {
        if load().device.is_some() {
            update(|m| m.on = v);
            sync_streams();
            snapshot();
        }
    });
    ms.on_create_mic(|| {
        st(|s| s.creating = true);
        render_controls();
        Client::get().call("install_device", Value::Null, |r| {
            st(|s| s.creating = false);
            if let Err(e) = r {
                if e != "disconnected" && e != "reconnecting" {
                    shell::toast(&format!("Could not create the microphone: {e}"));
                }
            }
            shell::refresh_devices();
            refresh_lists();
        });
    });
    ms.on_check_again(|| {
        shell::refresh_devices();
        refresh_lists();
    });
    ms.on_graph_resized(|w, h| {
        let changed = st(|s| {
            let ch = (s.gw - w).abs() > 0.5 || (s.gh - h).abs() > 0.5;
            s.gw = w;
            s.gh = h;
            ch
        });
        if changed {
            if let Some(app) = window() {
                render_graph(&app, &load());
                st(|s| s.spec_drawn = s.spec_drawn && s.gw > 0.0);
                render_spec(&app);
            }
        }
    });
    ms.on_graph_down(|x, y| {
        let m = load();
        let h = hit(&m, x, y);
        st(|s| {
            s.selected = h;
            s.drag = h;
        });
        render_eq();
    });
    ms.on_graph_move(|x, y| {
        let Some(i) = st(|s| s.drag) else { return };
        let (fc, gain) = (hz_at(x), db_at(y));
        update(|m| {
            if let Some(b) = m.bands.get_mut(i) {
                *b = rounded(Band { fc, gain, ..*b });
            }
        });
    });
    ms.on_graph_up(|| st(|s| s.drag = None));
    ms.on_graph_double(|x, y| {
        let m = load();
        if let Some(i) = hit(&m, x, y) {
            st(|s| s.selected = None);
            update(|m| {
                m.bands.remove(i);
            });
        } else {
            let (fc, gain) = (hz_at(x), db_at(y));
            let n = m.bands.len();
            st(|s| s.selected = Some(n));
            update(|m| m.bands.push(rounded(Band { kind: 1, fc, gain, q: 1.41 })));
        }
    });
    // true when the wheel was over a handle (it changes Q); false lets the page scroll.
    ms.on_graph_scroll(|x, y, dy| {
        let m = load();
        if let Some(i) = hit(&m, x, y) {
            let up = dy > 0.0;
            update(|m| {
                let b = &mut m.bands[i];
                b.q = ((if up { b.q * 1.1 } else { b.q / 1.1 }).clamp(0.1, 10.0) * 100.0).round() / 100.0;
            });
            true
        } else {
            false
        }
    });
    ms.on_graph_seen(|seen| {
        let was = st(|s| std::mem::replace(&mut s.seen, seen));
        if seen != was {
            if let Some(app) = window() {
                // Scrolled out: the image goes; scrolled back: the next frame draws it again.
                if !seen {
                    st(|s| s.cvs = [None, None]);
                }
                render_spec(&app);
            }
        }
    });
    ms.on_graph_focused(|| {
        // Tab arrived: the first band is the one to move (a click selects what it hits instead).
        let n = load().bands.len();
        if n > 0 && st(|s| s.selected.is_none()) {
            st(|s| s.selected = Some(0));
            render_eq();
        }
    });
    ms.on_graph_key(|code, shift| {
        let n = load().bands.len();
        let Some(i) = st(|s| s.selected).filter(|&i| i < n) else { return false };
        let step = if shift { 5.0 } else { 1.0 };
        match code {
            0..=3 => {
                update(|m| {
                    let b = &mut m.bands[i];
                    *b = match code {
                        0 => rounded(Band { fc: (b.fc / 1.02f64.powf(step)).clamp(F_MIN, F_MAX), ..*b }),
                        1 => rounded(Band { fc: (b.fc * 1.02f64.powf(step)).clamp(F_MIN, F_MAX), ..*b }),
                        2 => rounded(Band { gain: (b.gain + 0.5 * step).clamp(-DB_RANGE, DB_RANGE), ..*b }),
                        _ => rounded(Band { gain: (b.gain - 0.5 * step).clamp(-DB_RANGE, DB_RANGE), ..*b }),
                    };
                });
                true
            }
            4 => {
                st(|s| s.selected = None);
                update(|m| {
                    m.bands.remove(i);
                });
                true
            }
            // Tab and Shift+Tab walk the bands, then leave the graph.
            5 if i + 1 < n => {
                st(|s| s.selected = Some(i + 1));
                render_eq();
                true
            }
            6 if i > 0 => {
                st(|s| s.selected = Some(i - 1));
                render_eq();
                true
            }
            _ => false,
        }
    });
    ms.on_select_band(|i| {
        st(|s| s.selected = (i >= 0).then_some(i as usize));
        render_eq();
    });
    ms.on_remove_band(|i| {
        st(|s| s.selected = None);
        update(|m| {
            if (i as usize) < m.bands.len() {
                m.bands.remove(i as usize);
            }
        });
    });
    ms.on_add_band(|| {
        let m = load();
        let n = m.bands.len();
        let fc = emptiest(&m.bands);
        st(|s| s.selected = Some(n));
        update(|m| m.bands.push(Band { kind: 1, fc, gain: 0.0, q: 1.41 }));
    });
    ms.on_set_kind(|i, k| {
        st(|s| s.selected = Some(i as usize));
        update(|m| {
            if let Some(b) = m.bands.get_mut(i as usize) {
                b.kind = k.clamp(0, 2) as u8;
            }
        });
    });
    ms.on_edit_field(|band, field, text| {
        if let Some(v) = parse_num(&text) {
            set_field(band, field, v);
        }
    });
    ms.on_step_field(|band, field, dir, shift| {
        let m = load();
        let cur = field_value(&m, band, field);
        let step = base_step(band, field);
        let mult = if shift { 10.0 } else { 1.0 };
        set_field(band, field, step_value(cur, dir as f64, step, mult));
        slint::SharedString::from(raw(field_value(&load(), band, field)))
    });
    ms.on_lower_preamp(|| {
        let m = load();
        let peak = freqs(120).map(|f| total_db(&m, f)).fold(f64::MIN, f64::max);
        update(|m| m.preamp = ((m.preamp - peak) * 10.0).round() / 10.0);
    });

    client.on_settings(|changed| {
        if !shown() || changed.get("mic").is_none() {
            return;
        }
        render_all();
        retime();
    });
    client.on_event("devices", |_| {
        if st(|s| s.visible) {
            refresh_lists();
        }
    });
    client.on_conn(|up| {
        if up && st(|s| s.visible) {
            st(|s| s.analysing = false);
            refresh_lists();
            snapshot();
        }
    });
    shell::on_page(|view, _| page_changed(view == "mic"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mic(bands: Vec<Band>) -> Mic {
        Mic { device: None, on: false, strength: 1.0, volume: 0.0, monitor: false, preamp: -2.0, bands }
    }
    fn peak(fc: f64, gain: f64) -> Band {
        Band { kind: 1, fc, gain, q: 1.41 }
    }

    #[test]
    fn formats() {
        assert_eq!(format_hz(999.4), "999 Hz");
        assert_eq!(format_hz(1000.0), "1 kHz");
        assert_eq!(format_hz(2500.0), "2.5 kHz");
        assert_eq!(format_hz(12000.0), "12 kHz");
        assert_eq!(format_db(0.0), "0.0 dB");
        assert_eq!(format_db(-0.04), "0.0 dB");
        assert_eq!(format_db(4.0), "+4.0 dB");
        assert_eq!(format_db(-2.25), "-2.3 dB");
    }

    #[test]
    fn parses() {
        assert_eq!(parse_num(" 1,5 "), Some(1.5));
        assert_eq!(parse_num("\u{2212}3"), Some(-3.0));
        assert_eq!(parse_num(""), None);
        assert_eq!(parse_num("abc"), None);
        assert_eq!(parse_num("inf"), None);
    }

    #[test]
    fn emptiest_gap() {
        assert_eq!(emptiest(&[]), 1000.0);
        // one band at 1 kHz: the 1k..20k gap (ratio 20) beats 20..1k (ratio 50)? 50 is bigger -> geometric mean of 20 and 1000
        let fc = emptiest(&[peak(1000.0, 0.0)]);
        assert_eq!(fc, (20.0f64 * 1000.0).sqrt().round());
    }

    #[test]
    fn curve_ignores_preamp() {
        let m = mic(vec![peak(3000.0, 4.0)]);
        assert!((curve_db(&m, 20000.0)).abs() < 1.0);
        assert!((total_db(&m, 3000.0) - (curve_db(&m, 3000.0) - 2.0)).abs() < 1e-9);
        assert!((curve_db(&m, 3000.0) - 4.0).abs() < 1e-6);
    }

    #[test]
    fn hit_picks_nearest() {
        st(|s| {
            s.gw = 700.0;
            s.gh = 260.0;
        });
        let m = mic(vec![peak(1000.0, 0.0), peak(1200.0, 0.0)]);
        let (x, y) = (gx(1000.0), gy(0.0));
        assert_eq!(hit(&m, x, y), Some(0));
        assert_eq!(hit(&m, x + 40.0, y), None);
        assert_eq!(hit(&m, x + 100.0, y + 100.0), None);
    }

    #[test]
    fn steps_round_to_the_base_step() {
        assert_eq!(step_value(1000.0, 1.0, 1.0, 1.0), 1001.0);
        assert_eq!(step_value(1234.0, 1.0, 1.0, 10.0), 1244.0);
        assert!((step_value(0.3, -1.0, 0.1, 1.0) - 0.2).abs() < 1e-9);
    }
}
