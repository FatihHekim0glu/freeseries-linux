//! Package S1: the channel page (EqGraph.tsx + the Equalizer view + the toolbar's EQ on/Bypass and Headroom/Loud).
//!
//! Data: `channels.<key>.preset/presetName`, `bypass`, `loud`, `outputs[].correction` of the daemon's settings (patched with
//! `settings_patch`, coalesced: one request in flight, the newest edit goes next). The daemon turns them into audio.
//! Drawing: src/pages/eq_draw.rs fills two RGBA layers; every pointer event of the graph is handled here (hit test, drag,
//! wheel, double-click, keys). The live analyser: `set_analysing` + `spectrum` polled by one timer that exists only while
//! the page is visible and the window is not minimised; nothing runs otherwise.
use crate::client::Client;
use crate::{AppWindow, BandRow, EqState, Shell};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[path = "eq_draw.rs"]
mod eq_draw;
#[path = "eq_math.rs"]
mod eq_math;
use eq_draw::{Geo, Layer, Scratch, View};
use eq_math::*;

const MAX_BANDS: usize = 32;
const FRAME: Duration = Duration::from_millis(40);
const IDLE_FRAME: Duration = Duration::from_millis(250);
const QUIET_AFTER: u32 = 10;

#[derive(Default)]
struct St {
    app: Option<Weak<AppWindow>>,
    key: String,
    has_output: bool,
    preset: Preset,
    name: String,
    base: Option<Preset>,
    playing: Option<String>,
    channels: Value,
    bypass: bool,
    loud: bool,
    selected: Option<usize>,
    drag: Option<usize>,
    morph_key: String,
    geo: Geo,
    scale: f32,
    curve: [Option<Layer>; 2],
    ci: usize,
    spec: [Option<Layer>; 2],
    si: usize,
    sc: Scratch,
    held: Vec<f32>,
    levels: Vec<f32>,
    shown: bool,
    analysing: bool,
    waiting: bool,
    last_frame: Option<Instant>,
    in_flight: bool,
    pending: Option<Value>,
    rendered_name: String,
    model: Option<Rc<VecModel<BandRow>>>,
    ticking: bool,
    /// hidden (minimised, or no frame callbacks): the analyser is off and one slow timer watches for the window coming back
    hidden: bool,
    /// analyser frames pushed since the compositor last asked for a redraw (50 = 2 s without a frame callback: hidden)
    pushed_unseen: u32,
    /// frames in a row without a sound: poll slowly (4 per second) until one comes back
    quiet: u32,
    blank: bool,
    slow: bool,
    seen_frames: u64,
    poked_at: u64,
    filter_set: bool,
}
thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static TICK: Timer = Timer::default();
    /// Redraws the compositor asked for (winit RedrawRequested). Wayland cannot say "minimised"; a hidden surface just gets no frame callbacks.
    static FRAMES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn app() -> Option<AppWindow> {
    ST.with(|s| s.borrow().app.as_ref().and_then(|w| w.upgrade()))
}
fn accent_of(key: &str) -> [u8; 3] {
    match key {
        "main" => [0xff, 0x6a, 0x3d],
        "media" => [0x3d, 0xd6, 0xff],
        "chat" => [0xc3, 0xff, 0x3d],
        "mic" => [0xb4, 0x8c, 0xff],
        _ => [0xf2, 0xf2, 0xf2],
    }
}
fn js_num(v: f64) -> String {
    format!("{}", js_round(v * 100.0) / 100.0)
}

