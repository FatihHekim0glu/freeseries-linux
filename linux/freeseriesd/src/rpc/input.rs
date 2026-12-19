//! owned by WP15: set_hotkeys, idle_seconds; event `hotkey`.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
