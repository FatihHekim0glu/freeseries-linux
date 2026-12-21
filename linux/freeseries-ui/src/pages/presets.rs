//! Package page "presets": the preset popover of a channel page. The daemon (rpc/ui_presets.rs) holds the curves
//! and the naming rules; this file shows names and band counts from the settings cache, sends intents (use, store,
//! remove, rule, import, export, compare) and reads files only through the daemon (path from the portal dialog).
use crate::client::Client;
use crate::portal;
use crate::shell;
use crate::{AppWindow, PresetsState};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;

#[derive(Default)]
struct St {
    app: Option<slint::Weak<AppWindow>>,
    channel: String,
    /// Built-ins as the daemon lists them: (name, bands).
    builtin: Vec<(String, usize)>,
    /// `device` of `presets_state`: {id, name, rule} or null.
    device: Value,
    /// `correctionId` of `presets_state`: the playing output, else the first saved one.
    correction: Option<String>,
}
thread_local! { static ST: RefCell<St> = RefCell::new(St { channel: "main".into(), ..Default::default() }); }

fn bands(n: usize) -> String {
    format!("{n} {}", if n == 1 { "band" } else { "bands" })
}

fn base(name: &str) -> &str {
    name.strip_suffix(" (edited)").unwrap_or(name)
}