pub fn init(app: &AppWindow, client: &Client) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.app = Some(app.as_weak());
        s.key = "main".into();
        s.name = "Flat".into();
        s.channels = json!({});
        s.scale = 1.0;
        s.model = Some(Rc::new(VecModel::default()));
    });
    let st = app.global::<EqState>();
    st.set_bands(ST.with(|s| s.borrow().model.clone().unwrap()).into());

    st.on_page_shown(page_shown);
    st.on_graph_resized(|w, h| {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.geo = Geo { w: w as f64, h: h as f64 };
            s.curve = [None, None];
            s.spec = [None, None];
        });
        redraw_curve();
        // The graph came on screen after the stream was stopped for lack of one (no output yet): start it again.
        let go = ST.with(|s| {
            let s = s.borrow();
            s.shown && !s.analysing && s.geo.w >= 8.0
        });
        if go && crate::pages::eq::app().is_some_and(|a| a.global::<Shell>().get_page() == "channel" && !a.global::<Shell>().get_comparing()) {
            start_spectrum();
        }
    });
    st.on_g_press(|x, y| {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            let hit = hit(&s, x as f64, y as f64);
            s.selected = hit;
            s.drag = hit;
        });
        push();
    });
    st.on_g_move(|x, y| {
        let edit = ST.with(|s| {
            let s = s.borrow();
            let i = s.drag?;
            let b = *s.preset.bands.get(i)?;
            let n = round_band(Band { fc: s.geo.hz_at(x as f64), gain_db: s.geo.db_at(y as f64), ..b });
            (n != b).then_some((i, n))
        });
        if let Some((i, b)) = edit {
            set_band(i, b);
        }
    });
    st.on_g_release(|| ST.with(|s| s.borrow_mut().drag = None));
    st.on_g_double(|x, y| {
        let (hit, geo) = ST.with(|s| {
            let s = s.borrow();
            (hit(&s, x as f64, y as f64), s.geo)
        });
        match hit {
            Some(i) => remove(i),
            None => add(round_band(Band { kind: Kind::Peak, fc: geo.hz_at(x as f64), gain_db: geo.db_at(y as f64), q: 1.41 })),
        }
    });
    st.on_g_wheel(|x, y, dy| {
        let Some((i, b)) = ST.with(|s| {
            let s = s.borrow();
            hit(&s, x as f64, y as f64).map(|i| (i, s.preset.bands[i]))
        }) else {
            return false;
        };
        // Wheel up (Slint: positive delta) widens... EqGraph: deltaY < 0 (up) multiplies Q by 1.1.
        let q = clamp(b.q * if dy > 0.0 { 1.1 } else { 1.0 / 1.1 }, 0.1, 10.0);
        set_band(i, round_band(Band { q, ..b }));
        true
    });
    st.on_g_key(|code, shift| {
        let Some((i, b)) = ST.with(|s| {
            let s = s.borrow();
            s.selected.and_then(|i| s.preset.bands.get(i).map(|b| (i, *b)))
        }) else {
            return false;
        };
        let step = if shift { 5.0 } else { 1.0 };
        let n = match code {
            1 => Band { gain_db: clamp(b.gain_db + 0.5 * step, -DB_RANGE, DB_RANGE), ..b },
            2 => Band { gain_db: clamp(b.gain_db - 0.5 * step, -DB_RANGE, DB_RANGE), ..b },
            3 => Band { fc: clamp(b.fc * 1.02f64.powf(step), F_MIN, F_MAX), ..b },
            4 => Band { fc: clamp(b.fc / 1.02f64.powf(step), F_MIN, F_MAX), ..b },
            5 => {
                remove(i);
                return true;
            }
            _ => return false,
        };
        set_band(i, round_band(n));
        true
    });
    st.on_pick(|i| {
        ST.with(|s| s.borrow_mut().selected = Some(i as usize));
        push();
    });
    st.on_remove(|i| remove(i as usize));
    st.on_add_band(|| {
        let fc = ST.with(|s| emptiest_frequency(&s.borrow().preset.bands));
        add(Band { kind: Kind::Peak, fc, gain_db: 0.0, q: 1.41 });
    });
    st.on_set_kind(|i, k| {
        let b = ST.with(|s| s.borrow().preset.bands.get(i as usize).copied());
        if let Some(b) = b {
            set_band(i as usize, Band { kind: Kind::from_index(k), ..b });
        }
    });
    st.on_cell_edited(|i, col, text| {
        if let Some(v) = parse_draft(text.as_str()) {
            set_cell(i as usize, col, v);
        }
    });
    st.on_cell_step(|i, col, dir, shift| {
        let Some(b) = ST.with(|s| s.borrow().preset.bands.get(i as usize).copied()) else { return SharedString::new() };
        let (value, step, lo, hi) = cell_spec(&b, col);
        let next = js_round((value + dir as f64 * step * if shift { 10.0 } else { 1.0 }) / step) * step;
        set_cell(i as usize, col, next);
        js_num(clamp(next, lo, hi)).into()
    });
    st.on_preamp_edited(|text| {
        if let Some(v) = parse_draft(text.as_str()) {
            set_preamp(v);
        }
    });
    st.on_preamp_step(|dir, shift| {
        let v = ST.with(|s| s.borrow().preset.preamp_db);
        let next = js_round((v + dir as f64 * 0.1 * if shift { 10.0 } else { 1.0 }) / 0.1) * 0.1;
        set_preamp(next);
        js_num(clamp(next, -DB_RANGE, DB_RANGE)).into()
    });
    st.on_lower_preamp(|| {
        let (p, peak) = ST.with(|s| {
            let s = s.borrow();
            (s.preset.clone(), peak_db(&s))
        });
        set_preamp(js_round((p.preamp_db - peak) * 10.0) / 10.0);
    });
    st.on_set_bypass(|b| {
        ST.with(|s| s.borrow_mut().bypass = b);
        Client::get().patch(json!({ "bypass": b }));
        push();
    });
    st.on_set_loud(|b| {
        ST.with(|s| s.borrow_mut().loud = b);
        Client::get().patch(json!({ "loud": b }));
        push();
    });

    client.on_settings(|changed| {
        // Our own edits come back through the listeners too (the daemon does not echo them): while one is on its way the cache
        // is one step behind what the user sees, so it must not overwrite it.
        let ours = ST.with(|s| {
            let s = s.borrow();
            s.in_flight || s.pending.is_some()
        });
        let only_channels = changed.as_object().is_some_and(|o| o.len() == 1 && o.contains_key("channels"));
        if !ours || !only_channels {
            reload();
        } else {
            // Something else (tray, hotkey, agent) changed a channel while our edit is on its way. Our own echo carries our
            // preset; anything else is theirs and must not be reverted by our next whole-record patch: take every other
            // channel as it is, and for ours only volume and muted.
            let inc = Client::get().settings();
            if let Some(theirs) = inc.get("channels").and_then(|c| c.as_object()) {
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    let key = s.key.clone();
                    if !s.channels.is_object() {
                        s.channels = json!({});
                    }
                    let mine = s.channels.as_object_mut().unwrap();
                    for (k, v) in theirs {
                        if *k != key {
                            mine.insert(k.clone(), v.clone());
                        } else if let (Some(m), Some(t)) = (mine.get_mut(k).and_then(|m| m.as_object_mut()), v.as_object()) {
                            for f in ["volume", "muted"] {
                                if let Some(x) = t.get(f) {
                                    m.insert(f.into(), x.clone());
                                }
                            }
                        }
                    }
                });
            }
        }
    });
    client.on_event("devices", |_| refresh_playing());
    client.on_conn(|up| {
        if up {
            refresh_playing();
            // the daemon forgot what this window asked for when the link dropped (or never heard it): ask again
            let shown = ST.with(|s| {
                let mut s = s.borrow_mut();
                s.analysing = false;
                s.shown
            });
            if shown {
                start_spectrum();
            }
        }
    });
    #[cfg(feature = "shot")]
    if let Ok(script) = std::env::var("FREESERIES_UI_EQ_SCRIPT") {
        let t = Box::leak(Box::new(Timer::default()));
        let ms = std::env::var("FREESERIES_UI_EQ_SCRIPT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(3000u64);
        t.start(TimerMode::SingleShot, Duration::from_millis(ms), move || run_script(&script));
    }
    crate::shell::on_page(|view, channel| match view {
        // The window is minimised: no stream. The page itself stays; the shell tells us the view again when it is back.
        "" => stop_spectrum(),
        "channel" => {
            ST.with(|s| {
                if !channel.is_empty() {
                    s.borrow_mut().key = channel.to_string();
                }
            });
            reload();
            if ST.with(|s| s.borrow().shown) {
                start_spectrum();
            }
        }
        _ => leave(),
    });
}

