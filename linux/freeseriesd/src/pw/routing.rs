//! owned by WP10: Per-app routing: `audio_apps`, `assign_app` through `target.object`, `release_apps` at Quit.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
