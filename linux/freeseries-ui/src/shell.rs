//! The shell: navigation, the sidebar (channels, status, battery, mic alert, first page), toasts, window buttons,
//! `raise`/`quit`. The daemon computes the sidebar (`ui_shell`, linux/freeseriesd/src/rpc/ui_shell.rs); this file only
//! shows it. Everything is event-driven: the shell asks again when a `devices`/`status`/`headset`/`settings-changed`
//! event or a reconnect says something changed (one request at a time), and never polls. The only timer is the
//! one-shot that hides a toast, and it exists only while a toast is up.
use crate::client::Client;
use crate::{AppWindow, NavItem, Shell};
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

#[derive(Default)]
struct St {
    app: Option<slint::Weak<AppWindow>>,
    /// The daemon's last `ui_shell` answer (channels, status, battery, first page, mic, comparison): the window decides nothing.
    model: Value,
    /// A request is out; a trigger that comes meanwhile sets `again` (one request at a time, no timer).
    in_flight: bool,
    again: bool,
    /// What waits for the next answer (`--page compare` after a `raise`).
    waiting: Vec<Box<dyn FnOnce()>>,
    pages: Vec<Rc<dyn Fn(&str, &str)>>,
    /// The first page is chosen by the daemon once its first answer is in, unless the command line named one.
    auto_page: bool,
    /// `--page compare`: open the channel the comparison runs on once the daemon says which.
    want_compare: bool,
    /// (model, online, battery) of the last `headset` event: the dial moves that event many times a second.
    last_headset: (Value, Value, Value),
}
thread_local! {
    static ST: RefCell<St> = RefCell::new(St::default());
    static TOAST: Timer = Timer::default();
}

/// Maps a `--page` / raise page name to (view, channel). `compare` is the channel page; which channel is the daemon's.
pub fn page_of(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "mixer" => ("mixer", ""),
        "eq" | "channel" | "presets" | "compare" => ("channel", ""),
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
fn reduce_motion() -> bool {
    std::env::var_os("FREESERIES_REDUCE_MOTION").is_some_and(|v| !v.is_empty() && v != "0")
}

fn set_visible(v: bool) {
    let Some(app) = window() else { return };
    let sh = app.global::<Shell>();
    sh.set_shown(v && !reduce_motion());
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
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.auto_page = false;
        s.want_compare = false;
    });
    let hs: Vec<_> = ST.with(|s| s.borrow().pages.clone());
    for h in hs {
        h(page, &ch);
    }
}

fn channel_label(key: &str) -> String {
    ST.with(|s| {
        let s = s.borrow();
        s.model.get("channels").and_then(Value::as_array).and_then(|a| a.iter().find(|c| c["key"] == key)).and_then(|c| c["label"].as_str()).unwrap_or("").to_string()
    })
}

