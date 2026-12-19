//! owned by WP07: The channel sinks and `freeseries.mic` (`support.null-audio-sink` adapters, plan §6.1), created from state.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
