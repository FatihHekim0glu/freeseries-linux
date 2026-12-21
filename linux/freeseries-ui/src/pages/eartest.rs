//! Ear test (package S7). The staircase, the tone and the preset come from the daemon (`ui_ear_begin`,
//! `ui_ear_answer`, `ui_ear_stop`, src/rpc/ui_s7.rs), which also drops the tone if this window goes away.
//! The window shows the state, sends the three answers (buttons or keys 1 2 3) and stores the result in the
//! output (`outputs[].earTest`) and the library, as App.tsx does. Nothing runs while the page is idle.
use std::cell::RefCell;

use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::client::Client;
use crate::shell;
use crate::{AppWindow, EarRow, EarTestState};

#[derive(Default)]
struct St {
    /// The ear test page is the visible view.
    shown: bool,
    running: bool,
    /// The rows shown come from a run finished in this visit ("What it found", not "Last run").
    fresh: bool,
}
thread_local! { static ST: RefCell<St> = RefCell::new(St::default()); }

/// `formatHz`: 63 Hz ... 2 kHz, 6.3 kHz, 10 kHz.
fn format_hz(hz: f64) -> String {
    if hz >= 1000.0 {
        let mut s = format!("{:.*}", if hz >= 10000.0 { 1 } else { 2 }, hz / 1000.0);
        if s.contains('.') {
            s = s.trim_end_matches('0').trim_end_matches('.').to_string();
        }
        format!("{s} kHz")
    } else {
        format!("{} Hz", hz.round())
    }
}

fn words(dev: f64, limited: bool) -> String {
    if limited {
        if dev > 0.0 { "very weak: never matched" } else { "very strong: never matched" }.into()
    } else if dev.abs() < 1.0 {
        "as expected".into()
    } else {
        format!("{:.1} dB {}", dev.abs(), if dev > 0.0 { "weak" } else { "strong" })
    }
}

fn rows_of(points: &[Value]) -> ModelRc<EarRow> {
    let rows: Vec<EarRow> = points
        .iter()
        .map(|p| {
            let (hz, dev, limited) = (p["hz"].as_f64().unwrap_or(0.0), p["deviationDb"].as_f64().unwrap_or(0.0), p["limited"].as_bool().unwrap_or(false));
            EarRow { freq: format_hz(hz).into(), words: words(dev, limited).into(), strong: dev.abs() >= 3.0 || limited }
        })
        .collect();
    ModelRc::new(VecModel::from(rows))
}

/// Shows the idle page from the daemon's `EarState` (`ear_state`, event `ear`): which output is tested, whether
/// audio plays on it, the correction that stays on and the last stored run.
fn apply_idle(w: &Weak<AppWindow>, v: &Value) {
    let Some(app) = w.upgrade() else { return };
    if !ST.with(|s| s.borrow().shown) || ST.with(|s| s.borrow().running) {
        return;
    }
    let st = app.global::<EarTestState>();
    let Some(device) = v["outputName"].as_str() else {
        st.set_playing(false);
        st.set_device("".into());
        st.set_error("".into());
        st.set_rows(rows_of(&[]));
        return;
    };
    st.set_error("".into());
    st.set_playing(v["canRun"].as_bool().unwrap_or(false));
    st.set_device(device.into());
    st.set_correction(v["correctionName"].as_str().unwrap_or("").into());
    let last = v["last"]["points"].as_array().cloned().unwrap_or_default();
    st.set_rows(rows_of(&last));
    let title = if ST.with(|s| s.borrow().fresh) { "What it found".to_string() } else { format!("Last run, {}", v["last"]["date"].as_str().unwrap_or("")) };
    st.set_found_title(title.into());
}

/// Reads the idle state from the daemon (page shown, link up, settings or devices changed; never on a timer).
fn refresh(w: &Weak<AppWindow>, c: &Client) {
    if !ST.with(|s| s.borrow().shown) || ST.with(|s| s.borrow().running) {
        return;
    }
    let w2 = w.clone();
    c.call("ear_state", Value::Null, move |r| {
        if let Ok(v) = r {
            apply_idle(&w2, &v);
        }
    });
}

fn show_band(st: &EarTestState<'_>, v: &Value) {
    let band = v["band"].as_i64().unwrap_or(0) as i32;
    st.set_band(band);
    st.set_bands(v["bands"].as_i64().unwrap_or(8) as i32);
    st.set_freq(format_hz(v["hz"].as_f64().unwrap_or(0.0)).into());
}

fn stop(w: &Weak<AppWindow>, c: &Client) {
    let was = ST.with(|s| std::mem::replace(&mut s.borrow_mut().running, false));
    if was {
        c.fire("ear_stop", Value::Null);
    }
    if let Some(app) = w.upgrade() {
        app.global::<EarTestState>().set_running(false);
    }
}