pub fn init(app: &AppWindow, client: &Client, launch_page: Option<&str>) {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        s.app = Some(app.as_weak());
        s.model = Value::Null;
        s.auto_page = launch_page.and_then(page_of).is_none() || launch_page == Some("compare");
        s.want_compare = launch_page == Some("compare");
    });
    let sh = app.global::<Shell>();
    sh.set_shown(!reduce_motion());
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
            // Close = exit completely (the daemon keeps the audio running): the last window going away ends the
            // event loop and the process.
            if let Some(a) = w.upgrade() {
                let _ = a.hide();
            }
            let _ = slint::quit_event_loop();
        }
    });

    // Daemon events: each only says "ask again" (the daemon computes what the sidebar shows).
    client.on_event("quit", |_| {
        let _ = slint::quit_event_loop();
    });
    client.on_event("raise", |d| {
        let token = d.get("token").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string);
        raise(token.as_deref());
        match d.get("page").and_then(Value::as_str) {
            Some("compare") => open_compare(),
            Some(name) => {
                if let Some((p, c)) = page_of(name) {
                    navigate(p, c);
                }
            }
            None => {}
        }
    });
    client.on_event("devices", |_| refresh());
    // The engine pushes its status (started, stopped, output lost or back): no polling.
    client.on_event("status", |_| refresh());
    client.on_event("headset", |d| {
        let now = (d.get("model").cloned().unwrap_or(Value::Null), d.get("online").cloned().unwrap_or(Value::Null), d.get("battery").cloned().unwrap_or(Value::Null));
        if ST.with(|s| std::mem::replace(&mut s.borrow_mut().last_headset, now.clone())) != now {
            refresh();
        }
    });
    client.on_event("headset-access", |_| refresh());
    client.on_settings(|changed| {
        // Only what the sidebar shows asks again: not every volume drag.
        let relevant = match changed.as_object() {
            Some(o) => o.contains_key("source") || o.contains_key("outputs") || o.contains_key("mic") || (o.contains_key("channels") && details_changed()),
            None => true,
        };
        if relevant {
            refresh();
        }
    });
    client.on_conn(|up| {
        if let Some(a) = window() {
            a.global::<Shell>().set_conn((if up { "connected" } else { "reconnecting" }).into());
        }
        if up {
            refresh();
        }
        render();
    });

    // First page: --page, else the daemon's rule when its first answer arrives.
    let (p, c) = launch_page.filter(|p| *p != "compare").and_then(page_of).unwrap_or(("mixer", ""));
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

/// Does any channel's preset name (the sidebar's detail) differ from what the last `ui_shell` answer showed?
fn details_changed() -> bool {
    let settings = Client::get().settings();
    ST.with(|s| {
        let s = s.borrow();
        s.model.get("channels").and_then(Value::as_array).is_none_or(|a| a.iter().any(|c| detail_of(&settings, c["key"].as_str().unwrap_or("")) != c["detail"].as_str().unwrap_or("")))
    })
}
fn detail_of(settings: &Value, key: &str) -> String {
    let name = settings.get("channels").and_then(|c| c.get(key)).and_then(|c| c.get("presetName")).and_then(Value::as_str).unwrap_or("Flat");
    name.strip_suffix(" (edited)").map(|p| format!("{p}*")).unwrap_or_else(|| name.to_string())
}

/// Asks the daemon for the shell view model (one request at a time; a trigger meanwhile asks once more after it).
pub fn refresh() {
    refresh_then(|| {});
}

fn refresh_then(then: impl FnOnce() + 'static) {
    let mine = ST.with(|s| {
        let mut s = s.borrow_mut();
        s.waiting.push(Box::new(then));
        if s.in_flight {
            s.again = true;
            return None;
        }
        s.in_flight = true;
        Some(std::mem::take(&mut s.waiting))
    });
    let Some(mine) = mine else { return };
    Client::get().call("ui_shell", Value::Null, move |r| {
        let again = ST.with(|s| {
            let mut s = s.borrow_mut();
            s.in_flight = false;
            std::mem::take(&mut s.again)
        });
        match r {
            Ok(v) => {
                ST.with(|s| s.borrow_mut().model = v);
                apply();
            }
            Err(e) => {
                if e != "disconnected" && e != "reconnecting" {
                    toast(&format!("Could not read the daemon: {e}"));
                }
            }
        }
        for t in mine {
            t();
        }
        if again {
            refresh();
        }
    });
}

pub fn refresh_devices() {
    refresh();
}
pub fn refresh_status() {
    refresh();
}

/// `--page compare` / raise: the channel page of the channel the running comparison plays on.
fn open_compare() {
    refresh_then(|| {
        let ch = ST.with(|s| s.borrow().model.get("compareChannel").and_then(Value::as_str).map(str::to_string));
        if let Some(ch) = ch {
            navigate("channel", &ch);
        }
    });
}

