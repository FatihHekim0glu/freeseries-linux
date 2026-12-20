//! owned by WP13: The headset worker thread, ownership of the headset between instances (`headset-owner`), and `freeseriesd headset-release`.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}

/// `freeseriesd headset-release` (ExecStopPost): clears a frozen OLED and the dial, but only if this
/// instance owned the headset. Returns the exit code.
pub fn release_cli() -> i32 {
    0
}