// ---- state in, state out ----

fn reload() {
    let client = Client::get();
    if !client.settings_loaded() {
        return;
    }
    let s = client.settings();
    ST.with(|st| {
        let mut st = st.borrow_mut();
        let st = &mut *st;
        if let Some(a) = st.app.as_ref().and_then(|w| w.upgrade()) {
            let k = a.global::<Shell>().get_channel().to_string();
            if !k.is_empty() {
                st.key = k;
            }
        }
        let outputs = s.get("outputs").and_then(Value::as_array).cloned().unwrap_or_default();
        st.has_output = !outputs.is_empty();
        st.channels = s.get("channels").filter(|c| c.is_object()).cloned().unwrap_or_else(|| json!({}));
        st.bypass = s.get("bypass").and_then(Value::as_bool).unwrap_or(false);
        st.loud = s.get("loud").and_then(Value::as_bool).unwrap_or(false);
        let ch = st.channels.get(&st.key);
        st.preset = preset_of(ch.and_then(|c| c.get("preset")));
        st.name = ch.and_then(|c| c.get("presetName")).and_then(Value::as_str).unwrap_or("Flat").to_string();
        let editing = outputs.iter().find(|o| st.playing.as_deref().is_some_and(|p| o.get("id").and_then(Value::as_str) == Some(p))).or(outputs.first());
        st.base = editing.and_then(|o| o.get("correction")).filter(|c| c.is_object()).map(|c| preset_of(c.get("preset")));
        let morph = format!("{}|{}", st.key, st.name.strip_suffix(" (edited)").unwrap_or(&st.name));
        if morph != st.morph_key {
            st.morph_key = morph;
            st.selected = None;
        }
        if st.selected.is_some_and(|i| i >= st.preset.bands.len()) {
            st.selected = None;
        }
    });
    push();
}