/// A fresh answer is in: render it, then do what waited for it (the first page, `--page compare`).
fn apply() {
    render();
    let (auto, compare, first) = ST.with(|s| {
        let s = s.borrow();
        (s.auto_page, s.want_compare, s.model.get("firstPage").and_then(Value::as_str).unwrap_or("mixer").to_string())
    });
    let Some(app) = window() else { return };
    let cmp_ch = ST.with(|s| s.borrow().model.get("compareChannel").and_then(Value::as_str).map(str::to_string));
    if let (true, Some(ch)) = (compare, cmp_ch.as_deref()) {
        navigate("channel", ch);
    } else if auto {
        ST.with(|s| s.borrow_mut().want_compare = false);
        ST.with(|s| s.borrow_mut().auto_page = false);
        if app.global::<Shell>().get_page() != first.as_str() {
            navigate(&first, "");
        }
    }
}

fn raise(token: Option<&str>) {
    use slint::winit_030::WinitWindowAccessor;
    let Some(a) = window() else { return };
    let _ = a.show();
    a.window().set_minimized(false);
    set_visible(true);
    a.window().with_winit_window(|w| {
        w.set_minimized(false);
        // Wayland: an XDG activation token (from the launcher that started the second copy) is what lets the
        // compositor give focus; without one, ask for attention (the task bar entry flashes).
        if !token.is_some_and(|t| crate::activation::activate(w, t)) {
            w.focus_window();
            w.request_user_attention(Some(slint::winit_030::winit::window::UserAttentionType::Informational));
        }
    });
}

/// Rebuilds every Shell property from the cached answer. Cheap; called after each change.
pub fn render() {
    let Some(app) = window() else { return };
    let sh = app.global::<Shell>();
    let up = Client::get().connected();
    ST.with(|s| {
        let s = s.borrow();
        let m = &s.model;
        let items: Vec<NavItem> = m
            .get("channels")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|c| {
                        let key = c["key"].as_str().unwrap_or("");
                        NavItem { key: key.into(), label: c["label"].as_str().unwrap_or("").into(), detail: c["detail"].as_str().unwrap_or("").into(), color: slint::Color::from_argb_encoded(channel_argb(key)) }
                    })
                    .collect()
            })
            .unwrap_or_default();
        // Keep a model object stable when the list is unchanged (no needless repaint of the sidebar).
        let same = {
            let cur = sh.get_channels();
            cur.row_count() == items.len() && items.iter().enumerate().all(|(i, n)| cur.row_data(i).is_some_and(|o| o.key == n.key && o.label == n.label && o.detail == n.detail))
        };
        if !same {
            sh.set_channels(ModelRc::new(VecModel::from(items)));
        }
        let cur = sh.get_channel().to_string();
        sh.set_channel_label(m.get("channels").and_then(Value::as_array).and_then(|a| a.iter().find(|c| c["key"] == cur.as_str())).and_then(|c| c["label"].as_str()).unwrap_or("").into());
        if m.get("instance").and_then(Value::as_str) == Some("dev") {
            sh.set_dev(true);
        }

        let st = &m["status"];
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        let (state, head, line, battery) = if !up {
            ("reconnecting".to_string(), "Reconnecting".to_string(), "Waiting for the FreeSeries daemon".to_string(), String::new())
        } else if st.is_null() {
            ("stopped".to_string(), "Stopped".to_string(), String::new(), String::new())
        } else {
            (text(&st["state"]), text(&st["head"]), text(&st["line"]), text(&st["battery"]))
        };
        sh.set_status_state(state.as_str().into());
        sh.set_status_head(head.as_str().into());
        sh.set_status_line(line.as_str().into());
        sh.set_status_battery(battery.as_str().into());
        if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
            eprintln!("trace: status {head} | {line} | conn={}", if up { "up" } else { "down" });
        }
        sh.set_mic_detail(text(&m["micDetail"]).as_str().into());
        sh.set_mic_alert(text(&m["micAlert"]).as_str().into());
        if std::env::var_os("FREESERIES_UI_TRACE").is_some() {
            eprintln!("trace: mic {} | {}", sh.get_mic_detail(), sh.get_mic_alert());
        }
        sh.set_has_plugins(m["hasPlugins"].as_bool().unwrap_or(false));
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
