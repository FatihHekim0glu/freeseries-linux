//! owned by WP10: audio_apps, assign_app, app_icon.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
