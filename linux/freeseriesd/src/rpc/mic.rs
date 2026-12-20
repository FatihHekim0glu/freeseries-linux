//! owned by WP12: list_mics, set_mic, set_mic_strength, set_mic_volume, set_mic_eq, set_mic_analysing, mic_spectrum, mic_snapshot, mic_level, open_cable_site.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
