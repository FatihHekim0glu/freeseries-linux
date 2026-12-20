//! owned by WP20: settings.json owned by the daemon: migrate, patch, atomic throttled writes (`paths::write_atomic`, `WriteThrottle`).

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
pub const OWNED: bool = false;