fn refresh_playing() {
    Client::get().call("snapshot", Value::Null, |r| {
        if let Ok(v) = r {
            let playing = (v.pointer("/status/state").and_then(Value::as_str) == Some("running")).then(|| v.pointer("/status/output").and_then(Value::as_str).map(str::to_string)).flatten();
            let changed = ST.with(|s| std::mem::replace(&mut s.borrow_mut().playing, playing.clone()) != playing);
            if changed {
                reload();
            }
        }
    });
}

/// Pushes the state into the Slint globals and redraws the curve layer.
fn push() {
    let Some(app) = app() else { return };
    let es = app.global::<EqState>();
    let (model, rows, head) = ST.with(|s| {
        let s = s.borrow();
        let rows: Vec<BandRow> = s
            .preset
            .bands
            .iter()
            .map(|b| BandRow {
                kind: b.kind.index(),
                fc: format_hz(b.fc).into(),
                fc_raw: format!("{}", b.fc).into(),
                gain: format_db(b.gain_db).into(),
                gain_raw: format!("{}", b.gain_db).into(),
                q: format!("{:.2}", b.q).into(),
                q_raw: format!("{}", b.q).into(),
            })
            .collect();
        let peak = peak_db(&s);
        let sel = s.selected.and_then(|i| s.preset.bands.get(i).map(|b| (i, *b)));
        let (rx, ry) = sel.map_or((0.0, 0.0), |(_, b)| (clamp(s.geo.x(b.fc), 86.0, s.geo.w - 86.0), s.geo.y(b.gain_db)));
        (
            s.model.clone().unwrap(),
            rows,
            (
                s.has_output,
                s.bypass,
                s.loud,
                s.selected,
                s.preset.preamp_db,
                (peak > 0.05).then(|| (format!("Loudest point is {} above full scale. The limiter catches it, but loud passages will sound squashed.", format_db(peak)), format!("Lower preamp to {}", format_db(s.preset.preamp_db - peak)))),
                s.preset.bands.is_empty(),
                sel.map(|(i, b)| (i, b, rx, ry)),
                accent_of(&s.key),
            ),
        )
    });
    let (has_output, bypass, loud, selected, preamp, notice, empty, sel, acc) = head;
    es.set_has_output(has_output);
    es.set_bypass(bypass);
    es.set_loud(loud);
    es.set_accent(slint::Color::from_rgb_u8(acc[0], acc[1], acc[2]));
    es.set_selected(selected.map_or(-1, |i| i as i32));
    es.set_preamp(format_db(preamp).into());
    es.set_preamp_raw(format!("{preamp}").into());
    es.set_empty(empty);
    let (n, a) = notice.unwrap_or_default();
    es.set_notice(n.into());
    es.set_notice_action(a.into());
    match sel {
        Some((i, b, rx, ry)) => {
            es.set_readout_n(format!("{}", i + 1).into());
            es.set_readout_hz(format_hz(b.fc).into());
            es.set_readout_db(format_db(b.gain_db).into());
            es.set_readout_q(format!("Q {:.2}", b.q).into());
            es.set_readout_x(rx as f32);
            es.set_readout_y(ry as f32);
            es.set_readout_below(ry < 64.0);
            es.set_readout_shown(true);
        }
        None => es.set_readout_shown(false),
    }
    if model.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&r) {
                model.set_row_data(i, r);
            }
        }
    } else {
        model.set_vec(rows);
    }
    redraw_curve();
}

fn peak_db(s: &St) -> f64 {
    let all = combine(s.base.as_ref(), &s.preset);
    frequencies(120).into_iter().map(|hz| total_gain_db(&all, hz)).fold(f64::MIN, f64::max)
}

