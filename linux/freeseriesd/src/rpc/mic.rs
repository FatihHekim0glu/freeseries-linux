//! owned by WP12: list_mics, set_mic, set_mic_strength, set_mic_volume, set_mic_eq, set_mic_analysing, mic_spectrum, mic_snapshot, mic_level, open_cable_site.
//!
//! The Tauri commands of the Windows shell (lib.rs:379-445) over `pw::mic::MicPath`. Every handler runs on
//! the main loop and answers at once. Differences from Windows (§9, §14):
//! - `list_mics` lists the microphones of the graph and then `freeseries.mic` with `role: "mic"`.
//! - `set_mic(from, into, monitor)` ignores which node `into` names: it only has to be there (either
//!   missing stops the path, as on Windows). The route is kept and retried when the source is missing;
//!   the reply is still `null`, and `mic_snapshot.error` says what is wrong.
//! - `open_cable_site` has nothing to open on Linux (there is no cable to install): it returns the
//!   project's page as a string, and the UI's mic button calls `install_device` instead (WP07).

use std::rc::Rc;

use freeseries::eq::{self, Preset};
use serde_json::{Value, json};

use super::{Call, Handled};
use crate::pw::mic::{MicPath, Route, get};

/// What `open_cable_site` returns: where to read about the virtual microphone.
pub const DOCS_PAGE: &str = "https://github.com/noxire-dev/freeseries";

fn mic() -> Result<Rc<MicPath>, String> {
    get().ok_or_else(|| "the mic path is not running".to_string())
}

pub fn handle(call: &Call) -> Handled {
    let r = match call.cmd {
        "list_mics" => list_mics(),
        "set_mic" => set_mic(call),
        "set_mic_strength" => call
            .get::<f32>("strength")
            .and_then(|s| mic().map(|m| m.set_strength(s)))
            .map(|()| Value::Null),
        "set_mic_volume" => call
            .get::<f32>("db")
            .and_then(|db| mic().map(|m| m.set_volume_db(db)))
            .map(|()| Value::Null),
        "set_mic_eq" => set_mic_eq(call),
        "set_mic_analysing" => call
            .get::<bool>("on")
            .and_then(|on| {
                crate::policy::agent::ui_analysing(true, on);
                mic().map(|m| m.set_analysing(on))
            })
            .map(|()| Value::Null),
        "mic_spectrum" => call
            .get::<usize>("bands")
            .and_then(|bands| mic().map(|m| json!(m.spectrum(bands)))),
        "mic_snapshot" => mic().map(|m| snapshot(&m)),
        "mic_level" => mic().map(|m| json!(m.level())),
        "open_cable_site" => Ok(json!(DOCS_PAGE)),
        _ => return Handled::NotMine,
    };
    Handled::Now(r)
}

fn list_mics() -> Result<Value, String> {
    serde_json::to_value(mic()?.list_mics()).map_err(|e| e.to_string())
}

fn set_mic(call: &Call) -> Result<Value, String> {
    let from: Option<String> = call.get("from")?;
    let into: Option<String> = call.get("into")?;
    let monitor: Option<String> = call.get("monitor")?;
    let route = from.zip(into).map(|(from, _into)| Route { from, monitor });
    // The source missing is not an error of the command: the path waits for it, `mic_snapshot` says so.
    let _ = mic()?.set_route(route);
    Ok(Value::Null)
}

fn set_mic_eq(call: &Call) -> Result<Value, String> {
    let mut preset: Preset = call.get("preset")?;
    if preset.bands.len() > eq::MAX_BANDS {
        // More bands than the audio thread has room for would allocate there.
        log::warn!(
            "mic EQ: {} bands, only the first {} are used",
            preset.bands.len(),
            eq::MAX_BANDS
        );
        preset.bands.truncate(eq::MAX_BANDS);
    }
    mic()?.settings().eq.set(preset);
    Ok(Value::Null)
}

fn snapshot(m: &MicPath) -> Value {
    let (running, error) = m.snapshot();
    json!({ "running": running, "error": error, "notice": m.notice() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::ClientId;

    fn run(cmd: &str, args: Value) -> Handled {
        let id = json!(1);
        handle(&Call::new(cmd, &args, 1 as ClientId, &id))
    }

    #[test]
    fn other_commands_are_not_ours() {
        assert!(matches!(run("set_bypass", Value::Null), Handled::NotMine));
        assert!(matches!(run("list_outputs", Value::Null), Handled::NotMine));
    }

    #[test]
    fn open_cable_site_returns_the_page_and_the_rest_needs_the_daemon() {
        assert!(
            matches!(run("open_cable_site", Value::Null), Handled::Now(Ok(Value::String(s))) if s == DOCS_PAGE)
        );
        // Outside a running daemon there is no mic path: an error, not a panic.
        assert!(
            matches!(run("mic_snapshot", Value::Null), Handled::Now(Err(e)) if e.contains("not running"))
        );
        assert!(matches!(
            run("set_mic_strength", json!({ "strength": 0.5 })),
            Handled::Now(Err(_))
        ));
        assert!(
            matches!(run("set_mic_strength", json!({})), Handled::Now(Err(e)) if e.contains("strength"))
        );
    }
}
