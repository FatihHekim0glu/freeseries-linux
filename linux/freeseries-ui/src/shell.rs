//! The shell: navigation, the sidebar's data (channels, status, battery, mic alert), toasts, window buttons,
//! `raise`/`quit`. Mirrors the part of App.tsx that is not a page. Everything is event-driven: the shell re-reads
//! the daemon when a `devices`/`settings-changed`/`headset` event or a reconnect says something changed, and
//! never polls. The only timer is the one-shot that hides a toast, and it exists only while a toast is up.
use crate::client::Client;
use crate::model::{self, Channel, Device};
use crate::{AppWindow, NavItem, Shell};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

#[derive(Default)]
struct St {
    app: Option<slint::Weak<AppWindow>>,
    devices: Vec<Device>,
    devices_loaded: bool,
    status: Value,
    headset: Value,
    features: bool,
    access: String,
    mic_error: Option<String>,
    pages: Vec<Rc<dyn Fn(&str, &str)>>,
    /// The first page is chosen once the first data is in, unless the command line named one.
    auto_page: bool,
}
thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static TOAST: Timer = Timer::default();
}

/// Maps a `--page` / raise page name to (view, channel).
pub fn page_of(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "mixer" => ("mixer", ""),
        "eq" | "channel" | "presets" => ("channel", ""),
        "compare" => ("channel", ""),
        "devices" => ("devices", ""),
        "setup" => ("setup", ""),
        "ear" | "eartest" => ("ear", ""),
        "mic" => ("mic", ""),
        "plugins" | "headset" => ("plugins", ""),
        "settings" => ("settings", ""),
        "log" => ("log", ""),
        _ => return None,
    })
}

/// Called when the visible page changes (also once at start): `(view, channel)`. A page module starts its
/// streams (set_analysing, a level poll timer) when its view appears and stops them when another one does.
pub fn on_page(h: impl Fn(&str, &str) + 'static) {
    ST.with(|s| s.borrow_mut().pages.push(Rc::new(h)));
}

fn window() -> Option<AppWindow> {
    ST.with(|s| s.borrow().app.as_ref().and_then(|w| w.upgrade()))
}

/// Shows `msg` at the bottom of the window for 6 s (an error from a command, a confirmation).
pub fn toast(msg: &str) {
    let Some(app) = window() else { return };
    let sh = app.global::<Shell>();
    sh.set_toast(msg.into());
    sh.set_toast_shown(true);
    TOAST.with(|t| {
        t.start(TimerMode::SingleShot, Duration::from_secs(6), || {
            if let Some(app) = window() {
                app.global::<Shell>().set_toast_shown(false);
            }
        })
    });
}

/// Pages hear `("", "")` when the window is hidden (minimized) and the current view again when it is back, so
/// they stop and restart their streams.
fn set_visible(v: bool) {
    let Some(app) = window() else { return };
    let sh = app.global::<Shell>();
    let (p, c) = if v { (sh.get_page().to_string(), sh.get_channel().to_string()) } else { (String::new(), String::new()) };
    let hs: Vec<_> = ST.with(|s| s.borrow().pages.clone());
    for h in hs {
        h(&p, &c);
    }
}

pub fn navigate(page: &str, channel: &str) {
    let Some(app) = window() else { return };
    let sh = app.global::<Shell>();
    let ch = if channel.is_empty() { sh.get_channel().to_string() } else { channel.to_string() };
    sh.set_channel(ch.as_str().into());
    sh.set_channel_label(channel_label(&ch).into());
    sh.set_page(page.into());
    ST.with(|s| s.borrow_mut().auto_page = false);
    let hs: Vec<_> = ST.with(|s| s.borrow().pages.clone());
    for h in hs {
        h(page, &ch);
    }
}

fn channel_label(key: &str) -> String {
    ST.with(|s| {
        let s = s.borrow();
        let source = Client::get().settings_get("source").and_then(|v| v.as_str().map(str::to_string));
        model::channels_of(&s.devices, source.as_deref()).into_iter().find(|c| c.key == key).map(|c| c.label).unwrap_or_default()
    })
}

