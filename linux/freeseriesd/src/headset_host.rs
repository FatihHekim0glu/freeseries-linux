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
use std::sync::{Arc, OnceLock};

use freeseries::headset::{Headset, State};
use freeseries::headsets::ALL;
use serde_json::{Value, json};

use crate::daemon::{Daemon, ExitReason, ExitStage};
use crate::hid::{self, Access, DevNode, DevNodeRo, Hidraw, Release, Roots, Status};
use crate::UiBus;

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
    let Some(host) = HOST.get() else { return State::default() };
    masked(host.headset.state(), host.status.get())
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
    let on_access: Box<dyn Fn(Access) + Send + Sync> = Box::new(move |access| {
        tell.emit("headset-access", access_json(access));
        // The dial's mask follows the access: say so, as a state.
        if let Some(host) = HOST.get() {
            tell.emit("headset", serde_json::to_value(masked(host.headset.state(), access)).unwrap_or(Value::Null));
        }
    });
    let events = ui.clone();
    let on_change = move |state: &State| {
        let access = HOST.get().map_or(Access::Absent, |h| h.status.get());
        events.emit("headset", serde_json::to_value(masked(state.clone(), access)).unwrap_or(Value::Null));
    };
    let io = |e: std::io::Error| format!("headset: {e}");
    let (headset, status) = if cx.instance.is_dev() {
        let transport = Hidraw::with_node(DevNodeRo, roots, Some(on_access)).map_err(io)?.monitor_only();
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
        if reason != ExitReason::PipeWireGone {
            stopper.stop();
        }
    });
    Ok(())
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
        Ok(Release::Released(name)) => log::info!("headset-release: gave the dial and display of {name} back"),
        Ok(other) => log::debug!("headset-release: {other:?}, nothing to do"),
        Err(e) => eprintln!("freeseriesd: headset-release: {e}"),
    }
    0
}
