//! Blind A/B (package S7): the daemon holds the comparison (`begin_comparison`, `update_comparison`,
//! `finish_comparison`, event `comparison`); this page shows it in place of the channel's editor
//! (`Shell.comparing`) and sends the clicks. Nothing runs while no test does: no timer, no poll.
use std::cell::RefCell;

use serde_json::{Value, json};
use slint::{ComponentHandle, Weak};

use crate::client::Client;
use crate::shell;
use crate::{AppWindow, CompareState, Shell, Theme};

thread_local! {
    /// The channel of the comparison being shown.
    static CUR: RefCell<Option<String>> = const { RefCell::new(None) };
}

fn turned(db: f64) -> String {
    if db < -0.05 { format!("turned down {:.1} dB to match", -db) } else { "at its own level".into() }
}

fn clear(w: &Weak<AppWindow>) {
    CUR.with(|c| *c.borrow_mut() = None);
    if let Some(app) = w.upgrade() {
        app.global::<Shell>().set_comparing(false);
    }
}

/// Shows the comparison `v` (the daemon's `compare_state`: the comparison plus `matchDb` and `audioRunning`; `null`: none).
fn apply(w: &Weak<AppWindow>, v: &Value) {
    let Some(app) = w.upgrade() else { return };
    if v.is_null() {
        clear(w);
        return;
    }
    let ch = v["channel"].as_str().unwrap_or("main").to_string();
    CUR.with(|c| *c.borrow_mut() = Some(ch.clone()));
    let st = app.global::<CompareState>();
    let name = |i: usize| v["presets"][i]["name"].as_str().unwrap_or("").to_string();
    st.set_name0(name(0).into());
    st.set_name1(name(1).into());
    st.set_playing(v["playing"].as_i64().unwrap_or(0).clamp(0, 1) as i32);
    let revealed = v["revealed"].as_bool().unwrap_or(false);
    st.set_revealed(revealed);
    if let Some(m) = v["matchDb"].as_array().filter(|m| m.len() == 2) {
        st.set_detail0(turned(m[0].as_f64().unwrap_or(0.0)).into());
        st.set_detail1(turned(m[1].as_f64().unwrap_or(0.0)).into());
    }
    st.set_audio_running(v["audioRunning"].as_bool().unwrap_or(true));
    st.set_accent(app.global::<Theme>().invoke_channel_color(ch.as_str().into()));
    st.set_error("".into());
    let sh = app.global::<Shell>();
    sh.set_comparing(true);
    let moved = sh.get_page() != "channel" || sh.get_channel() != ch;
    drop(sh);
    drop(st);
    if moved {
        shell::navigate("channel", &ch);
    }
}

/// Asks the daemon for the comparison (answer: `compare_state`). Called when the link comes up and on the events that
/// change what a shown test displays (Loud and audio state: `settings-changed`, `devices`); never on a timer.
fn fetch(w: &Weak<AppWindow>, c: &Client) {
    let w2 = w.clone();
    c.call("compare_state", Value::Null, move |r| {
        if let Ok(v) = r {
            apply(&w2, &v);
        }
    });
}

fn finish(w: &Weak<AppWindow>, c: &Client, keep: Option<i32>) {
    let w2 = w.clone();
    c.call("finish_comparison", json!({ "keep": keep }), move |r| match r {
        Ok(_) => clear(&w2),
        Err(e) => shell::toast(&format!("Could not end the test: {e}")),
    });
}

pub fn init(app: &AppWindow, client: &Client) {
    let w = app.as_weak();
    let st = app.global::<CompareState>();

    let (w2, c) = (w.clone(), client.clone());
    st.on_play(move |i| {
        if let Some(app) = w2.upgrade() {
            app.global::<CompareState>().set_playing(i);
        }
        c.fire("update_comparison", json!({ "playing": i }));
    });
    let (w2, c) = (w.clone(), client.clone());
    st.on_swap(move || {
        let Some(app) = w2.upgrade() else { return };
        let st = app.global::<CompareState>();
        let next = 1 - st.get_playing();
        st.set_playing(next);
        c.fire("update_comparison", json!({ "playing": next }));
    });
    let (w2, c) = (w.clone(), client.clone());
    st.on_reveal(move || {
        let _ = &w2;
        c.fire("update_comparison", json!({ "revealed": true }));
    });
    let (w2, c) = (w.clone(), client.clone());
    st.on_end(move |keep| finish(&w2, &c, (keep >= 0).then_some(keep)));

    // The daemon says what runs: event `compare` carries the comparison after every change, so a test the agent
    // started shows up here and one that ended goes away. A window opened (or reconnected) while a test runs resumes it.
    let w2 = w.clone();
    client.on_event("compare", move |v| apply(&w2, v));
    let (w2, c) = (w.clone(), client.clone());
    client.on_conn(move |up| {
        if up {
            fetch(&w2, &c);
        }
    });
    fetch(&w, client);
    let live = |w: &Weak<AppWindow>, c: &Client| {
        if CUR.with(|c| c.borrow().is_some()) {
            fetch(w, c);
        }
    };
    let (w2, c) = (w.clone(), client.clone());
    client.on_settings(move |_| live(&w2, &c));
    let (w2, c) = (w.clone(), client.clone());
    client.on_event("devices", move |_| live(&w2, &c));

    // Leaving the channel (another page or another channel) ends the test and puts the sound back.
    let (w2, c) = (w.clone(), client.clone());
    shell::on_page(move |view, channel| {
        let Some(cur) = CUR.with(|c| c.borrow().clone()) else { return };
        if view != "channel" || channel != cur {
            c.fire("finish_comparison", json!({ "keep": null }));
            clear(&w2);
        }
    });

    #[cfg(feature = "shot")]
    script(app);
}

/// Test rig (feature `shot`): FREESERIES_UI_CMP_SCRIPT="swap,reveal,keep1,..." presses those buttons, one per 400 ms.
#[cfg(feature = "shot")]
fn script(app: &AppWindow) {
    let Ok(list) = std::env::var("FREESERIES_UI_CMP_SCRIPT") else { return };
    let w = app.as_weak();
    let steps: Vec<String> = list.split(',').map(str::to_string).collect();
    let i = std::cell::Cell::new(0usize);
    let t = Box::leak(Box::new(slint::Timer::default()));
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(400), move || {
        let (Some(app), Some(step)) = (w.upgrade(), steps.get(i.get())) else { return };
        if !app.global::<Shell>().get_comparing() {
            return;
        }
        i.set(i.get() + 1);
        let st = app.global::<CompareState>();
        match step.as_str() {
            "swap" => st.invoke_swap(),
            "reveal" => st.invoke_reveal(),
            "play0" => st.invoke_play(0),
            "play1" => st.invoke_play(1),
            "keep0" => st.invoke_end(0),
            "keep1" => st.invoke_end(1),
            _ => st.invoke_end(-1),
        }
    });
}
