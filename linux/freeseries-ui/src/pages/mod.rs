//! One module per later package; each has `pub fn init(app, client)` and owns its own file only.
pub mod compare;
pub mod devices;
pub mod eartest;
pub mod eq;
pub mod headset;
pub mod mic;
pub mod mixer;
pub mod presets;
pub mod settings;

use crate::AppWindow;
use crate::client::Client;

pub fn init_all(app: &AppWindow, client: &Client) {
    eq::init(app, client);
    presets::init(app, client);
    mixer::init(app, client);
    devices::init(app, client);
    mic::init(app, client);
    headset::init(app, client);
    compare::init(app, client);
    eartest::init(app, client);
    settings::init(app, client);
}
