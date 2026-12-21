//! UI helpers for the native window's blind A/B and ear test pages (package S7), so the window holds no
//! logic of its own: `compare_state {}` (the running comparison plus its level-match offsets and whether audio
//! plays; pushed as event `compare` whenever `compare::announce` runs), `ear_state {}`, `ear_begin {}`,
//! `ear_answer {heard}`, `ear_stop {}`, `ear_save {}` (DESIGN 6.5; the stored result and the library entry are the
//! daemon's; every ear command answers with the whole `EarState` and pushes it as event `ear`).
//!
//! A blind test the window started (`begin_comparison` from the window's connection) ends, with the sound put
//! back, when the window's connection drops (BL-12): this file is listed before `compare` in `rpc::dispatch` so
//! it sees who sends `begin_comparison` or `preset_compare` (the preset picker's A/B), and then lets the command through.
//!
//! The ear test's staircase is `policy::eqmath::{start_ear, answer, ear_preset}` (the port of eartest.ts);
//! this file only keeps its state between calls and drives the probe tone, so the tone is always the
//! daemon's to clear: on the end of the test, on `ear_stop`, and when the window's connection drops.
//! No thread, no timer; the state is one small struct while a test runs and nothing otherwise.

use std::cell::RefCell;

use freeseries::engine::Status;
use freeseries::probe::Tone;
use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::ipc::Peer;
use crate::policy::eqmath::{self, EAR_BANDS, EarAnswer, EarState, REFERENCE_DB};
use crate::policy::{plan, settings};
use crate::rt;

/// A running test: the staircase, the output tested and the correction that was on (stored with the result).
#[derive(Clone)]
struct Run {
    state: EarState,
    output: String,
    correction: Option<String>,
}

thread_local! {
    static EAR: RefCell<Option<Run>> = const { RefCell::new(None) };
    static HOOKED: RefCell<bool> = const { RefCell::new(false) };
    /// The running comparison was begun by the window (so it ends with the window).
    /// Identity (channel, preset names) of that comparison; only a comparison still matching it is ended with the window.
    static WINDOW_TEST: RefCell<Option<(String, [String; 2])>> = const { RefCell::new(None) };
    /// The last finished ear run was saved as a library preset (cleared by the next `ear_begin`).
    static SAVED: RefCell<bool> = const { RefCell::new(false) };
}

pub fn handle(call: &Call) -> Handled {
    let r = match call.cmd {
        "begin_comparison" | "preset_compare" => {
            // Run the owner here (the window's A/B button sends `preset_compare`), and record ownership only on success.
            let by_window = crate::ipc::peer(call.client).is_some_and(|(p, _)| p == Peer::Ui);
            let out = if call.cmd == "preset_compare" {
                super::ui_presets::handle(call)
            } else {
                super::compare::handle(call)
            };
            if let Handled::Now(Ok(_)) = &out {
                let id = by_window.then(running_identity).flatten();
                if id.is_some() {
                    hook();
                }
                WINDOW_TEST.with(|w| *w.borrow_mut() = id);
            }
            return out;
        }
        "compare_state" => compare_state,
        "ear_state" => ear_state,
        "ear_begin" => ear_begin,
        "ear_answer" => ear_answer,
        "ear_stop" => ear_stop,
        "ear_save" => ear_save,
        _ => return Handled::NotMine,
    };
    let res = r(call);
    if call.cmd.starts_with("ear_") && call.cmd != "ear_state" {
        // The event carries the reply itself (the staircase after the last answer is already cleared), except for `ear_save`.
        match &res {
            Ok(v) if call.cmd != "ear_save" => crate::ipc::emit("ear", v),
            Ok(_) => crate::ipc::emit("ear", &ear_value(None)),
            Err(_) => {}
        }
    }
    Handled::Now(res)
}

/// `compare_state {}`: the running comparison (`{channel, presets, playing, revealed}`) plus `matchDb: [a, b]`
/// (dB each preset is turned down by to match the other) and `audioRunning`, or `null` when none runs.
fn compare_state(_: &Call) -> Result<Value, String> {
    Ok(compare_value())
}

fn compare_value() -> Value {
    let Some(c) = plan::comparison() else {
        return Value::Null;
    };
    let loud = settings::with(|s| s.loud).unwrap_or(false);
    let mut v = serde_json::to_value(&c).unwrap_or(Value::Null);
    v["matchDb"] = plan::match_db(Some(&c), loud).map_or(Value::Null, |m| json!(m));
    v["audioRunning"] = json!(active_id().is_some());
    v
}

