//! Ear test (package S7). The staircase, the tone and the preset come from the daemon (`ui_ear_begin`,
//! `ui_ear_answer`, `ui_ear_stop`, src/rpc/ui_s7.rs), which also drops the tone if this window goes away.
//! The window shows the state, sends the three answers (buttons or keys 1 2 3) and stores the result in the
//! output (`outputs[].earTest`) and the library, as App.tsx does. Nothing runs while the page is idle.
use std::cell::RefCell;

use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};

use crate::client::Client;
use crate::model::short_name;
use crate::shell;
use crate::{AppWindow, EarRow, EarTestState};

#[derive(Default)]
struct St {
    /// The ear test page is the visible view.
    shown: bool,
    running: bool,
    /// The output tested: its id and short name.
    output: String,
    device: String,
    /// The correction on during the run (null when bypassed), stored with the result.
    correction: Option<String>,
    /// What the last finished run found (for "Save as a preset").
    points: Vec<Value>,
    preset: Value,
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

/// Today's date in local time, `YYYY-MM-DD`.
fn today() -> String {
    // SAFETY: time/localtime_r with our own zeroed tm.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
    }
}

/// Reads which output is tested and what the page shows before a run (the last stored result).
fn refresh(w: &Weak<AppWindow>, c: &Client) {
    let Some(app) = w.upgrade() else { return };
    if !ST.with(|s| s.borrow().shown) || ST.with(|s| s.borrow().running) {
        return;
    }
    let outputs = c.settings_get("outputs").and_then(|v| v.as_array().cloned()).unwrap_or_default();
    let w2 = w.clone();
    c.call("snapshot", Value::Null, move |r| {
        let Some(app) = w2.upgrade() else { return };
        let snap = r.unwrap_or(Value::Null);
        let active = (snap["status"]["state"] == "running").then(|| snap["status"]["output"].as_str().unwrap_or("").to_string());
        let bypass = snap["bypass"].as_bool().unwrap_or(false);
        let editing = outputs.iter().find(|o| active.as_deref() == o["id"].as_str()).or_else(|| outputs.first());
        let st = app.global::<EarTestState>();
        let Some(o) = editing else {
            st.set_playing(false);
            st.set_device("".into());
            st.set_error("No output saved yet. Add your headphones in Devices first.".into());
            st.set_rows(rows_of(&[]));
            return;
        };
        let id = o["id"].as_str().unwrap_or("").to_string();
        let device = short_name(o["name"].as_str().unwrap_or(&id));
        let correction = if bypass { None } else { o["correction"]["name"].as_str().map(str::to_string) };
        st.set_error("".into());
        st.set_playing(active.as_deref() == Some(id.as_str()));
        st.set_device(device.as_str().into());
        st.set_correction(correction.clone().unwrap_or_default().into());
        let last = o["earTest"]["points"].as_array().cloned().unwrap_or_default();
        st.set_rows(rows_of(&last));
        st.set_found_title(format!("Last run, {}", o["earTest"]["date"].as_str().unwrap_or("")).into());
        ST.with(|s| {
            let mut s = s.borrow_mut();
            s.output = id;
            s.device = device;
            s.correction = correction;
        });
    });
    let _ = app;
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
        c.fire("ui_ear_stop", Value::Null);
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
        let (w3, c3) = (w2.clone(), c.clone());
        c.call("ui_ear_begin", Value::Null, move |r| {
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
            let _ = &c3;
        });
    });

    let (w2, c) = (w.clone(), client.clone());
    st.on_stop(move || {
        stop(&w2, &c);
        refresh(&w2, &c);
    });

    let (w2, c) = (w.clone(), client.clone());
    st.on_answer(move |heard| {
        if !ST.with(|s| s.borrow().running) {
            return;
        }
        let (w3, c3) = (w2.clone(), c.clone());
        c.call("ui_ear_answer", json!({ "heard": heard.as_str() }), move |r| {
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
                    let points = v["points"].as_array().cloned().unwrap_or_default();
                    let (output, correction) = ST.with(|s| {
                        let mut s = s.borrow_mut();
                        s.running = false;
                        s.points = points.clone();
                        s.preset = v["preset"].clone();
                        (s.output.clone(), s.correction.clone())
                    });
                    st.set_running(false);
                    st.set_rows(rows_of(&points));
                    st.set_found_title("What it found".into());
                    // The result goes on the output (the whole array is patched: take the latest copy).
                    let mut outputs = c3.settings_get("outputs").and_then(|v| v.as_array().cloned()).unwrap_or_default();
                    for o in outputs.iter_mut().filter(|o| o["id"] == output.as_str()) {
                        o["earTest"] = json!({ "date": today(), "correction": correction, "points": points });
                    }
                    c3.patch(json!({ "outputs": outputs }));
                }
                Ok(v) => show_band(&st, &v),
            }
        });
    });

    let (w2, c) = (w.clone(), client.clone());
    st.on_save(move || {
        let (device, preset, have) = ST.with(|s| {
            let s = s.borrow();
            (s.device.clone(), s.preset.clone(), !s.points.is_empty())
        });
        if !have {
            return;
        }
        let name = format!("Ear test, {device}");
        let mut lib: Vec<Value> = c.settings_get("library").and_then(|v| v.as_array().cloned()).unwrap_or_default();
        lib.retain(|p| p["name"] != name.as_str());
        lib.push(json!({ "name": name, "preset": preset }));
        c.patch(json!({ "library": lib }));
        if let Some(app) = w2.upgrade() {
            let st = app.global::<EarTestState>();
            st.set_saved(true);
            st.set_saved_name(name.into());
        }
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
            }
            ST.with(|s| s.borrow_mut().points.clear());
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
    client.on_settings(move |changed| {
        if changed.get("outputs").is_some() {
            refresh(&w2, &c);
        }
    });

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
            a => st.invoke_answer(a.into()),
        }
    });
}
