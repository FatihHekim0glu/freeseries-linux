//! The Mixer page (app/src/views.tsx `Mixer`): strips per channel with volume, mute, meters, EQ thumbnail, apps and
//! drag-and-drop between channels, the output strip and the balance. Event driven: while the page is not shown nothing
//! is loaded, held or polled; while it is shown the daemon's `apps`/`devices`/`headset`/`settings-changed` events keep it
//! current and one timer polls `levels` (only while the engine runs: 50 ms with sound, 500 ms when the meters rest at the floor).
use crate::client::Client;
use crate::draw::{self, Canvas};
use crate::model::{self, Channel, Device};
use crate::shell;
use crate::{AppWindow, MixApp, MixStrip, MixerState};
use serde_json::{Value, json};
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

const FLOOR_DB: f32 = -60.0;
const THUMB_W: u32 = 200;
const THUMB_H: u32 = 44;
const ICON_PX: u32 = 36; // drawn at 18 px; twice that for scaled screens

#[derive(Clone)]
struct AudioApp {
    pid: u64,
    name: String,
    path: String,
    device: Option<String>,
}

#[derive(Default)]
struct St {
    app: Option<slint::Weak<AppWindow>>,
    shown: bool,
    devices: Vec<Device>,
    apps: Vec<AudioApp>,
    status: Value,
    headset: Value,
    icons: HashMap<String, Option<Image>>,
    thumbs: HashMap<u64, Image>,
    /// `channels` as edited by the faders, until the coalesced patch has been sent.
    pending: Option<Value>,
    held: HashMap<String, f32>,
    last_tick: Option<Instant>,
    calm: u32,
    in_flight: bool,
    levels_fast: bool,
    dirty_apps: bool,
    bal_sent: Option<f64>,
    moved: HashMap<String, (String, Instant)>,
    error: String,
    /// The saved output the output strip edits (React `editing?.id`): the correction picker opens for it.
    out_id: Option<String>,
}
thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static FLUSH: Timer = Timer::default();
    static BAL: Timer = Timer::default();
    static LEVELS: Timer = Timer::default();
}

fn window() -> Option<AppWindow> {
    ST.with(|s| s.borrow().app.as_ref().and_then(|w| w.upgrade()))
}

pub fn init(app: &AppWindow, client: &Client) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.app = Some(app.as_weak());
        s.status = Value::Null;
        s.headset = Value::Null;
    });
    let st = app.global::<MixerState>();
    st.on_set_volume(|key, v| set_channel(key.as_str(), |c| c["volume"] = json!(((v as f64) * 100.0).round() / 100.0)));
    st.on_set_muted(|key, m| {
        set_channel(key.as_str(), |c| c["muted"] = json!(m));
        flush();
    });
    st.on_set_balance(|v| {
        if let Some(a) = window() {
            a.global::<MixerState>().set_balance(v);
        }
        let v = ((v as f64) * 50.0).round() / 50.0;
        let cur = ST.with(|s| s.borrow().bal_sent).or_else(|| Client::get().settings_get("balance").and_then(|x| x.as_f64()));
        if cur == Some(v) {
            return;
        }
        ST.with(|s| s.borrow_mut().bal_sent = Some(v));
        BAL.with(|t| {
            if !t.running() {
                t.start(TimerMode::SingleShot, Duration::from_millis(50), || {
                    if let Some(v) = ST.with(|s| s.borrow_mut().bal_sent.take()) {
                        Client::get().patch(json!({ "balance": v }));
                    }
                });
            }
        });
    });
    st.on_edit(|key| shell::navigate("channel", key.as_str()));
    st.on_pick(|key| {
        shell::navigate("channel", key.as_str());
        crate::pages::presets::open_picker();
    });
    st.on_open_output(|| match ST.with(|s| s.borrow().out_id.clone()) {
        Some(id) => crate::pages::devices::open_correction(&id),
        None => shell::navigate("devices", ""),
    });
    st.on_move_app(|name, to| {
        move_app(name.as_str(), to.as_str());
    });
    st.on_step_app(|name, from, dir| {
        let chans = channels();
        if let Some(i) = chans.iter().position(|c| c.key == from.as_str()) {
            let j = i as i32 + dir;
            if j >= 0 && (j as usize) < chans.len() {
                move_app(name.as_str(), &chans[j as usize].key.clone());
            }
        }
    });
    st.on_add_channel(add_channel);
    #[cfg(feature = "shot")]
    script(app);
    st.on_drag_ended(after_drag);

    shell::on_page(|view, _| {
        let show = view == "mixer";
        let was = ST.with(|s| std::mem::replace(&mut s.borrow_mut().shown, show));
        if show && !was {
            load_all();
        } else if !show && was {
            stop();
        }
    });
    let c = client.clone();
    c.on_event("apps", |_| if shown() { refresh_apps() });
    c.on_event("devices", |_| if shown() {
        refresh_devices();
        refresh_status();
    });
    c.on_event("headset", |d| {
        if shown() {
            ST.with(|s| s.borrow_mut().headset = d.clone());
            render();
        }
    });
    c.on_event("status", |d| if shown() {
        ST.with(|s| s.borrow_mut().status = d.clone());
        render();
        sync_levels();
    });
    c.on_settings(|_| if shown() {
        // A fader being dragged already shows its value; the echo of our own patch would only rebuild everything.
        if ST.with(|s| s.borrow().pending.is_some()) || FLUSH.with(|t| t.running()) {
            return;
        }
        render();
    });
    c.on_conn(|up| if up && shown() { load_all() });
}

