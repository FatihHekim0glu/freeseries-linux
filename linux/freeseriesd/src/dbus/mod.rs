//! The session bus (plan §11.3 to §11.6), on the PipeWire main loop through libdbus (`dbus`,
//! `dbus-crossroads`; no zbus, no tokio). WP06 declares the modules; their owners fill them in.
//!
//! This module shadows the `dbus` crate inside the daemon: write crate paths as `::dbus::...`
//! (pre-work dbus-desktop).

pub mod conn;
pub mod menu;
pub mod notify;
pub mod portal;
pub mod sni;
pub mod systemd;
