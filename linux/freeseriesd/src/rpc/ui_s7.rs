//! UI helpers for the native window's blind A/B and ear test pages (package S7), so the window holds no
//! logic of its own: `ui_match {}` (the running comparison's level-match offsets), `ui_ear_begin {}`,
//! `ui_ear_answer {heard}`, `ui_ear_stop {}`.
//!
//! The ear test's staircase is `policy::eqmath::{start_ear, answer, ear_preset}` (the port of eartest.ts);
//! this file only keeps its state between calls and drives the probe tone, so the tone is always the
//! daemon's to clear: on the end of the test, on `ui_ear_stop`, and when the window's connection drops.
//! No thread, no timer; the state is one small struct while a test runs and nothing otherwise.

use std::cell::RefCell;

use freeseries::probe::Tone;
use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::ipc::Peer;
use crate::policy::eqmath::{self, EAR_BANDS, EarAnswer, EarState, REFERENCE_DB};
use crate::policy::{plan, settings};
use crate::rt;

thread_local! {
    static EAR: RefCell<Option<EarState>> = const { RefCell::new(None) };
    static HOOKED: RefCell<bool> = const { RefCell::new(false) };
}

pub fn handle(call: &Call) -> Handled {
    let r = match call.cmd {
        "ui_match" => match_db,
        "ui_ear_begin" => ear_begin,
        "ui_ear_answer" => ear_answer,
        "ui_ear_stop" => ear_stop,
        _ => return Handled::NotMine,
    };
    Handled::Now(r(call))
}

/// `ui_match {}`: `[a, b]` dB each comparison preset is turned down by to match the other, or `null`.
fn match_db(_: &Call) -> Result<Value, String> {
    let loud = settings::with(|s| s.loud).unwrap_or(false);
    Ok(match plan::match_db(plan::comparison().as_ref(), loud) {
        Some(m) => json!(m),
        None => Value::Null,
    })
}

fn set_tone(tone: Option<Tone>) -> Result<(), String> {
    let engine = cx().engine().ok_or_else(|| "the audio engine is not running".to_string())?;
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

fn play(s: &EarState) -> Result<(), String> {
    if s.done() {
        return set_tone(None);
    }
    set_tone(Some(Tone { hz: EAR_BANDS[s.band] as f32, db: s.db as f32, reference_db: REFERENCE_DB as f32 }))
}

fn hook() {
    if HOOKED.with(|h| std::mem::replace(&mut *h.borrow_mut(), true)) {
        return;
    }
    crate::ipc::on_disconnect(|_, peer| {
        if peer == Peer::Ui && EAR.with(|e| e.borrow().is_some()) {
            clear_quietly();
        }
    });
}

fn ear_begin(_: &Call) -> Result<Value, String> {
    hook();
    let s = eqmath::start_ear();
    play(&s)?;
    let v = view(&s);
    EAR.with(|e| *e.borrow_mut() = Some(s));
    Ok(v)
}

fn ear_answer(call: &Call) -> Result<Value, String> {
    let heard: EarAnswer = call.get("heard")?;
    let Some(s) = EAR.with(|e| e.borrow().clone()) else {
        return Err("no ear test is running".into());
    };
    let next = eqmath::answer(&s, heard);
    play(&next)?;
    let v = view(&next);
    EAR.with(|e| *e.borrow_mut() = if next.done() { None } else { Some(next) });
    Ok(v)
}

fn ear_stop(_: &Call) -> Result<Value, String> {
    EAR.with(|e| *e.borrow_mut() = None);
    // Not an error when no engine runs: nothing plays then.
    let _ = set_tone(None);
    Ok(Value::Null)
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
