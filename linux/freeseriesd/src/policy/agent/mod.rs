//! owned by WP25: The MCP tools in the daemon.

pub mod instructions;
pub mod tools;

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
pub const OWNED: bool = false;
