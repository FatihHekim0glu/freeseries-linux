//! owned by WP13: the headset worker thread, ownership of the headset between instances
//! (`headset-owner`), and `freeseriesd headset-release` (plan §10).
//!
//! `freeseries::headset::Headset` is the worker (its one thread, named `headset`); `hid::Hidraw` is its
//! transport. This file wires them to the daemon: the `headset` and `headset-access` events to the UI,
//! the exit hook (dial off, OLED released), and the accessors the other modules use (`handle()` for the
//! engine's `Presence`, `state()` and `access()` for the policy and the tray).
//!
//! Read-only (Arctis Sound Manager has the node): battery, mute and presence work, `dial` is masked
//! (hidraw gives us ASM's ChatMix events too, but the dial is not ours), and writes are held (hid.rs).
//! The development instance never writes (`hid::DevNodeRo`, `monitor_only`).

use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};

use freeseries::headset::{Headset, State};
use freeseries::headsets::ALL;
use serde_json::{Value, json};

use crate::UiBus;
use crate::daemon::{Daemon, ExitReason, ExitStage};
use crate::hid::{self, Access, DevNode, DevNodeRo, Hidraw, Release, Roots, Status};

struct Host {
    headset: Headset,
    status: Arc<Status>,
}

static HOST: OnceLock<Host> = OnceLock::new();

/// The running headset (cheap to clone), for the engine's `Presence`. `None` before `start`.
pub fn handle() -> Option<Headset> {
    HOST.get().map(|h| h.headset.clone())
}

/// What we may do with the headset right now.
pub fn access() -> Access {
    HOST.get().map_or(Access::Absent, |h| h.status.get())
}

/// The headset's state as the UI and the policy should see it: `dial` is only ours as the owner.
pub fn state() -> State {
    let Some(host) = HOST.get() else {
        return State::default();
    };
    masked(host.headset.state(), host.status.get())
}

/// `state()` as JSON for the UI (the `headset_state` reply).
pub fn state_json() -> Result<Value, String> {
    to_json(&state())
}

/// The state as the Windows shell sends it. `serde_json::to_value` would widen every `f32` to `f64`
/// (`0.91` becomes `0.9100000262260437`), and the UI's dead zone on the dial (`|chat - game| < 0.03`)
/// then decides differently. Through text, the shortest `f32` form survives, as in Tauri.
fn to_json(state: &State) -> Result<Value, String> {
    let text = serde_json::to_string(state).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// Whether the exit hook gives the dial and the display back. After a PipeWire disconnect (exit 75)
/// systemd restarts us within a second and `headset-release` skips the release too, so the OLED does
/// not flicker to the stock screen and back.
fn releases_on(reason: ExitReason) -> bool {
    reason != ExitReason::PipeWireGone
}

fn masked(mut state: State, access: Access) -> State {
    if access != Access::Owner {
        state.dial = None;
    }
    state
}

/// The words the UI shows for each access (`headset-access` event, `headset_access` command).
pub fn access_name(access: Access) -> &'static str {
    match access {
        Access::Absent => "absent",
        Access::NoPermission => "noPermission",
        Access::Owner => "owner",
        Access::ReadOnly => "readOnly",
        Access::Monitor => "monitor",
    }
}

pub fn access_json(access: Access) -> Value {
    json!({ "access": access_name(access) })
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if HOST.get().is_some() {
        return Err("the headset is already started".into());
    }
    let roots = Roots::system(Some(cx.paths.headset_owner()));
    let ui = cx.ui.clone();
    let tell = ui.clone();
    // The last `headset` event sent: while Arctis Sound Manager owns the dial every ChatMix event of
    // it changes the raw state, but not the masked one, and the UI need not hear of it.
    let last: Arc<Mutex<Option<Value>>> = Arc::default();
    let seen = last.clone();
    let on_access: Box<dyn Fn(Access) + Send + Sync> = Box::new(move |access| {
        tell.emit("headset-access", access_json(access));
        // The dial's mask follows the access: say so, as a state.
        if let Some(host) = HOST.get() {
            emit_state(&*tell, &seen, masked(host.headset.state(), access));
        }
    });
    let events = ui.clone();
    let on_change = move |state: &State| {
        let access = HOST.get().map_or(Access::Absent, |h| h.status.get());
        emit_state(&*events, &last, masked(state.clone(), access));
    };
    let io = |e: std::io::Error| format!("headset: {e}");
    let (headset, status) = if cx.instance.is_dev() {
        let transport = Hidraw::with_node(DevNodeRo, roots, Some(on_access))
            .map_err(io)?
            .monitor_only();
        let status = transport.status();
        (Headset::start(transport, &ALL, on_change), status)
    } else {
        let transport = Hidraw::with_node(DevNode, roots, Some(on_access)).map_err(io)?;
        let status = transport.status();
        (Headset::start(transport, &ALL, on_change), status)
    };
    let stopper = headset.clone();
    let _ = HOST.set(Host { headset, status });
    // Session end and Quit give the dial and the display back. After a PipeWire disconnect (exit 75)
    // systemd restarts us within a second and `headset-release` skips the release, so the OLED does
    // not flicker to the stock screen and back.
    cx.on_exit(ExitStage::Headset, move |reason| {
        if releases_on(reason) {
            stopper.stop();
        }
    });
    Ok(())
}