fn shown() -> bool {
    ST.with(|s| s.borrow().shown)
}

/// Free everything the page held: it costs nothing while hidden.
fn stop() {
    LEVELS.with(|t| t.stop());
    flush();
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.apps = Vec::new();
        s.icons = HashMap::new();
        s.thumbs = HashMap::new();
        s.held = HashMap::new();
        s.in_flight = false;
        s.error.clear();
        s.moved.clear();
        s.bal_sent = None;
    });
    if let Some(a) = window() {
        let m = a.global::<MixerState>();
        m.set_strips(ModelRc::new(VecModel::<MixStrip>::default()));
        m.set_drag_name("".into());
        m.set_drag_over("".into());
    }
}

fn load_all() {
    refresh_devices();
    refresh_apps();
    refresh_status();
    Client::get().call("headset_state", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().headset = v);
            render();
        }
    });
    render();
}

fn refresh_devices() {
    Client::get().call("list_outputs", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().devices = model::parse_devices(&v));
            render();
        }
    });
}

fn refresh_status() {
    Client::get().call("snapshot", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().status = v.get("status").cloned().unwrap_or(Value::Null));
            render();
            sync_levels();
        }
    });
}

fn dragging() -> bool {
    window().is_some_and(|a| !a.global::<MixerState>().get_drag_name().is_empty())
}

fn refresh_apps() {
    if dragging() {
        // A list rebuilt under the pointer would end the drag: look again when it is over.
        ST.with(|s| s.borrow_mut().dirty_apps = true);
        return;
    }
    Client::get().call("audio_apps", Value::Null, |r| match r {
        Ok(v) => {
            let apps: Vec<AudioApp> = v
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            Some(AudioApp {
                                pid: x.get("pid")?.as_u64()?,
                                name: x.get("name")?.as_str()?.to_string(),
                                path: x.get("path").and_then(Value::as_str).unwrap_or("").to_string(),
                                device: x.get("device").and_then(Value::as_str).map(str::to_string),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if dragging() {
                ST.with(|s| s.borrow_mut().dirty_apps = true);
                return;
            }
            for a in &apps {
                fetch_icon(&a.path);
            }
            let mut apps = apps;
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.moved.retain(|_, (_, t)| t.elapsed() < Duration::from_secs(6));
                for a in apps.iter_mut() {
                    if let Some((d, _)) = s.moved.get(&a.name) {
                        let d = if d.is_empty() { None } else { Some(d.clone()) };
                        a.device = d;
                    }
                }
                s.apps = apps;
            });
            if shown() {
                render();
                // Any stream (notification, loopback, no pid too) can make sound: wake the meters for a while.
                sync_levels();
            }
        }
        Err(e) => set_error(&e),
    });
}

fn set_error(e: &str) {
    if e == "disconnected" || e == "reconnecting" {
        return;
    }
    ST.with(|s| s.borrow_mut().error = e.to_string());
    render();
}

fn after_drag() {
    if ST.with(|s| std::mem::take(&mut s.borrow_mut().dirty_apps)) {
        refresh_apps();
    }
}

fn channels() -> Vec<Channel> {
    let source = Client::get().settings_get("source").and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty());
    ST.with(|s| model::channels_of(&s.borrow().devices, source.as_deref()))
}

