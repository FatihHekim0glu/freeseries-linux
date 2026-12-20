//! freeseriesd: FreeSeries on Linux, as one headless daemon (plan `docs/linux-port.md`).
//!
//! One thread runs everything that is not audio or the headset: the PipeWire main loop with the core,
//! the registry, the UI socket, libdbus, signals and timers (`daemon.rs`). The engine control thread,
//! the headset worker and the agent's accept thread are the only other threads; the PipeWire data
//! thread runs the audio.
//!
//! Every module is declared here up front (plan §18): later work packages fill in their files and never
//! edit this list. A stub says which work package owns it.
//!
//! The interfaces between work packages are the traits below: `DesktopSink`, `UiBus` and `EngineHandle`.
#![cfg(target_os = "linux")]

// libspa-sys spells its constants without an enum prefix (`SPA_PARAM_EnumFormat`), pipewire-sys with
// one; both are needed under their usual names (pre-work C8).
extern crate libspa_sys as spa_sys;

pub mod daemon;
pub mod log;
pub mod paths;
pub mod shared;

pub mod dbus;
pub mod ipc;
pub mod policy;
pub mod pw;
pub mod rpc;

pub mod asm;
pub mod engine_host;
pub mod follow;
pub mod headset_host;
pub mod hid;
pub mod icons;
pub mod idle;
pub mod mcp;
pub mod rt;
pub mod state;
pub mod ui_launch;

use std::sync::Arc;
use std::time::Duration;

use freeseries::engine::{Dsp, Engine, Plan, Status};
use freeseries::eq::Preset;
use serde_json::Value;

/// The daemon's version, as `hello` and `about` report it.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The commit it was built from (build.rs), or "unknown".
pub const COMMIT: &str = env!("FREESERIES_COMMIT");

/// What the desktop shows outside the window: the tray tooltip and notifications (WP14 implements it
/// over D-Bus; tests use a fake). Main loop only.
pub trait DesktopSink {
    /// The tray tooltip, one entry per line. The Windows shell's is "FreeSeries" followed by the problems.
    fn tooltip(&self, lines: &[String]);
    /// A desktop notification. The Windows shell titles its notifications "FreeSeries".
    fn notify(&self, summary: &str, body: &str);
}

/// Why `UiBus::request` got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unavailable {
    /// No UI is connected (or it went away while asked).
    NoUi,
    /// The UI did not answer in time.
    Timeout,
    /// Called on the main loop, which would wait for itself, or the daemon is shutting down.
    WrongThread,
}

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            Unavailable::NoUi => "the FreeSeries window is not open",
            Unavailable::Timeout => "the FreeSeries window did not answer",
            Unavailable::WrongThread => "the UI cannot be asked from the main loop",
        })
    }
}

/// Events to the UI and questions to it, from any thread (the Windows shell's `app.emit` and its
/// `UiBridge`). The socket implementation is `ipc::Bus`.
pub trait UiBus: Send + Sync {
    /// Sends `{"event":event,"data":data}` to the connected UI, if any. Never blocks.
    fn emit(&self, event: &str, data: Value);
    /// Emits `event` with `data` plus a fresh `"id"`, then waits up to `timeout` for `answer` with that
    /// id (the agent's `agent-request`/`agent_reply`). Never call it on the main loop: it would wait
    /// for itself (`Unavailable::WrongThread`).
    fn request(&self, event: &str, data: Value, timeout: Duration) -> Result<Value, Unavailable>;
    /// The UI's answer to a `request` (an RPC handler calls this). Unknown or late ids are ignored.
    fn answer(&self, id: u64, value: Value);
}

/// The running engine, as the modules that drive it see it (WP09 starts it, WP11, WP16 and WP21 use
/// it). `freeseries::engine::Engine` implements it; tests can fake it.
pub trait EngineHandle: Send + Sync {
    /// `None` stops audio.
    fn set_plan(&self, plan: Option<Plan>);
    fn set_preset(&self, preset: Preset);
    fn status(&self) -> Status;
    /// Something about the outputs changed: look now rather than at the next tick.
    fn poke(&self);
    /// Called on the engine thread after every status change (see `Engine::on_status`).
    fn on_status(&self, listener: Box<dyn FnMut(&Status) + Send>);
    /// The shared DSP state: levels, spectra, bypass, probe.
    fn dsp(&self) -> Arc<Dsp>;
}

impl EngineHandle for Engine {
    fn set_plan(&self, plan: Option<Plan>) {
        Engine::set_plan(self, plan)
    }
    fn set_preset(&self, preset: Preset) {
        Engine::set_preset(self, preset)
    }
    fn status(&self) -> Status {
        Engine::status(self)
    }
    fn poke(&self) {
        Engine::poke(self)
    }
    fn on_status(&self, listener: Box<dyn FnMut(&Status) + Send>) {
        Engine::on_status(self, listener)
    }
    fn dsp(&self) -> Arc<Dsp> {
        self.dsp.clone()
    }
}
