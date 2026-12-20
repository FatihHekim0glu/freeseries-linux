//! owned by WP15: org.freedesktop.portal.GlobalShortcuts: the hotkeys.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