pub fn init(app: &AppWindow, client: &Client) {
    let w = app.as_weak();
    let st = app.global::<EarTestState>();

    let (w2, c) = (w.clone(), client.clone());
    st.on_start(move || {
        let w3 = w2.clone();
        c.call("ear_begin", Value::Null, move |r| {
            let Some(app) = w3.upgrade() else { return };
            match r {
                Ok(v) => {
                    ST.with(|s| s.borrow_mut().running = true);
                    let st = app.global::<EarTestState>();
                    st.set_error("".into());
                    st.set_saved(false);
                    show_band(&st, &v);
                    st.set_running(true);
                }
                Err(e) => app.global::<EarTestState>().set_error(format!("Could not start the test: {e}").into()),
            }
        });
    });

    let (w2, c) = (w.clone(), client.clone());
    st.on_stop(move || {
        stop(&w2, &c);
        ST.with(|s| s.borrow_mut().fresh = false);   // a stopped run shows the last stored one, as "Last run, <date>"
        refresh(&w2, &c);
    });

    let (w2, c) = (w.clone(), client.clone());
    st.on_answer(move |heard| {
        if !ST.with(|s| s.borrow().running) {
            return;
        }
        let w3 = w2.clone();
        c.call("ear_answer", json!({ "heard": heard.as_str() }), move |r| {
            let Some(app) = w3.upgrade() else { return };
            if !ST.with(|s| s.borrow().running) {
                return;
            }
            let st = app.global::<EarTestState>();
            match r {
                Err(e) => {
                    ST.with(|s| s.borrow_mut().running = false);
                    st.set_running(false);
                    st.set_error(e.into());
                }
                Ok(v) if v["finished"] == true => {
                    // The daemon stored the result on the output (`earTest`); the rows come from it.
                    let points = v["points"].as_array().cloned().unwrap_or_default();
                    ST.with(|s| s.borrow_mut().running = false);
                    st.set_running(false);
                    st.set_rows(rows_of(&points));
                    ST.with(|s| s.borrow_mut().fresh = true);
                    st.set_found_title("What it found".into());
                }
                Ok(v) => show_band(&st, &v),
            }
        });
    });

    let (w2, c) = (w.clone(), client.clone());
    st.on_save(move || {
        let w3 = w2.clone();
        c.call("ear_save", Value::Null, move |r| {
            let Some(app) = w3.upgrade() else { return };
            let st = app.global::<EarTestState>();
            match r {
                Ok(v) => {
                    st.set_saved(true);
                    st.set_saved_name(v["name"].as_str().unwrap_or("").into());
                }
                Err(e) => st.set_error(format!("Could not save: {e}").into()),
            }
        });
    });

    st.on_back(|| shell::navigate("devices", ""));

    let (w2, c) = (w.clone(), client.clone());
    shell::on_page(move |view, _| {
        let now = view == "ear";
        let was = ST.with(|s| std::mem::replace(&mut s.borrow_mut().shown, now));
        if was && !now {
            stop(&w2, &c);
        }
        if now && !was {
            if let Some(app) = w2.upgrade() {
                let st = app.global::<EarTestState>();
                st.set_saved(false);
                st.set_running(false);
                st.set_content_y(0.0);
            }
            ST.with(|s| s.borrow_mut().fresh = false);
            refresh(&w2, &c);
        }
    });
    // The shell may have opened this page (`--page ear`) before this module registered.
    if app.global::<crate::Shell>().get_page() == "ear" {
        ST.with(|s| s.borrow_mut().shown = true);
    }
    // A dropped link ends the run (the daemon clears the tone itself); a new one reads the output again.
    let (w2, c) = (w.clone(), client.clone());
    client.on_conn(move |up| {
        if !up {
            ST.with(|s| s.borrow_mut().running = false);
            if let Some(app) = w2.upgrade() {
                app.global::<EarTestState>().set_running(false);
            }
        } else {
            refresh(&w2, &c);
        }
    });
    let (w2, c) = (w.clone(), client.clone());
    client.on_settings(move |_| refresh(&w2, &c));
    let (w2, c) = (w.clone(), client.clone());
    client.on_event("devices", move |_| refresh(&w2, &c));
    let w2 = w.clone();
    client.on_event("ear", move |v| apply_idle(&w2, v));

    #[cfg(feature = "shot")]
    script(app);
}

/// Test rig (feature `shot`): FREESERIES_UI_EAR_SCRIPT="start,same,louder,..." presses those buttons, one per 400 ms.
#[cfg(feature = "shot")]
fn script(app: &AppWindow) {
    let Ok(list) = std::env::var("FREESERIES_UI_EAR_SCRIPT") else { return };
    let w = app.as_weak();
    let steps: Vec<String> = list.split(',').map(str::to_string).collect();
    let i = std::cell::Cell::new(0usize);
    let t = Box::leak(Box::new(slint::Timer::default()));
    t.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(400), move || {
        let (Some(app), Some(step)) = (w.upgrade(), steps.get(i.get())) else { return };
        if !ST.with(|s| s.borrow().shown) {
            return;
        }
        i.set(i.get() + 1);
        let st = app.global::<EarTestState>();
        match step.as_str() {
            "start" => st.invoke_start(),
            "stop" => st.invoke_stop(),
            "save" => st.invoke_save(),
            "bottom" => st.set_content_y(-420.0),
            a => st.invoke_answer(a.into()),
        }
    });
}
