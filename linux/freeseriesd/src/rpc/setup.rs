//! owned by WP07: install_device, name_device (no-op), add_channel_device.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