/// A fader or mute edit: shown at once (only the edited strip's row), sent after a short pause so a drag is one patch
/// every 50 ms, not one per pixel. The kept `pending` value is changed in place: nothing is cloned or rebuilt per move.
fn set_channel(key: &str, f: impl FnOnce(&mut Value)) {
    let mut ch = ST.with(|s| s.borrow_mut().pending.take()).or_else(|| Client::get().settings_get("channels")).unwrap_or_else(|| json!({}));
    if !ch.is_object() {
        ch = json!({});
    }
    let entry = ch.as_object_mut().unwrap().entry(key.to_string()).or_insert_with(|| json!({"volume": 1.0, "muted": false, "presetName": "Flat", "preset": {"preampDb": 0, "bands": []}}));
    f(entry);
    let volume = entry.get("volume").and_then(Value::as_f64).unwrap_or(1.0);
    let muted = entry.get("muted").and_then(Value::as_bool).unwrap_or(false);
    ST.with(|s| s.borrow_mut().pending = Some(ch));
    let mut done = false;
    if shown() {
        if let Some(a) = window() {
            let strips = a.global::<MixerState>().get_strips();
            if let Some(i) = (0..strips.row_count()).find(|i| strips.row_data(*i).is_some_and(|s| s.key == key)) {
                let mut row = strips.row_data(i).unwrap();
                if row.volume != volume as f32 || row.muted != muted {
                    row.volume = volume as f32;
                    row.muted = muted;
                    row.db = db_text(volume).into();
                    strips.set_row_data(i, row);
                }
                done = true;
            }
        }
    }
    if !done {
        render();
    }
    FLUSH.with(|t| {
        if !t.running() {
            t.start(TimerMode::SingleShot, Duration::from_millis(50), flush);
        }
    });
}

fn flush() {
    FLUSH.with(|t| t.stop());
    if let Some(ch) = ST.with(|s| s.borrow_mut().pending.take()) {
        Client::get().patch(json!({ "channels": ch }));
    }
}

// ---- moving apps ----

fn strip_of(name: &str, chans: &[Channel], apps: &[AudioApp]) -> usize {
    let pinned = apps.iter().find(|a| a.name == name && a.device.is_some()).and_then(|a| a.device.clone());
    chans.iter().position(|c| Some(&c.device.id) == pinned.as_ref()).unwrap_or(0)
}

fn move_app(name: &str, to_key: &str) {
    let chans = channels();
    let Some(to) = chans.iter().find(|c| c.key == to_key).cloned() else { return };
    let to_main = chans.first().is_some_and(|c| c.key == to.key);
    // assignments: main is never stored (policy.ts assignApp)
    let mut a = Client::get().settings_get("assignments").and_then(|v| v.as_object().cloned()).unwrap_or_default();
    a.remove(name);
    if !to_main {
        a.insert(name.to_string(), json!(to.key));
    }
    Client::get().patch(json!({ "assignments": Value::Object(a) }));
    let device = if to_main { None } else { Some(to.device.id.clone()) };
    let pids: Vec<u64> = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.error.clear();
        s.moved.insert(name.to_string(), (device.clone().unwrap_or_default(), Instant::now()));
        s.apps.iter_mut().filter(|a| a.name == name).map(|a| {
            a.device = device.clone();
            a.pid
        }).collect()
    });
    render();
    let left = Rc::new(Cell::new(pids.len()));
    let first_err: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
    if pids.is_empty() {
        return;
    }
    for pid in pids {
        let (left, first_err, device) = (left.clone(), first_err.clone(), device.clone());
        Client::get().call("assign_app", json!({ "pid": pid, "device": device }), move |r| {
            if let Err(e) = r {
                first_err.borrow_mut().get_or_insert(e);
            }
            left.set(left.get() - 1);
            if left.get() == 0 {
                if let Some(e) = first_err.borrow().clone() {
                    set_error(&e);
                }
                refresh_apps();
            }
        });
    }
}

fn add_channel() {
    let Some(a) = window() else { return };
    a.global::<MixerState>().set_adding(true);
    a.global::<MixerState>().set_error("".into());
    ST.with(|s| s.borrow_mut().error.clear());
    Client::get().call("add_channel_device", Value::Null, |r| {
        if let Some(a) = window() {
            a.global::<MixerState>().set_adding(false);
        }
        match r {
            Ok(_) => {
                refresh_devices();
                shell::refresh_devices();
            }
            Err(e) => set_error(&e),
        }
    });
}

// ---- icons ----

