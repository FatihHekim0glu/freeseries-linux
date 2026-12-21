//! Settings and Log pages (views.tsx Settings / Log). The daemon owns hotkeys, the agent endpoint and autostart:
//! this file only patches the settings and shows what the daemon reports (hotkeys_state, agent_status, about).
use std::cell::RefCell;
use std::rc::Rc;

use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::client::Client;
use crate::shell;
use crate::{AppWindow, LogLine, SettingsState};

const CLOSE_HINT: &str = "Closing the window only closes this screen. The FreeSeries service keeps running in the background and your audio keeps playing. Use the tray icon to switch the output, the sound preset, the EQ or the mic without opening the window. To stop it completely, choose Quit there.";
const MAX_LOG: usize = 500;

thread_local! {
    static LOG: Rc<VecModel<LogLine>> = Rc::new(VecModel::default());
    static SUBSCRIBED: RefCell<bool> = const { RefCell::new(false) };
}

fn clock() -> String {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
    }
}

fn problems(app: &AppWindow) {
    let n = LOG.with(|l| l.iter().filter(|e| e.level != "info").count());
    app.global::<SettingsState>().set_problems(n as i32);
}

fn apply_hotkeys(app: &AppWindow, state: &Value) {
    let s = app.global::<SettingsState>();
    let trig = |id: &str| -> String {
        state["bound"].as_array().and_then(|a| a.iter().find(|b| b["id"] == id)).and_then(|b| b["trigger"].as_str()).unwrap_or("").to_string()
    };
    s.set_hotkeys_known(true);
    s.set_hk_next(trig("next-sound").into());
    s.set_hk_prev(trig("previous-sound").into());
    s.set_hk_bypass(trig("bypass").into());
    s.set_hk_hint(state["hint"].as_str().unwrap_or("").into());
}

/// The daemon's `agent_connect` / `agent_enable` answer: `{on, url, token, connect}`.
fn apply_agent(app: &AppWindow, v: &Value) {
    let s = app.global::<SettingsState>();
    s.set_agent_on(v["on"].as_bool().unwrap_or(false));
    s.set_agent_url(v["url"].as_str().unwrap_or("").into());
    s.set_agent_token(v["token"].as_str().unwrap_or("").into());
    s.set_connect_cmd(v["connect"].as_str().unwrap_or("").into());
}

fn read_agent(w: &slint::Weak<AppWindow>) {
    let w = w.clone();
    Client::get().call("agent_connect", json!({}), move |r| {
        if let (Ok(v), Some(app)) = (r, w.upgrade()) {
            apply_agent(&app, &v);
        }
    });
}

