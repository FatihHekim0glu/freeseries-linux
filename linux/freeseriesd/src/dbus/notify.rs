//! owned by WP14: org.freedesktop.Notifications (`DesktopSink::notify`).
//!
//! One `Notify` call per failure after HICCUP (plan §11.8); the decision is `Failing`'s (WP05), this only
//! builds the message and sends it. `desktop-entry` lets Plasma group the notification under the app and
//! apply the user's per-app settings. No notification service on the bus is not an error worth more than a
//! log line.

use ::dbus::Message;
use ::dbus::arg::{IterAppend, Variant};
use ::dbus::strings::Signature;

use super::conn::{conn, err_text, is_absent, mcall};

pub const DEST: &str = "org.freedesktop.Notifications";
pub const PATH: &str = "/org/freedesktop/Notifications";
/// The desktop file's name without `.desktop` (`packaging/desktop`).
pub const DESKTOP_ENTRY: &str = "dev.freeseries.app";

/// `Notify(app_name, replaces_id, app_icon, summary, body, actions, hints, expire_timeout) -> u`.
pub fn message(app_name: &str, desktop_entry: &str, summary: &str, body: &str) -> Message {
    let mut m = mcall(DEST, PATH, DEST, "Notify");
    let mut ia = IterAppend::new(&mut m);
    ia.append(app_name);
    ia.append(0u32);
    ia.append(desktop_entry); // app_icon: an icon name is fine
    ia.append(summary);
    ia.append(body);
    ia.append_array(&Signature::from("s"), |_| {});
    ia.append_dict(&Signature::from("s"), &Signature::from("v"), |d| {
        d.append_dict_entry(|e| {
            e.append("desktop-entry");
            e.append(Variant(desktop_entry));
        });
        d.append_dict_entry(|e| {
            e.append("urgency");
            e.append(Variant(1u8)); // normal
        });
    });
    ia.append(-1i32);
    m
}

/// `DesktopSink::notify`. The Windows shell titles its notifications "FreeSeries" and puts the problem in
/// the body; `summary` is that title.
pub fn notify(summary: &str, body: &str) {
    let Some(conn) = conn() else { return };
    let Some(cx) = crate::daemon::try_cx() else {
        return;
    };
    let msg = message(
        super::sni::product(cx.instance),
        DESKTOP_ENTRY,
        summary,
        body,
    );
    conn.call(msg, |r| match r {
        Ok(_) => {}
        Err(e) if is_absent(&e) => log::info!("notify: no notification service on the bus"),
        Err(e) => log::warn!("notify: {}", err_text(&e)),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::conn::signature_of;

    #[test]
    fn the_call_has_the_notify_signature_and_hints() {
        let m = message(
            "FreeSeries",
            DESKTOP_ENTRY,
            "FreeSeries",
            "No sound: the headset is gone",
        );
        assert_eq!(m.destination().as_deref(), Some(DEST));
        assert_eq!(m.member().as_deref(), Some("Notify"));
        assert_eq!(signature_of(&m), "susssasa{sv}i");
    }
}