pub fn init(app: &AppWindow, client: &Client, launch_page: Option<&str>) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.app = Some(app.as_weak());
        s.status = json!({"state": "stopped"});
        s.headset = Value::Null;
        s.auto_page = launch_page.and_then(page_of).is_none();
    });
    let sh = app.global::<Shell>();
    sh.set_dev(std::env::var("FREESERIES_INSTANCE").as_deref() == Ok("dev"));
    sh.on_navigate(|p, c| navigate(p.as_str(), c.as_str()));
    sh.on_toast_dismiss(|| {
        if let Some(a) = window() {
            a.global::<Shell>().set_toast_shown(false);
        }
        TOAST.with(|t| t.stop());
    });
    sh.on_show_toast(|m| toast(m.as_str()));
    let w = app.as_weak();
    sh.on_win_minimize({
        let w = w.clone();
        move || {
            if let Some(a) = w.upgrade() {
                a.window().set_minimized(true);
                set_visible(false);
            }
        }
    });
    sh.on_win_toggle_maximize({
        let w = w.clone();
        move || {
            if let Some(a) = w.upgrade() {
                let m = !a.window().is_maximized();
                a.window().set_maximized(m);
                a.global::<Shell>().set_maximized(m);
            }
        }
    });
    sh.on_win_close({
        let w = w.clone();
        move || {
            // Close = exit completely: the last window going away ends the event loop and the process.
            if let Some(a) = w.upgrade() {
                let _ = a.hide();
            }
            let _ = slint::quit_event_loop();
        }
    });
    sh.on_win_drag({
        let w = w.clone();
        move || {
            use slint::winit_030::WinitWindowAccessor;
            if let Some(a) = w.upgrade() {
                a.window().with_winit_window(|win| {
                    let _ = win.drag_window();
                });
            }
        }
    });

    // Daemon events
    client.on_event("quit", |_| {
        let _ = slint::quit_event_loop();
    });
    client.on_event("raise", |d| {
        raise();
        if let Some((p, c)) = d.get("page").and_then(Value::as_str).and_then(page_of) {
            navigate(p, c);
        }
    });
    client.on_event("devices", |_| {
        refresh_devices();
        refresh_status();
        refresh_mic();
    });
    // The engine pushes its status (started, stopped, output lost or back): no polling.
    client.on_event("status", |d| {
        ST.with(|s| s.borrow_mut().status = d.clone());
        render();
    });
    client.on_event("headset", |d| {
        let model_changed = ST.with(|s| {
            let mut s = s.borrow_mut();
            let changed = s.headset.get("model") != d.get("model");
            s.headset = d.clone();
            changed
        });
        if model_changed {
            refresh_features();
        }
        render();
    });
    client.on_event("headset-access", |d| {
        ST.with(|s| s.borrow_mut().access = d.get("access").and_then(Value::as_str).unwrap_or("").to_string());
        render();
    });
    client.on_settings(|_| {
        render();
        refresh_status();
        refresh_mic();
        choose_first_page();
    });
    client.on_conn(|up| {
        if let Some(a) = window() {
            a.global::<Shell>().set_conn((if up { "connected" } else { "reconnecting" }).into());
        }
        if up {
            refresh_devices();
            refresh_status();
            refresh_mic();
            let c = Client::get();
            c.call("headset_state", Value::Null, |r| {
                if let Ok(v) = r {
                    ST.with(|s| s.borrow_mut().headset = v);
                    refresh_features();
                }
            });
            c.call("headset_access", Value::Null, |r| {
                if let Ok(v) = r {
                    ST.with(|s| s.borrow_mut().access = v.get("access").and_then(Value::as_str).unwrap_or("").to_string());
                    render();
                }
            });
        }
        render();
    });

    // First page: --page, else decided by choose_first_page() when the first data arrives.
    let (p, c) = launch_page.and_then(page_of).unwrap_or(("mixer", ""));
    sh.set_page(p.into());
    sh.set_channel(if c.is_empty() { "main".into() } else { c.into() });
    render();
}

