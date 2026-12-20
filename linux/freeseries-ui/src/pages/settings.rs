//! Package page "settings": owned by the package that builds it. `init` is called once from main.rs after the window
//! exists. Fill the `SettingsState` global (ui/pages/settings.slint), register callbacks, and use:
//!   client.call / on_event / settings_get / patch / on_settings   (src/client.rs)
//!   shell::on_page(|page, channel| ..)   start / stop streams when the page is shown or left (src/shell.rs)
//!   shell::toast(..)                      errors for the user;  portal::open / save  file dialogs;  draw::Canvas
use crate::AppWindow;
use crate::client::Client;

pub fn init(_app: &AppWindow, _client: &Client) {}
