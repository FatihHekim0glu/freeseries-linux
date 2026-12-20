//! owned by WP13: headset_state, headset_features, headset_set, display_draw, display_release, set_dial; event `headset`.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
