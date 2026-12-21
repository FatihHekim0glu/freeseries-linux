//! owned by WP14: set_tray_menu, starts_with_windows, set_starts_with_windows, open_ui, asm_*; events `tray`, `raise`, `quit`.
//!
//! The commands keep the Windows shell's names (`starts_with_windows` is "Start on login" here). Replies
//! that wait for D-Bus use `Call::later`, so the main loop never blocks. Events:
//! - `tray` (a string: the menu entry's id) from `dbus/sni.rs`, for entries the daemon does not handle;
//! - `raise` (`{token, page}`) from `ui_launch::open` and from the socket's second-window `hello`;
//! - `quit` (null) from the exit hook in `ui_launch.rs`, when the daemon ends by `Quit`.

use serde_json::Value;

use super::{Call, Handled};
use crate::dbus::{menu::TrayItem, sni, systemd};

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "set_tray_menu" => set_tray_menu(call).into(),
        "starts_with_windows" => starts_with_windows(call),
        "set_starts_with_windows" => set_starts_with_windows(call),
        "open_ui" => open_ui(call).into(),
        "asm_status" => crate::asm::status(call),
        "asm_takeover" => crate::asm::takeover(call),
        "asm_giveback" => crate::asm::giveback(call),
        // Debug aids for `freeseriesd ctl` and the tests: what the tray shows, and the two things
        // `DesktopSink` does for the daemon's own modules.
        "tray_state" => Handled::Now(Ok(sni::state())),
        "tray_tooltip" => ctl_only(call, |call| {
            let lines: Vec<String> = call.get("lines")?;
            desktop()?.tooltip(&lines);
            Ok(Value::Null)
        }),
        "notify" => ctl_only(call, |call| {
            let (summary, body): (String, String) = (call.get("summary")?, call.get("body")?);
            desktop()?.notify(&summary, &body);
            Ok(Value::Null)
        }),
        _ => Handled::NotMine,
    }
}

fn desktop() -> Result<std::rc::Rc<dyn crate::DesktopSink>, String> {
    crate::daemon::cx()
        .desktop()
        .ok_or_else(|| "there is no session bus: no tray and no notifications".to_string())
}

/// The commands only `freeseriesd ctl` may send (the window has no use for them).
fn ctl_only(call: &Call, f: impl FnOnce(&Call) -> Result<Value, String>) -> Handled {
    match call.peer() {
        Some((crate::ipc::Peer::Ctl, _)) => f(call).into(),
        _ => Handled::Now(Err(format!("{} is a ctl command", call.cmd))),
    }
}

/// "Start on login" refuses in a development build (debug build, or the dev instance), as the Windows shell
/// does: it would enable the installed app's unit. `FREESERIES_ALLOW_AUTOSTART` lets tests through.
pub fn autostart_refused(debug_build: bool, dev_instance: bool, allowed: bool) -> bool {
    (debug_build || dev_instance) && !allowed
}

fn set_tray_menu(call: &Call) -> Result<Value, String> {
    // The daemon builds its own menu (Stage 2); a window's would replace it.
    if matches!(call.peer(), Some((crate::ipc::Peer::Ui, _))) {
        return Err("the daemon owns the tray menu".into());
    }
    let items: Vec<TrayItem> = call.get("items")?;
    sni::set_menu(&items);
    Ok(Value::Null)
}

fn starts_with_windows(call: &Call) -> Handled {
    let reply = call.later();
    systemd::autostart(move |r| reply.send(r.map(Value::Bool)));
    Handled::Later
}

/// "Start on login" toggles the user unit over D-Bus (a development build refuses, see `autostart_refused`).
fn set_starts_with_windows(call: &Call) -> Handled {
    let enabled: bool = match call.get("enabled") {
        Ok(v) => v,
        Err(e) => return Handled::Now(Err(e)),
    };
    if autostart_refused(
        cfg!(debug_assertions),
        crate::daemon::cx().instance.is_dev(),
        std::env::var_os("FREESERIES_ALLOW_AUTOSTART").is_some(),
    ) {
        return Handled::Now(Err(
            "Start on login only works in the installed app, not in a development build.".into(),
        ));
    }
    let reply = call.later();
    systemd::set_autostart(enabled, move |r| reply.send(r.map(|()| Value::Null)));
    Handled::Later
}

fn open_ui(call: &Call) -> Result<Value, String> {
    let page: Option<String> = call.get("page")?;
    if let Some(p) = page.as_deref()
        && !matches!(p, "ear" | "compare")
    {
        return Err(format!("open_ui: no page {p:?}"));
    }
    crate::ui_launch::open_command(page.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_development_build_does_not_touch_the_installed_unit() {
        assert!(
            !autostart_refused(false, false, false),
            "the installed app may"
        );
        assert!(
            autostart_refused(true, false, false),
            "a debug build refuses, as on Windows"
        );
        assert!(
            autostart_refused(false, true, false),
            "so does the dev instance"
        );
        assert!(!autostart_refused(true, true, true), "tests opt in");
    }
}