fn fetch_icon(path: &str) {
    if path.is_empty() || ST.with(|s| s.borrow().icons.contains_key(path)) {
        return;
    }
    ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.icons.len() > 64 {
            s.icons.clear();
        }
        s.icons.insert(path.to_string(), None); // no retry after a miss, as in the React cache
    });
    let p = path.to_string();
    Client::get().call("app_icon", json!({ "path": path }), move |r| {
        let img = r.ok().and_then(|v| v.get("url").and_then(Value::as_str).and_then(decode_data_url));
        if let Some(img) = img {
            ST.with(|s| s.borrow_mut().icons.insert(p, Some(img)));
            if shown() {
                render();
            }
        }
    });
}

fn b64(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for ch in s.bytes() {
        let v = match ch {
            b'A'..=b'Z' => ch - b'A',
            b'a'..=b'z' => ch - b'a' + 26,
            b'0'..=b'9' => ch - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

/// `data:image/png;base64,...` -> an `ICON_PX` square image. SVG icons are not drawn (the letter tile shows instead).
fn decode_data_url(url: &str) -> Option<Image> {
    let b = url.strip_prefix("data:image/png;base64,")?;
    let bytes = b64(b);
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut rd = dec.read_info().ok()?;
    let mut buf = vec![0; rd.output_buffer_size()?];
    let info = rd.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    let px = |x: usize, y: usize| -> [f32; 4] {
        match info.color_type {
            png::ColorType::Rgba => {
                let i = (y * w + x) * 4;
                [buf[i] as f32, buf[i + 1] as f32, buf[i + 2] as f32, buf[i + 3] as f32]
            }
            png::ColorType::Rgb => {
                let i = (y * w + x) * 3;
                [buf[i] as f32, buf[i + 1] as f32, buf[i + 2] as f32, 255.0]
            }
            png::ColorType::GrayscaleAlpha => {
                let i = (y * w + x) * 2;
                [buf[i] as f32, buf[i] as f32, buf[i] as f32, buf[i + 1] as f32]
            }
            _ => {
                let i = y * w + x;
                [buf[i] as f32, buf[i] as f32, buf[i] as f32, 255.0]
            }
        }
    };
    let n = ICON_PX as usize;
    let mut out = SharedPixelBuffer::<Rgba8Pixel>::new(n as u32, n as u32);
    let o = out.make_mut_slice();
    for oy in 0..n {
        for ox in 0..n {
            // area average over the source box, alpha weighted
            let (x0, x1) = (ox * w / n, ((ox + 1) * w).div_ceil(n).min(w).max(ox * w / n + 1));
            let (y0, y1) = (oy * h / n, ((oy + 1) * h).div_ceil(n).min(h).max(oy * h / n + 1));
            let (mut r, mut g, mut b, mut a, mut cnt) = (0.0, 0.0, 0.0, 0.0, 0.0);
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = px(x, y);
                    r += p[0] * p[3];
                    g += p[1] * p[3];
                    b += p[2] * p[3];
                    a += p[3];
                    cnt += 1.0;
                }
            }
            o[oy * n + ox] = if a > 0.0 { Rgba8Pixel { r: (r / a) as u8, g: (g / a) as u8, b: (b / a) as u8, a: (a / cnt) as u8 } } else { Rgba8Pixel { r: 0, g: 0, b: 0, a: 0 } };
        }
    }
    Some(Image::from_rgba8(out))
}

// ---- the EQ thumbnail (views.tsx EqThumb, eqmath.ts bandGainDb) ----

fn band_gain_db(kind: &str, fc: f64, gain: f64, q: f64, freq: f64) -> f64 {
    let sr = 48000.0;
    let a = 10f64.powf(gain / 40.0);
    let w0 = 2.0 * std::f64::consts::PI * fc / sr;
    let (cos, alpha) = (w0.cos(), w0.sin() / (2.0 * q));
    let (b0, b1, b2, a0, a1, a2);
    if kind == "peak" {
        (b0, b1, b2, a0, a1, a2) = (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a);
    } else {
        let s = 2.0 * a.sqrt() * alpha;
        let sign = if kind == "lowShelf" { 1.0 } else { -1.0 };
        b0 = a * (a + 1.0 - sign * (a - 1.0) * cos + s);
        b1 = sign * 2.0 * a * (a - 1.0 - sign * (a + 1.0) * cos);
        b2 = a * (a + 1.0 - sign * (a - 1.0) * cos - s);
        a0 = a + 1.0 + sign * (a - 1.0) * cos + s;
        a1 = sign * -2.0 * (a - 1.0 + sign * (a + 1.0) * cos);
        a2 = a + 1.0 + sign * (a - 1.0) * cos - s;
    }
    let w = 2.0 * std::f64::consts::PI * freq / sr;
    let (c1, c2) = (w.cos(), (2.0 * w).cos());
    let num = b0 * b0 + b1 * b1 + b2 * b2 + 2.0 * (b0 * b1 + b1 * b2) * c1 + 2.0 * b0 * b2 * c2;
    let den = a0 * a0 + a1 * a1 + a2 * a2 + 2.0 * (a0 * a1 + a1 * a2) * c1 + 2.0 * a0 * a2 * c2;
    10.0 * (num / den).log10()
}

/// Cached by preset text and colour: a strip keeps its image until its sound changes.
fn thumb(preset: Option<&Value>, color: u32) -> Image {
    let key = {
        use std::hash::{Hash, Hasher};
        fn walk(v: &Value, h: &mut std::collections::hash_map::DefaultHasher) {
            match v {
                Value::Null => 0u8.hash(h),
                Value::Bool(b) => b.hash(h),
                Value::Number(n) => n.as_f64().unwrap_or(0.0).to_bits().hash(h),
                Value::String(s) => s.hash(h),
                Value::Array(a) => a.iter().for_each(|x| walk(x, h)),
                Value::Object(o) => o.iter().for_each(|(k, x)| {
                    k.hash(h);
                    walk(x, h)
                }),
            }
        }
        let mut h = std::collections::hash_map::DefaultHasher::new();
        color.hash(&mut h);
        preset.is_some().hash(&mut h);
        if let Some(p) = preset {
            walk(p, &mut h);
        }
        h.finish()
    };
    if let Some(i) = ST.with(|s| s.borrow().thumbs.get(&key).cloned()) {
        return i;
    }
    let mut cv = Canvas::new(THUMB_W, THUMB_H);
    cv.clear();
    let k = |y: f32| y * THUMB_H as f32 / 36.0;
    let bands: Vec<(String, f64, f64, f64)> = preset
        .and_then(|p| p.get("bands")?.as_array().cloned())
        .map(|b| b.iter().filter_map(|x| Some((x.get("kind")?.as_str()?.to_string(), x.get("fc")?.as_f64()?, x.get("gainDb")?.as_f64()?, x.get("q")?.as_f64()?))).collect())
        .unwrap_or_default();
    let n = 56;
    let pts: Vec<(f32, f32)> = (0..n)
        .map(|i| {
            let hz = 20.0 * (1000.0f64).powf(i as f64 / (n - 1) as f64);
            let db = if preset.is_some() { bands.iter().map(|b| band_gain_db(&b.0, b.1, b.2, b.3, hz)).sum::<f64>().clamp(-12.0, 12.0) } else { 0.0 };
            (i as f32 / (n - 1) as f32 * (THUMB_W - 1) as f32, k(18.0 - (db / 12.0 * 15.0) as f32))
        })
        .collect();
    let zero = k(18.0);
    for x in 0..THUMB_W as i32 {
        cv.blend(x, zero.round() as i32, draw::rgba(0x33363bff), 1.0);
    }
    // fill between the curve and the zero line, 16 % of the colour
    let fill = Rgba8Pixel { r: (color >> 16) as u8, g: (color >> 8) as u8, b: color as u8, a: 41 };
    for x in 0..THUMB_W as i32 {
        let f = x as f32 / (THUMB_W - 1) as f32 * (n - 1) as f32;
        let i = (f.floor() as usize).min(n - 2);
        let y = pts[i].1 + (pts[i + 1].1 - pts[i].1) * (f - i as f32);
        let (a, b) = if y < zero { (y, zero) } else { (zero, y) };
        for yy in a.round() as i32..b.round() as i32 {
            cv.blend(x, yy, fill, 1.0);
        }
    }
    let line = Rgba8Pixel { r: (color >> 16) as u8, g: (color >> 8) as u8, b: color as u8, a: 255 };
    cv.polyline(&pts, line);
    let lower: Vec<(f32, f32)> = pts.iter().map(|p| (p.0, p.1 + 0.7)).collect();
    cv.polyline(&lower, line);
    let img = cv.image();
    ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.thumbs.len() > 24 {
            s.thumbs.clear();
        }
        s.thumbs.insert(key, img.clone());
    });
    img
}