type StateListener = Box<dyn Fn(&State) + Send + Sync>;

static LISTENERS: Mutex<Vec<StateListener>> = Mutex::new(Vec::new());

/// Calls `f` with the headset's masked state (see `state()`) every time it changes, on the `headset`
/// thread: keep it small and have it post to the main loop (WP22's dial policy). Never removed. The
/// listeners are called with the list locked: a listener must not call `on_state` itself.
pub fn on_state(f: impl Fn(&State) + Send + Sync + 'static) {
    LISTENERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Box::new(f));
}

/// Sends the `headset` event unless the UI already has exactly this.
fn emit_state(ui: &dyn UiBus, last: &Mutex<Option<Value>>, state: State) {
    let Ok(value) = to_json(&state) else { return };
    {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if last.as_ref() == Some(&value) {
            return;
        }
        *last = Some(value.clone());
    }
    ui.emit("headset", value);
    for f in LISTENERS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        f(&state);
    }
}

/// `freeseriesd headset-release` (ExecStopPost): clears a frozen OLED and the dial, but only if this
/// instance owned the headset. Returns the exit code (0 also when something was wrong, so a headset
/// that went away does not mark the stopped unit as failed; the reason is printed).
pub fn release_cli() -> i32 {
    let paths = match crate::paths::Instance::from_env().and_then(crate::paths::Paths::from_env) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("freeseriesd: {e}");
            return 2;
        }
    };
    let roots = Roots::system(Some(paths.headset_owner()));
    let exit_status = std::env::var("EXIT_STATUS").ok();
    match hid::release(&DevNode, &roots, &ALL, exit_status.as_deref()) {
        Ok(Release::Released(name)) => {
            log::info!("headset-release: gave the dial and display of {name} back")
        }
        Ok(other) => log::debug!("headset-release: {other:?}, nothing to do"),
        Err(e) => eprintln!("freeseriesd: headset-release: {e}"),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_dial() -> State {
        State {
            model: Some("Arctis Nova Pro Wireless"),
            volume: Some(0.27),
            dial: Some((0.91, 0.83)),
            ..State::default()
        }
    }

    #[test]
    fn f32_numbers_keep_their_short_form_on_the_wire() {
        let line = to_json(&with_dial()).unwrap().to_string();
        assert!(line.contains("\"dial\":[0.91,0.83]"), "{line}");
        assert!(
            line.contains("\"volume\":0.27,") || line.contains("\"volume\":0.27}"),
            "{line}"
        );
    }

    #[test]
    fn the_dial_is_ours_only_as_the_owner() {
        for access in [
            Access::Absent,
            Access::NoPermission,
            Access::ReadOnly,
            Access::Monitor,
        ] {
            assert_eq!(masked(with_dial(), access).dial, None, "{access:?}");
        }
        assert_eq!(masked(with_dial(), Access::Owner).dial, Some((0.91, 0.83)));
        assert_eq!(
            masked(with_dial(), Access::ReadOnly).volume,
            Some(0.27),
            "the rest stays"
        );
    }

    #[test]
    fn access_words_for_the_ui() {
        let words: Vec<_> = [
            Access::Absent,
            Access::NoPermission,
            Access::Owner,
            Access::ReadOnly,
            Access::Monitor,
        ]
        .map(|a| access_json(a)["access"].as_str().unwrap().to_string())
        .into();
        assert_eq!(
            words,
            ["absent", "noPermission", "owner", "readOnly", "monitor"]
        );
    }

    #[test]
    fn the_exit_hook_releases_except_after_a_pipewire_disconnect() {
        assert!(releases_on(ExitReason::Quit));
        assert!(releases_on(ExitReason::SessionEnd));
        assert!(releases_on(ExitReason::Failed(1)));
        assert!(!releases_on(ExitReason::PipeWireGone));
    }
}
