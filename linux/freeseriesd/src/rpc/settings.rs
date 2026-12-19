//! owned by WP20: state_get, settings_patch; event `settings-changed`.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
