//! owned by WP07: install_device, name_device (no-op), add_channel_device. Also `gains` (the sinks' volumes
//! as the engine sees them), for `freeseriesd ctl gains`.
//!
//! No driver and no admin on Linux (plan §3): the nodes are created at runtime and recorded in state.json,
//! so a restart creates them again. All three commands are idempotent in the way the UI needs: a second
//! `install_device` when everything exists succeeds and creates nothing. Each reply waits for one core
//! roundtrip, so the new nodes are in the registry (and `list_outputs`) when the UI hears back.

use freeseries::engine::DeviceRole;
use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::pw::nodes::{self, description};
use crate::pw::props::{CHANNELS, GAINS};
use crate::state;

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "install_device" => install(call),
        "name_device" => Handled::Now(Ok(json!([]))),
        "add_channel_device" => add_channel(call),
        "gains" => Handled::Now(Ok(gains())),
        _ => Handled::NotMine,
    }
}

fn line(role: DeviceRole, created: bool) -> String {
    let what = format!(
        "{} ({})",
        description(role),
        cx().instance.node_name(role.as_str())
    );
    if created {
        format!("Created {what}")
    } else {
        format!("{what} already exists")
    }
}

/// Creates what `roles` name, records it, and replies once the server has them.
fn setup(call: &Call, roles: &[DeviceRole]) -> Handled {
    let cx = cx();
    let mut lines = Vec::new();
    for &role in roles {
        match nodes::create(&cx, role) {
            Ok(created) => lines.push(line(role, created)),
            Err(e) => return Handled::Now(Err(e)),
        }
    }
    state::update(|d| {
        for &role in roles {
            match role {
                DeviceRole::Mic => d.mic = true,
                r if !d.channels.contains(&r) => d.channels.push(r),
                _ => {}
            }
        }
        d.channels = state::CHANNEL_ORDER
            .into_iter()
            .filter(|r| d.channels.contains(r))
            .collect();
    });
    let responder = std::rc::Rc::new(std::cell::Cell::new(Some(call.later())));
    let lines = Value::from(lines);
    let reply = {
        let (responder, lines) = (responder.clone(), lines.clone());
        move || {
            if let Some(r) = responder.take() {
                r.ok(lines)
            }
        }
    };
    if !cx.pw.sync(reply.clone()) {
        reply();
    }
    Handled::Later
}

/// Nodes state.json lists that the graph lost (someone destroyed them): `setup` re-creates them first.
fn missing() -> Vec<DeviceRole> {
    let (channels, mic) = state::with(|d| (d.channels.clone(), d.mic));
    channels
        .into_iter()
        .chain(mic.then_some(DeviceRole::Mic))
        .filter(|&r| !nodes::exists(r))
        .collect()
}

fn install(call: &Call) -> Handled {
    let mut roles = missing();
    for r in [DeviceRole::Main, DeviceRole::Mic] {
        if !roles.contains(&r) {
            roles.push(r);
        }
    }
    setup(call, &roles)
}

/// Re-creates what was lost; otherwise creates the first of media and chat that is missing. Main (and the
/// mic) come from `install_device`.
fn add_channel(call: &Call) -> Handled {
    let mut roles = missing();
    if roles.is_empty() {
        if !state::with(|d| d.channels.contains(&DeviceRole::Main)) {
            return Handled::Now(Err(
                "Run install_device first: the FreeSeries channel does not exist yet.".into(),
            ));
        }
        match state::with(|d| d.next_channel()) {
            Some(role) => roles.push(role),
            None => {
                return Handled::Now(Err(
                    "All three channels (FreeSeries, Media and Chat) already exist.".into(),
                ));
            }
        }
    }
    setup(call, &roles)
}

/// The volumes of the channel sinks that exist. `volume` is the slider position (what `wpctl` and KDE
/// show: the cube root of the gain, PipeWire's volumes are cubic), `own` the linear gain of the sink,
/// `gain` what the engine applies (main: its own; the others: own x main).
fn gains() -> Value {
    let mut out = serde_json::Map::new();
    for role in CHANNELS {
        if !GAINS.present(role) {
            continue;
        }
        let level = GAINS.level(role);
        out.insert(
            role.as_str().into(),
            json!({ "volume": level.cbrt(), "own": GAINS.own(role), "gain": GAINS.effective(role), "mute": GAINS.muted(role) }),
        );
    }
    let master = if GAINS.present(DeviceRole::Main) {
        json!(GAINS.own(DeviceRole::Main))
    } else {
        Value::Null
    };
    json!({ "master": master, "channels": out })
}
