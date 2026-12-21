//! P1 (the Slint window's Equalizer page): the analyser as a PUSH. `eq_spectrum {on, bands?}` subscribes the caller to
//! `spectrum` events (`number[]` dBFS per log band rounded to 0.1, or `null` once the sound has been gone for a while);
//! `{on:false}`, a disconnect or the window going away ends it. No thread: while somebody watches and the sound is
//! playing, one main-loop iteration hook asks for the next frame every 33 ms (the FFT of the existing tap, as `spectrum`
//! did when the window polled); silence costs one look every 250 ms and no traffic; with nobody watching the hook does
//! not exist and the analyser is off again. Replaces the window's `set_analysing` + `spectrum` polling (82 wakeups/s).
use std::cell::RefCell;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::{Daemon, cx};
use crate::ipc::{self, ClientId};

/// 30 frames a second while there is sound.
const FRAME: Duration = Duration::from_millis(33);
/// One look this often while it is silent (a sound starts within a quarter of a second).
const SILENT_LOOK: Duration = Duration::from_millis(250);
/// Frames still sent after the last sound, so the window's decay (27 dB/s from 0 dBFS) reaches the floor on its own.
const TAIL: u32 = 100;
/// Below this every band counts as silence (the tap reports -120 when nothing arrived).
const SILENT_DB: f32 = -90.0;

/// What to do with one analyser reading.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Send the frame, look again after `FRAME`.
    Frame,
    /// Send `null` (the sound is over), then look every `SILENT_LOOK`.
    End,
    /// Nothing to send; look again after `SILENT_LOOK`.
    Quiet,
}

/// The pacing of one subscription, without any clock or socket (tested below).
#[derive(Debug, Default)]
pub struct Pacer {
    tail: u32,
}

impl Pacer {
    pub fn new() -> Pacer {
        Pacer { tail: TAIL }
    }

    pub fn step(&mut self, silent: bool) -> Step {
        if !silent {
            self.tail = TAIL;
            return Step::Frame;
        }
        match self.tail {
            0 => Step::Quiet,
            1 => {
                self.tail = 0;
                Step::End
            }
            _ => {
                self.tail -= 1;
                Step::Frame
            }
        }
    }

    pub fn wait(step: &Step) -> Duration {
        if *step == Step::Frame {
            FRAME
        } else {
            SILENT_LOOK
        }
    }
}

pub fn is_silent(bands: &[f32]) -> bool {
    // not above the floor, NaN included (what `!(b > floor)` said)
    bands
        .iter()
        .all(|b| !matches!(b.partial_cmp(&SILENT_DB), Some(std::cmp::Ordering::Greater)))
}

fn frame_json(bands: &[f32]) -> Value {
    Value::Array(
        bands
            .iter()
            .map(|b| json!((f64::from(*b) * 10.0).round() / 10.0))
            .collect(),
    )
}

struct Watch {
    client: ClientId,
    bands: usize,
    pacer: Pacer,
    next: Instant,
    hook: u64,
}

thread_local! {
    static WATCH: RefCell<Option<Watch>> = const { RefCell::new(None) };
}

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "eq_spectrum" => Handled::Now(watch(call)),
        _ => Handled::NotMine,
    }
}

fn watch(call: &Call) -> Result<Value, String> {
    let on: bool = call.get("on")?;
    let bands: usize = call.get::<Option<usize>>("bands")?.unwrap_or(96);
    if !(8..=256).contains(&bands) {
        return Err("eq_spectrum: bands must be 8..256".into());
    }
    if on {
        subscribe(&cx(), call.client, bands)
    } else {
        unsubscribe(&cx(), Some(call.client))
    }
    Ok(Value::Null)
}

fn analysing(cx: &Daemon, on: bool) {
    crate::policy::agent::ui_analysing(false, on);
    if let Some(e) = cx.engine() {
        e.dsp().set_analysing(on);
        if !on {
            // The rings and FFT scratch were just freed: hand the pages back (§13).
            // SAFETY: malloc_trim only returns free heap pages to the system.
            unsafe { libc::malloc_trim(0) };
        }
    }
}

fn subscribe(cx: &Daemon, client: ClientId, bands: usize) {
    let had = WATCH.with(|w| w.borrow_mut().take());
    let hook = match had {
        Some(old) => old.hook, // same hook, new subscriber
        None => {
            analysing(cx, true);
            cx.on_iteration(tick)
        }
    };
    WATCH.with(|w| {
        *w.borrow_mut() = Some(Watch {
            client,
            bands,
            pacer: Pacer::new(),
            next: Instant::now(),
            hook,
        });
    });
}

