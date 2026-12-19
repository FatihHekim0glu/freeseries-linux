//! owned by WP09: `Engine::start` with the PipeWire backend and the last plan; Linux `Timing` (retry 500 ms, watch 30 s); pokes on graph changes. Stores the engine with `Daemon::set_engine`.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
