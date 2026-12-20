//! Code the daemon shares byte for byte with the Windows shell (plan §5.1, D19): the files are
//! compiled from `app/src-tauri/src/` with `#[path]`, so there is one copy, and their own tests run
//! in `cargo test -p freeseriesd` too.
//!
//! - `agent`: the MCP HTTP edge on 127.0.0.1 (WP16 starts it). It depends on std only; implement
//!   `agent::Handler::warn` to send its warnings to the daemon log instead of stderr.
//! - `handback`: where the default output goes when the engine goes away and comes back (WP11).
//! - `failing`: `Failing` and `HICCUP`, a failure followed over time (WP11).

// Rust 1.100's clippy finds a collapsible `if` in agent.rs, a file this crate may not edit (WP05's).
#[allow(clippy::collapsible_if)]
#[path = "../../../app/src-tauri/src/agent.rs"]
pub mod agent;

#[path = "../../../app/src-tauri/src/failing.rs"]
pub mod failing;

#[path = "../../../app/src-tauri/src/handback.rs"]
pub mod handback;