// ---- building the page ----

fn db_text(p: f64) -> String {
    if p <= 0.0 {
        return "−∞ dB".into();
    }
    let db = 40.0 * p.log10();
    let db = (db * 10.0).round() / 10.0;
    format!("{}{:.1} dB", if db > 0.0 { "+" } else if db < 0.0 { "−" } else { "" }, db.abs())
}

fn color_of(key: &str) -> u32 {
    match key {
        "main" => 0xff6a3d,
        "media" => 0x3dd6ff,
        "chat" => 0xc3ff3d,
        "mic" => 0xb48cff,
        _ => 0xf2f2f2,
    }
}
fn slint_color(rgb: u32) -> slint::Color {
    slint::Color::from_argb_encoded(0xff000000 | rgb)
}

fn render() {
    let Some(app) = window() else { return };
    if !shown() {
        return;
    }
    let m = app.global::<MixerState>();
    let client = Client::get();
    let settings = client.settings();
    let chans = channels();
    let saved = ST.with(|s| s.borrow().pending.clone()).or_else(|| settings.get("channels").cloned()).unwrap_or(Value::Null);
    let (apps, icons, status, headset, devices, error) = ST.with(|s| {
        let s = s.borrow();
        (s.apps.clone(), s.icons.clone(), s.status.clone(), s.headset.clone(), s.devices.clone(), s.error.clone())
    });
    // apps by name, first seen first; an app sits on the channel its first pinned process points at, else on the first
    let mut names: Vec<&str> = Vec::new();
    for a in &apps {
        if !names.contains(&a.name.as_str()) {
            names.push(&a.name);
        }
    }
    let strips: Vec<MixStrip> = chans
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let ch = saved.get(&c.key);
            let volume = ch.and_then(|c| c.get("volume")).and_then(Value::as_f64).unwrap_or(1.0);
            let muted = ch.and_then(|c| c.get("muted")).and_then(Value::as_bool).unwrap_or(false);
            let preset_name = ch.and_then(|c| c.get("presetName")).and_then(Value::as_str).unwrap_or("Flat");
            let rows: Vec<MixApp> = names
                .iter()
                .filter(|n| strip_of(n, &chans, &apps) == i)
                .map(|n| {
                    let path = apps.iter().find(|a| a.name == **n).map(|a| a.path.as_str()).unwrap_or("");
                    let icon = icons.get(path).cloned().flatten();
                    MixApp { name: (*n).into(), letter: n.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(), has_icon: icon.is_some(), icon: icon.unwrap_or_default() }
                })
                .collect();
            // "FreeSeries Media (..)" -> "FreeSeries Media"
            let device = match c.device.name.rfind(" (") {
                Some(p) if c.device.name.ends_with(')') => c.device.name[..p].to_string(),
                _ => c.device.name.clone(),
            };
            MixStrip {
                key: c.key.as_str().into(),
                label: c.label.as_str().into(),
                device: device.into(),
                color: slint_color(color_of(&c.key)),
                preset: preset_name.into(),
                volume: volume as f32,
                muted,
                db: db_text(volume).into(),
                thumb: thumb(ch.and_then(|c| c.get("preset")), color_of(&c.key)),
                apps: ModelRc::new(VecModel::from(rows)),
            }
        })
        .collect();
    // In place when the shape is the same, so strips (and a fader being dragged) are never rebuilt.
    let cur = m.get_strips();
    let same_shape = cur.row_count() == strips.len() && strips.iter().enumerate().all(|(i, s)| cur.row_data(i).is_some_and(|o| o.key == s.key));
    if same_shape {
        for (i, s) in strips.into_iter().enumerate() {
            let o = cur.row_data(i).unwrap();
            let apps_same = o.apps.row_count() == s.apps.row_count() && (0..s.apps.row_count()).all(|j| {
                let (x, y) = (o.apps.row_data(j).unwrap(), s.apps.row_data(j).unwrap());
                x.name == y.name && x.has_icon == y.has_icon
            });
            let mut n = s;
            if apps_same {
                n.apps = o.apps.clone();
            }
            if o.label != n.label || o.device != n.device || o.preset != n.preset || o.volume != n.volume || o.muted != n.muted || o.db != n.db || !apps_same || o.thumb != n.thumb {
                cur.set_row_data(i, n);
            }
        }
    } else {
        let n = strips.len();
        m.set_strips(ModelRc::new(VecModel::from(strips)));
        m.set_levels(ModelRc::new(VecModel::from(vec![0.0f32; n])));
    }

    // second channel / balance
    m.set_has_second(chans.len() > 1);
    if let Some(c) = chans.get(1) {
        m.set_second_label(c.label.as_str().into());
        m.set_second_color(slint_color(color_of(&c.key)));
    }
    m.set_balance(settings.get("balance").and_then(Value::as_f64).unwrap_or(0.0) as f32);
    // placeholder: the next missing of media, chat
    let next = ["media", "chat"].into_iter().find(|k| !chans.iter().any(|c| c.key == *k)).unwrap_or("");
    m.set_next_key(if chans.is_empty() || chans.len() >= 3 { "" } else { next }.into());
    m.set_error(error.into());

    // output strip: the playing output, else the first saved one
    let outputs = settings.get("outputs").and_then(Value::as_array).cloned().unwrap_or_default();
    let active = if status.get("state").and_then(Value::as_str) == Some("running") { status.get("output").and_then(Value::as_str).map(str::to_string) } else { None };
    let editing = active.as_ref().and_then(|id| outputs.iter().find(|o| o.get("id").and_then(Value::as_str) == Some(id.as_str()))).or_else(|| outputs.first()).cloned();
    match editing {
        Some(o) if !chans.is_empty() => {
            let id = active.clone().or_else(|| o.get("id").and_then(Value::as_str).map(str::to_string)).unwrap_or_default();
            let name = devices.iter().find(|d| d.id == id).map(|d| d.name.clone()).or_else(|| outputs.iter().find(|x| x.get("id").and_then(Value::as_str) == Some(id.as_str())).and_then(|x| x.get("name").and_then(Value::as_str).map(str::to_string))).unwrap_or_else(|| "Unknown device".into());
            let name = model::short_name(&name);
            let extra = (|| {
                if headset.get("online").and_then(Value::as_bool) != Some(true) {
                    return None;
                }
                let model = headset.get("model").and_then(Value::as_str)?;
                if !name.contains(model.trim_end_matches(" Wireless")) {
                    return None;
                }
                let bat = headset.get("battery").and_then(Value::as_f64);
                let muted = headset.get("micMuted").and_then(Value::as_bool).unwrap_or(false);
                let mut parts = Vec::new();
                if let Some(b) = bat {
                    parts.push(format!("Battery {} %", (b * 100.0).round() as i64));
                }
                if muted {
                    parts.push("mic muted".to_string());
                }
                (!parts.is_empty()).then(|| parts.join(", "))
            })();
            let corr = o.get("correction").filter(|c| !c.is_null());
            let saved = o.get("id").and_then(Value::as_str).map(str::to_string);
            ST.with(|s| s.borrow_mut().out_id = saved);
            m.set_out_shown(true);
            m.set_out_title(if active.is_some() { "Output" } else { "Stopped" }.into());
            m.set_out_name(name.into());
            m.set_out_extra(extra.unwrap_or_default().into());
            m.set_out_correction(corr.and_then(|c| c.get("name")).and_then(Value::as_str).unwrap_or("No correction").into());
            m.set_out_thumb(thumb(corr.and_then(|c| c.get("preset")), 0xededee));
        }
        _ => {
            ST.with(|s| s.borrow_mut().out_id = None);
            m.set_out_shown(false);
        }
    }
}

