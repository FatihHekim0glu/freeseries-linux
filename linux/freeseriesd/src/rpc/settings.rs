//! owned by WP20: state_get, settings_patch; event `settings-changed`.
//!
//! `state_get` returns the whole `Saved` (`{}` until the window has uploaded its Stage-1 localStorage
//! once or a settings file was loaded). `settings_patch {patch}` is a shallow merge of top-level keys; a
//! change is written within 500 ms and goes to the window as `settings-changed`, except when the window
//! itself sent it.
//!
//! Key order: the UI's records (`assignments`, `channels`, presets, ...) keep JavaScript's key order, and
//! the library and the follow-output rules depend on it. So nothing here goes through `serde_json::Value`
//! (sorted keys): the patch is parsed from the request's raw `args` text into `Json` (ordered), and
//! `state_get` and the event data are sent as JSON text. The event carries the *effective* values of the
//! patched keys (what the daemon now holds), not the raw patch: a wrongly typed value that reset to its
//! default is reported to the window as that default.

use serde::Deserialize;
use serde_json::value::RawValue;

use super::{Call, Handled};
use crate::ipc::{self, Peer};
use crate::policy::settings::{self, Json};

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "state_get" => Handled::Raw(state_get()),
        "settings_patch" => Handled::Raw(settings_patch(call)),
        _ => Handled::NotMine,
    }
}

fn state_get() -> Result<Box<RawValue>, String> {
    let text = settings::state_json().ok_or("settings are not loaded yet")?;
    RawValue::from_string(text).map_err(|e| format!("state_get: {e}"))
}

/// The `patch` argument as the client wrote it.
fn patch_text(call: &Call) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Args<'a> {
        #[serde(borrow)]
        patch: Option<&'a RawValue>,
    }
    let missing = || "bad args for settings_patch: patch is missing".to_string();
    match call.raw_args {
        Some(raw) => {
            let args: Args = serde_json::from_str(raw.get())
                .map_err(|_| "bad args for settings_patch: args must be an object".to_string())?;
            let patch = args
                .patch
                .filter(|p| p.get() != "null")
                .ok_or_else(missing)?;
            Ok(patch.get().to_owned())
        }
        // A `Call` built by hand has only the parsed arguments.
        None => Ok(call.arg("patch").ok_or_else(missing)?.to_string()),
    }
}

fn settings_patch(call: &Call) -> Result<Box<RawValue>, String> {
    let text = patch_text(call)?;
    let parsed = match Json::parse(&text) {
        Some(p @ Json::Obj(_)) => p,
        Some(_) => return Err("bad args for settings_patch: patch must be an object".into()),
        None => return Err("bad args for settings_patch: patch is not valid JSON".into()),
    };
    let from_ui = matches!(call.peer(), Some((Peer::Ui, _)));
    let changed = if from_ui {
        settings::patch_from_ui(&parsed)?
    } else {
        settings::patch(&parsed)?
    };
    if changed
        && let Some(ui) = ipc::ui_client().filter(|ui| *ui != call.client)
        && let Some(data) = effective(&parsed)
    {
        ipc::send_event_raw(ui, "settings-changed", &data);
    }
    RawValue::from_string("null".into()).map_err(|e| e.to_string())
}

/// The daemon's values of the keys `patch` names, in the patch's key order.
fn effective(patch: &Json) -> Option<Box<RawValue>> {
    let Json::Obj(keys) = patch else { return None };
    let now = Json::parse(&settings::with(|s| s.to_json())?)?;
    let Json::Obj(mut now) = now else { return None };
    let mut out = crate::policy::ordmap::OrdMap::new();
    for (k, _) in keys.iter() {
        if let Some(v) = now.remove(k) {
            out.insert(k.to_owned(), v);
        }
    }
    RawValue::from_string(crate::policy::jsnum::to_js_string(&Json::Obj(out))).ok()
}
