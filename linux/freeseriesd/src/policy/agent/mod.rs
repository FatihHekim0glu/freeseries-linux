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

pub(crate) fn enabled() -> bool {
    OWNED || std::env::var_os(FORCE_ENV).is_some()
}

pub use daemon::start;
