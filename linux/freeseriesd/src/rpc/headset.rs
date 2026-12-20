//! owned by WP13: headset_state, headset_features, headset_set, display_draw, display_release, set_dial; event `headset`.
//!
//! The Tauri commands of the Windows shell, with the same arguments and answers. Added for Linux:
//! `headset_access` (`{access: "absent" | "noPermission" | "owner" | "readOnly" | "monitor"}`, also pushed as the
//! event `headset-access`), so Settings can say "the udev rule is missing" or "Arctis Sound Manager
//! controls the headset" (plan §10, §12).

use serde_json::Value;

use super::{Call, Handled};
use crate::headset_host;
use crate::hid::Access;

/// One bit per pixel, row by row, most significant bit first (as `display_draw` in the Windows shell).
pub fn unpack(bits: &[u8]) -> Vec<bool> {
    bits.iter()
        .flat_map(|byte| (0..8).map(move |i| byte & (0x80 >> i) != 0))
        .collect()
}

pub fn handle(call: &Call) -> Handled {
    if !matches!(
        call.cmd,
        "headset_state"
            | "headset_features"
            | "headset_set"
            | "display_draw"
            | "display_release"
            | "set_dial"
            | "headset_access"
    ) {
        return Handled::NotMine;
    }
    let Some(headset) = headset_host::handle() else {
        // Not started: nothing is plugged in as far as anybody can tell.
        return Handled::Now(if call.cmd == "headset_access" {
            Ok(headset_host::access_json(Access::Absent))
        } else {
            Err("the headset is not started".into())
        });
    };
    let value = |v: Result<Value, serde_json::Error>| v.map_err(|e| e.to_string());
    Handled::Now(match call.cmd {
        "headset_state" => headset_host::state_json(),
        "headset_features" => value(serde_json::to_value(headset.features())),
        "headset_access" => Ok(headset_host::access_json(headset_host::access())),
        "headset_set" => call
            .get::<String>("key")
            .and_then(|key| call.get::<u8>("value").and_then(|v| headset.set(&key, v)))
            .map(|()| Value::Null),
        "display_draw" => call
            .get::<Vec<u8>>("bits")
            .and_then(|bits| headset.draw(&unpack(&bits)))
            .map(|()| Value::Null),
        "display_release" => headset.release_display().map(|()| Value::Null),
        "set_dial" => call.get::<bool>("enabled").map(|on| {
            headset.set_dial(on);
            Value::Null
        }),
        _ => unreachable!(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_are_msb_first_row_by_row() {
        assert_eq!(
            unpack(&[0b1000_0001, 0b0100_0000]),
            [
                true, false, false, false, false, false, false, true, false, true, false, false,
                false, false, false, false
            ]
        );
        assert!(unpack(&[]).is_empty());
    }

    #[test]
    fn unknown_commands_are_not_ours() {
        let args = serde_json::json!({});
        let id = serde_json::json!(1);
        assert!(matches!(
            handle(&Call::new("list_outputs", &args, 1, &id)),
            Handled::NotMine
        ));
    }
}
