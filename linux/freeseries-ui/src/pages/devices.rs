//! Package page "devices": the Devices page (views.tsx `Devices`) and the first-run Setup page (view "setup"). The
//! daemon derives the whole view (`devices_state`, rpc/ui_devices.rs: online/offline, available, doubled spatial, the
//! correction target) and does the edits (`output_add/remove/move`, `autoeq_use`, `correction_clear`); this file only
//! renders it. The daemon sends `devices` (graph, default sink), `status` (engine) and `settings-changed` events, each
//! of which asks for the view again while a page is shown. No timer runs here: the AutoEq search reply simply waits
//! in the daemon while the index downloads.
use std::cell::RefCell;
#[cfg(feature = "shot")]
use std::time::Duration;

use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::client::Client;
use crate::model;
use crate::shell;
use crate::{AppWindow, DevAvail, DevHit, DevOut, DevSource, DevSur, DevicesState};

#[derive(Default)]
struct St {
    app: Option<Weak<AppWindow>>,
    visible: bool,
    /// The last `devices_state` reply (Null before the first).
    view: Value,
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
    surround_error: String,
    index_state: String, // "" (asking) | "failed" | "ready"
    picker_error: String,
    loading: Option<String>,
    token: u64,
}

thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
}

fn c() -> Client {
    Client::get()
}

fn s_str(o: &Value, k: &str) -> String {
    o.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}
fn out_id(i: i32) -> Option<String> {
    ST.with(|s| s.borrow().view.get("outputs")?.get(i as usize).map(|o| s_str(o, "id")))
}
fn target_id() -> Option<String> {
    ST.with(|s| s.borrow().view.get("correctionTarget").filter(|t| !t.is_null()).map(|t| s_str(t, "id")))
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
        let main = st.view.get("main").filter(|m| !m.is_null());
        g.set_setup_installed(main.is_some());
        g.set_setup_name(main.map(|m| s_str(m, "fullName")).unwrap_or_default().into());
        g.set_setup_default(main.and_then(|m| m.get("defaultIsMain")).and_then(Value::as_bool) == Some(true));
        g.set_setup_installing(st.installing);
        g.set_setup_error(st.setup_error.clone().into());
        g.set_setup_has_outputs(st.view.get("outputs").and_then(Value::as_array).is_some_and(|a| !a.is_empty()));
    });
}

/// The search results and the messages around them (the only part a keystroke changes).
fn picker_props(st: &St, g: &DevicesState) {
    let Some(o) = st.view.get("correctionTarget").filter(|t| !t.is_null()) else { return };
    let cname = o.get("correction").filter(|c| !c.is_null()).map(|c| s_str(c, "name"));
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
    let q = st.query.trim().chars().count() >= 2;
    let msg = if !q {
        "".to_string()
    } else if st.index_state.is_empty() {
        "Loading the headphone list…".to_string()
    } else if st.index_state == "ready" && st.hits.is_empty() {
        format!("No model matches “{}”. Try fewer words.", st.query.trim())
    } else {
        "".to_string()
    };
    g.set_picker_msg(msg.into());
    g.set_picker_error(st.picker_error.clone().into());
}

fn render_picker() {
    ST.with(|st| {
        let st = st.borrow();
        if let Some(app) = st.app.as_ref().and_then(|a| a.upgrade()) {
            if st.visible {
                picker_props(&st, &app.global::<DevicesState>());
            }
        }
    });
}

