//! owned by WP14: Starting the UI: `systemd-run --user` as app-dev.freeseries.app@<pid>x<n>.service, the setsid fallback, the activation token. Stage 1 launches it hidden at start-up.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
