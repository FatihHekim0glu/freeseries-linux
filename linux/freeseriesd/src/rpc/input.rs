//! owned by WP15: set_hotkeys, idle_seconds, action; event `hotkey`.
//!
//! - `set_hotkeys {enabled}` binds (or releases) the three global shortcuts through the portal and replies
//!   with the labels that could not be taken, as the Windows command does (`dbus/portal.rs`). It never
//!   blocks: on KDE the first bind waits for the user's dialog.
//! - `idle_seconds` is the seconds since the last keyboard or mouse input (`idle.rs`; 0 without Wayland).
//! - `action {id}` is what `freeseriesd action <id>` sends, for compositors and desktops without the
//!   GlobalShortcuts portal: the same thing a portal activation does.
//! - `hotkeys_state {}` is the payload of the last `hotkeys` event (`{bound, refused, hint?}`) for a window
//!   that opened after the bind.
//! - Event `hotkey` (a string: `previous-sound`, `next-sound` or `bypass`) goes to the window in Stage 1,
//!   the Windows shell's `hotkey` event. In Stage 2 the daemon runs the action itself (`set_action_hook`,
//!   which WP23's `policy/actions.rs` installs) and the window hears nothing.

use std::cell::RefCell;

use serde_json::Value;

use super::{Call, Handled};
use crate::dbus::portal;

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "set_hotkeys" => set_hotkeys(call),
        "idle_seconds" => Handled::Now(Ok(Value::from(crate::idle::query()))),
        "hotkeys_state" => Handled::Now(Ok(portal::state())),
        "action" => action(call).into(),
        "idle_watch" => idle_watch(call).into(),
        _ => Handled::NotMine,
    }
}

fn set_hotkeys(call: &Call) -> Handled {
    let enabled: bool = match call.get("enabled") {
        Ok(v) => v,
        Err(e) => return Handled::Now(Err(e)),
    };
    if crate::dbus::conn::conn().is_none() {
        // No session bus, so no portal: every shortcut is refused, and the window says so.
        return Handled::Now(Ok(if enabled {
            portal::all_refused()
        } else {
            serde_json::json!([])
        }));
    }
    portal::set_hotkeys(enabled, call.later());
    Handled::Later
}

/// A debug aid for `freeseriesd ctl` and the tests (the headset screen arms the watch itself, WP24):
/// `{"thresholdMs": n}` arms it with T = n ms, `{}` or `null` disarms it. Re-arming replaces the connection.
fn idle_watch(call: &Call) -> Result<Value, String> {
    match call.peer() {
        Some((crate::ipc::Peer::Ctl, _)) => {}
        _ => return Err("idle_watch is a ctl command".into()),
    }
    let ms: Option<u64> = call.get("threshold_ms")?;
    crate::idle::set_watch(ms.map(std::time::Duration::from_millis))?;
    Ok(Value::Null)
}

type Hook = Box<dyn Fn(&str) -> bool>;

thread_local! {
    static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
}

/// Stage 2 (WP23): `f(id)` runs the action in the daemon and returns true; false leaves it to the window.
/// Main thread only.
pub fn set_action_hook(f: impl Fn(&str) -> bool + 'static) {
    HOOK.with(|h| *h.borrow_mut() = Some(Box::new(f)));
}

/// True for the ids a shortcut can fire.
pub fn is_hotkey(id: &str) -> bool {
    portal::HOTKEYS.iter().any(|k| k.0 == id)
}

/// A shortcut or `freeseriesd action <id>` fired. Main thread only.
pub fn fire(id: &str) -> bool {
    let hook = HOOK.with(|h| h.borrow().as_ref().is_some_and(|f| f(id)));
    if hook {
        return true;
    }
    if crate::ipc::ui_client().is_none() {
        return false;
    }
    crate::ipc::emit("hotkey", &Value::String(id.to_string()));
    true
}

fn action(call: &Call) -> Result<Value, String> {
    let id: String = call.get("id")?;
    let hooked = HOOK.with(|h| h.borrow().is_some());
    if !hooked && !is_hotkey(&id) {
        return Err(format!(
            "action: no action {id:?} (previous-sound, next-sound, bypass)"
        ));
    }
    if fire(&id) {
        Ok(Value::Null)
    } else {
        Err(format!("action {id}: {}", crate::Unavailable::NoUi))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_three_shortcut_ids_are_actions() {
        assert!(is_hotkey("bypass") && is_hotkey("next-sound") && is_hotkey("previous-sound"));
        assert!(!is_hotkey("quit") && !is_hotkey(""));
    }

    #[test]
    fn action_checks_its_argument_before_anything_else() {
        let args = json!({ "id": "dance" });
        let id = json!(1);
        let call = Call::new("action", &args, 1, &id);
        assert!(action(&call).unwrap_err().contains("no action"));
        let none = Value::Null;
        let call = Call::new("action", &none, 1, &id);
        assert!(action(&call).unwrap_err().contains("argument id"));
    }

    #[test]
    fn other_commands_are_not_ours() {
        let args = Value::Null;
        let id = json!(1);
        assert!(matches!(
            handle(&Call::new("levels", &args, 1, &id)),
            Handled::NotMine
        ));
    }
}
