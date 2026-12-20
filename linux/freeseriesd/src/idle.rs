//! owned by WP15: Wayland ext-idle-notify-v1 over `wayland-client` (no Connection::connect_to_env), only while the headset screen needs it.

// The crates this side is built on, declared by WP06 (remove once used).
use std::rc::Rc;
use wayland_client as _;
use wayland_protocols as _;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