fn library_of(settings: &Value) -> Vec<(String, usize)> {
    settings
        .get("library")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|n| {
                    let name = n.get("name")?.as_str()?.to_string();
                    let b = n.pointer("/preset/bands").and_then(Value::as_array).map_or(0, |b| b.len());
                    Some((name, b))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Rebuilds everything the popover shows from the cache. Cheap; called after each change.
fn render() {
    let Some(app) = ST.with(|s| s.borrow().app.as_ref().and_then(|a| a.upgrade())) else { return };
    let client = Client::get();
    let settings = json!({
        "channels": client.settings_get("channels").unwrap_or(Value::Null),
        "library": client.settings_get("library").unwrap_or(Value::Null),
    });
    let (channel, builtin, device) = ST.with(|s| {
        let s = s.borrow();
        (s.channel.clone(), s.builtin.clone(), s.device.clone())
    });
    let current = settings
        .pointer(&format!("/channels/{channel}/presetName"))
        .and_then(Value::as_str)
        .unwrap_or("Flat")
        .to_string();
    let cur_base = base(&current).to_string();
    let edited = current.ends_with(" (edited)");
    let detail = |name: &str, n: usize| {
        if name == cur_base && edited { "edited".to_string() } else { bands(n) }
    };
    let library = library_of(&settings);
    let strs = |v: Vec<String>| ModelRc::new(VecModel::from(v.into_iter().map(SharedString::from).collect::<Vec<_>>()));
    let idx = |names: &[String], hit: bool| names.iter().position(|n| hit && *n == cur_base).map_or(-1, |i| i as i32);
    // Built in: Flat, then the built-ins.
    let mut b_names = vec!["Flat".to_string()];
    let mut b_details = vec!["no change".to_string()];
    for (n, b) in &builtin {
        b_names.push(n.clone());
        b_details.push(detail(n, *b));
    }
    let b_current = if current == "Flat" { 0 } else { idx(&b_names[1..], true) + if idx(&b_names[1..], true) >= 0 { 1 } else { 0 } };
    let y_names: Vec<String> = library.iter().map(|(n, _)| n.clone()).collect();
    let y_details: Vec<String> = library.iter().map(|(n, b)| detail(n, *b)).collect();
    let y_current = idx(&y_names, true);
    let mut all = b_names.clone();
    all.extend(y_names.iter().cloned());

    let st = app.global::<PresetsState>();
    // The compare pair is kept by name: rows may come and go while the popover is open.
    let old = st.get_all_names();
    let old_a = old.row_data(st.get_pair_a() as usize);
    let old_b = old.row_data(st.get_pair_b() as usize);
    st.set_current_name(current.as_str().into());
    st.set_builtin_names(strs(b_names));
    st.set_builtin_details(strs(b_details));
    st.set_builtin_current(b_current);
    st.set_yours_names(strs(y_names));
    st.set_yours_details(strs(y_details));
    st.set_yours_current(y_current);
    if let (Some(a), Some(b)) = (old_a, old_b) {
        let pos = |n: &SharedString| all.iter().position(|x| x == n.as_str());
        if let (Some(i), Some(j)) = (pos(&a), pos(&b)) {
            st.set_pair_a(i as i32);
            st.set_pair_b(j as i32);
        } else {
            let i = all.iter().position(|n| *n == cur_base).unwrap_or(0);
            st.set_pair_a(i as i32);
            st.set_pair_b(all.iter().position(|n| *n != all[i]).unwrap_or(0) as i32);
        }
    }
    st.set_all_names(strs(all));

    // "On this device"
    let dev_name = device.get("name").and_then(Value::as_str);
    match dev_name {
        None => {
            st.set_has_device(false);
            st.set_rule_on(false);
            st.set_rule_enabled(false);
        }
        Some(dev) => {
            let rule = device.get("rule").and_then(Value::as_str);
            let saved = !edited && (cur_base == "Flat" || builtin.iter().any(|(n, _)| *n == cur_base) || library.iter().any(|(n, _)| *n == cur_base));
            let on = rule == Some(cur_base.as_str());
            st.set_has_device(true);
            st.set_rule_on(on);
            st.set_rule_enabled(saved || on);
            st.set_rule_label(format!("Load {cur_base} whenever {dev} plays").into());
            st.set_rule_hint(
                match rule {
                    Some(r) if !on => format!("{dev} loads {r} now. Switching this on replaces it."),
                    _ if !saved => "Save the edit as a preset first: a device loads a saved preset.".to_string(),
                    _ => "Other devices keep whatever is loaded when you switch to them, unless they have one too.".to_string(),
                }
                .into(),
            );
        }
    }
}

/// The popover was just opened: the compare selects start at the current preset, the device rule and the copy
/// text are read fresh.
fn on_opened(app: &AppWindow) {
    render();
    let st = app.global::<PresetsState>();
    let names: Vec<String> = st.get_all_names().iter().map(|s| s.to_string()).collect();
    let cur = base(&st.get_current_name()).to_string();
    let a = names.iter().position(|n| *n == cur).unwrap_or(0);
    let b = names.iter().position(|n| *n != names[a]).unwrap_or(0);
    st.set_pair_a(a as i32);
    st.set_pair_b(b as i32);
    st.set_copied(false);
    st.set_clip_text("".into());
    let scale = app.window().scale_factor();
    st.set_max_h((app.window().size().height as f32 / scale - 80.0).max(200.0));
    fetch_state();
    let channel = ST.with(|s| s.borrow().channel.clone());
    let weak = app.as_weak();
    Client::get().call("preset_to_text", json!({ "channel": channel }), move |r| {
        if let (Ok(v), Some(app)) = (r, weak.upgrade()) {
            if let Some(t) = v.get("text").and_then(Value::as_str) {
                app.global::<PresetsState>().set_clip_text(t.into());
            }
        }
    });
}

/// Built-ins and the playing device from the daemon.
fn fetch_state() {
    let channel = ST.with(|s| s.borrow().channel.clone());
    Client::get().call("presets_state", json!({ "channel": channel }), |r| {
        if let Ok(v) = r {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                if let Some(b) = v.get("builtin").and_then(Value::as_array) {
                    s.builtin = b
                        .iter()
                        .filter_map(|x| Some((x.get("name")?.as_str()?.to_string(), x.get("bands")?.as_u64()? as usize)))
                        .collect();
                }
                s.device = v.get("device").cloned().unwrap_or(Value::Null);
                s.correction = v.get("correctionId").and_then(Value::as_str).map(str::to_string);
            });
            render();
        }
    });
}