fn running_identity() -> Option<(String, [String; 2])> {
    plan::comparison().map(|c| {
        (
            c.channel,
            [c.presets[0].name.clone(), c.presets[1].name.clone()],
        )
    })
}

/// Event `compare` (called by `compare::announce` after every change of the comparison, main loop).
pub fn announce_compare() {
    if plan::comparison().is_none() {
        WINDOW_TEST.with(|w| *w.borrow_mut() = None);
    }
    crate::ipc::emit("compare", &compare_value());
}

fn set_tone(tone: Option<Tone>) -> Result<(), String> {
    let engine = cx()
        .engine()
        .ok_or_else(|| "the audio engine is not running".to_string())?;
    rt::set_probe(&engine.dsp(), tone);
    crate::pw::backend::follow_passivity();
    Ok(())
}

fn clear_quietly() {
    EAR.with(|e| *e.borrow_mut() = None);
    let _ = set_tone(None);
}

fn view(s: &EarState) -> Value {
    let mut v = json!({
        "band": s.band,
        "bands": EAR_BANDS.len(),
        "hz": EAR_BANDS.get(s.band),
        "db": s.db,
        "finished": s.done(),
        "points": s.points,
    });
    if s.done() {
        v["preset"] = serde_json::to_value(eqmath::ear_preset(&s.points)).unwrap_or(Value::Null);
    }
    v
}

/// The whole `EarState` (DESIGN 6.5): the staircase `s` (or the running one), and the idle facts about the output.
fn ear_value(shown: Option<&EarState>) -> Value {
    let run = EAR.with(|e| e.borrow().clone());
    let st = shown
        .cloned()
        .or_else(|| run.as_ref().map(|r| r.state.clone()));
    let mut v = match &st {
        Some(s) => view(s),
        None => json!({ "band": 0, "bands": EAR_BANDS.len(), "finished": false, "points": [] }),
    };
    v["running"] = json!(run.is_some() && st.as_ref().is_some_and(|s| !s.done()));
    let editing = editing();
    let active = active_id();
    v["outputName"] = json!(editing.as_ref().map(|(_, n)| plan::short_name(n)));
    v["canRun"] = json!(
        editing
            .as_ref()
            .is_some_and(|(id, _)| active.as_deref() == Some(id.as_str()))
    );
    v["presetName"] = json!(
        editing
            .as_ref()
            .map(|(_, n)| format!("Ear test, {}", plan::short_name(n)))
    );
    let bypass = cx().engine().is_some_and(|e| e.dsp().bypassed());
    let (correction, last) = editing
        .as_ref()
        .and_then(|(id, _)| {
            settings::with(|s| {
                s.outputs.iter().find(|o| &o.id == id).map(|o| {
                    let c = if bypass {
                        None
                    } else {
                        o.correction.clone().flatten().map(|c| c.name)
                    };
                    (c, serde_json::to_value(&o.ear_test).unwrap_or(Value::Null))
                })
            })
            .flatten()
        })
        .unwrap_or((None, Value::Null));
    v["correctionName"] = json!(correction);
    v["last"] = last;
    v["saved"] = json!(SAVED.with(|s| *s.borrow()));
    v
}

/// `ear_state {}`: the page's idle state (last run, can it run, names) or the run in progress.
fn ear_state(_: &Call) -> Result<Value, String> {
    Ok(ear_value(None))
}

fn play(s: &EarState) -> Result<(), String> {
    if s.done() {
        return set_tone(None);
    }
    set_tone(Some(Tone {
        hz: EAR_BANDS[s.band] as f32,
        db: s.db as f32,
        reference_db: REFERENCE_DB as f32,
    }))
}

fn hook() {
    if HOOKED.with(|h| std::mem::replace(&mut *h.borrow_mut(), true)) {
        return;
    }
    crate::ipc::on_disconnect(|_, peer| {
        if peer != Peer::Ui {
            return;
        }
        if EAR.with(|e| e.borrow().is_some()) {
            clear_quietly();
        }
        // A blind test the window began ends with it; the sound goes back to the channel's own preset.
        let mine = WINDOW_TEST.with(|w| w.borrow_mut().take());
        if mine.is_some() && mine == running_identity() {
            let _ = plan::finish_comparison(None);
            super::compare::announce();
        }
    });
}

/// The output the pages act on: the playing one, or the first (`editingOutput`).
fn editing() -> Option<(String, String)> {
    let active = active_id();
    settings::with(|s| {
        plan::editing_output(&s.outputs, active.as_deref()).map(|o| (o.id.clone(), o.name.clone()))
    })
    .flatten()
}

fn active_id() -> Option<String> {
    match cx().engine()?.status() {
        Status::Running { output } => Some(output),
        _ => None,
    }
}

