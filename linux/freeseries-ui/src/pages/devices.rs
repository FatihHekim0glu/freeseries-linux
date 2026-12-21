//! Package page "devices": the Devices page (views.tsx `Devices`). State is rebuilt from the settings cache (`outputs`,
//! `source`, `chosen`, `autoSwitch`, `running`), `list_outputs`, `snapshot`, `headset_state`, `default_output` and
//! `spatial_state`; every edit is a `settings_patch` (the daemon owns the plan and applies it). The AutoEq lookups are
//! daemon rpc (`ui_autoeq_search`, `ui_autoeq_fetch`): the window has no network code and keeps no index.
//! Nothing runs while the page is not shown; while it is, a 3 s `default_output` poll (the daemon sends no event when
//! the default sink changes) and a short retry while the AutoEq index downloads. The first-run Setup page
//! (views.tsx `Setup`, view "setup") lives here too: it uses the same global (`setup-*` properties) and, only while
//! it is shown, a 1.5 s `default_output` poll (step 2 happens in the system's sound settings).
use std::cell::RefCell;
use std::time::Duration;

use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};

use crate::client::Client;
use crate::model::{self, Device};
use crate::shell;
use crate::{AppWindow, DevAvail, DevHit, DevOut, DevSource, DevSur, DevicesState};

#[derive(Default)]
struct St {
    app: Option<Weak<AppWindow>>,
    visible: bool,
    devices: Vec<Device>,
    status: Value,
    headset: Value,
    /// None: not asked yet; Some(None): no default known.
    default_id: Option<Option<String>>,
    /// `spatial_state`, None when the call failed (the block is hidden).
    spatial: Option<Value>,
    surround_error: String,
    /// The output whose correction picker is open.
    picking: Option<String>,
    query: String,
    /// (name, source, path) of the search hits.
    hits: Vec<(String, String, String)>,
    /// The correction just applied here: (output id, name, path), to tell same-named hits apart.
    used: Option<(String, String, String)>,
    /// The Setup page is shown.
    setup: bool,
    installing: bool,
    setup_error: String,
    index_state: String, // "" | "loading" | "failed" | "ready"
    picker_error: String,
    loading: Option<String>,
    token: u64,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static POLL: Timer = Timer::default();
    static RETRY: Timer = Timer::default();
    static SETUP_POLL: Timer = Timer::default();
}

fn c() -> Client {
    Client::get()
}

fn outputs() -> Vec<Value> {
    c().settings_get("outputs").and_then(|v| v.as_array().cloned()).unwrap_or_default()
}
fn s_str(o: &Value, k: &str) -> String {
    o.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}
fn chosen() -> Option<String> {
    c().settings_get("chosen").and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty())
}
fn auto_switch() -> bool {
    c().settings_get("autoSwitch").and_then(|v| v.as_bool()).unwrap_or(true)
}
fn strip_parens(n: &str) -> String {
    match (n.find(" ("), n.ends_with(')')) {
        (Some(i), true) => n[..i].to_string(),
        _ => n.to_string(),
    }
}
fn is_virtual(d: &Device) -> bool {
    model::is_role(d, &["main", "media", "chat"])
}
fn active_id(st: &St) -> Option<String> {
    (st.status.get("state").and_then(Value::as_str) == Some("running")).then(|| s_str(&st.status, "output")).filter(|s| !s.is_empty())
}
fn away(st: &St) -> Option<String> {
    let h = &st.headset;
    if h.get("online").and_then(Value::as_bool) == Some(false) {
        let m = h.get("model").and_then(Value::as_str)?;
        return Some(m.strip_suffix(" Wireless").unwrap_or(m).to_string());
    }
    None
}
fn name_of(st: &St, o: &Value) -> String {
    let id = s_str(o, "id");
    st.devices.iter().find(|d| d.id == id).map(|d| d.name.clone()).unwrap_or_else(|| s_str(o, "name"))
}
/// The output whose correction is shown: the one being picked for, else the playing one, else the first (or pinned).
fn corrected(st: &St, outs: &[Value]) -> Option<Value> {
    let pinned = chosen().filter(|c| outs.iter().any(|o| s_str(o, "id") == *c));
    let first = pinned.or_else(|| outs.first().map(|o| s_str(o, "id")));
    let want = st.picking.clone().or_else(|| active_id(st)).or(first)?;
    outs.iter().find(|o| s_str(o, "id") == want).cloned()
}

