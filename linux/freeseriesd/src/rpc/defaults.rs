//! owned by WP11: default_output, make_default, open_sound_settings.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
