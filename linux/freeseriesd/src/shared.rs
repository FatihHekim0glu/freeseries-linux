//! Code the daemon shares byte for byte with the Windows shell (plan §5.1, D19): the files are
//! compiled from `app/src-tauri/src/` with `#[path]`, so there is one copy, and their own tests run
//! in `cargo test -p freeseriesd` too.
//!
//! - `agent`: the MCP HTTP edge on 127.0.0.1 (WP16 starts it). Master's file, unchanged (it logs through `log`);
//!   the daemon's own endpoint is `mcp.rs`, and this copy runs only in the byte-identity test.
//! - `handback`: where the default output goes when the engine goes away and comes back (WP11).
//! - `failing`: `Failing` and `HICCUP`, a failure followed over time (WP11).

// Rust 1.100's clippy finds a collapsible `if` in agent.rs, a file this crate may not edit (WP05's).
// `rustfmt::skip` on all three: the files keep master's formatting, `cargo fmt` must not touch them.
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