fn model_of<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn render() {
    render_devices();
    render_setup();
}

fn render_setup() {
    ST.with(|st| {
        let st = st.borrow();
        let Some(app) = st.app.as_ref().and_then(|a| a.upgrade()) else { return };
        if !st.setup {
            return;
        }
        let g = app.global::<DevicesState>();
        let detected = model::find_virtual(&st.devices);
        let installed = detected.is_some();
        g.set_setup_installed(installed);
        g.set_setup_name(detected.map(|d| d.name.clone()).unwrap_or_default().into());
        g.set_setup_default(matches!((&st.default_id, detected), (Some(Some(id)), Some(d)) if *id == d.id));
        g.set_setup_installing(st.installing);
        g.set_setup_error(st.setup_error.clone().into());
        g.set_setup_has_outputs(!outputs().is_empty());
    });
}

fn render_devices() {
    ST.with(|st| {
        let st = st.borrow();
        let Some(app) = st.app.as_ref().and_then(|a| a.upgrade()) else { return };
        if !st.visible {
            return;
        }
        let g = app.global::<DevicesState>();
        let outs = outputs();
        let chosen_id = chosen();
        let auto = auto_switch();
        let detected = model::find_virtual(&st.devices);
        let source = c().settings_get("source").and_then(|v| v.as_str().map(str::to_string));
        let virt = detected.map(|d| d.id.clone()).or(source.clone());
        let active = active_id(&st);
        let away = away(&st);
        let ids: Vec<String> = outs.iter().map(|o| s_str(o, "id")).collect();

        // system output
        g.set_has_device(detected.is_some());
        g.set_device_name(detected.map(|d| strip_parens(&d.name)).unwrap_or_default().into());
        let dstate = match (&st.default_id, detected) {
            (Some(Some(id)), Some(d)) if *id == d.id => "default",
            (Some(_), Some(_)) if st.status.get("state").and_then(Value::as_str) != Some("running") && st.status.get("state").and_then(Value::as_str) != Some("reconnecting") => "takes",
            (Some(_), Some(_)) => "not",
            _ => "",
        };
        g.set_default_state(dstate.into());
        let extras: Vec<String> = st
            .devices
            .iter()
            .filter(|d| is_virtual(d) && Some(&d.id) != virt.as_ref() && d.name.to_lowercase().starts_with("freeseries "))
            .map(|d| strip_parens(&d.name))
            .collect();
        let mut note = "Everything plays into this device and FreeSeries passes it on to what you listen on.".to_string();
        if !extras.is_empty() {
            note += &format!(" {} {} a channel{} for the Mixer, not a default to pick.", extras.join(" and "), if extras.len() == 1 { "is" } else { "are" }, if extras.len() == 1 { "" } else { "s" });
        }
        g.set_note(note.into());
        g.set_not_installed("The FreeSeries audio devices aren't available, so there's nothing for your apps to play into yet.".into());
        g.set_own_cable("Pick the device your apps play into here.".into());
        g.set_sources(model_of(
            st.devices
                .iter()
                .map(|d| DevSource { id: d.id.clone().into(), name: d.name.clone().into(), checked: source.as_deref() == Some(d.id.as_str()), disabled: ids.contains(&d.id) })
                .collect(),
        ));

        // outputs
        let pinned = chosen_id.clone().filter(|c| ids.contains(c));
        let first = pinned.clone().or_else(|| ids.first().cloned());
        let rows: Vec<DevOut> = outs
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let id = s_str(o, "id");
                let name = name_of(&st, o);
                let online = st.devices.iter().any(|d| d.id == id) && !away.as_ref().is_some_and(|a| name.contains(a.as_str()));
                let state = if Some(&id) == active.as_ref() { "playing" } else if online { "online" } else { "offline" };
                DevOut {
                    pinned: chosen_id.as_deref() == Some(id.as_str()),
                    can_play: state == "online",
                    unused: !auto && Some(&id) != first.as_ref(),
                    order: i as i32 + 1,
                    state: state.into(),
                    name: name.into(),
                    id: id.into(),
                    tip: "".into(),
                }
            })
            .collect();
        g.set_outputs(model_of(rows));
        g.set_order_hint(
            if outs.is_empty() {
                "Add the headphones and speakers you use."
            } else if auto {
                "In your order of preference: audio plays on the highest one that is online and moves when that changes."
            } else {
                "Only the first one plays."
            }
            .into(),
        );
        let doubled: Vec<String> = if virt.as_ref().and_then(|v| st.devices.iter().find(|d| &d.id == v)).is_some_and(|d| d.spatial) {
            st.devices.iter().filter(|d| ids.contains(&d.id) && d.spatial).map(|d| strip_parens(&d.name)).collect()
        } else {
            vec![]
        };
        g.set_doubled(if doubled.is_empty() { "".into() } else {
            format!(
                "Spatial sound is also switched on for {}. Sound that was already made spatial on the FreeSeries device goes through it a second time there, and comes out hollow. Route {} without a spatial filter, or turn the filter off there.",
                doubled.join(" and "),
                if doubled.len() == 1 { "it" } else { "them" }
            ).into()
        });

        // virtual surround
        let chans: Vec<(String, bool)> = st
            .spatial
            .as_ref()
            .filter(|s| s.get("available").and_then(Value::as_bool) == Some(true))
            .and_then(|s| s.get("channels").and_then(Value::as_object))
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_bool().unwrap_or(false))).collect())
            .unwrap_or_default();
        g.set_surround(!chans.is_empty());
        let hrir = st.spatial.as_ref().and_then(|s| s.get("hrir")).and_then(Value::as_str).map(str::to_string);
        g.set_has_hrir(hrir.is_some());
        g.set_channels(model_of(chans.iter().map(|(k, on)| DevSur { label: channel_label(k).into(), on: *on }).collect()));
        g.set_surround_hint(match &hrir {
            Some(p) => format!("Using {p}. FreeSeries does not move apps for you: in your system sound settings, send an app's sound to the channel's \"Virtual Surround\" device (7.1). An app that FreeSeries itself routes to a channel is put back on the channel. The EQ comes after the surround."),
            None => "Virtual surround needs an HRIR file, which FreeSeries does not ship. Pick your own.".to_string(),
        }.into());
        let serr = if !st.surround_error.is_empty() { st.surround_error.clone() } else { st.spatial.as_ref().and_then(|s| s.get("error")).and_then(Value::as_str).unwrap_or("").to_string() };
        g.set_surround_error(serr.into());

        g.set_show_auto(outs.len() > 1);
        g.set_auto_switch(auto);
        g.set_available(model_of(
            st.devices
                .iter()
                .filter(|d| Some(&d.id) != virt.as_ref() && !ids.contains(&d.id) && !model::is_role(d, &["main", "media", "chat", "mic", "micFeed"]))
                .map(|d| DevAvail { id: d.id.clone().into(), name: d.name.clone().into() })
                .collect(),
        ));

        // correction
        let cor = corrected(&st, &outs);
        g.set_show_correction(cor.is_some());
        g.set_picking(st.picking.is_some());
        if let Some(o) = &cor {
            let cname = o.get("correction").and_then(|c| c.get("name")).and_then(Value::as_str).map(str::to_string);
            g.set_corr_title(model::short_name(&name_of(&st, o)).into());
            g.set_corr_detail(cname.clone().unwrap_or_else(|| "None".into()).into());
            g.set_corr_set(cname.is_some());
            let ear = o.get("earTest").filter(|e| !e.is_null());
            g.set_ear_detail(ear.map(|e| format!("Last run {}", s_str(e, "date"))).unwrap_or_else(|| "Not run yet".into()).into());
            g.set_ear_can(Some(s_str(o, "id")) == active);
            g.set_ear_label(if ear.is_some() { "Open" } else { "Start" }.into());
            // Same name from several sources: only the one just applied (or, after a restart, the first) is "in use".
            let oid = s_str(o, "id");
            let first_named = cname.as_deref().and_then(|c| st.hits.iter().position(|h| h.0 == c));
            let used = st.used.as_ref().filter(|u| u.0 == oid && Some(u.1.as_str()) == cname.as_deref());
            g.set_hits(model_of(
                st.hits
                    .iter()
                    .enumerate()
                    .map(|(i, (n, s, p))| DevHit {
                        name: n.clone().into(),
                        source: s.clone().into(),
                        path: p.clone().into(),
                        current: cname.as_deref() == Some(n.as_str()) && match used {
                            Some(u) => u.2 == *p,
                            None => first_named == Some(i),
                        },
                        loading: st.loading.as_deref() == Some(p.as_str()),
                    })
                    .collect(),
            ));
        }
        let q = st.query.trim().chars().count() >= 2;
        let msg = if !q {
            "".to_string()
        } else if st.index_state == "loading" || st.index_state.is_empty() {
            "Loading the headphone list…".to_string()
        } else if st.index_state == "ready" && st.hits.is_empty() {
            format!("No model matches “{}”. Try fewer words.", st.query.trim())
        } else {
            "".to_string()
        };
        g.set_picker_msg(msg.into());
        g.set_picker_error(st.picker_error.clone().into());

        // bottom
        let running = c().settings_get("running").and_then(|v| v.as_bool()).unwrap_or(false);
        g.set_running(running);
        g.set_can_start(virt.is_some() && !outs.is_empty());
        let err = if st.status.get("state").and_then(Value::as_str) == Some("reconnecting") { s_str(&st.status, "error") } else { String::new() };
        g.set_engine_error(err.into());
    });
}