/// Called by main after every page module is initialised, so their `on_page` handlers hear the first page.
pub fn announce() {
    if let Some(a) = window() {
        let sh = a.global::<Shell>();
        let (p, c) = (sh.get_page().to_string(), sh.get_channel().to_string());
        let hs: Vec<_> = ST.with(|s| s.borrow().pages.clone());
        for h in hs {
            h(&p, &c);
        }
    }
}

fn choose_first_page() {
    let go = ST.with(|s| s.borrow().auto_page && s.borrow().devices_loaded);
    if !go {
        return;
    }
    let c = Client::get();
    if !c.settings_loaded() {
        return;
    }
    let has_outputs = c.settings_get("outputs").and_then(|v| v.as_array().map(|a| !a.is_empty())).unwrap_or(false);
    let source = c.settings_get("source").and_then(|v| v.as_str().map(str::to_string)).filter(|s| !s.is_empty());
    let no_virtual = ST.with(|s| model::find_virtual(&s.borrow().devices).is_none());
    let (page, _) = if no_virtual && source.is_none() { ("setup", "") } else if has_outputs { ("mixer", "") } else { ("devices", "") };
    let cur = window().map(|a| a.global::<Shell>().get_page().to_string()).unwrap_or_default();
    ST.with(|s| s.borrow_mut().auto_page = false);
    if cur != page {
        navigate(page, "");
    }
}

fn raise() {
    use slint::winit_030::WinitWindowAccessor;
    let Some(a) = window() else { return };
    let _ = a.show();
    a.window().set_minimized(false);
    set_visible(true);
    a.window().with_winit_window(|w| {
        w.set_minimized(false);
        w.focus_window();
        w.request_user_attention(Some(slint::winit_030::winit::window::UserAttentionType::Informational));
    });
}

pub fn refresh_devices() {
    Client::get().call("list_outputs", Value::Null, |r| match r {
        Ok(v) => {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.devices = model::parse_devices(&v);
                s.devices_loaded = true;
            });
            render();
            choose_first_page();
        }
        Err(e) => {
            if e != "disconnected" && e != "reconnecting" {
                toast(&format!("Could not list devices: {e}"));
            }
        }
    });
}

pub fn refresh_status() {
    Client::get().call("snapshot", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().status = v.get("status").cloned().unwrap_or(Value::Null));
            render();
        }
    });
}

fn refresh_mic() {
    Client::get().call("mic_snapshot", Value::Null, |r| {
        if let Ok(v) = r {
            ST.with(|s| s.borrow_mut().mic_error = v.get("error").and_then(Value::as_str).map(str::to_string));
            render();
        }
    });
}

fn refresh_features() {
    let has_model = ST.with(|s| s.borrow().headset.get("model").is_some_and(|m| !m.is_null()));
    if !has_model {
        ST.with(|s| s.borrow_mut().features = false);
        render();
        return;
    }
    Client::get().call("headset_features", Value::Null, |r| {
        ST.with(|s| s.borrow_mut().features = matches!(r, Ok(ref v) if !v.is_null()));
        render();
    });
}