fn hit(s: &St, x: f64, y: f64) -> Option<usize> {
    s.preset.bands.iter().enumerate().rev().find(|(_, b)| (x - s.geo.x(b.fc)).abs() <= 16.0 && (y - s.geo.y(b.gain_db)).abs() <= 16.0).map(|(i, _)| i)
}

fn redraw_curve() {
    let Some(app) = app() else { return };
    let img = ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        if !s.shown || s.geo.w < 8.0 || s.geo.h < 8.0 {
            return None;
        }
        let k = app.window().scale_factor();
        s.scale = k;
        let (pw, ph) = ((s.geo.w * k as f64).round() as u32, (s.geo.h * k as f64).round() as u32);
        if s.curve[0].as_ref().is_none_or(|l| l.w != pw || l.h != ph) {
            s.curve = [Some(Layer::new(pw, ph)), Some(Layer::new(pw, ph))];
        }
        let n = 1 - s.ci;
        let layer = s.curve[n].as_mut().unwrap();
        eq_draw::draw_curve(layer, &mut s.sc, &View { geo: s.geo, scale: k, preset: &s.preset, base: s.base.as_ref(), selected: s.selected, bypass: s.bypass, accent: accent_of(&s.key) });
        let img = layer.image();
        s.ci = n;
        Some(img)
    });
    if let Some(img) = img {
        if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
            eprintln!("trace: curve layer {:?}", ST.with(|s| s.borrow().geo.h));
        }
        app.global::<EqState>().set_graph(img);
    }
}

// ---- edits ----

fn commit(preset: Preset, name: Option<&str>) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        s.name = edited_name(&s.name, &preset, name);
        s.preset = preset;
        let entry = json!({"volume": 1, "muted": false, "presetName": "Flat", "preset": {"preampDb": 0, "bands": []}});
        if !s.channels.is_object() {
            s.channels = json!({});
        }
        let ch = s.channels.as_object_mut().unwrap();
        let e = ch.entry(s.key.clone()).or_insert(entry);
        if let Some(o) = e.as_object_mut() {
            o.insert("preset".into(), preset_json(&s.preset));
            o.insert("presetName".into(), json!(s.name));
        }
    });
    send(None);
    push();
}

/// settings_patch with the channels; while one is in flight the newest edit waits and goes next.
fn send(from_done: Option<Value>) {
    let ch = ST.with(|s| {
        let mut s = s.borrow_mut();
        if from_done.is_none() && s.in_flight {
            s.pending = Some(s.channels.clone());
            return None;
        }
        s.in_flight = true;
        Some(from_done.unwrap_or_else(|| s.channels.clone()))
    });
    let Some(ch) = ch else { return };
    Client::get().patch_then(json!({ "channels": ch }), |_| {
        let next = ST.with(|s| {
            let mut s = s.borrow_mut();
            s.in_flight = false;
            s.pending.take()
        });
        match next {
            Some(p) => send(Some(p)),
            None => {
                // the sidebar shows the preset's name
                let changed = ST.with(|s| {
                    let mut s = s.borrow_mut();
                    let c = s.rendered_name != s.name;
                    s.rendered_name = s.name.clone();
                    c
                });
                if changed {
                    crate::shell::render();
                }
            }
        }
    });
}

fn set_band(i: usize, b: Band) {
    let preset = ST.with(|s| {
        let mut p = s.borrow().preset.clone();
        p.bands.get_mut(i).map(|x| *x = b)?;
        Some(p)
    });
    if let Some(p) = preset {
        commit(p, None);
    }
}
fn add(b: Band) {
    let preset = ST.with(|s| {
        let mut s = s.borrow_mut();
        if s.preset.bands.len() >= MAX_BANDS {
            return None;
        }
        let mut p = s.preset.clone();
        p.bands.push(b);
        s.selected = Some(p.bands.len() - 1);
        Some(p)
    });
    match preset {
        Some(p) => commit(p, None),
        None => crate::shell::toast("A preset holds at most 32 bands"),
    }
}
fn remove(i: usize) {
    let preset = ST.with(|s| {
        let mut s = s.borrow_mut();
        if i >= s.preset.bands.len() {
            return None;
        }
        let mut p = s.preset.clone();
        p.bands.remove(i);
        s.selected = None;
        s.drag = None;
        Some(p)
    });
    if let Some(p) = preset {
        commit(p, None);
    }
}
fn set_preamp(v: f64) {
    let mut p = ST.with(|s| s.borrow().preset.clone());
    p.preamp_db = js_num(clamp(v, -DB_RANGE, DB_RANGE)).parse().unwrap_or(0.0);
    commit(p, None);
}

