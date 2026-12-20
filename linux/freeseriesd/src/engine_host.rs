//! owned by WP09: `Engine::start` with the PipeWire backend and the last plan; Linux `Timing` (retry 500 ms, watch 30 s); pokes on graph changes. Stores the engine with `Daemon::set_engine`.
//!
//! Start-up (plan §4 step 6): the audio thread's waker, the engine on its own thread (`engine`, named so the
//! per-thread wakeup budget can find it), the plan the last run left in `state.json` (Stage 1: the UI sends
//! the same plan again when it connects), and one registry observer that
//! - moves the open session on and notices its target, sources or filter vanishing (`backend::on_event`),
//! - pokes the engine when the usable outputs may have changed, so a headset coming back is noticed within
//!   a moment instead of at the next 30 s watch.
//!
//! Nothing here runs periodically: the engine thread wakes on commands, pokes and its 30 s watch.

use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use freeseries::engine::{DeviceInfo, Engine, Plan, Presence, Timing};

use crate::daemon::{Daemon, try_cx};
use crate::pw::backend::{self, PwBackend};
use crate::rt;

/// Between attempts while nothing plays, and between checks while it does (plan §6.3).
pub const TIMING: Timing = Timing {
    retry: Duration::from_millis(500),
    watch: Duration::from_secs(30),
    // Registry events and the headset's presence (below) poke the engine, so with no usable output it
    // need not look every 500 ms.
    absent: Duration::from_secs(30),
};

type Shared = Arc<dyn Presence + Sync>;

static PRESENCE: Mutex<Option<Shared>> = Mutex::new(None);

/// An override for whose word decides whether an output that is listed can be heard (tests). Normally unset:
/// the headset decides (`headset_host::handle`).
pub fn set_presence(presence: Option<Shared>) {
    *PRESENCE.lock().unwrap_or_else(|e| e.into_inner()) = presence;
}

/// What the engine asks: the override above, else the running headset (plan §6.3: `Engine::start_with(.., headset,
/// ..)`). Before the headset worker exists, or without one, every output counts as on.
struct Deferred;

impl Presence for Deferred {
    fn is_on(&self, output: &DeviceInfo) -> bool {
        let p = PRESENCE.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match p {
            Some(p) => p.is_on(output),
            None => crate::headset_host::handle().is_none_or(|h| h.is_on(output)),
        }
    }
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    rt::init_waker(cx.lp, Box::new(backend::on_wake));
    cx.on_iteration(backend::glitch_tick);

    let engine = Arc::new(Engine::start_with(PwBackend::new(cx), Deferred, TIMING));
    cx.set_engine(Some(engine.clone()));
    // A headset switching on or off changes `Presence::is_on` without any registry event.
    let poker = engine.clone();
    let online = std::sync::atomic::AtomicU8::new(2);
    crate::headset_host::on_state(move |s| {
        let now = s.online.map_or(2, u8::from);
        if online.swap(now, Ordering::Relaxed) != now {
            poker.poke();
        }
    });

    let graph = cx.pw.graph.clone();
    cx.pw.observe(move |ev| {
        backend::on_event(ev);
        if backend::outputs_may_have_changed(ev, &graph)
            && let Some(engine) = try_cx().and_then(|cx| cx.engine())
        {
            engine.poke();
        }
    });

    // Stage 2: the plan area alone sets the plan (from settings.json), so a plan left in `state.json` by a
    // Stage 1 run is not restored (WP21 item d).
    let restore = if crate::policy::plan::enabled() {
        Ok(None)
    } else {
        serde_json::from_value::<Option<Plan>>(crate::state::plan())
    };
    match restore {
        Ok(Some(mut plan)) => {
            cap_plan(&mut plan, "the plan in state.json");
            log::info!(
                "engine: restoring the last plan ({} channels, {} outputs)",
                plan.channels.len(),
                plan.outputs.len()
            );
            engine.set_plan(Some(plan));
        }
        Ok(None) => {}
        Err(e) => log::warn!(
            "engine: the last plan in state.json is unusable ({e}); waiting for the UI's"
        ),
    }
    Ok(())
}

/// Cuts every preset of `plan` to `eq::MAX_BANDS` bands (the audio thread has room for no more, and a longer
/// one would allocate there), with one warning for the whole plan. `what` says where it came from.
pub fn cap_plan(plan: &mut Plan, what: &str) {
    let max = freeseries::eq::MAX_BANDS;
    let presets = plan
        .channels
        .iter_mut()
        .map(|c| &mut c.preset)
        .chain(plan.outputs.iter_mut().map(|o| &mut o.preset));
    let mut cut = 0;
    for p in presets {
        if p.bands.len() > max {
            p.bands.truncate(max);
            cut += 1;
        }
    }
    if cut > 0 {
        log::warn!(
            "{what}: {cut} presets had more than {max} bands, only the first {max} are used"
        );
    }
}

/// [`cap_plan`] for one preset.
pub fn cap_preset(preset: &mut freeseries::eq::Preset, what: &str) {
    let max = freeseries::eq::MAX_BANDS;
    if preset.bands.len() > max {
        log::warn!(
            "{what}: {} bands, only the first {max} are used",
            preset.bands.len()
        );
        preset.bands.truncate(max);
    }
}

/// "Let the output sleep when nothing plays" (D7, §6.5): the engine is passive, so the real sink idles when
/// nothing plays. Reopens the live session, because a node's passivity reaches its links only when they are
/// made (pre-work C2). Main loop only.
pub fn set_sleep(on: bool) {
    backend::SLEEP.store(on, Ordering::Relaxed);
    backend::follow_passivity();
}

#[cfg(test)]
mod tests {
    use super::*;
    use freeseries::engine::{Channel, Output};
    use freeseries::eq::{Band, Kind, Preset};

    fn long(n: usize) -> Preset {
        Preset {
            preamp_db: 0.0,
            bands: vec![
                Band {
                    kind: Kind::Peak,
                    fc: 1000.0,
                    gain_db: 0.0,
                    q: 1.0
                };
                n
            ],
        }
    }

    #[test]
    fn a_plan_is_cut_to_the_bands_the_audio_thread_has_room_for() {
        let max = freeseries::eq::MAX_BANDS;
        let mut plan = Plan {
            channels: vec![Channel {
                id: "main".into(),
                from: "x".into(),
                volume: 1.0,
                preset: long(max + 40),
            }],
            outputs: vec![
                Output {
                    id: "a".into(),
                    preset: long(max + 1),
                },
                Output {
                    id: "b".into(),
                    preset: long(3),
                },
            ],
        };
        cap_plan(&mut plan, "test");
        assert_eq!(plan.channels[0].preset.bands.len(), max);
        assert_eq!(plan.outputs[0].preset.bands.len(), max);
        assert_eq!(plan.outputs[1].preset.bands.len(), 3);
        let mut p = long(max * 2);
        cap_preset(&mut p, "test");
        assert_eq!(p.bands.len(), max);
    }
}