fn channel_label(k: &str) -> String {
    match k {
        "main" => "FreeSeries".into(),
        "media" => "FreeSeries Media".into(),
        "chat" => "FreeSeries Chat".into(),
        o => o.into(),
    }
}
fn channel_keys() -> Vec<String> {
    ST.with(|s| {
        s.borrow().spatial.as_ref().and_then(|v| v.get("channels")).and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default()
    })
}

fn refresh_default() {
    c().call("default_output", Value::Null, |r| {
        if let Ok(v) = r {
            let id = v.as_str().map(str::to_string);
            let changed = ST.with(|s| {
                let mut s = s.borrow_mut();
                let n = Some(id);
                let ch = s.default_id != n;
                s.default_id = n;
                ch && (s.visible || s.setup)
            });
            if changed {
                render();
            }
        }
    });
}
fn refresh_snapshot() {
    c().call("snapshot", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().status = v.get("status").cloned().unwrap_or(Value::Null));
            render();
        }
    });
}
fn refresh_spatial() {
    c().call("spatial_state", Value::Null, |r| {
        ST.with(|s| s.borrow_mut().spatial = r.ok());
        render();
    });
}
fn refresh_all() {
    let cl = c();
    cl.call("list_outputs", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().devices = model::parse_devices(&v));
            render();
        }
    });
    cl.call("snapshot", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().status = v.get("status").cloned().unwrap_or(Value::Null));
            render();
        }
    });
    cl.call("headset_state", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().headset = v);
            render();
        }
    });
    refresh_default();
    refresh_spatial();
}