/// (current value, step, min, max) of a table column: 0 frequency, 1 gain, 2 Q.
fn cell_spec(b: &Band, col: i32) -> (f64, f64, f64, f64) {
    match col {
        0 => (b.fc, 1.0, F_MIN, F_MAX),
        1 => (b.gain_db, 0.1, -DB_RANGE, DB_RANGE),
        _ => (b.q, 0.01, 0.1, 10.0),
    }
}
fn set_cell(i: usize, col: i32, v: f64) {
    let Some(b) = ST.with(|s| s.borrow().preset.bands.get(i).copied()) else { return };
    let (_, _, lo, hi) = cell_spec(&b, col);
    let v = js_num(clamp(v, lo, hi)).parse().unwrap_or(0.0);
    let n = match col {
        0 => Band { fc: v, ..b },
        1 => Band { gain_db: v, ..b },
        _ => Band { q: v, ..b },
    };
    if n != b {
        set_band(i, n);
    }
}
/// What a number cell accepts while typing: "−" and "," are taken, an empty or unparseable draft changes nothing.
fn parse_draft(text: &str) -> Option<f64> {
    let t = text.replace('\u{2212}', "-").replace(',', ".");
    let t = t.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

// ---- the live analyser ----

fn page_shown() {
    ST.with(|s| s.borrow_mut().shown = true);
    watch_frames();
    reload();
    refresh_playing();
    start_spectrum();
}

fn watch_frames() {
    use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
    let Some(app) = app() else { return };
    if ST.with(|s| std::mem::replace(&mut s.borrow_mut().filter_set, true)) {
        return;
    }
    app.window().on_winit_window_event(|_, ev| {
        if matches!(ev, WindowEvent::RedrawRequested) {
            FRAMES.with(|f| f.set(f.get() + 1));
        }
        EventResult::Propagate
    });
}

fn leave() {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.shown = false;
        s.curve = [None, None];
        s.drag = None;
    });
    stop_spectrum();
    if let Some(a) = app() {
        a.global::<EqState>().set_graph(Default::default());
    }
}

fn start_spectrum() {
    let go = ST.with(|s| {
        let mut s = s.borrow_mut();
        let first = !s.analysing;
        s.analysing = true;
        s.waiting = false;
        s.ticking = true;
        s.slow = false;
        s.quiet = 0;
        s.blank = false;
        first
    });
    if go {
        Client::get().fire("set_analysing", json!({ "on": true }));
    }
    TICK.with(|t| t.start(TimerMode::Repeated, FRAME, tick));
}

fn stop_spectrum() {
    TICK.with(|t| t.stop());
    let was = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.ticking = false;
        s.hidden = false;
        s.slow = false;
        s.quiet = 0;
        s.pushed_unseen = 0;
        s.waiting = false;
        s.last_frame = None;
        s.held = Vec::new();
        s.levels = Vec::new();
        s.spec = [None, None];
        std::mem::replace(&mut s.analysing, false)
    });
    if was {
        Client::get().fire("set_analysing", json!({ "on": false }));
    }
    if let Some(a) = app() {
        a.global::<EqState>().set_spectrum(Default::default());
    }
}

