//! Code the daemon shares byte for byte with the Windows shell (plan §5.1, D19): the files are
//! compiled from `app/src-tauri/src/` with `#[path]`, so there is one copy, and their own tests run
//! in `cargo test -p freeseriesd` too.
//!
//! - `agent`: the MCP HTTP edge on 127.0.0.1 (WP16 starts it). Master's file, unchanged (it logs through `log`);
//!   the daemon's own endpoint is `mcp.rs`; this copy is used only by the loopback comparison tests in
//!   `tests/sandbox_mcp.rs` and its own unit test.
//! - `handback`: where the default output goes when the engine goes away and comes back (WP11).
//! - `failing`: `Failing` and `HICCUP`, a failure followed over time (WP11).

// Rust 1.100's clippy finds a collapsible `if` in agent.rs, a file this crate may not edit (WP05's).
// `rustfmt::skip`: agent.rs and handback.rs keep master's formatting (`cargo fmt` must not touch them);
// failing.rs is skipped for consistency.
#[rustfmt::skip]
#[allow(clippy::collapsible_if)]
#[path = "../../../app/src-tauri/src/agent.rs"]
pub mod agent;

#[rustfmt::skip]
#[path = "../../../app/src-tauri/src/failing.rs"]
pub mod failing;

#[rustfmt::skip]
#[path = "../../../app/src-tauri/src/handback.rs"]
pub mod handback;