/// Opens the popover (a page that just navigated to the channel page, e.g. the mixer's preset button).
pub fn open_picker() {
    if let Some(app) = ST.with(|s| s.borrow().app.as_ref().and_then(|a| a.upgrade())) {
        let st = app.global::<PresetsState>();
        // The picker exists only on the channel page: if it is not there yet it opens itself on creation.
        st.set_open_pending(true);
        st.set_open_request(st.get_open_request() + 1);
    }
}

/// An intent whose only visible result is the settings change that follows (or a toast when refused).
fn intent(cmd: &str, args: Value) {
    Client::get().call(cmd, args, |r| {
        if let Err(e) = r {
            shell::toast(&e);
        }
    });
}

pub fn init(app: &AppWindow, client: &Client) {
    ST.with(|s| s.borrow_mut().app = Some(app.as_weak()));
    let st = app.global::<PresetsState>();
    let chan = || ST.with(|s| s.borrow().channel.clone());

    st.on_load(move |name, yours| {
        let src = if yours { "library" } else { "builtin" };
        intent("preset_use", json!({ "channel": chan(), "name": name.as_str(), "source": src }))
    });
    st.on_has_text(|t| !t.trim().is_empty());
    st.on_remove(move |name| intent("preset_remove", json!({ "name": name.as_str() })));
    let weak = app.as_weak();
    st.on_save(move |name| {
        let weak = weak.clone();
        Client::get().call("preset_store", json!({ "channel": chan(), "name": name.as_str() }), move |r| {
            if let (Err(e), Some(app)) = (r, weak.upgrade()) {
                app.global::<PresetsState>().set_error(e.as_str().into());
            }
        });
    });
    // Import by typed path (no portal: PK-08): the same daemon call as the file dialog.
    fn import_path(weak: slint::Weak<AppWindow>, channel: String, path: String) {
        Client::get().call("preset_import_file", json!({ "channel": channel, "path": path }), move |r| {
            let Some(app) = weak.upgrade() else { return };
            let st = app.global::<PresetsState>();
            match r {
                Ok(_) => st.set_close_request(st.get_close_request() + 1),
                Err(e) => st.set_error(e.as_str().into()),
            }
        });
    }
    let weak = app.as_weak();
    st.on_import_path(move |p| import_path(weak.clone(), chan(), p.trim().to_string()));
    let weak = app.as_weak();
    st.on_import_file(move || {
        let weak = weak.clone();
        portal::open_with("Import an Equalizer APO preset", &[portal::PRESET_FILES], move |path| {
            let Some(path) = path else { return };
            import_path(weak.clone(), chan(), path.to_string_lossy().into_owned());
        });
    });
    let weak = app.as_weak();
    st.on_export_file(move || {
        let Some(app) = weak.upgrade() else { return };
        let name = format!("{} ParametricEQ.txt", base(&app.global::<PresetsState>().get_current_name()));
        let weak = weak.clone();
        portal::save_with("Export the preset", &name, &[portal::PRESET_FILES], move |path| {
            let Some(path) = path else { return };
            Client::get().call("preset_export_file", json!({ "channel": chan(), "path": path.to_string_lossy() }), move |r| {
                if let (Err(e), Some(app)) = (r, weak.upgrade()) {
                    app.global::<PresetsState>().set_error(e.as_str().into());
                }
            });
        });
    });
    let weak = app.as_weak();
    st.on_start_compare(move || {
        let Some(app) = weak.upgrade() else { return };
        let st = app.global::<PresetsState>();
        let names = st.get_all_names();
        let (Some(a), Some(b)) = (names.row_data(st.get_pair_a() as usize), names.row_data(st.get_pair_b() as usize)) else { return };
        let weak = weak.clone();
        Client::get().call("preset_compare", json!({ "channel": chan(), "a": a.as_str(), "b": b.as_str() }), move |r| {
            let Some(app) = weak.upgrade() else { return };
            let st = app.global::<PresetsState>();
            match r {
                Ok(_) => st.set_close_request(st.get_close_request() + 1),
                Err(e) => st.set_error(e.as_str().into()),
            }
        });
    });
    let weak = app.as_weak();
    st.on_set_rule(move |on| {
        let weak = weak.clone();
        Client::get().call("preset_rule", json!({ "channel": chan(), "on": on }), move |r| {
            if let (Err(e), Some(app)) = (&r, weak.upgrade()) {
                app.global::<PresetsState>().set_error(e.as_str().into());
            }
            // The rule is stored in `outputs`; read the device again and redraw (also undoes a refused switch).
            fetch_state();
        });
    });
    // The footer link: Devices with the correction picker of the playing output open (NAV-18); else the first saved output; none: Devices.
    st.on_open_devices(|| {
        let id = ST.with(|s| s.borrow().correction.clone());
        match id {
            Some(id) => crate::pages::devices::open_correction(&id),
            None => shell::navigate("devices", ""),
        }
    });
    let weak = app.as_weak();
    st.on_opened(move || {
        if let Some(app) = weak.upgrade() {
            on_opened(&app);
        }
    });

    // The channel page shows one channel at a time.
    shell::on_page(|view, channel| {
        if view == "channel" {
            ST.with(|s| s.borrow_mut().channel = channel.to_string());
            render();
        }
    });
    client.on_settings(|changed| {
        let hit = |k: &str| changed.get(k).is_some();
        if hit("channels") || hit("library") || hit("outputs") {
            render();
        }
    });
    #[cfg(feature = "shot")]
    {
        shot_open();
        rig(app);
    }
    client.on_conn(|up| {
        if up {
            fetch_state();
        }
    });
}