fn today() -> String {
    // SAFETY: time/localtime_r with our own zeroed tm.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!(
            "{:04}-{:02}-{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday
        )
    }
}

fn patch(v: Value) -> Result<(), String> {
    let j = crate::policy::settings::Json::parse(&v.to_string())
        .ok_or("could not build the settings patch")?;
    settings::patch(&j).map(|_| ())
}

/// Sets `earTest` on output `id` (whole `outputs` array patched, as the settings merge replaces arrays).
fn store_result(
    id: &str,
    correction: &Option<String>,
    points: &[crate::policy::eqmath::EarPoint],
) -> Result<(), String> {
    let mut outputs = settings::with(|s| serde_json::to_value(&s.outputs).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    for o in outputs
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter(|o| o["id"] == id)
    {
        o["earTest"] = json!({ "date": today(), "correction": correction, "points": points });
    }
    patch(json!({ "outputs": outputs }))
}

fn ear_begin(_: &Call) -> Result<Value, String> {
    hook();
    let Some(output) = active_id() else {
        return Err("audio isn't playing".into());
    };
    let Some((id, _)) = editing().filter(|(id, _)| *id == output) else {
        return Err("audio isn't playing on the saved output".into());
    };
    let bypass = cx().engine().is_some_and(|e| e.dsp().bypassed());
    let correction = if bypass {
        None
    } else {
        settings::with(|s| {
            s.outputs
                .iter()
                .find(|o| o.id == id)
                .and_then(|o| o.correction.clone().flatten())
                .map(|c| c.name)
        })
        .flatten()
    };
    let s = eqmath::start_ear();
    play(&s)?;
    SAVED.with(|f| *f.borrow_mut() = false);
    EAR.with(|e| {
        *e.borrow_mut() = Some(Run {
            state: s.clone(),
            output: id,
            correction,
        })
    });
    Ok(ear_value(Some(&s)))
}

fn ear_answer(call: &Call) -> Result<Value, String> {
    let heard: EarAnswer = call.get("heard")?;
    let Some(run) = EAR.with(|e| e.borrow().clone()) else {
        return Err("no ear test is running".into());
    };
    let next = eqmath::answer(&run.state, heard);
    play(&next)?;
    if next.done() {
        EAR.with(|e| *e.borrow_mut() = None);
        store_result(&run.output, &run.correction, &next.points)?;
    } else {
        EAR.with(|e| {
            *e.borrow_mut() = Some(Run {
                state: next.clone(),
                ..run
            })
        });
    }
    Ok(ear_value(Some(&next)))
}

/// `ear_save {}`: the editing output's stored ear test as the library preset "Ear test, {device}".
fn ear_save(_: &Call) -> Result<Value, String> {
    let Some((id, name)) = editing() else {
        return Err("no output saved yet".into());
    };
    let points = settings::with(|s| {
        s.outputs
            .iter()
            .find(|o| o.id == id)
            .and_then(|o| o.ear_test.clone())
    })
    .flatten()
    .map(|t| t.points)
    .ok_or("no ear test result yet")?;
    let preset_name = format!("Ear test, {}", plan::short_name(&name));
    let preset = serde_json::to_value(eqmath::ear_preset(&points)).map_err(|e| e.to_string())?;
    let mut lib = settings::with(|s| serde_json::to_value(&s.library).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    let arr = lib.as_array_mut().ok_or("library is not a list")?;
    arr.retain(|p| p["name"] != preset_name.as_str());
    arr.push(json!({ "name": preset_name, "preset": preset }));
    patch(json!({ "library": lib }))?;
    SAVED.with(|f| *f.borrow_mut() = true);
    Ok(json!({ "name": preset_name }))
}

fn ear_stop(_: &Call) -> Result<Value, String> {
    EAR.with(|e| *e.borrow_mut() = None);
    // Not an error when no engine runs: nothing plays then.
    let _ = set_tone(None);
    Ok(ear_value(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_same_answers_finish_with_a_preset() {
        let mut s = eqmath::start_ear();
        let v = view(&s);
        assert_eq!(v["band"], 0);
        assert_eq!(v["bands"], 8);
        assert_eq!(v["finished"], false);
        assert!(v.get("preset").is_none());
        for _ in 0..EAR_BANDS.len() {
            s = eqmath::answer(&s, EarAnswer::Same);
        }
        let v = view(&s);
        assert_eq!(v["finished"], true);
        assert_eq!(v["points"].as_array().map(Vec::len), Some(8));
        assert!(v["preset"]["preampDb"].is_number());
    }
}