fn render_devices() {
    ST.with(|st| {
        let st = st.borrow();
        let Some(app) = st.app.as_ref().and_then(|a| a.upgrade()) else { return };
        if !st.visible {
            return;
        }
        let v = &st.view;
        if v.is_null() {
            return;
        }
        let g = app.global::<DevicesState>();
        let arr = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let strs = |k: &str| -> Vec<String> { arr(k).iter().filter_map(|x| x.as_str().map(str::to_string)).collect() };
        let outs = arr("outputs");
        let auto = v.get("autoSwitch").and_then(Value::as_bool).unwrap_or(true);

        // system output
        let main = v.get("main").filter(|m| !m.is_null());
        g.set_has_device(main.is_some());
        g.set_device_name(main.map(|m| s_str(m, "name")).unwrap_or_default().into());
        g.set_default_state(s_str(v, "defaultState").into());
        let extras = strs("extras");
        let mut note = "Everything plays into this device and FreeSeries passes it on to what you listen on.".to_string();
        if !extras.is_empty() {
            note += &format!(" {} {} a channel{} for the Mixer, not a default to pick.", extras.join(" and "), if extras.len() == 1 { "is" } else { "are" }, if extras.len() == 1 { "" } else { "s" });
        }
        g.set_note(note.into());
        g.set_not_installed("The FreeSeries audio devices aren't available, so there's nothing for your apps to play into yet.".into());
        g.set_own_cable("Pick the device your apps play into here.".into());
        let source = c().settings_get("source").and_then(|v| v.as_str().map(str::to_string));
        g.set_sources(model_of(
            arr("all")
                .iter()
                .map(|d| DevSource {
                    id: s_str(d, "id").into(),
                    name: s_str(d, "name").into(),
                    checked: source.as_deref() == Some(s_str(d, "id").as_str()),
                    disabled: d.get("isOutput").and_then(Value::as_bool) == Some(true),
                })
                .collect(),
        ));

        // outputs (the rows are rebuilt, so a tooltip of one of them goes)
        g.set_tip_text("".into());
        g.set_outputs(model_of(
            outs.iter()
                .enumerate()
                .map(|(i, o)| {
                    let state = s_str(o, "state");
                    DevOut {
                        pinned: o.get("pinned").and_then(Value::as_bool) == Some(true),
                        can_play: state == "online",
                        unused: o.get("unused").and_then(Value::as_bool) == Some(true),
                        order: i as i32 + 1,
                        state: state.into(),
                        name: s_str(o, "name").into(),
                        id: s_str(o, "id").into(),
                        tip: "".into(),
                    }
                })
                .collect(),
        ));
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
        let doubled = strs("doubledSpatial");
        g.set_doubled(if doubled.is_empty() { "".into() } else {
            format!(
                "Spatial sound is also switched on for {}. Sound that was already made spatial on the FreeSeries device goes through it a second time there, and comes out hollow. Route {} without a spatial filter, or turn the filter off there.",
                doubled.join(" and "),
                if doubled.len() == 1 { "it" } else { "them" }
            ).into()
        });

        // virtual surround
        let spatial = v.get("spatial").filter(|s| !s.is_null());
        let chans: Vec<(String, bool)> = spatial
            .filter(|s| s.get("available").and_then(Value::as_bool) == Some(true))
            .and_then(|s| s.get("channels").and_then(Value::as_object))
            .map(|m| m.iter().map(|(k, v)| (k.clone(), v.as_bool().unwrap_or(false))).collect())
            .unwrap_or_default();
        g.set_surround(!chans.is_empty());
        let hrir = spatial.and_then(|s| s.get("hrir")).and_then(Value::as_str).map(str::to_string);
        g.set_has_hrir(hrir.is_some());
        g.set_channels(model_of(chans.iter().map(|(k, on)| DevSur { label: channel_label(k).into(), on: *on }).collect()));
        g.set_surround_hint(match &hrir {
            Some(p) => format!("Using {p}. FreeSeries does not move apps for you: in your system sound settings, send an app's sound to the channel's \"Virtual Surround\" device (7.1). An app that FreeSeries itself routes to a channel is put back on the channel. The EQ comes after the surround."),
            None => "Virtual surround needs an HRIR file, which FreeSeries does not ship. Pick your own.".to_string(),
        }.into());
        let serr = if !st.surround_error.is_empty() { st.surround_error.clone() } else { spatial.and_then(|s| s.get("error")).and_then(Value::as_str).unwrap_or("").to_string() };
        g.set_surround_error(serr.into());

        g.set_show_auto(outs.len() > 1);
        g.set_auto_switch(auto);
        g.set_available(model_of(arr("available").iter().map(|d| DevAvail { id: s_str(d, "id").into(), name: s_str(d, "name").into() }).collect()));

        // correction
        let cor = v.get("correctionTarget").filter(|t| !t.is_null());
        g.set_show_correction(cor.is_some());
        g.set_picking(st.picking.is_some());
        if let Some(o) = cor {
            let cname = o.get("correction").filter(|c| !c.is_null()).map(|c| s_str(c, "name"));
            g.set_corr_title(model::short_name(&s_str(o, "name")).into());
            g.set_corr_detail(cname.clone().unwrap_or_else(|| "None".into()).into());
            g.set_corr_set(cname.is_some());
            let ear = o.get("earTest").filter(|e| !e.is_null());
            g.set_ear_detail(ear.map(|e| format!("Last run {}", s_str(e, "date"))).unwrap_or_else(|| "Not run yet".into()).into());
            g.set_ear_can(o.get("playing").and_then(Value::as_bool) == Some(true));
            g.set_ear_label(if ear.is_some() { "Open" } else { "Start" }.into());
        }
        picker_props(&st, &g);

        // bottom
        g.set_running(v.get("running").and_then(Value::as_bool).unwrap_or(false));
        g.set_can_start(v.get("canStart").and_then(Value::as_bool).unwrap_or(false));
        g.set_engine_error(s_str(v, "error").into());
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
        s.borrow().view.get("spatial").and_then(|v| v.get("channels")).and_then(Value::as_object).map(|m| m.keys().cloned().collect()).unwrap_or_default()
    })
}