fn tick() {
    let Some(app) = app() else { return };
    let sh = app.global::<Shell>();
    if sh.get_page() != "channel" || sh.get_comparing() || !ST.with(|s| s.borrow().shown) {
        ST.with(|s| s.borrow_mut().shown = sh.get_page() == "channel" && s.borrow().shown);
        stop_spectrum();
        return;
    }
    let client = Client::get();
    let frames = FRAMES.with(|f| f.get());
    if ST.with(|s| s.borrow().hidden) {
        // Hidden: no stream. One look a second: did the compositor draw a frame since the last poke?
        let (back, minimized) = ST.with(|s| {
            let s = s.borrow();
            (frames != s.poked_at, app.window().is_minimized())
        });
        if back && !minimized {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.hidden = false;
                s.slow = false;
                s.quiet = 0;
                s.pushed_unseen = 0;
                s.seen_frames = frames;
            });
            TICK.with(|t| t.start(TimerMode::Repeated, FRAME, tick));
        } else {
            ST.with(|s| s.borrow_mut().poked_at = frames);
            app.window().request_redraw();
            return;
        }
    } else if app.window().is_minimized() || ST.with(|s| s.borrow().pushed_unseen >= 50) {
        let was = ST.with(|s| {
            let mut s = s.borrow_mut();
            s.hidden = true;
            s.poked_at = frames;
            s.spec = [None, None];
            s.held = Vec::new();
            s.waiting = false;
            std::mem::replace(&mut s.analysing, false)
        });
        if was {
            client.fire("set_analysing", json!({ "on": false }));
        }
        app.global::<EqState>().set_spectrum(Default::default());
        TICK.with(|t| t.start(TimerMode::Repeated, Duration::from_secs(1), tick));
        return;
    }
    if !ST.with(|s| s.borrow().analysing) {
        ST.with(|s| s.borrow_mut().analysing = true);
        client.fire("set_analysing", json!({ "on": true }));
        TICK.with(|t| t.start(TimerMode::Repeated, FRAME, tick));
    }
    if ST.with(|s| std::mem::replace(&mut s.borrow_mut().waiting, true)) {
        return;
    }
    client.call("spectrum", json!({ "bands": 96 }), |r| {
        ST.with(|s| s.borrow_mut().waiting = false);
        if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
            eprintln!("trace: spectrum {}", match &r { Ok(Value::Array(a)) => format!("{} bands, max {:.1}", a.len(), a.iter().filter_map(Value::as_f64).fold(f64::MIN, f64::max)), Ok(v) => v.to_string(), Err(e) => e.clone() });
        }
        match r {
            Ok(Value::Array(a)) => {
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    s.levels.clear();
                    s.levels.extend(a.iter().map(|v| v.as_f64().unwrap_or(-120.0) as f32));
                });
                spectrum_frame(true);
            }
            Ok(_) => spectrum_frame(false),
            Err(e) => {
                spectrum_frame(false);
                if e.contains("disconnected") || e.contains("reconnecting") {
                    // the daemon is away: stop asking until the link is back (on_conn restarts)
                    TICK.with(|t| t.stop());
                    ST.with(|s| s.borrow_mut().analysing = false);
                }
            }
        }
    });
}

fn spectrum_frame(live: bool) {
    let Some(app) = app() else { return };
    let mut retime = None;
    let mut stop_now = false;
    let img = ST.with(|s| {
        let mut s = s.borrow_mut();
        let s = &mut *s;
        if !s.shown || !s.analysing {
            return None;
        }
        if s.geo.w < 8.0 {
            // No graph on screen (the empty state: no output yet): nothing to show, so no stream and no timer;
            // on_graph_resized starts it again when a graph appears.
            stop_now = true;
            return None;
        }
        let now = Instant::now();
        let dt = s.last_frame.replace(now).map_or(0.04, |t| now.duration_since(t).as_secs_f64());
        if live {
            eq_draw::hold(&mut s.held, &s.levels, dt);
        } else if s.held.is_empty() {
            s.quiet += 1;
            if s.quiet >= QUIET_AFTER && !s.slow {
                s.slow = true;
                retime = Some(IDLE_FRAME);
            }
            return None;
        } else {
            s.held.clear();
        }
        let k = s.scale.max(0.5);
        let (pw, ph) = (s.geo.plot_w(), s.geo.plot_h());
        let (w, h) = ((pw * k as f64).round() as u32, (ph * k as f64).round() as u32);
        if s.spec[0].as_ref().is_none_or(|l| l.w != w || l.h != h) {
            s.spec = [Some(Layer::new(w, h)), Some(Layer::new(w, h))];
            s.blank = false;
        }
        let n = 1 - s.si;
        let layer = s.spec[n].as_mut().unwrap();
        let silent = eq_draw::draw_spectrum(layer, &mut s.sc, &s.held, pw, ph, k);
        s.si = n;
        let was_blank = std::mem::replace(&mut s.blank, silent);
        s.quiet = if silent { s.quiet + 1 } else { 0 };
        let want_slow = s.quiet >= QUIET_AFTER;
        if want_slow != s.slow {
            s.slow = want_slow;
            retime = Some(if want_slow { IDLE_FRAME } else { FRAME });
        }
        let frames = FRAMES.with(|f| f.get());
        if frames != s.seen_frames {
            s.seen_frames = frames;
            s.pushed_unseen = 0;
        } else {
            s.pushed_unseen += 1;
        }
        if silent && was_blank {
            return None; // still nothing to see: no new image, no repaint
        }
        Some(layer.image())
    });
    if stop_now {
        stop_spectrum();
        return;
    }
    if let Some(every) = retime {
        TICK.with(|t| t.start(TimerMode::Repeated, every, tick));
    }
    if let Some(img) = img {
        app.global::<EqState>().set_spectrum(img);
    }
}

