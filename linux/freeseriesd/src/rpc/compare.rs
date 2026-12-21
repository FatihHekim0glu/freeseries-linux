//! owned by WP21 (the plan area), exposed here: begin_comparison, update_comparison, finish_comparison,
//! comparison; event `comparison`.
//!
//! Blind A/B in the daemon (plan §15, WP21 item b), the Rust side of App.tsx's `startComparison`,
//! `setComparison` and `endComparison`. The comparison is a plan override held by `policy::plan`; these
//! commands are how the window (and the agent, through `policy/agent/daemon.rs`) drive it. After every
//! change the `comparison` event carries the current one (`null` once it ended), so a window that is open
//! follows what the agent started or ended.
//!
//! Stage 1 (the plan area not running): every command answers "comparisons run in the window", and the UI
//! keeps its own state.

use serde_json::Value;

use super::{Call, Handled};
use crate::policy::plan;
use crate::policy::settings::NamedPreset;

pub fn handle(call: &Call) -> Handled {
    let r = match call.cmd {
        "begin_comparison" => begin,
        "update_comparison" => update,
        "finish_comparison" => finish,
        "comparison" => current,
        _ => return Handled::NotMine,
    };
    Handled::Now(if plan::enabled() {
        r(call)
    } else {
        Err("comparisons run in the window".into())
    })
}

fn json_of<T: serde::Serialize>(v: &T) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

/// Tells the window what comparison is running now (`null`: none). Main loop only.
pub fn announce() {
    if let Ok(v) = json_of(&plan::comparison()) {
        crate::ipc::emit("comparison", &v);
    }
    super::ui_s7::announce_compare();
}

/// `begin_comparison {channel, a: {name, preset}, b: {name, preset}, random?}`: `random` is the window's
/// `Math.random()` (below 0.5 keeps the order); without it the daemon draws its own.
fn begin(call: &Call) -> Result<Value, String> {
    let channel: String = call.get("channel")?;
    let a: NamedPreset = call.get("a")?;
    let b: NamedPreset = call.get("b")?;
    let random: Option<f64> = call.get("random")?;
    let c = plan::start_comparison(
        &channel,
        a,
        b,
        random.unwrap_or_else(crate::policy::agent::daemon::random),
    );
    plan::begin_comparison(c)?;
    announce();
    json_of(&plan::comparison())
}

/// `update_comparison {playing?, revealed?}`.
fn update(call: &Call) -> Result<Value, String> {
    let playing: Option<usize> = call.get("playing")?;
    let revealed: Option<bool> = call.get("revealed")?;
    plan::update_comparison(playing, revealed)?;
    announce();
    Ok(Value::Null)
}

/// `finish_comparison {keep: 0|1|null}`: `{one, two, kept}`, or `null` when none was running.
fn finish(call: &Call) -> Result<Value, String> {
    let keep: Option<usize> = call.get("keep")?;
    // The comparison is cleared even when saving the kept sound fails: announce either way, so the
    // window's view and the tray do not stay on a comparison that is gone.
    let result = plan::finish_comparison(keep);
    announce();
    json_of(&result?)
}

/// `comparison {}`: the one running, or `null`.
fn current(_: &Call) -> Result<Value, String> {
    json_of(&plan::comparison())
}
