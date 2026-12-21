//! owned by the native window's mic package (P5): `ui_mic_device {device}` and `ui_mic_frame {bands}`.
//!
//! Picking a microphone is the window's intent; the rule that goes with it is the daemon's: NVIDIA Broadcast
//! has removed the noise on the graphics card already, so RNNoise on top of it only adds artefacts and the
//! strength drops to 0 (the React page did this in the window, views.tsx). The daemon looks the name up in its
//! own list, writes `settings.mic` and returns the new `mic` object, which the window takes into its cache (the
//! sender of a patch gets no `settings-changed` echo). No thread, no timer, no state.
//!
//! `ui_mic_frame {bands}` is the meter and the analyser in one answer, `{level, spec}` (what `mic_level` and
//! `mic_spectrum` give, read together): the window polls it while the page is shown and the mic runs, and one
//! request per tick wakes it half as often as two.

use serde_json::{Value, json};

use super::{Call, Handled};
use crate::ipc::Peer;
use crate::policy::settings::{self, Json};

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "ui_mic_device" => Handled::Now(device(call)),
        "ui_mic_frame" => Handled::Now(frame(call)),
        _ => Handled::NotMine,
    }
}

/// True for the noise-removing virtual microphone of NVIDIA Broadcast.
fn is_broadcast(name: &str) -> bool {
    name.contains("NVIDIA Broadcast")
}

/// `mic` with `device` set (null clears it); the strength goes to 0 when the device is NVIDIA Broadcast.
/// Every other key of the object stays as it is.
fn device_patch(mut mic: Value, device: Option<&str>, name: Option<&str>) -> Value {
    if !mic.is_object() {
        mic = json!({});
    }
    mic["device"] = device.map_or(Value::Null, Value::from);
    if name.is_some_and(is_broadcast) {
        mic["strength"] = json!(0);
    }
    mic
}

/// `{level, spec}`: the peak since the last read and the `bands` spectrum levels (null while the analyser has
/// nothing). Either read keeps the real mic scheduled for its lease, as the two single commands do.
fn frame(call: &Call) -> Result<Value, String> {
    let bands: usize = call.get("bands")?;
    let mic = crate::pw::mic::get().ok_or_else(|| "the mic path is not running".to_string())?;
    Ok(json!({ "level": mic.level(), "spec": mic.spectrum(bands) }))
}

fn device(call: &Call) -> Result<Value, String> {
    let id: Option<String> = match call.arg("device") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::String(_)) => None,
        Some(_) => {
            return Err("bad args for ui_mic_device: device must be a string or null".into());
        }
    };
    // The name comes from the mic list. Without a running mic path the rule has nothing to look at.
    let name = id.as_deref().and_then(|id| {
        crate::pw::mic::get()?
            .list_mics()
            .into_iter()
            .find(|d| d.id == id)
            .map(|d| d.name)
    });
    let current = settings::with(|s| s.to_json())
        .and_then(|j| serde_json::from_str::<Value>(&j).ok())
        .and_then(|v| v.get("mic").cloned())
        .unwrap_or(Value::Null);
    let mic = device_patch(current, id.as_deref(), name.as_deref());
    let patch =
        Json::parse(&json!({ "mic": mic }).to_string()).ok_or("could not build the patch")?;
    let from_ui = matches!(call.peer(), Some((Peer::Ui, _)));
    if from_ui {
        settings::patch_from_ui(&patch)?;
    } else {
        settings::patch(&patch)?;
    }
    Ok(mic)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_broadcast_turns_the_strength_off() {
        let mic =
            json!({ "device": "pw:old", "on": true, "strength": 0.7, "volumeDb": 3, "extra": [1] });
        let out = device_patch(
            mic.clone(),
            Some("pw:b"),
            Some("Microphone (NVIDIA Broadcast)"),
        );
        assert_eq!(out["device"], "pw:b");
        assert_eq!(out["strength"], 0);
        assert_eq!(out["volumeDb"], 3);
        assert_eq!(out["extra"], json!([1]));
        assert_eq!(out["on"], true);
    }

    #[test]
    fn other_microphones_keep_the_strength() {
        let mic = json!({ "device": null, "strength": 0.7 });
        let out = device_patch(mic, Some("pw:usb"), Some("USB Audio Mic"));
        assert_eq!(out["device"], "pw:usb");
        assert_eq!(out["strength"], 0.7);
        // an unknown name (no mic path) applies no rule; clearing sets null
        assert_eq!(
            device_patch(json!({ "strength": 0.3 }), Some("x"), None)["strength"],
            0.3
        );
        assert_eq!(
            device_patch(json!({ "device": "a" }), None, None)["device"],
            Value::Null
        );
        assert_eq!(
            device_patch(Value::Null, Some("a"), None),
            json!({ "device": "a" })
        );
    }

    #[test]
    fn the_command_is_ours_and_checks_its_argument() {
        use crate::ipc::ClientId;
        let id = json!(1);
        let bad = json!({ "device": 5 });
        assert!(matches!(
            handle(&Call::new("ui_mic_device", &bad, 1 as ClientId, &id)),
            Handled::Now(Err(e)) if e.contains("device")
        ));
        // the frame needs `bands`, and outside a running daemon there is no mic path
        let no_bands = json!({});
        assert!(matches!(
            handle(&Call::new("ui_mic_frame", &no_bands, 1 as ClientId, &id)),
            Handled::Now(Err(e)) if e.contains("bands")
        ));
        let bands = json!({ "bands": 96 });
        assert!(matches!(
            handle(&Call::new("ui_mic_frame", &bands, 1 as ClientId, &id)),
            Handled::Now(Err(e)) if e.contains("not running")
        ));
        let none = Value::Null;
        assert!(matches!(
            handle(&Call::new("set_bypass", &none, 1 as ClientId, &id)),
            Handled::NotMine
        ));
    }
}
