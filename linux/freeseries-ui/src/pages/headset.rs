//! Headset page ("Plugins"): state, access notices, ChatMix dial, headset settings, OLED display options, ASM take over.
//! Pure client: edits settings with settings_patch (the daemon owns dial and display), `headset_set` for device settings.
//! No timers; everything is driven by the `headset` / `headset-access` / settings events.
use crate::client::Client;
use crate::{AppWindow, HeadsetSetting, HeadsetState};
use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;

const IDLE: [i64; 6] = [1, 2, 5, 10, 30, 0];

#[derive(Default)]
struct St {
    app: Option<Weak<AppWindow>>,
    state: Value,
    features: Value,
    access: String,
    taking: bool,
    take_error: String,
}
thread_local! { static ST: RefCell<St> = RefCell::new(St::default()); }

fn status(state: &Value) -> String {
    let online = state.get("online").and_then(Value::as_bool);
    let mut parts: Vec<String> = Vec::new();
    match online {
        Some(false) => parts.push("Headset switched off".into()),
        Some(true) => parts.push("Connected".into()),
        None => {}
    }
    if online == Some(true) {
        if let Some(b) = state.get("battery").and_then(Value::as_f64) {
            parts.push(format!("battery {}%", (b * 100.0).round() as i64));
        }
        if state.get("micMuted").and_then(Value::as_bool) == Some(true) {
            parts.push("mic muted".into());
        }
    }
    parts.join(", ")
}

/// Setting rows: (key, min, has_placeholder) kept in the model order so a pick maps back to a value.
fn setting_rows(features: &Value, saved: &Value) -> (Vec<HeadsetSetting>, Vec<(String, i64, bool)>) {
    let model = features.get("model").and_then(Value::as_str).unwrap_or("");
    let mut rows = Vec::new();
    let mut meta = Vec::new();
    for s in features.get("settings").and_then(Value::as_array).into_iter().flatten() {
        let key = s.get("key").and_then(Value::as_str).unwrap_or("").to_string();
        let min = s.get("min").and_then(Value::as_i64).unwrap_or(0);
        let max = s.get("max").and_then(Value::as_i64).unwrap_or(min);
        let names: Vec<&str> = s.get("names").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let value = saved.get(format!("{model}:{key}")).and_then(Value::as_i64);
        let mut opts: Vec<SharedString> = Vec::new();
        if value.is_none() {
            opts.push("As it is".into());
        }
        for (i, v) in (min..=max).enumerate() {
            opts.push(names.get(i).map(|n| n.to_string()).unwrap_or_else(|| v.to_string()).into());
        }
        let current = match value {
            None => 0,
            Some(v) if (min..=max).contains(&v) => (v - min) as i32,
            Some(_) => -1,
        };
        rows.push(HeadsetSetting {
            label: s.get("label").and_then(Value::as_str).unwrap_or(&key).into(),
            options: ModelRc::new(VecModel::from(opts)),
            current,
        });
        meta.push((key, min, value.is_none()));
    }
    (rows, meta)
}

thread_local! { static META: RefCell<Vec<(String, i64, bool)>> = const { RefCell::new(Vec::new()) }; }

fn render() {
    let Some(app) = ST.with(|s| s.borrow().app.as_ref().and_then(Weak::upgrade)) else { return };
    let c = Client::get();
    let settings = c.settings();
    let g = app.global::<HeadsetState>();
    ST.with(|s| {
        let s = s.borrow();
        g.set_access(s.access.as_str().into());
        g.set_taking(s.taking);
        g.set_take_error(s.take_error.as_str().into());
        g.set_status(status(&s.state).into());
        let has = s.features.is_object();
        g.set_has_plugin(has);
        g.set_model(s.features.get("model").and_then(Value::as_str).unwrap_or("").into());
        g.set_has_dial(s.features.get("dial").and_then(Value::as_bool) == Some(true));
        g.set_has_display(s.features.get("display").is_some_and(|d| !d.is_null()));
        let saved = settings.get("headsetSettings").cloned().unwrap_or(Value::Null);
        let (rows, meta) = if has { setting_rows(&s.features, &saved) } else { (vec![], vec![]) };
        META.with(|m| *m.borrow_mut() = meta);
        g.set_settings(ModelRc::new(VecModel::from(rows)));
    });
    g.set_dial(settings.get("dial").and_then(Value::as_bool).unwrap_or(true));
    g.set_show_balance(settings.get("display").and_then(Value::as_bool).unwrap_or(true));
    let screen = settings.get("screen").cloned().unwrap_or(Value::Null);
    g.set_screen_mode(screen.get("mode").and_then(Value::as_str).unwrap_or("stock").into());
    g.set_shift(screen.get("shift").and_then(Value::as_bool).unwrap_or(true));
    let idle = screen.get("idleMinutes").and_then(Value::as_i64).unwrap_or(5);
    g.set_idle(IDLE.iter().position(|m| *m == idle).map_or(-1, |i| i as i32));
}

