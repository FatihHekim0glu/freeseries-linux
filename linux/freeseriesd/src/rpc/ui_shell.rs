//! The native window's shell view model (package P0), so the window keeps no logic of its own:
//!
//! - `ui_shell {}` -> `{instance, channels: [{key, label, detail, deviceId}], names: {deviceId: shortName},
//!   status: {state, head, line, battery}, firstPage, hasPlugins, micDetail, micAlert, compareChannel}`. It replaces the window's
//!   copies of `channelsOf`, `shortName`, the sidebar status text, the battery rule and the first-page rule.
//!   `status.state` is `running | reconnecting | stopped`; the window itself says "Reconnecting" while its link to the
//!   daemon is down. `micDetail` is `""` (no cable) or `on | off | error`. `compareChannel` is the channel a running
//!   blind comparison plays on, else `null` (`--page compare` and `raise {page: "compare"}` open that channel).
//! - `ui_state_get {}` -> the whole of `Saved` (defaults, or what the file holds) even before the window has uploaded
//!   anything: `state_get` answers `{}` until the first UI patch, which is the Windows UI's localStorage import cue and
//!   means nothing to this window.
//!
//! No thread, no timer, no state: both are computed from what the daemon already holds when asked.

use freeseries::engine::{DeviceInfo, DeviceRole, Status};
use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::policy::plan::{self, Comparison};
use crate::policy::settings::{self, Saved};
use crate::pw::{loopguard, registry::lock};

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "ui_shell" => Handled::Now(shell()),
        "ui_state_get" => Handled::Now(state()),
        _ => Handled::NotMine,
    }
}

