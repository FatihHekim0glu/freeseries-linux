//! Shared helpers of the measurement examples (latency, soak, gap): WAV, tone and click analysis (`audio`) and
//! thin wrappers around `pw-link` (`pw`). Std only: the examples drive `pw-cat`, `pw-record` and `pw-link`, so they
//! need neither libpipewire nor the daemon, and run against the sandbox (or, on purpose, a live session).
//! Not an example itself: cargo only builds `examples/*.rs` and `examples/*/main.rs`.
#![allow(dead_code, clippy::chunks_exact_to_as_chunks)] // as_chunks needs Rust 1.88, the plan says 1.85
pub mod audio;
pub mod pw;
