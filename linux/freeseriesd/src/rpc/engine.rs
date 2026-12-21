//! owned by WP09: list_outputs, snapshot, set_plan, set_preset, set_bypass, set_loud, set_analysing, spectrum, channel_spectrum, set_probe, levels, parse_preset.
//!
//! The Tauri commands of the Windows shell (`app/src-tauri/src/lib.rs`) with their argument names and
//! reply shapes, over the engine of `engine_host`. Two additions that the plan's table does not list:
//! `set_sleep` ("Let the output sleep when nothing plays", D7; the settings code calls
//! `engine_host::set_sleep` itself once it owns that setting) and `engine_stats` (cycles, xruns, links;
//! `freeseriesd ctl engine_stats`, and what the sandbox tests read).

use std::sync::Arc;

use freeseries::engine::{Dsp, Plan, Status};
use freeseries::eq::Preset;
use freeseries::probe::Tone;
use serde_json::Value;

use super::{Call, Handled};
use crate::daemon::cx;
use crate::pw::{backend, loopguard, registry::lock};
use crate::{EngineHandle, engine_host, rt};

/// A band count the analyser accepts, as the Windows shell clamps it.
fn bands(call: &Call) -> Result<usize, String> {
    Ok(call.get::<usize>("bands")?.clamp(8, 256))
}

fn engine() -> Result<Arc<dyn EngineHandle>, String> {
    cx().engine()
        .ok_or_else(|| "the audio engine is not running".to_string())
}

fn json_of<T: serde::Serialize>(v: T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "list_outputs" => {
            let cx = cx();
            Handled::Now(json_of(loopguard::outputs_with_mic_feed(
                &lock(&cx.pw.graph),
                cx.instance,
            )))
        }
        "parse_preset" => Handled::Now(
            call.get::<String>("text")
                .and_then(|t| json_of(freeseries::eq::parse(&t))),
        ),
        "snapshot" | "set_plan" | "set_preset" | "set_bypass" | "set_loud" | "set_analysing"
        | "spectrum" | "channel_spectrum" | "set_probe" | "levels" | "set_sleep"
        | "engine_stats" => Handled::Now(engine().and_then(|e| with_engine(call, &*e))),
        _ => Handled::NotMine,
    }
}

fn with_engine(call: &Call, engine: &dyn EngineHandle) -> Result<Value, String> {
    let dsp: Arc<Dsp> = engine.dsp();
    match call.cmd {
        "snapshot" => {
            #[derive(serde::Serialize)]
            struct Snapshot {
                status: Status,
                bypass: bool,
            }
            json_of(Snapshot {
                status: engine.status(),
                bypass: dsp.bypassed(),
            })
        }
        "set_plan" => {
            // The daemon derives the plan from settings.json (plan area, Stage 2). A window that sent its
            // own would fight it, and the old Stage 1 write to state.json is gone: refuse the window.
            if matches!(call.peer(), Some((crate::ipc::Peer::Ui, _))) {
                return Err("the daemon owns the plan; change settings instead".into());
            }
            let mut plan: Option<Plan> = call.get("plan")?;
            if let Some(p) = plan.as_mut() {
                engine_host::cap_plan(p, "set_plan");
            }
            engine.set_plan(plan);
            Ok(Value::Null)
        }
        "set_preset" => {
            let mut preset = call.get::<Preset>("preset")?;
            engine_host::cap_preset(&mut preset, "set_preset");
            engine.set_preset(preset);
            Ok(Value::Null)
        }
        "set_bypass" => {
            dsp.set_bypass(call.get("bypass")?);
            Ok(Value::Null)
        }
        "set_loud" => {
            dsp.set_loud(call.get("loud")?);
            Ok(Value::Null)
        }
        "set_analysing" => {
            let on: bool = call.get("on")?;
            dsp.set_analysing(on);
            crate::policy::agent::ui_analysing(false, on);
            if !on {
                // The rings and FFT scratch were just freed: hand the pages back (§13).
                // SAFETY: malloc_trim only returns free heap pages to the system.
                unsafe { libc::malloc_trim(0) };
            }
            Ok(Value::Null)
        }
        "spectrum" => json_of(dsp.spectrum(bands(call)?)),
        "channel_spectrum" => json_of(dsp.channel_spectrum(
            &call.get::<String>("channel")?,
            call.get("after_eq")?,
            bands(call)?,
        )),
        "set_probe" => {
            rt::set_probe(&dsp, call.get::<Option<Tone>>("tone")?);
            // With "Let the output sleep" on, a passive engine would stay silent: the ear test needs it active.
            backend::follow_passivity();
            Ok(Value::Null)
        }
        "levels" => json_of(dsp.levels()),
        "set_sleep" => {
            engine_host::set_sleep(call.get("on")?);
            Ok(Value::Null)
        }
        "engine_stats" => json_of(backend::stats()),
        _ => unreachable!("handle() lists the commands"),
    }
}