/// Rebuilds every Shell property from what is cached. Cheap; called after each change.
pub fn render() {
    let Some(app) = window() else { return };
    let sh = app.global::<Shell>();
    let client = Client::get();
    let settings = client.settings();
    let source = settings.get("source").and_then(Value::as_str).map(str::to_string).filter(|s| !s.is_empty());
    ST.with(|s| {
        let s = s.borrow();
        let channels: Vec<Channel> = model::channels_of(&s.devices, source.as_deref());
        let items: Vec<NavItem> = channels
            .iter()
            .map(|c| {
                let preset = settings.pointer(&format!("/channels/{}/presetName", c.key)).and_then(Value::as_str).unwrap_or("Flat");
                let detail = preset.strip_suffix(" (edited)").map(|p| format!("{p}*")).unwrap_or_else(|| preset.to_string());
                NavItem { key: c.key.as_str().into(), label: c.label.as_str().into(), detail: detail.into(), color: slint::Color::from_argb_encoded(channel_argb(&c.key)) }
            })
            .collect();
        // Keep a model object stable when the list is unchanged (no needless repaint of the sidebar).
        let same = {
            let cur = sh.get_channels();
            cur.row_count() == items.len() && items.iter().enumerate().all(|(i, n)| cur.row_data(i).is_some_and(|o| o.key == n.key && o.label == n.label && o.detail == n.detail))
        };
        if !same {
            sh.set_channels(ModelRc::new(VecModel::from(items)));
        }
        let cur = sh.get_channel().to_string();
        sh.set_channel_label(channels.iter().find(|c| c.key == cur).map(|c| c.label.clone()).unwrap_or_default().into());

        let name_of = |id: &str| -> String {
            let n = s.devices.iter().find(|d| d.id == id).map(|d| d.name.clone()).or_else(|| {
                settings.get("outputs").and_then(Value::as_array).and_then(|a| a.iter().find(|o| o.get("id").and_then(Value::as_str) == Some(id))).and_then(|o| o.get("name").and_then(Value::as_str).map(str::to_string))
            });
            model::short_name(&n.unwrap_or_else(|| "Unknown device".into()))
        };
        let outputs = settings.get("outputs").and_then(Value::as_array).map_or(0, Vec::len);
        let up = client.connected();
        let state = s.status.get("state").and_then(Value::as_str).unwrap_or("stopped");
        let (head, line, st) = if !up {
            ("Reconnecting", "Waiting for the FreeSeries daemon".to_string(), "reconnecting")
        } else {
            match state {
                "running" => ("Playing on", name_of(s.status.get("output").and_then(Value::as_str).unwrap_or("")), "running"),
                "reconnecting" => ("Reconnecting", s.status.get("error").and_then(Value::as_str).unwrap_or("").to_string(), "reconnecting"),
                _ => ("Stopped", if outputs > 0 { "Press Start in Devices" } else { "Pick your outputs to start" }.to_string(), "stopped"),
            }
        };
        sh.set_status_state(st.into());
        sh.set_status_head(head.into());
        sh.set_status_line(line.clone().into());
        let battery = (|| {
            if state != "running" || s.headset.get("online").and_then(Value::as_bool) != Some(true) {
                return None;
            }
            let b = s.headset.get("battery").and_then(Value::as_f64)?;
            let model = s.headset.get("model").and_then(Value::as_str)?;
            line.contains(model.trim_end_matches(" Wireless")).then(|| format!("Battery {} %", (b * 100.0).round() as i64))
        })();
        sh.set_status_battery(battery.unwrap_or_default().into());
        if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
            eprintln!("trace: status {head} | {line} | conn={}", if up { "up" } else { "down" });
        }

        let mic = settings.get("mic").cloned().unwrap_or(Value::Null);
        let mic_on = mic.get("on").and_then(Value::as_bool).unwrap_or(false);
        let cable = model::find_cable_input(&s.devices).is_some();
        let mic_state = if !mic_on { "off" } else if s.mic_error.is_some() { "error" } else { "on" };
        sh.set_mic_detail(if cable { mic_state } else { "" }.into());
        sh.set_mic_alert(if mic_on { s.mic_error.clone().unwrap_or_default() } else { String::new() }.into());
        if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
            eprintln!("trace: mic {} | {}", sh.get_mic_detail(), sh.get_mic_alert());
        }
        sh.set_has_plugins(s.features || matches!(s.access.as_str(), "noPermission" | "readOnly" | "monitor"));
    });
}

fn channel_argb(key: &str) -> u32 {
    match key {
        "main" => 0xffff6a3d,
        "media" => 0xff3dd6ff,
        "chat" => 0xffc3ff3d,
        "mic" => 0xffb48cff,
        _ => 0xfff2f2f2,
    }
}

#[allow(dead_code)]
fn _unused(_: SharedString) {}
