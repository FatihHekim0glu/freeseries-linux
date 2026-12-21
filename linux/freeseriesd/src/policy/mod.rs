//! owned by WP20: the policy that Stage 2 moves from the UI into the daemon, one area at a time
//! (plan §15). WP06 declares the modules below; `rpc::owns` reads each area's `OWNED` flag.

pub mod actions;
pub mod agent;
pub mod autoeq;
pub mod builtin;
pub mod dial;
pub mod eqmath;
pub mod fdlibm;
pub mod follow;
pub mod jsnum;
pub mod microute;
pub mod oled_font;
pub mod ordmap;
pub mod placement;
pub mod plan;
pub mod screen;
pub mod settings;
pub mod tray;

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): the policy areas the daemon owns start after the engine.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    // Each area starts even when an earlier one failed; the first error is reported.
    let results = [
        plan::start(cx),
        tray::start(cx),
        actions::start(cx),
        placement::start(cx),
        dial::start(cx),
        agent::start(cx),
        screen::start(cx),
        crate::rpc::ui_s0::start(cx),
        crate::rpc::ui_eq::start(cx),
    ];
    results.into_iter().collect()
}
