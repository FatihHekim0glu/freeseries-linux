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

fn token() -> Option<String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).ok()?;
    Some(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn problems(app: &AppWindow) {
    let n = LOG.with(|l| l.iter().filter(|e| e.level != "info").count());
    app.global::<SettingsState>().set_problems(n as i32);
}

fn connect(url: &str, token: &str) -> String {
    if url.is_empty() || token.is_empty() {
        String::new()
    } else {
        format!("claude mcp add --transport http freeseries {url} --header \"Authorization: Bearer {token}\"")
    }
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

fn apply_agent(app: &AppWindow, state: &Value, token: &str) {
    let s = app.global::<SettingsState>();
    let url = state["url"].as_str().unwrap_or("");
    s.set_agent_url(url.into());
    s.set_agent_error(state["error"].as_str().unwrap_or("").into());
    s.set_connect_cmd(connect(url, token).into());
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
    let ww = w.clone();
    c.call("agent_status", json!({}), move |r| {
        if let (Ok(v), Some(app)) = (r, ww.upgrade()) {
            let tok = app.global::<SettingsState>().get_agent_token().to_string();
            apply_agent(&app, &v, &tok);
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
            if changed.get("agent").is_some() {
                s.set_agent_on(c.settings_get("agent").and_then(|v| v.as_bool()).unwrap_or(false));
            }
            if changed.get("agentToken").is_some() {
                let tok = c.settings_get("agentToken").and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                s.set_agent_token(tok.as_str().into());
                let url = s.get_agent_url();
                s.set_connect_cmd(connect(&url, &tok).into());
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
                let tok = app.global::<SettingsState>().get_agent_token().to_string();
                apply_agent(&app, d, &tok);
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
        let w = weak.clone();
        s.on_set_startup(move |on| {
            let Some(app) = w.upgrade() else { return };
            let st = app.global::<SettingsState>();
            st.set_startup_error("".into());
            let ww = w.clone();
            Client::get().call("set_starts_with_windows", json!({ "enabled": on }), move |r| {
                if let (Err(e), Some(app)) = (r, ww.upgrade()) {
                    let st = app.global::<SettingsState>();
                    st.set_starts_on_login(!on); // the switch is two-way bound: roll it back
                    st.set_startup_error(e.into());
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
        let w = weak.clone();
        s.on_set_agent(move |on| {
            let c = Client::get();
            let mut p = json!({ "agent": on });
            let have = c.settings_get("agentToken").and_then(|v| v.as_str().map(|t| !t.is_empty())).unwrap_or(false);
            if on && !have {
                match token() {
                    Some(t) => p["agentToken"] = json!(t),
                    None => {
                        if let Some(app) = w.upgrade() {
                            app.global::<SettingsState>().set_agent_on(false);
                        }
                        shell::toast("Could not create a secure agent token");
                        return;
                    }
                }
            }
            if let Some(app) = w.upgrade() {
                // patch() does not run the settings handlers locally: mirror it here.
                let st = app.global::<SettingsState>();
                st.set_agent_error("".into());
                st.set_agent_on(on);
                let tok = p["agentToken"].as_str().map(str::to_string).or_else(|| c.settings_get("agentToken").and_then(|v| v.as_str().map(str::to_string))).unwrap_or_default();
                st.set_agent_token(tok.as_str().into());
                st.set_connect_cmd(connect(&st.get_agent_url(), &tok).into());
            }
            c.patch(p);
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
