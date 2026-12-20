//! owned by WP16: about, open_log_folder, log_subscribe; event `log`.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
