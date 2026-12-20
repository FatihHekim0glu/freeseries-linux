//! owned by WP10: audio_apps, assign_app, app_icon.
//!
//! Same names and shapes as the Tauri commands (`app/src-tauri/src/lib.rs`): `audio_apps` is the
//! `AudioApp` list, `assign_app {pid, device}` pins (or, with a null device, unpins) every stream of the
//! pid and replies `null`, `app_icon {path}` is `{url}` (a data URL) or `null`.

use freeseries::routing::AppRouting;
use serde_json::{Value, json};

use super::{Call, Handled};
use crate::icons;
use crate::pw::routing::PwRouting;

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "audio_apps" => apps().into(),
        "assign_app" => assign(call).into(),
        "app_icon" => icon(call).into(),
        _ => Handled::NotMine,
    }
}

fn apps() -> Result<Value, String> {
    serde_json::to_value(PwRouting::new().apps()?).map_err(|e| e.to_string())
}

fn assign(call: &Call) -> Result<Value, String> {
    let pid: u32 = call.get("pid")?;
    let device: Option<String> = call.get("device")?;
    PwRouting::new().assign(pid, device.as_deref())?;
    Ok(Value::Null)
}

fn icon(call: &Call) -> Result<Value, String> {
    let path: String = call.get("path")?;
    Ok(icons::lookup(&path).map_or(Value::Null, |url| json!({ "url": url })))
}