fn refresh_features() {
    let has_model = ST.with(|s| s.borrow().state.get("model").is_some_and(|m| !m.is_null()));
    if !has_model {
        ST.with(|s| s.borrow_mut().features = Value::Null);
        render();
        return;
    }
    Client::get().call("headset_features", Value::Null, |r| {
        ST.with(|s| s.borrow_mut().features = r.unwrap_or(Value::Null));
        render();
    });
}

fn patch_screen(f: impl FnOnce(&mut serde_json::Map<String, Value>)) {
    let c = Client::get();
    let mut screen = match c.settings_get("screen") {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    screen.entry("mode").or_insert(json!("stock"));
    screen.entry("shift").or_insert(json!(true));
    screen.entry("idleMinutes").or_insert(json!(5));
    f(&mut screen);
    c.patch(json!({ "screen": screen }));
    render();
}

pub fn init(app: &AppWindow, client: &Client) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.app = Some(app.as_weak());
        s.state = Value::Null;
        s.features = Value::Null;
    });
    let g = app.global::<HeadsetState>();

    g.on_set_dial(|on| {
        Client::get().patch(json!({ "dial": on }));
        render();
    });
    g.on_set_show_balance(|on| {
        Client::get().patch(json!({ "display": on }));
        render();
    });
    g.on_pick_mode(|m| patch_screen(|s| { s.insert("mode".into(), json!(m.as_str())); }));
    g.on_set_shift(|on| patch_screen(|s| { s.insert("shift".into(), json!(on)); }));
    g.on_pick_idle(|i| {
        if let Some(m) = IDLE.get(i as usize) {
            patch_screen(|s| { s.insert("idleMinutes".into(), json!(*m)); });
        }
    });
    g.on_pick_setting(|row, opt| {
        let Some((key, min, placeholder)) = META.with(|m| m.borrow().get(row as usize).cloned()) else { return };
        let idx = opt as i64 - if placeholder { 1 } else { 0 };
        if idx < 0 {
            return;
        }
        let value = min + idx;
        let model = ST.with(|s| s.borrow().features.get("model").and_then(Value::as_str).unwrap_or("").to_string());
        let c = Client::get();
        let mut saved = match c.settings_get("headsetSettings") {
            Some(Value::Object(m)) => m,
            _ => serde_json::Map::new(),
        };
        saved.insert(format!("{model}:{key}"), json!(value));
        c.patch(json!({ "headsetSettings": saved }));
        // A refusal (read-only access) is swallowed: the choice is stored and the daemon resends it when it can.
        c.fire("headset_set", json!({ "key": key, "value": value }));
        render();
    });
    g.on_take_over(|| {
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.taking = true;
            s.take_error.clear();
        });
        render();
        Client::get().call("asm_takeover", json!({}), |r| {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.taking = false;
                if let Err(e) = r {
                    s.take_error = e;
                }
            });
            render();
        });
    });

    client.on_event("headset", |d| {
        let changed = ST.with(|s| {
            let mut s = s.borrow_mut();
            let c = s.state.get("model") != d.get("model");
            s.state = d.clone();
            c
        });
        if changed {
            refresh_features();
        } else {
            render();
        }
    });
    client.on_event("headset-access", |d| {
        ST.with(|s| s.borrow_mut().access = d.get("access").and_then(Value::as_str).unwrap_or("").to_string());
        render();
    });
    client.on_settings(|_| render());
    client.on_conn(|up| {
        if !up {
            return;
        }
        let c = Client::get();
        c.call("headset_state", Value::Null, |r| {
            if let Ok(v) = r {
                ST.with(|s| s.borrow_mut().state = v);
                refresh_features();
            }
        });
        c.call("headset_access", Value::Null, |r| {
            if let Ok(v) = r {
                ST.with(|s| s.borrow_mut().access = v.get("access").and_then(Value::as_str).unwrap_or("").to_string());
                render();
            }
        });
    });
    render();
}
