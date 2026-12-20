//! owned by WP16: The MCP endpoint (`shared::agent`) on 127.0.0.1, port by instance, while agent access is on.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
