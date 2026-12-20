//! owned by WP14: set_tray_menu, starts_with_windows, set_starts_with_windows, open_ui, asm_*; events `tray`, `raise`, `quit`.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
