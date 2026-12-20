//! owned by WP27: (optional) The Level 2 spatial toggle: `spatial_state`, `spatial_set`, `spatial_hrir`.
//!
//! Linux-only commands with no Windows twin (the UI calls them only on Linux). They are new in §11.1:
//! - `spatial_state` -> `{available, hrir, kind, channels: {main: bool, ...}, error}`; `channels` lists the
//!   channels that exist.
//! - `spatial_set {channel, on}` -> `null`, or an error text (no HRIR chosen, module missing, file unusable).
//! - `spatial_hrir {path}` -> `null`; `path: null` forgets the file and switches every channel off.

use serde_json::Value;

use super::{Call, Handled};
use crate::pw::spatial;

pub fn handle(call: &Call) -> Handled {
    let r = match call.cmd {
        "spatial_state" => Ok(spatial::state_json()),
        "spatial_set" => call
            .get::<String>("channel")
            .and_then(|ch| {
                let on: bool = call.get("on")?;
                spatial::set(&ch, on)
            })
            .map(|()| Value::Null),
        "spatial_hrir" => call
            .get::<Option<String>>("path")
            .and_then(|p| spatial::set_hrir(p.as_deref()))
            .map(|()| Value::Null),
        _ => return Handled::NotMine,
    };
    Handled::Now(r)
}