/// Test rigs only (`--features shot`): FREESERIES_PRESETS_OPEN=<ms> opens the popover that long after start.
#[cfg(feature = "shot")]
pub fn shot_open() {
    if let Some(ms) = std::env::var("FREESERIES_PRESETS_OPEN").ok().and_then(|v| v.parse::<u64>().ok()) {
        slint::Timer::single_shot(std::time::Duration::from_millis(ms), open_picker);
    }
}

/// Test rig (`--features shot`): FREESERIES_PRESETS_RIG="open,click:715:140,type:Mine,enter,..." runs one step
/// every 700 ms from 1 s after start, with real pointer and key events (PointerPressed/Released, KeyPressed).
#[cfg(feature = "shot")]
pub fn rig(app: &AppWindow) {
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{LogicalPosition, SharedString};
    let Ok(script) = std::env::var("FREESERIES_PRESETS_RIG") else { return };
    let steps: Vec<String> = script.split(',').map(str::to_string).collect();
    let w = app.as_weak();
    let t = Box::leak(Box::new(slint::Timer::default()));
    let mut i = 0usize;
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(700), move || {
        let Some(app) = w.upgrade() else { return };
        let Some(step) = steps.get(i) else { return };
        i += 1;
        let win = app.window();
        let mut p = step.splitn(3, ':');
        match p.next().unwrap_or("") {
            "open" => open_picker(),
            "click" => {
                let pos = LogicalPosition::new(p.next().unwrap().parse().unwrap(), p.next().unwrap().parse().unwrap());
                win.dispatch_event(WindowEvent::PointerMoved { position: pos });
                win.dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Left });
                win.dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Left });
            }
            "type" => {
                for c in p.next().unwrap().chars() {
                    let t = SharedString::from(c.to_string());
                    win.dispatch_event(WindowEvent::KeyPressed { text: t.clone() });
                    win.dispatch_event(WindowEvent::KeyReleased { text: t });
                }
            }
            "enter" => {
                win.dispatch_event(WindowEvent::KeyPressed { text: "\n".into() });
                win.dispatch_event(WindowEvent::KeyReleased { text: "\n".into() });
            }
            _ => {}
        }
    });
}