// ---- meters ----

/// Meters are polled only while the page is shown AND the engine runs: no sound can exist otherwise.
fn sync_levels() {
    let running = ST.with(|s| s.borrow().status.get("state").and_then(Value::as_str) == Some("running"));
    if shown() && running {
        if !LEVELS.with(|t| t.running()) {
            start_levels();
        }
    } else {
        LEVELS.with(|t| t.stop());
        ST.with(|s| s.borrow_mut().held.clear());
        if let Some(a) = window() {
            let m = a.global::<MixerState>();
            m.set_out_level(0.0);
            let lv = m.get_levels();
            for i in 0..lv.row_count() {
                lv.set_row_data(i, 0.0);
            }
        }
    }
}

fn start_levels() {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.calm = 0;
        s.last_tick = None;
        s.levels_fast = true;
    });
    set_interval(50);
}

fn set_interval(ms: u64) {
    LEVELS.with(|t| t.start(TimerMode::Repeated, Duration::from_millis(ms), tick));
}

fn tick() {
    if !shown() || ST.with(|s| s.borrow().in_flight) {
        return;
    }
    if window().is_some_and(|a| a.window().is_minimized()) {
        return;
    }
    ST.with(|s| s.borrow_mut().in_flight = true);
    Client::get().call("levels", Value::Null, |r| {
        ST.with(|s| s.borrow_mut().in_flight = false);
        let (Ok(v), Some(app)) = (r, window()) else { return };
        if !shown() {
            return;
        }
        let m = app.global::<MixerState>();
        let now = Instant::now();
        let mut busy = false;
        let strips = m.get_strips();
        let keys: Vec<String> = (0..strips.row_count()).filter_map(|i| strips.row_data(i)).map(|s| s.key.to_string()).chain(std::iter::once("out".to_string())).collect();
        let mut fracs = Vec::with_capacity(keys.len());
        ST.with(|s| {
            let mut s = s.borrow_mut();
            let dt = s.last_tick.map(|t| now.duration_since(t).as_secs_f32()).unwrap_or(0.05).clamp(0.0, 1.0);
            s.last_tick = Some(now);
            for k in &keys {
                let level = v.get(k).and_then(Value::as_f64).unwrap_or(0.0) as f32;
                let db = (20.0 * level.max(1e-6).log10()).max(FLOOR_DB);
                let prev = s.held.get(k).copied().unwrap_or(FLOOR_DB);
                let held = db.max(prev - 44.0 * dt); // rises at once, falls about 44 dB/s
                s.held.insert(k.clone(), held);
                if held > FLOOR_DB + 0.5 {
                    busy = true;
                }
                fracs.push((held - FLOOR_DB) / -FLOOR_DB);
            }
        });
        let out = fracs.pop().unwrap_or(0.0);
        let lv = m.get_levels();
        for (i, f) in fracs.iter().enumerate() {
            if i < lv.row_count() && lv.row_data(i) != Some(*f) {
                lv.set_row_data(i, *f);
            }
        }
        if m.get_out_level() != out {
            m.set_out_level(out);
        }
        // Silence: look every 500 ms; the first sound brings the 50 ms rate back.
        let fast = ST.with(|s| {
            let mut s = s.borrow_mut();
            s.calm = if busy { 0 } else { s.calm + 1 };
            let fast = s.calm < 20;
            let changed = fast != s.levels_fast;
            s.levels_fast = fast;
            changed.then_some(fast)
        });
        // Nothing plays and no app has a stream: no sound can appear without an `apps` event, so stop the timer
        // altogether (zero wakeups); `refresh_apps` starts it again when a stream shows up.
        let nothing = ST.with(|s| {
            let s = s.borrow();
            s.calm >= 20 && s.apps.is_empty()
        });
        if nothing {
            LEVELS.with(|t| t.stop());
            return;
        }
        if let Some(f) = fast {
            set_interval(if f { 50 } else { 500 });
        }
    });
}