/// Test rig only (`--features shot`): real pointer events are dispatched to the window, so the Slint wiring (TouchArea,
/// callbacks), the hit test, the edit path (settings_patch) and the redraw are all exercised.
///   FREESERIES_UI_EQ_SCRIPT=select        press and release on band 1 (readout and selection in the screenshot)
///   FREESERIES_UI_EQ_SCRIPT=drag:<secs>   hold band 1 and move it in circles at 60 Hz for <secs>, then release
///   FREESERIES_UI_EQ_SCRIPT=wheel         wheel up three notches over band 1, then double-click empty space (adds a band)
#[cfg(feature = "shot")]
fn w_dispatch_click(app: &AppWindow, p: slint::LogicalPosition) {
    use slint::platform::{PointerEventButton, WindowEvent};
    let w = app.window();
    w.dispatch_event(WindowEvent::PointerMoved { position: p });
    w.dispatch_event(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left });
    w.dispatch_event(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left });
}

#[cfg(feature = "shot")]
fn run_script(script: &str) {
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::LogicalPosition;
    let Some(app) = app() else { return };
    // The graph's origin in the window: sidebar 208 + page padding 28, toolbar 56 + 20.
    let (ox, oy) = (236.0f32, 76.0f32);
    let (geo, b) = ST.with(|s| {
        let s = s.borrow();
        (s.geo, s.preset.bands.first().copied())
    });
    if script == "type" {
        // click the Freq cell of band 2 (window coordinates of the table layout), type 1200 and Enter, then ArrowUp (+1 Hz)
        let p = LogicalPosition::new(450.0, 544.0);
        w_dispatch_click(&app, p);
        for ch in ["1", "2", "0", "0"] {
            app.window().dispatch_event(WindowEvent::KeyPressed { text: ch.into() });
            app.window().dispatch_event(WindowEvent::KeyReleased { text: ch.into() });
        }
        app.window().dispatch_event(WindowEvent::KeyPressed { text: slint::platform::Key::UpArrow.into() });
        app.window().dispatch_event(WindowEvent::KeyReleased { text: slint::platform::Key::UpArrow.into() });
        eprintln!("script: typed, band 2 fc = {}", ST.with(|s| s.borrow().preset.bands[1].fc));
        return;
    }
    if script == "bypass" {
        app.global::<EqState>().invoke_set_bypass(true);
        return;
    }
    let Some(b) = b else { return eprintln!("script: no bands") };
    let at = move |x: f64, y: f64| LogicalPosition::new(ox + x as f32, oy + y as f32);
    let (bx, by) = (geo.x(b.fc), geo.y(b.gain_db));
    let w = app.window();
    let press = |p| w.dispatch_event(WindowEvent::PointerPressed { position: p, button: PointerEventButton::Left });
    let release = |p| w.dispatch_event(WindowEvent::PointerReleased { position: p, button: PointerEventButton::Left });
    let mv = |p| w.dispatch_event(WindowEvent::PointerMoved { position: p });
    mv(at(bx, by));
    if script == "select" {
        press(at(bx, by));
        release(at(bx, by));
    } else if script == "wheel" {
        mv(at(bx, by));
        for _ in 0..3 {
            w.dispatch_event(WindowEvent::PointerScrolled { position: at(bx, by), delta_x: 0.0, delta_y: 20.0 });
        }
        let p = at(geo.x(3000.0), geo.y(-9.0));
        mv(p);
        for _ in 0..2 {
            press(p);
            release(p);
        }
        eprintln!("script: wheel + double-click done, bands now {}", ST.with(|s| s.borrow().preset.bands.len()));
    } else if let Some(secs) = script.strip_prefix("drag:").and_then(|v| v.parse::<f64>().ok()) {
        press(at(bx, by));
        let t0 = Instant::now();
        let t = Box::leak(Box::new(Timer::default()));
        let w2 = app.as_weak();
        let tt: &'static Timer = t;
        t.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(app) = w2.upgrade() else { return };
            let el = t0.elapsed().as_secs_f64();
            let w = app.window();
            if el > secs {
                tt.stop();
                w.dispatch_event(WindowEvent::PointerReleased { position: at(bx, by), button: PointerEventButton::Left });
                eprintln!("script: drag done {el:.1}s");
                return;
            }
            let (x, y) = (bx + (el * 5.0).sin() * 60.0, by + (el * 7.0).cos() * 40.0);
            w.dispatch_event(WindowEvent::PointerMoved { position: at(x, y) });
        });
    }
}