/// `who`: only that client's own subscription ends (`None`: whatever there is).
fn unsubscribe(cx: &Daemon, who: Option<ClientId>) {
    let gone = WATCH.with(|w| {
        let mut w = w.borrow_mut();
        if who.is_some_and(|c| w.as_ref().is_some_and(|x| x.client != c)) {
            return None;
        }
        w.take()
    });
    if let Some(old) = gone {
        cx.remove_iteration_hook(old.hook);
        analysing(cx, false);
    }
}

/// The iteration hook: runs after every loop iteration, acts when a frame is due, says when it wants to run again.
fn tick() -> Option<Instant> {
    let now = Instant::now();
    let due = WATCH.with(|w| w.borrow().as_ref().map(|w| w.next))?;
    if now < due {
        return Some(due);
    }
    let c = cx();
    let (client, n) = WATCH.with(|w| w.borrow().as_ref().map(|w| (w.client, w.bands)))?;
    let frame = c
        .engine()
        .and_then(|e| e.dsp().spectrum(n))
        .unwrap_or_default();
    let step = WATCH.with(|w| {
        w.borrow_mut()
            .as_mut()
            .map(|w| w.pacer.step(is_silent(&frame)))
    })?;
    match step {
        Step::Frame if !frame.is_empty() => {
            ipc::send_event(client, "spectrum", &frame_json(&frame))
        }
        Step::Frame | Step::End => ipc::send_event(client, "spectrum", &Value::Null),
        Step::Quiet => {}
    }
    let next = now + Pacer::wait(&step);
    WATCH.with(|w| w.borrow_mut().as_mut().map(|w| w.next = next));
    Some(next)
}

/// Start-up: a client that goes takes its subscription with it.
pub fn start(_cx: &std::rc::Rc<Daemon>) -> Result<(), String> {
    ipc::on_disconnect(|client, _| unsubscribe(&cx(), Some(client)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sound_streams_at_30_hz_and_silence_goes_quiet_after_a_tail() {
        let mut p = Pacer::new();
        assert_eq!(p.step(false), Step::Frame);
        assert_eq!(Pacer::wait(&Step::Frame), Duration::from_millis(33));
        // the sound stops: the tail keeps the window's decay fed, then one null, then nothing
        let mut sent = 0;
        let mut ended = 0;
        for _ in 0..TAIL + 50 {
            match p.step(true) {
                Step::Frame => sent += 1,
                Step::End => ended += 1,
                Step::Quiet => {}
            }
        }
        assert_eq!((sent, ended), (TAIL - 1, 1));
        assert_eq!(p.step(true), Step::Quiet);
        assert_eq!(Pacer::wait(&Step::Quiet), Duration::from_millis(250));
        // the sound returns: frames at once
        assert_eq!(p.step(false), Step::Frame);
    }

    #[test]
    fn a_new_subscription_starts_with_a_tail_so_a_silent_start_still_ends_with_null() {
        let mut p = Pacer::new();
        let steps: Vec<Step> = (0..TAIL).map(|_| p.step(true)).collect();
        assert_eq!(steps.iter().filter(|s| **s == Step::End).count(), 1);
    }

    #[test]
    fn silence_is_every_band_at_the_floor() {
        assert!(is_silent(&[-120.0; 96]));
        assert!(is_silent(&[]));
        let mut b = [-120.0f32; 96];
        b[40] = -60.0;
        assert!(!is_silent(&b));
        assert!(is_silent(&[f32::NAN]));
    }

    #[test]
    fn frames_are_rounded_to_a_tenth() {
        assert_eq!(
            frame_json(&[-12.34, 0.0, -119.96]),
            json!([-12.3, 0.0, -120.0])
        );
    }

    #[test]
    fn bad_arguments_are_refused() {
        let id = Value::Null;
        let args = json!({"on": true, "bands": 3});
        let c = Call::new("eq_spectrum", &args, ipc::ClientId::default(), &id);
        assert!(matches!(handle(&c), Handled::Now(Err(e)) if e.contains("bands")));
        let args = json!({});
        let c = Call::new("eq_spectrum", &args, ipc::ClientId::default(), &id);
        assert!(matches!(handle(&c), Handled::Now(Err(_))));
        let c = Call::new("other", &args, ipc::ClientId::default(), &id);
        assert!(matches!(handle(&c), Handled::NotMine));
    }
}