/// Test rig only (`--features shot`): FS_MIXER_SCRIPT="ms:press:x:y;ms:move:x:y;ms:release:x:y;ms:key:left|right|esc"
/// plays synthetic pointer and key events into the window, one step `ms` after the previous one.
#[cfg(feature = "shot")]
fn script(app: &AppWindow) {
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    use slint::{LogicalPosition, SharedString};
    let Ok(sc) = std::env::var("FS_MIXER_SCRIPT") else { return };
    let w = app.as_weak();
    let steps: Vec<(u64, Vec<String>)> = sc.split(';').filter(|s| !s.is_empty()).map(|s| {
        let mut p = s.split(':').map(str::to_string);
        (p.next().and_then(|m| m.parse().ok()).unwrap_or(100), p.collect())
    }).collect();
    let mut at = 1500u64;
    for (ms, cmd) in steps {
        at += ms;
        let w = w.clone();
        let t = Box::leak(Box::new(Timer::default()));
        t.start(TimerMode::SingleShot, Duration::from_millis(at), move || {
            let Some(a) = w.upgrade() else { return };
            let num = |i: usize| cmd.get(i).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
            let pos = LogicalPosition::new(num(1), num(2));
            let ev = match cmd[0].as_str() {
                "move" => Some(WindowEvent::PointerMoved { position: pos }),
                "press" => Some(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Left }),
                "release" => Some(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Left }),
                _ => None,
            };
            if let Some(ev) = ev {
                a.window().dispatch_event(ev);
            } else if cmd[0] == "key" {
                let k: SharedString = match cmd.get(1).map(String::as_str) {
                    Some("left") => Key::LeftArrow.into(),
                    Some("right") => Key::RightArrow.into(),
                    Some("up") => Key::UpArrow.into(),
                    _ => Key::Escape.into(),
                };
                a.window().dispatch_event(WindowEvent::KeyPressed { text: k.clone() });
                a.window().dispatch_event(WindowEvent::KeyReleased { text: k });
            }
        });
    }
}
