//! owned by WP20: state_get, settings_patch; event `settings-changed`.
//!
//! `state_get` returns the whole `Saved` (`{}` while the daemon has no settings file yet: the UI's cue to
//! upload its Stage-1 localStorage once). `settings_patch {patch}` is a shallow merge of top-level keys;
//! a change is written within 500 ms and goes to the window as `settings-changed` with the patch as its
//! data, except when the window itself sent it.
//!
//! Key order of nested records: `rpc::dispatch_line` parses a request into a `serde_json::Value` (sorted
//! keys), so a record that arrives in a patch (`assignments`, `channels`, ...) is stored with sorted keys
//! rather than the UI's insertion order. Nothing reads that order.

use serde::Deserialize;
use serde_json::Value;

use super::{Call, Handled};
use crate::ipc;
use crate::policy::settings::{self, Json};

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "state_get" => state_get().into(),
        "settings_patch" => settings_patch(call).into(),
        _ => Handled::NotMine,
    }
}

fn state_get() -> Result<Value, String> {
    let text = settings::state_json().ok_or("settings are not loaded yet")?;
    serde_json::from_str(&text).map_err(|e| format!("state_get: {e}"))
}

fn settings_patch(call: &Call) -> Result<Value, String> {
    let patch = call
        .arg("patch")
        .ok_or("bad args for settings_patch: patch is missing")?;
    if !patch.is_object() {
        return Err("bad args for settings_patch: patch must be an object".into());
    }
    let parsed = Json::deserialize(patch).map_err(|e| format!("settings_patch: {e}"))?;
    if settings::patch(&parsed)? {
        if let Some(ui) = ipc::ui_client().filter(|ui| *ui != call.client) {
            ipc::send_event(ui, "settings-changed", patch);
        }
    }
    Ok(Value::Null)
}
