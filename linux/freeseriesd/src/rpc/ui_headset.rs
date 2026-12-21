//! S6 (the Slint window's Plugins page): `headset_setting {key, value}`, the Windows app's `onHeadsetSetting`.
//! The daemon remembers the choice under "<model>:<key>" and sends it to the headset; the window keeps no store.
use super::{Call, Handled};

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "headset_setting" => setting(call).into(),
        _ => Handled::NotMine,
    }
}

fn setting(call: &Call) -> Result<serde_json::Value, String> {
    let key: String = call.get("key")?;
    let value: f64 = call.get("value")?;
    crate::policy::dial::on_headset_setting(&key, value)?;
    Ok(serde_json::Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn other_commands_are_not_ours() {
        let (args, id) = (json!({}), json!(1));
        assert!(matches!(
            handle(&Call::new("headset_set", &args, 1, &id)),
            Handled::NotMine
        ));
    }

    #[test]
    fn bad_arguments_are_refused() {
        let id = json!(1);
        for args in [
            json!({}),
            json!({"key": "sidetone"}),
            json!({"key": "sidetone", "value": "x"}),
            json!({"value": 1}),
        ] {
            match handle(&Call::new("headset_setting", &args, 1, &id)) {
                Handled::Now(Err(e)) => assert!(e.contains("headset_setting"), "{e}"),
                _ => panic!("expected a refusal for {args}"),
            }
        }
    }
}
