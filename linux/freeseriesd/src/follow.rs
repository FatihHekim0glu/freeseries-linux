//! owned by WP11: Follow the engine: the tray tooltip and notifications from `Failing`, hand-back of the default output when the engine stops or comes back.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
