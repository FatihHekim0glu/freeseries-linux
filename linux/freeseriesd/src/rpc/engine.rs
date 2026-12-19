//! owned by WP09: list_outputs, snapshot, set_plan, set_preset, set_bypass, set_loud, set_analysing, spectrum, channel_spectrum, set_probe, levels, parse_preset.
//!
//! WP06 placeholder until WP09: `list_outputs` straight from the registry snapshot (the outputs and our
//! own channel sinks), so the skeleton can be checked with `freeseriesd ctl list_outputs`.

use super::{Call, Handled};
use crate::daemon::cx;
use crate::pw::registry::lock;

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "list_outputs" => {
            let sinks = lock(&cx().pw.graph).sinks();
            Handled::Now(serde_json::to_value(sinks).map_err(|e| e.to_string()))
        }
        _ => Handled::NotMine,
    }
}
