//! owned by WP25: The MCP tools in the daemon (plan §11.8, Stage 2).
//!
//! `app/src/agent.ts` in Rust: [`tools`] holds the JSON-RPC dispatcher and the 16 tools over the
//! [`host::AgentHost`] trait, [`js`] the JavaScript JSON and number rules their output depends on, and
//! [`daemon`] implements the host over the daemon's settings, plan, engine, mic and AutoEq. The endpoint
//! (WP16, `crate::mcp`) is the handler's caller: it never blocks, and `listen` samples from its timer.

pub mod daemon;
pub mod host;
pub mod instructions;
pub mod js;
pub mod tools;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use tools::{Agent, INSTRUCTIONS_JSON, TOOL_NAMES, TOOLS_JSON};

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
///
/// Stays false until the integrator flips the whole of Stage 2 (WP26): the agent's tools act on the daemon's
/// settings, which the window only writes once it follows `settings-changed` like the plan area does. While
/// false, [`start`] does nothing and the Stage 1 bridge forwards to the window.
pub const OWNED: bool = false;

/// Environment switch that runs the area in the daemon although [`OWNED`] is false (the sandbox tests).
pub const FORCE_ENV: &str = "FREESERIES_AGENT_FORCE";

/// The tools patch the settings, comparisons live in the plan area's RT state and settings reach the engine
/// through it: flipping this needs `plan::OWNED` too.
const _: () = assert!(
    !OWNED || super::plan::OWNED,
    "the agent acts through the plan area"
);

pub(crate) fn enabled() -> bool {
    (OWNED || std::env::var_os(FORCE_ENV).is_some())
        && (super::plan::OWNED || std::env::var_os(super::plan::FORCE_ENV).is_some())
}

use std::sync::atomic::{AtomicBool, Ordering};

static UI_ENGINE: AtomicBool = AtomicBool::new(false);
static UI_MIC: AtomicBool = AtomicBool::new(false);

/// What the window last asked of an analyser (`set_analysing`, `set_mic_analysing`): the agent's `listen`
/// lingers on top of it and goes back to it, never below. Called by the RPC handlers.
pub fn ui_analysing(mic: bool, on: bool) {
    (if mic { &UI_MIC } else { &UI_ENGINE }).store(on, Ordering::Relaxed);
}

/// The window is gone: it no longer wants either analyser.
pub(crate) fn ui_gone() {
    ui_analysing(false, false);
    ui_analysing(true, false);
}

pub(crate) fn ui_wants(mic: bool) -> bool {
    (if mic { &UI_MIC } else { &UI_ENGINE }).load(Ordering::Relaxed)
}

pub use daemon::start;
