//! WP26: the Stage 2 switch itself. With every area running and `hello.owns` listing all nine, a tray host
//! being present must NOT make the daemon launch the UI hidden at login (the tray is the way in); a click on
//! the tray icon then opens the window visible (no `--minimized`). Fake desktop services on the sandbox's
//! private session bus (the `dbus_support` harness of WP14). Ignored by default:
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --profile dist -p freeseriesd --test dbus_stage2 -- --ignored
//! ```
#![cfg(target_os = "linux")]

mod dbus_support;

use std::time::Duration;

use dbus_support::*;
use serde_json::json;

const SHORT: Duration = Duration::from_secs(10);
const UNITS: [(&str, &str, &str, &str); 1] =
    [("freeseriesd.service", "loaded", "active", "disabled")];

#[test]
#[ignore]
fn stage2_makes_no_hidden_launch_at_login_and_a_tray_click_opens_the_window() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, true, &[("REC", rec.to_str().unwrap())]);
    // No FREESERIES_*_FORCE and no FREESERIES_OWNS_ALL: the flipped consts alone make the daemon own everything.
    let daemon = start_daemon("dbus-stage2.log", &ui, &rec, &[]);
    let service = format!("org.kde.StatusNotifierItem-{}-1", daemon.pid());
    mocks
        .log
        .wait(&format!("watcher Register {service}"), 1, SHORT);

    // The daemon says it owns everything: that is what turns the hidden launch off.
    let (mut c, _) = freeseriesd::ipc::client::Client::connect(&socket()).unwrap();
    let hello = c
        .call(
            "hello",
            json!({ "client": "ui", "pid": std::process::id() }),
        )
        .unwrap();
    assert_eq!(hello["owns"].as_array().unwrap().len(), 9, "{hello}");

    // Stage 1 launches here (dbus_desktop.rs asserts "ARGV --minimized" and a transient unit); Stage 2 does not.
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(
        mocks.log.count("systemd StartTransientUnit"),
        0,
        "{:?}",
        mocks.log.lines()
    );
    assert!(
        std::fs::read_to_string(&rec).unwrap_or_default().is_empty(),
        "the UI was launched at login in Stage 2"
    );
    drop(c);

    // The tray host clicks the icon: the window opens, visible.
    let host = Host::new(&service);
    host.item_call("ProvideXdgActivationToken", |m| m.append1("tok-open"));
    host.item_call("Activate", |m| m.append2(0i32, 0i32));
    let run = recorded(&rec, 1, SHORT);
    assert_eq!(run[0], "ARGV ", "no --minimized on a click: {run:?}");
    assert_eq!(run[1], "TOKEN tok-open", "{run:?}");
    assert_eq!(mocks.log.count("systemd StartTransientUnit"), 1);
}