thread_local! {
    static SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn subscribe() {
    let c = Client::get();
    if c.connected() && !SUBSCRIBED.with(|x| x.replace(true)) {
        c.call("log_subscribe", json!({}), |_| {});
    }
}

fn refresh(w: &slint::Weak<AppWindow>, settings: bool) {
    let c = Client::get();
    if !c.connected() {
        return;
    }
    subscribe();
    if !settings {
        return;
    }
    if let Some(app) = w.upgrade() {
        app.global::<SettingsState>().set_startup_error("".into());
    }
    let ww = w.clone();
    c.call("starts_with_windows", json!({}), move |r| {
        if let Some(app) = ww.upgrade() {
            let s = app.global::<SettingsState>();
            match r {
                Ok(v) => s.set_starts_on_login(v.as_bool().unwrap_or(false)),
                Err(e) if e == "disconnected" || e == "reconnecting" => {}
                Err(e) => s.set_startup_error(e.into()),
            }
        }
    });
    let ww = w.clone();
    c.call("hotkeys_state", json!({}), move |r| {
        if let (Ok(v), Some(app)) = (r, ww.upgrade()) {
            if v.is_object() {
                apply_hotkeys(&app, &v);
            }
        }
    });
    read_agent(w);
    let ww = w.clone();
    c.call("agent_status", json!({}), move |r| {
        if let (Ok(v), Some(app)) = (r, ww.upgrade()) {
            app.global::<SettingsState>().set_agent_error(v["error"].as_str().unwrap_or("").into());
        }
    });
    if w.upgrade().is_some_and(|a| a.global::<SettingsState>().get_version().is_empty()) {
        let ww = w.clone();
        c.call("about", json!({}), move |r| {
            if let (Ok(v), Some(app)) = (r, ww.upgrade()) {
                let dev = if v["dev"].as_bool().unwrap_or(false) { ", development build" } else { "" };
                let t = format!("{} ({}){}", v["version"].as_str().unwrap_or(""), v["commit"].as_str().unwrap_or(""), dev);
                app.global::<SettingsState>().set_version(t.into());
            }
        });
    }
}

pub fn init(app: &AppWindow, client: &Client) {
    let s = app.global::<SettingsState>();
    s.set_close_hint(CLOSE_HINT.into());
    s.set_log(ModelRc::from(LOG.with(|l| l.clone())));
    let weak = app.as_weak();

    // Settings the daemon holds: hotkeys, agent, agentToken (also changed by the tray or an agent).
    {
        let w = weak.clone();
        client.on_settings(move |changed| {
            let Some(app) = w.upgrade() else { return };
            let s = app.global::<SettingsState>();
            let c = Client::get();
            if changed.get("hotkeys").is_some() {
                s.set_hotkeys_on(c.settings_get("hotkeys").and_then(|v| v.as_bool()).unwrap_or(true));
            }
            // The tray or an agent can change these: the daemon owns the token, ask it again.
            if (changed.get("agent").is_some() || changed.get("agentToken").is_some()) && SHOWN.with(|x| x.get()) {
                read_agent(&w);
            }
        });
    }
    // Hotkeys bound by the desktop and the agent endpoint's state arrive as events; fetched when the page is first shown.
    {
        let w = weak.clone();
        client.on_event("hotkeys", move |d| {
            if let Some(app) = w.upgrade() {
                apply_hotkeys(&app, d);
            }
        });
        let w = weak.clone();
        client.on_event("agent", move |d| {
            if let Some(app) = w.upgrade() {
                app.global::<SettingsState>().set_agent_error(d["error"].as_str().unwrap_or("").into());
                read_agent(&app.as_weak());
            }
        });
        let w = weak.clone();
        client.on_event("log", move |d| {
            let (level, text) = match d {
                Value::String(m) => ("info".to_string(), m.clone()),
                _ => (d["level"].as_str().unwrap_or("info").to_string(), d["message"].as_str().unwrap_or("").to_string()),
            };
            LOG.with(|l| {
                if l.row_count() >= MAX_LOG {
                    l.remove(0);
                }
                l.push(LogLine { time: clock().into(), level: level.into(), text: text.into() });
            });
            if let Some(app) = w.upgrade() {
                problems(&app);
            }
        });
    }

    // Read the daemon-side state when the page appears or the link comes back (nothing while it is closed).
    {
        let w = weak.clone();
        shell::on_page(move |page, _| {
            let shown = page == "settings" || page == "log";
            SHOWN.with(|x| x.set(page == "settings"));
            if shown {
                refresh(&w, page == "settings");
            }
        });
        let w = weak.clone();
        client.on_conn(move |up| {
            // The daemon forgets log subscribers when the link drops: resubscribe on every (re)connect.
            SUBSCRIBED.with(|x| *x.borrow_mut() = false);
            if up {
                LOG.with(|l| l.clear());
                subscribe();
                if SHOWN.with(|x| x.get()) {
                    refresh(&w, true);
                }
            }
        });
    }

    // Callbacks
    {
        // The switch is two-way bound and has already flipped: put it back and flip it for good only when the daemon says yes.
        let w = weak.clone();
        s.on_set_startup(move |on| {
            let Some(app) = w.upgrade() else { return };
            let st = app.global::<SettingsState>();
            st.set_startup_error("".into());
            st.set_starts_on_login(!on);
            let ww = w.clone();
            Client::get().call("set_starts_with_windows", json!({ "enabled": on }), move |r| {
                if let Some(app) = ww.upgrade() {
                    let st = app.global::<SettingsState>();
                    match r {
                        Ok(_) => st.set_starts_on_login(on),
                        Err(e) => st.set_startup_error(e.into()),
                    }
                }
            });
        });
    }
    {
        let w = weak.clone();
        s.on_set_hotkeys(move |on| {
            if let Some(app) = w.upgrade() {
                app.global::<SettingsState>().set_hotkeys_on(on);
            }
            Client::get().patch(json!({ "hotkeys": on }));
        });
    }
    {
        // Same as the startup switch: the daemon makes the token and answers; the switch moves on its answer.
        let w = weak.clone();
        s.on_set_agent(move |on| {
            let Some(app) = w.upgrade() else { return };
            let st = app.global::<SettingsState>();
            st.set_agent_error("".into());
            st.set_agent_on(!on);
            let ww = w.clone();
            Client::get().call("agent_enable", json!({ "enabled": on }), move |r| {
                if let Some(app) = ww.upgrade() {
                    match r {
                        Ok(v) => apply_agent(&app, &v),
                        Err(e) => app.global::<SettingsState>().set_agent_error(e.into()),
                    }
                }
            });
        });
    }
    s.on_open_setup(|| shell::navigate("setup", ""));
    s.on_open_log(|| shell::navigate("log", ""));
    s.on_back_to_settings(|| shell::navigate("settings", ""));
    s.on_open_log_folder(|| {
        Client::get().call("open_log_folder", json!({}), |r| {
            if let Err(e) = r {
                shell::toast(&e);
            }
        });
    });
}