fn patch(p: Value) {
    c().patch(p);
    render();
}
fn patch_outputs(v: Vec<Value>) {
    patch(json!({ "outputs": v }));
}

/// Stores the correction on the output (the daemon's plan area follows the setting) and, when that output is the one
/// playing, applies it live with `set_preset` (App.tsx applyCorrection).
fn set_correction(id: &str, corr: Option<Value>) {
    let next: Vec<Value> = outputs()
        .into_iter()
        .map(|mut o| {
            if s_str(&o, "id") == id {
                if let Some(m) = o.as_object_mut() {
                    match &corr {
                        Some(c) => m.insert("correction".into(), c.clone()),
                        None => m.remove("correction"),
                    };
                }
            }
            o
        })
        .collect();
    patch_outputs(next);
    if ST.with(|s| active_id(&s.borrow())).as_deref() == Some(id) {
        let preset = corr.and_then(|c| c.get("preset").cloned()).unwrap_or_else(|| json!({ "preampDb": 0, "bands": [] }));
        c().fire("set_preset", json!({ "preset": preset }));
    }
}

fn run_search() {
    let (q, token) = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.token += 1;
        (s.query.clone(), s.token)
    });
    RETRY.with(|t| t.stop());
    if q.trim().chars().count() < 2 {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.hits.clear();
            s.index_state.clear();
            s.picker_error.clear();
        });
        render();
        return;
    }
    c().call("ui_autoeq_search", json!({ "query": q }), move |r| {
        if ST.with(|s| s.borrow().token != token) {
            return;
        }
        match r {
            Ok(v) => {
                let state = s_str(&v, "state");
                ST.with(|s| {
                    let mut s = s.borrow_mut();
                    s.picker_error = if state == "failed" { s_str(&v, "error") } else { String::new() };
                    s.hits = v
                        .get("results")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().map(|e| (s_str(e, "name"), s_str(e, "source"), s_str(e, "path"))).collect())
                        .unwrap_or_default();
                    s.index_state = state.clone();
                });
                if state == "loading" {
                    RETRY.with(|t| t.start(TimerMode::SingleShot, Duration::from_millis(700), move || {
                        if ST.with(|s| s.borrow().token == token && s.borrow().visible) {
                            run_search();
                        }
                    }));
                }
            }
            Err(e) => ST.with(|s| {
                let mut s = s.borrow_mut();
                s.picker_error = e;
                s.index_state = "failed".into();
            }),
        }
        render();
    });
}