fn state() -> Result<Value, String> {
    let text = settings::with(Saved::to_json).ok_or("settings are not loaded yet")?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn shell() -> Result<Value, String> {
    let cx = cx();
    let devices = loopguard::outputs_with_mic_feed(&lock(&cx.pw.graph), cx.instance);
    let saved = settings::with(Clone::clone).ok_or("settings are not loaded yet")?;
    let status = cx.engine().map_or(Status::Stopped, |e| e.status());
    let headset = crate::headset_host::state_json().unwrap_or(Value::Null);
    let mic_error = crate::pw::mic::get().and_then(|m| m.snapshot().1);
    let mut v = model(
        &devices,
        &saved,
        &status,
        &headset,
        mic_error.as_deref(),
        plan::comparison().as_ref(),
    );
    v["hasPlugins"] = json!(has_plugins(&headset));
    v["instance"] = json!(cx.instance.as_str());
    Ok(v)
}

/// Whether the Plugins page shows: the headset has features, or the daemon may not drive it (access states the page explains).
fn has_plugins(headset: &Value) -> bool {
    let access = crate::headset_host::access_json(crate::headset_host::access());
    if matches!(
        access["access"].as_str(),
        Some("noPermission" | "readOnly" | "monitor")
    ) {
        return true;
    }
    headset.get("model").is_some_and(|m| !m.is_null())
        && crate::headset_host::handle().is_some_and(|h| h.features().is_some())
}

/// The view model for the given state (pure, so the rules are tested without a daemon).
pub fn model(
    devices: &[DeviceInfo],
    saved: &Saved,
    status: &Status,
    headset: &Value,
    mic_error: Option<&str>,
    comparison: Option<&Comparison>,
) -> Value {
    let source = saved.source.as_deref().filter(|s| !s.is_empty());
    let channels = plan::channels(devices, source);
    let items: Vec<Value> = channels
        .iter()
        .map(|c| {
            let name = saved
                .channels
                .get(&c.key)
                .map_or("Flat", |s| s.preset_name.as_str());
            let detail = name
                .strip_suffix(" (edited)")
                .map_or_else(|| name.to_string(), |p| format!("{p}*"));
            json!({"key": c.key, "label": c.label, "detail": detail, "deviceId": c.device.id})
        })
        .collect();
    let names: serde_json::Map<String, Value> = devices
        .iter()
        .map(|d| (d.id.clone(), json!(plan::short_name(&d.name))))
        .collect();
    let name_of = |id: &str| -> String {
        let n = devices
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.name.as_str())
            .or_else(|| {
                saved
                    .outputs
                    .iter()
                    .find(|o| o.id == id)
                    .map(|o| o.name.as_str())
            })
            .unwrap_or("Unknown device");
        plan::short_name(n).to_string()
    };
    let (state, head, line) = match status {
        Status::Running { output } => ("running", "Playing on", name_of(output)),
        Status::Reconnecting { error } => ("reconnecting", "Reconnecting", error.clone()),
        Status::Stopped => (
            "stopped",
            "Stopped",
            if saved.outputs.is_empty() {
                "Pick your outputs to start"
            } else {
                "Press Start in Devices"
            }
            .to_string(),
        ),
    };
    // The battery shows only while the headset is online and is the device we play on.
    let battery = (|| {
        if state != "running" || headset.get("online").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let b = headset.get("battery").and_then(Value::as_f64)?;
        let model = headset.get("model").and_then(Value::as_str)?;
        line.contains(model.trim_end_matches(" Wireless"))
            .then(|| format!("Battery {} %", (b * 100.0).round() as i64))
    })();
    let has_virtual = plan::find_virtual_device(devices).is_some();
    let first_page = if !has_virtual && source.is_none() {
        "setup"
    } else if !saved.outputs.is_empty() {
        "mixer"
    } else {
        "devices"
    };
    let cable = devices.iter().any(|d| d.role == Some(DeviceRole::MicFeed));
    let mic_state = if !saved.mic.on {
        "off"
    } else if mic_error.is_some() {
        "error"
    } else {
        "on"
    };
    json!({
        "channels": items,
        "names": names,
        "status": {"state": state, "head": head, "line": line, "battery": battery},
        "firstPage": first_page,
        "micDetail": if cable { mic_state } else { "" },
        "micAlert": if saved.mic.on { mic_error.unwrap_or("") } else { "" },
        "compareChannel": comparison.map(|c| c.channel.as_str()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::settings::{SavedChannel, SavedOutput};

    fn dev(id: &str, name: &str, role: Option<DeviceRole>) -> DeviceInfo {
        DeviceInfo {
            id: id.into(),
            name: name.into(),
            channels: 2,
            sample_rate: 48000,
            role,
            ..DeviceInfo::default()
        }
    }
    fn out(id: &str, name: &str) -> SavedOutput {
        serde_json::from_value(json!({"id": id, "name": name})).unwrap()
    }

    #[test]
    fn channels_names_and_first_page() {
        let d = [
            dev("a", "FreeSeries", Some(DeviceRole::Main)),
            dev("b", "FreeSeries Media", Some(DeviceRole::Media)),
            dev("h", "Headphones (8- Arctis Nova Pro Wireless)", None),
            dev("m", "freeseries.mic-in", Some(DeviceRole::MicFeed)),
        ];
        let mut s = Saved::default();
        let v = model(&d, &s, &Status::Stopped, &Value::Null, None, None);
        assert_eq!(v["channels"][0]["label"], "Game");
        assert_eq!(v["channels"][1]["key"], "media");
        assert_eq!(v["channels"][0]["detail"], "Flat");
        assert_eq!(v["names"]["h"], "Arctis Nova Pro Wireless");
        assert_eq!(v["firstPage"], "devices");
        assert_eq!(v["status"]["line"], "Pick your outputs to start");
        assert_eq!(v["micDetail"], "off");
        s.outputs
            .push(out("h", "Headphones (8- Arctis Nova Pro Wireless)"));
        s.channels.insert(
            "main".into(),
            SavedChannel {
                preset_name: "Bass boost (edited)".into(),
                ..SavedChannel::default()
            },
        );
        let v = model(&d, &s, &Status::Stopped, &Value::Null, None, None);
        assert_eq!(v["firstPage"], "mixer");
        assert_eq!(v["channels"][0]["detail"], "Bass boost*");
        assert_eq!(v["status"]["line"], "Press Start in Devices");
        // no virtual device and no source: set up
        let v = model(
            &d[2..3],
            &Saved::default(),
            &Status::Stopped,
            &Value::Null,
            None,
            None,
        );
        assert_eq!(v["firstPage"], "setup");
        assert_eq!(v["micDetail"], "");
    }

    #[test]
    fn battery_only_for_the_playing_headset() {
        let d = [
            dev("a", "FreeSeries", Some(DeviceRole::Main)),
            dev("h", "Headphones (8- Arctis Nova Pro Wireless)", None),
            dev("s", "Speakers (Realtek)", None),
        ];
        let s = Saved::default();
        let hs = json!({"model": "Arctis Nova Pro Wireless", "online": true, "battery": 0.72});
        let on = |id: &str| {
            model(
                &d,
                &s,
                &Status::Running { output: id.into() },
                &hs,
                None,
                None,
            )
        };
        assert_eq!(on("h")["status"]["head"], "Playing on");
        assert_eq!(on("h")["status"]["battery"], "Battery 72 %");
        assert_eq!(on("s")["status"]["battery"], Value::Null);
        let off = json!({"model": "Arctis Nova Pro Wireless", "online": false, "battery": 0.72});
        let v = model(
            &d,
            &s,
            &Status::Running { output: "h".into() },
            &off,
            None,
            None,
        );
        assert_eq!(v["status"]["battery"], Value::Null);
    }

    #[test]
    fn mic_alert_and_compare_channel() {
        let d = [
            dev("a", "FreeSeries", Some(DeviceRole::Main)),
            dev("m", "mic-in", Some(DeviceRole::MicFeed)),
        ];
        let mut s = Saved::default();
        s.mic.on = true;
        let v = model(
            &d,
            &s,
            &Status::Stopped,
            &Value::Null,
            Some("source gone"),
            None,
        );
        assert_eq!(
            (v["micDetail"].as_str(), v["micAlert"].as_str()),
            (Some("error"), Some("source gone"))
        );
        s.mic.on = false;
        let v = model(
            &d,
            &s,
            &Status::Stopped,
            &Value::Null,
            Some("source gone"),
            None,
        );
        assert_eq!(v["micAlert"], "");
        assert_eq!(v["compareChannel"], Value::Null);
    }

    #[test]
    fn state_is_not_empty_before_the_first_ui_patch() {
        // `Saved::default().to_json()` is what `ui_state_get` sends: the defaults, not `{}`.
        let v: Value = serde_json::from_str(&Saved::default().to_json()).unwrap();
        assert!(v.as_object().is_some_and(|o| !o.is_empty()));
    }
}
