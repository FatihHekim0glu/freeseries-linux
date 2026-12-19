//! owned by WP12: The mic path: capture, `mic::Voice` on the data thread, `freeseries.mic` as the virtual source.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
