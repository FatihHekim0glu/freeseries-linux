//! No idle wakeups, even with text focused. Slint 1.19 starts its caret-blink timer on focus for every TextInput,
//! read-only ones too (the Log lines, the MCP hint, the version), and it keeps firing for as long as the text keeps
//! focus. It does not start the timer when the platform's `cursor_flash_cycle()` is zero. So the winit backend is
//! wrapped: every method is passed through, only that one answers zero. Trade-off: the caret in an editable field
//! is steady, not blinking.
use std::rc::Rc;
use std::time::Duration;

use i_slint_backend_winit::Backend;
use slint::platform::{Clipboard, EventLoopProxy, Platform, PlatformError, WindowAdapter};

struct Quiet(Backend);

impl Platform for Quiet {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        self.0.create_window_adapter()
    }
    fn run_event_loop(&self) -> Result<(), PlatformError> {
        self.0.run_event_loop()
    }
    fn process_events(&self, t: Option<Duration>, k: i_slint_core::InternalToken) -> Result<std::ops::ControlFlow<()>, PlatformError> {
        self.0.process_events(t, k)
    }
    fn bind_context(&self, c: i_slint_core::SlintContextWeak, k: i_slint_core::InternalToken) {
        self.0.bind_context(c, k)
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        self.0.new_event_loop_proxy()
    }
    fn duration_since_start(&self) -> Duration {
        self.0.duration_since_start()
    }
    fn click_interval(&self) -> Duration {
        self.0.click_interval()
    }
    fn cursor_flash_cycle(&self) -> Duration {
        Duration::ZERO
    }
    fn set_clipboard_text(&self, text: &str, c: Clipboard) {
        self.0.set_clipboard_text(text, c)
    }
    fn clipboard_text(&self, c: Clipboard) -> Option<String> {
        self.0.clipboard_text(c)
    }
    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        self.0.open_url(url)
    }
}

/// Call first, before any window and before `set_xdg_app_id`: it installs the platform itself (a backend selector
/// would install one first and make this a no-op).
pub fn install() -> Result<(), String> {
    let b = Backend::new().map_err(|e| e.to_string())?;
    slint::platform::set_platform(Box::new(Quiet(b))).map_err(|e| e.to_string())
}