/// Asks the daemon for the view (Devices and Setup both read it).
fn refresh_all() {
    let picking = ST.with(|s| s.borrow().picking.clone());
    c().call("devices_state", json!({ "correctionFor": picking }), |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().view = v);
            render();
        }
    });
}
fn shown() -> bool {
    ST.with(|s| s.borrow().visible || s.borrow().setup)
}

fn patch(p: Value) {
    c().patch(p);
}
/// An edit through the daemon: the `settings-changed` event it sends refreshes the view; an error is shown.
fn edit(cmd: &str, args: Value) {
    c().call(cmd, args, |r| {
        if let Err(e) = r {
            shell::toast(&e);
            refresh_all();
        }
    });
}

fn run_search() {
    let (q, token) = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.token += 1;
        (s.query.clone(), s.token)
    });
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
        s.view = Value::Null;
    });
    let g = app.global::<DevicesState>();

    g.on_move(|from, to| {
        if let Some(id) = out_id(from) {
            edit("output_move", json!({ "id": id, "to": to }));
        }
    });
    g.on_remove(|i| {
        if let Some(id) = out_id(i) {
            edit("output_remove", json!({ "id": id }));
        }
    });
    g.on_play_here(|i| {
        if let Some(id) = out_id(i) {
            patch(json!({ "chosen": id }));
        }
    });
    g.on_unpin(|| patch(json!({ "chosen": null })));
    g.on_add(|id| edit("output_add", json!({ "id": id.as_str() })));
    g.on_toggle_auto(|on| patch(json!({ "autoSwitch": on })));
    g.on_choose_source(|id| patch(json!({ "source": id.as_str() })));
    g.on_start_stop(|| {
        let next = !c().settings_get("running").and_then(|v| v.as_bool()).unwrap_or(false);
        patch(json!({ "running": next }));
        if next {
            shell::navigate("mixer", "");
        }
    });
    g.on_refresh(|| {
        shell::refresh_devices();
        refresh_all();
    });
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
            let id = target_id();
            ST.with(|s| s.borrow_mut().picking = id);
        }
        refresh_all();
        render();
    });
    g.on_close_picking(|| {
        if ST.with(|s| s.borrow().picking.is_some()) {
            close_picker();
            refresh_all();
            render();
        }
    });
    g.on_remove_correction(|| {
        let Some(id) = target_id() else { return };
        ST.with(|s| s.borrow_mut().used = None);
        edit("correction_clear", json!({ "outputId": id }));
    });
    g.on_query_edited(|q| {
        let same = ST.with(|s| {
            let mut s = s.borrow_mut();
            let same = s.query == q.as_str();
            s.query = q.to_string();
            s.picker_error.clear();
            same
        });
        if !same {
            run_search();
            render_picker();
        }
    });
    g.on_use_hit(|i| {
        let Some(id) = target_id() else { return };
        let Some((name, path)) = ST.with(|s| s.borrow().hits.get(i as usize).map(|h| (h.0.clone(), h.2.clone()))) else { return };
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.loading = Some(path.clone());
            s.picker_error.clear();
        });
        render_picker();
        c().call("autoeq_use", json!({ "outputId": id, "path": path, "name": name }), move |r| {
            ST.with(|s| s.borrow_mut().loading = None);
            match r {
                Ok(_) => {
                    ST.with(|s| s.borrow_mut().used = Some((id.clone(), name.clone(), path.clone())));
                    refresh_all();
                    render_picker();
                }
                Err(e) => {
                    ST.with(|s| s.borrow_mut().picker_error = format!("Couldn't download that correction ({e}). Check your connection and try again."));
                    render_picker();
                }
            }
        });
    });
    g.on_start_ear(|| shell::navigate("ear", ""));
    g.on_surround_toggle(|i, on| {
        let Some(ch) = channel_keys().get(i as usize).cloned() else { return };
        c().call("spatial_set", json!({ "channel": ch, "on": on }), |r| {
            ST.with(|s| s.borrow_mut().surround_error = r.err().unwrap_or_default());
            refresh_all();
        });
    });
    g.on_hrir_submit(|p| {
        let p = p.trim().to_string();
        if p.is_empty() {
            return;
        }
        c().call("spatial_hrir", json!({ "path": p }), |r| {
            ST.with(|s| s.borrow_mut().surround_error = r.err().unwrap_or_default());
            refresh_all();
        });
    });

    #[cfg(feature = "shot")]
    if let Some(q) = std::env::var("FREESERIES_UI_SHOT_PICK").ok().filter(|q| !q.is_empty()) {
        // test rig: open the correction picker with this query once the page has data
        slint::Timer::single_shot(Duration::from_millis(1500), move || {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                let id = s.view.get("correctionTarget").filter(|t| !t.is_null()).map(|t| s_str(t, "id"));
                s.picking = id;
                s.query = q.clone();
            });
            refresh_all();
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
            refresh_all();
            render();
        });
    });
    g.on_setup_make_default(|| {
        c().call("make_default", Value::Null, |r| {
            ST.with(|s| s.borrow_mut().setup_error = r.err().unwrap_or_default());
            // The daemon's `devices` event follows the change of default; this is for a refusal.
            refresh_all();
            render();
        });
    });
    g.on_setup_open_devices(|| shell::navigate("devices", ""));

    // The daemon nudges: the graph or the system default output changed, the engine moved, a setting changed.
    client.on_event("devices", |_| {
        if shown() {
            refresh_all();
        }
    });
    client.on_event("status", |_| {
        if shown() {
            refresh_all();
        }
    });
    client.on_settings(|changed| {
        let mine = ["outputs", "chosen", "autoSwitch", "running", "source"];
        if shown() && changed.as_object().is_some_and(|m| mine.iter().any(|k| m.contains_key(*k))) {
            refresh_all();
        }
    });
    client.on_conn(|up| {
        if up && shown() {
            refresh_all();
        }
    });
    shell::on_page(|view, _| {
        let show = view == "devices";
        let was = ST.with(|s| std::mem::replace(&mut s.borrow_mut().visible, show));
        if show && !was {
            refresh_all();
            render();
        } else if !show && was {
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
            refresh_all();
            render();
        }
        if !show && !setup {
            // nothing shown: let go of the view
            ST.with(|s| s.borrow_mut().view = Value::Null);
        }
    });
}

/// Opens the Devices page with the correction picker for `output_id` (the Mixer's correction thumb and the presets
/// footer link: React `openCorrection`).
pub fn open_correction(output_id: &str) {
    ST.with(|s| s.borrow_mut().picking = Some(output_id.to_string()));
    shell::navigate("devices", "");
}