fn close_picker() {
    RETRY.with(|t| t.stop());
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.picking = None;
        s.query.clear();
        s.hits.clear();
        s.index_state.clear();
        s.picker_error.clear();
        s.loading = None;
        s.token += 1;
    });
    if let Some(a) = ST.with(|s| s.borrow().app.as_ref().and_then(|a| a.upgrade())) {
        a.global::<DevicesState>().set_query("".into());
    }
}

pub fn init(app: &AppWindow, client: &Client) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.app = Some(app.as_weak());
        s.status = json!({"state": "stopped"});
    });
    let g = app.global::<DevicesState>();

    g.on_move(|from, to| {
        let mut o = outputs();
        let (f, t) = (from as usize, to as usize);
        if f < o.len() && t < o.len() && f != t {
            let x = o.remove(f);
            o.insert(t, x);
            patch_outputs(o);
        }
    });
    g.on_remove(|i| {
        let mut o = outputs();
        if (i as usize) < o.len() {
            let gone = s_str(&o.remove(i as usize), "id");
            if chosen().as_deref() == Some(gone.as_str()) {
                c().patch(json!({ "chosen": null }));
            }
            patch_outputs(o);
        }
    });
    g.on_play_here(|i| {
        if let Some(o) = outputs().get(i as usize) {
            patch(json!({ "chosen": s_str(o, "id") }));
        }
    });
    g.on_unpin(|| patch(json!({ "chosen": null })));
    g.on_add(|id| {
        let name = ST.with(|s| s.borrow().devices.iter().find(|d| d.id == id.as_str()).map(|d| d.name.clone())).unwrap_or_default();
        let mut o = outputs();
        if !o.iter().any(|x| s_str(x, "id") == id.as_str()) {
            o.push(json!({ "id": id.as_str(), "name": name }));
            patch_outputs(o);
        }
    });
    g.on_toggle_auto(|on| patch(json!({ "autoSwitch": on })));
    g.on_choose_source(|id| patch(json!({ "source": id.as_str() })));
    g.on_start_stop(|| {
        let next = !c().settings_get("running").and_then(|v| v.as_bool()).unwrap_or(false);
        patch(json!({ "running": next }));
        if next {
            shell::navigate("mixer", "");
        }
    });
    g.on_refresh(refresh_all);
    g.on_set_up(|| shell::navigate("setup", ""));
    g.on_open_sound(|| {
        c().call("open_sound_settings", Value::Null, |r| {
            if let Err(e) = r {
                shell::toast(&e);
            }
        });
    });
    g.on_toggle_picking(|| {
        if ST.with(|s| s.borrow().picking.is_some()) {
            close_picker();
        } else {
            let id = ST.with(|s| corrected(&s.borrow(), &outputs())).map(|o| s_str(&o, "id"));
            ST.with(|s| s.borrow_mut().picking = id);
        }
        render();
    });
    g.on_remove_correction(|| {
        let outs = outputs();
        let Some(id) = ST.with(|s| corrected(&s.borrow(), &outs)).map(|o| s_str(&o, "id")) else { return };
        ST.with(|s| s.borrow_mut().used = None);
        set_correction(&id, None);
    });
    g.on_query_edited(|q| {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.query = q.to_string();
            s.picker_error.clear();
        });
        run_search();
        render();
    });
    g.on_use_hit(|i| {
        let outs = outputs();
        let Some(out) = ST.with(|s| corrected(&s.borrow(), &outs)) else { return };
        let id = s_str(&out, "id");
        let Some((name, path)) = ST.with(|s| s.borrow().hits.get(i as usize).map(|h| (h.0.clone(), h.2.clone()))) else { return };
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.loading = Some(path.clone());
            s.picker_error.clear();
        });
        render();
        c().call("ui_autoeq_fetch", json!({ "name": name, "path": path }), move |r| {
            ST.with(|s| s.borrow_mut().loading = None);
            match r {
                Ok(v) => {
                    let preset = v.get("preset").cloned().unwrap_or(Value::Null);
                    let corr = json!({ "name": name, "preset": preset });
                    set_correction(&id, Some(corr));
                    ST.with(|s| s.borrow_mut().used = Some((id.clone(), name.clone(), path.clone())));
                    render();
                }
                Err(e) => {
                    ST.with(|s| s.borrow_mut().picker_error = format!("Couldn't download that correction ({e}). Check your connection and try again."));
                    render();
                }
            }
        });
    });
    g.on_start_ear(|| shell::navigate("ear", ""));
    g.on_surround_toggle(|i, on| {
        let Some(ch) = channel_keys().get(i as usize).cloned() else { return };
        c().call("spatial_set", json!({ "channel": ch, "on": on }), |r| {
            ST.with(|s| s.borrow_mut().surround_error = r.err().unwrap_or_default());
            refresh_spatial();
        });
    });
    g.on_hrir_submit(|p| {
        let p = p.trim().to_string();
        if p.is_empty() {
            return;
        }
        c().call("spatial_hrir", json!({ "path": p }), |r| {
            ST.with(|s| s.borrow_mut().surround_error = r.err().unwrap_or_default());
            refresh_spatial();
        });
    });

    #[cfg(feature = "shot")]
    if let Some(q) = std::env::var("FREESERIES_UI_SHOT_PICK").ok().filter(|q| !q.is_empty()) {
        // test rig: open the correction picker with this query once the page has data
        slint::Timer::single_shot(Duration::from_millis(1500), move || {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                let id = corrected(&s, &outputs()).map(|o| s_str(&o, "id"));
                s.picking = id;
                s.query = q.clone();
            });
            if let Some(a) = ST.with(|s| s.borrow().app.as_ref().and_then(|a| a.upgrade())) {
                a.global::<DevicesState>().set_query(q.as_str().into());
            }
            run_search();
            render();
        });
        slint::Timer::single_shot(Duration::from_millis(3000), || {
            run_search();
            if let Some(a) = ST.with(|s| s.borrow().app.as_ref().and_then(|a| a.upgrade())) {
                a.global::<DevicesState>().set_scroll_y(-620.0);
                if let Some(i) = std::env::var("FREESERIES_UI_SHOT_USE").ok().and_then(|v| v.parse::<i32>().ok()) {
                    a.global::<DevicesState>().invoke_use_hit(i);
                }
            }
        });
    }
    g.on_setup_install(|| {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.installing = true;
            s.setup_error.clear();
        });
        render();
        c().call("install_device", Value::Null, |r| {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.installing = false;
                s.setup_error = r.err().unwrap_or_default();
            });
            shell::refresh_devices();
            refresh_setup();
            render();
        });
    });
    g.on_setup_make_default(|| {
        c().call("make_default", Value::Null, |r| {
            ST.with(|s| s.borrow_mut().setup_error = r.err().unwrap_or_default());
            refresh_default();
            render();
        });
    });
    g.on_setup_open_devices(|| shell::navigate("devices", ""));

    client.on_event("devices", |_| {
        if ST.with(|s| s.borrow().visible) {
            refresh_all();
        } else if ST.with(|s| s.borrow().setup) {
            refresh_setup();
        }
    });
    // The engine started, stopped or moved to another output (one event from the daemon, no polling).
    client.on_event("status", |_| {
        shell::refresh_status();
        if ST.with(|s| s.borrow().visible) {
            refresh_snapshot();
        }
    });
    client.on_settings(|_| render());
    client.on_conn(|up| {
        if up && ST.with(|s| s.borrow().visible) {
            refresh_all();
        } else if up && ST.with(|s| s.borrow().setup) {
            refresh_setup();
        }
    });
    shell::on_page(|view, _| {
        let show = view == "devices";
        let was = ST.with(|s| std::mem::replace(&mut s.borrow_mut().visible, show));
        if show && !was {
            refresh_all();
            render();
            POLL.with(|t| t.start(TimerMode::Repeated, Duration::from_secs(3), refresh_default));
        } else if !show && was {
            POLL.with(|t| t.stop());
            close_picker();
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.hits.clear();
                s.hits.shrink_to_fit();
            });
        }
        let setup = view == "setup";
        let was = ST.with(|s| std::mem::replace(&mut s.borrow_mut().setup, setup));
        if setup && !was {
            ST.with(|s| s.borrow_mut().setup_error.clear());
            refresh_setup();
            render();
            SETUP_POLL.with(|t| t.start(TimerMode::Repeated, Duration::from_millis(1500), refresh_default));
        } else if !setup && was {
            SETUP_POLL.with(|t| t.stop());
        }
    });
}

/// What the Setup page needs: the devices (is ours there?) and the system default.
fn refresh_setup() {
    c().call("list_outputs", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().devices = model::parse_devices(&v));
            render();
        }
    });
    refresh_default();
}

/// Opens the Devices page with the correction picker for `output_id` (the Mixer's correction thumb and the presets
/// footer link: React `openCorrection`).
pub fn open_correction(output_id: &str) {
    ST.with(|s| s.borrow_mut().picking = Some(output_id.to_string()));
    shell::navigate("devices", "");
    render();
}
