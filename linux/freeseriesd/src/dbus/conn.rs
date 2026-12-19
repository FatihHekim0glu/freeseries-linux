//! owned by WP14: The session-bus connection on the main loop: libdbus fd as an `add_io` source, write interest and call deadlines from an iteration hook.

// The crates this side is built on, declared by WP06 (remove once used).
use ::dbus as _;
use dbus_crossroads as _;
use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
