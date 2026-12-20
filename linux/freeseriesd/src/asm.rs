//! owned by WP14: Arctis Sound Manager coexistence: who drives the headset (`asm_status`, `asm_takeover`, `asm_giveback`).

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
