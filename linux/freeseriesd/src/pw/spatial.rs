//! owned by WP27: (optional) Level 2 spatial: a binaural filter-chain in front of the engine.

use std::rc::Rc;

use crate::daemon::Daemon;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}
