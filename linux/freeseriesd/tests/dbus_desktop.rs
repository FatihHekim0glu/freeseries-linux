//! The desktop side of the daemon against fake desktop services on the sandbox's private session bus
//! (WP14 acceptance): the tray, the notifications, "Start on login", and launching the UI. Ignored by
//! default: run inside `tools/pw-sandbox/run.sh`, one test at a time (they share the bus names and the
//! daemon's socket):
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test dbus_desktop -- --ignored --test-threads=1
//! ```
#![cfg(target_os = "linux")]

mod dbus_support;

use std::time::Duration;

use dbus::arg::{RefArg, Variant};
use dbus_support::*;
use serde_json::{Value, json};
use std::collections::HashMap;

const SHORT: Duration = Duration::from_secs(10);
const UNITS: [(&str, &str, &str, &str); 1] =
    [("freeseriesd.service", "loaded", "active", "disabled")];

fn item(name: &str, checked: Option<bool>) -> Value {
    match checked {
        Some(c) => json!({ "id": name, "label": name, "checked": c }),
        None => json!({ "id": name, "label": name }),
    }
}

/// Stage 1 start-up, the tray's registration, the menu mirrored from `set_tray_menu`, its diffing, the
/// tooltip, a click that raises the window with its activation token, one that launches it, and Quit.
#[test]
#[ignore]
fn the_tray_registers_mirrors_the_menu_and_launches_or_raises_the_ui() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, true, &[("REC", rec.to_str().unwrap())]);
    let daemon = start_daemon("dbus-tray.log", &ui, &rec, &[]);
    let service = format!("org.kde.StatusNotifierItem-{}-1", daemon.pid());

    // The registration, and the Stage 1 launch: hidden, as a transient unit of its own.
    mocks
        .log
        .wait(&format!("watcher Register {service}"), 1, SHORT);
    let first = recorded(&rec, 1, SHORT);
    assert_eq!(first[0], "ARGV --minimized", "{first:?}");
    let launch = mocks.log.wait("systemd StartTransientUnit", 1, SHORT);
    assert!(
        launch[0].contains(&format!(
            "app-dev.freeseries.app@{}x1.service",
            daemon.pid()
        )),
        "{launch:?}"
    );
    assert!(launch[0].contains("slice=app.slice"), "{launch:?}");
    assert!(
        launch[0].contains(&format!(
            "exec={} {} --minimized",
            ui.display(),
            ui.display()
        )),
        "{launch:?}"
    );
    assert_eq!(
        mocks.log.count("systemd ListUnitsByPatterns"),
        1,
        "asks whether a UI unit still runs first"
    );

    // What a host sees.
    let host = Host::new(&service);
    assert_eq!(host.item_prop("IconName"), "dev.freeseries.app");
    assert_eq!(host.item_prop("ItemIsMenu"), "0");
    assert_eq!(host.item_prop("Status"), "Active");
    assert_eq!(host.item_prop("Menu"), "/MenuBar");
    assert!(host.item_prop("ToolTip").contains("FreeSeries"));
    let (rev0, layout) = host.menu_layout();
    assert_eq!(
        layout.outline(),
        ["Open FreeSeries", "-", "Quit (stops audio processing)"]
    );

    // The menu follows set_tray_menu, with the Windows shell's frame around it.
    let mut window = Window::open();
    host.listen("type='signal',interface='com.canonical.dbusmenu'");
    host.listen("type='signal',interface='org.kde.StatusNotifierItem'");
    let tree = |bypass: bool| {
        json!([
            { "id": "outputs", "label": "Play on", "items": [item("output:pw:a", Some(true)), item("output:pw:b", Some(false))] },
            item("bypass", Some(bypass)),
            { "id": "x", "label": "-" },
            item("running", Some(true)),
        ])
    };
    let set = |window: &mut Window, tree: Value, id: u64| {
        window.send(json!({ "id": id, "cmd": "set_tray_menu", "args": { "items": tree } }));
        let r = window.wait(|v| v["id"] == id, SHORT);
        assert_eq!(r["ok"], Value::Null, "{r}");
        assert!(r.get("err").is_none(), "{r}");
    };
    set(&mut window, tree(true), 1);
    assert_eq!(host.signals(Duration::from_millis(300)), ["LayoutUpdated"]);
    let (rev1, layout) = host.menu_layout();
    assert!(rev1 > rev0);
    assert_eq!(
        layout.outline(),
        [
            "Open FreeSeries",
            "-",
            "Play on",
            "  output:pw:a [x]",
            "  output:pw:b [ ]",
            "bypass [x]",
            "-",
            "running [x]",
            "-",
            "Quit (stops audio processing)",
        ]
    );
    // The same tree again: nothing is sent. A flipped check mark: properties only, same revision.
    set(&mut window, tree(true), 2);
    assert!(
        host.signals(Duration::from_millis(300)).is_empty(),
        "an identical menu says nothing"
    );
    set(&mut window, tree(false), 3);
    assert_eq!(
        host.signals(Duration::from_millis(300)),
        ["ItemsPropertiesUpdated"]
    );
    let (rev2, layout) = host.menu_layout();
    assert_eq!(rev2, rev1);
    assert_eq!(layout.find("bypass").unwrap().toggle, Some(0));

    // The tooltip: the name, then the problems; a problem asks for attention.
    ctl(
        "tray_tooltip",
        json!({ "lines": ["FreeSeries", "No sound: the headset is gone"] }),
    )
    .unwrap();
    assert_eq!(
        host.signals(Duration::from_millis(300)),
        ["NewToolTip", "NewStatus"]
    );
    assert!(
        host.item_prop("ToolTip")
            .contains("No sound: the headset is gone")
    );
    assert_eq!(host.item_prop("Status"), "NeedsAttention");
    ctl("tray_tooltip", json!({ "lines": ["FreeSeries"] })).unwrap();
    assert_eq!(
        host.signals(Duration::from_millis(300)),
        ["NewToolTip", "NewStatus"]
    );
    assert_eq!(host.item_prop("Status"), "Active");
    ctl("tray_tooltip", json!({ "lines": ["FreeSeries"] })).unwrap();
    assert!(
        host.signals(Duration::from_millis(200)).is_empty(),
        "an unchanged tooltip says nothing"
    );

    // A click on one of the UI's items goes to the window; "Open" with a window open raises it.
    let (_, layout) = host.menu_layout();
    host.menu_click(layout.find("bypass").unwrap().id);
    assert_eq!(window.event("tray", SHORT), json!("bypass"));
    host.item_call("ProvideXdgActivationToken", |m| m.append1("tok-raise"));
    host.item_call("Activate", |m| m.append2(0i32, 0i32));
    assert_eq!(
        window.event("raise", SHORT),
        json!({ "token": "tok-raise", "page": null })
    );
    assert_eq!(
        mocks.log.count("systemd StartTransientUnit"),
        1,
        "no second window"
    );

    // No window open: Activate launches it, visible, with the token the host gave.
    drop(window);
    std::thread::sleep(Duration::from_millis(200));
    host.item_call("ProvideXdgActivationToken", |m| m.append1("tok-launch"));
    host.item_call("Activate", |m| m.append2(0i32, 0i32));
    let two = recorded(&rec, 2, SHORT);
    assert_eq!(
        (two[5].as_str(), two[6].as_str()),
        ("ARGV ", "TOKEN tok-launch"),
        "{two:?}"
    );
    let second = mocks.log.wait("systemd StartTransientUnit", 2, SHORT);
    assert!(
        second[1].contains("x2.service") && second[1].contains("XDG_ACTIVATION_TOKEN=tok-launch"),
        "{second:?}"
    );
    // The token is spent: the next launch gets none.
    ctl("open_ui", json!({ "page": "ear" })).unwrap();
    let three = recorded(&rec, 3, SHORT);
    assert_eq!(
        (three[10].as_str(), three[11].as_str()),
        ("ARGV --page ear", "TOKEN "),
        "{three:?}"
    );
    assert!(ctl("open_ui", json!({ "page": "nonsense" })).is_err());

    // Quit: the window is told, and the daemon ends with 0.
    let mut window = Window::open();
    let (_, layout) = host.menu_layout();
    host.menu_click(layout.find("Quit (stops audio processing)").unwrap().id);
    window.event("quit", SHORT);
    let mut daemon = daemon;
    let t0 = std::time::Instant::now();
    let status = loop {
        if let Some(s) = daemon.0.try_wait().unwrap() {
            break s;
        }
        assert!(t0.elapsed() < SHORT, "the daemon did not end after Quit");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.code(), Some(0));
}

/// A plasmashell or kded6 restart: the new watcher gets the registration again.
#[test]
#[ignore]
fn the_tray_registers_again_when_the_watcher_restarts() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, false, &[]);
    let daemon = start_daemon("dbus-watcher.log", &ui, &rec, &[]);
    let service = format!("org.kde.StatusNotifierItem-{}-1", daemon.pid());
    mocks
        .log
        .wait(&format!("watcher Register {service}"), 1, SHORT);
    mocks.cmd("watcher stop");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        mocks.log.count("watcher Register"),
        1,
        "nothing to register with while it is gone"
    );
    mocks.cmd("watcher start");
    mocks
        .log
        .wait(&format!("watcher Register {service}"), 2, SHORT);
    assert_eq!(
        mocks.log.count("systemd StartTransientUnit"),
        1,
        "a new watcher does not launch the UI again"
    );
}

/// Without a StatusNotifierWatcher nobody could see the tray, so the window opens at start (§11.3).
#[test]
#[ignore]
fn no_watcher_opens_the_window_at_start() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, true, &[("REC", rec.to_str().unwrap())]);
    mocks.cmd("watcher stop");
    std::thread::sleep(Duration::from_millis(200));
    let _daemon = start_daemon("dbus-nowatcher.log", &ui, &rec, &[]);
    let run = recorded(&rec, 1, SHORT);
    assert_eq!(run[0], "ARGV ", "visible: no --minimized, {run:?}");
}

/// A UI unit that outlived the previous daemon is still reconnecting: no second window at start.
#[test]
#[ignore]
fn a_surviving_ui_unit_is_not_started_twice() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, true, &[("REC", rec.to_str().unwrap())]);
    mocks.cmd("transient add app-dev.freeseries.app@999x1.service");
    let daemon = start_daemon("dbus-survivor.log", &ui, &rec, &[]);
    mocks.log.wait(
        &format!(
            "watcher Register org.kde.StatusNotifierItem-{}-1",
            daemon.pid()
        ),
        1,
        SHORT,
    );
    mocks.log.wait("systemd ListUnitsByPatterns", 1, SHORT);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(mocks.log.count("systemd StartTransientUnit"), 0);
    assert!(!rec.exists());
}

/// The user manager cannot start the unit: the daemon starts the UI itself (posix_spawn plus setsid).
#[test]
#[ignore]
fn the_ui_is_started_directly_when_systemd_refuses() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, false, &[]);
    mocks.cmd("transient fail");
    let daemon = start_daemon("dbus-fallback.log", &ui, &rec, &[]);
    let run = recorded(&rec, 1, SHORT);
    assert_eq!(run[0], "ARGV --minimized");
    let pid: u32 = run[3].strip_prefix("PID ").unwrap().parse().unwrap();
    let sid: u32 = run[4].strip_prefix("SID ").unwrap().parse().unwrap();
    assert_eq!(
        sid, pid,
        "its own session, so it does not share the daemon's terminal or process group"
    );
    assert_ne!(pid, daemon.pid());
    assert_eq!(
        mocks.log.count("systemd StartTransientUnit"),
        1,
        "tried the manager first"
    );
    // Reaped once it exits: no zombie child of the daemon.
    std::thread::sleep(Duration::from_millis(500));
    let zombies = std::fs::read_to_string(format!(
        "/proc/{}/task/{}/children",
        daemon.pid(),
        daemon.pid()
    ))
    .unwrap_or_default();
    assert!(zombies.trim().is_empty(), "left children: {zombies}");
}

/// One Notify per call, grouped under the app by its desktop entry; nothing without a notification service.
#[test]
#[ignore]
fn a_notification_is_one_notify_call() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, false, &[]);
    let _daemon = start_daemon("dbus-notify.log", &ui, &rec, &[]);
    ctl(
        "notify",
        json!({ "summary": "FreeSeries", "body": "No sound: the headset is gone" }),
    )
    .unwrap();
    let got = mocks.log.wait("notify Notify", 1, SHORT);
    assert_eq!(
        got[0],
        "notify Notify app=FreeSeries icon=dev.freeseries.app summary=FreeSeries body=No sound: the headset is gone actions=0 hints=desktop-entry:dev.freeseries.app,urgency:1 timeout=-1"
    );
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(mocks.log.count("notify Notify"), 1);
}

/// "Start on login" is the user unit's file state, toggled over D-Bus.
#[test]
#[ignore]
fn start_on_login_enables_and_disables_the_user_unit() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(
        &[("freeseriesd.service", "loaded", "active", "disabled")],
        false,
        &[],
    );
    let _daemon = start_daemon("dbus-autostart.log", &ui, &rec, &[]);
    assert_eq!(ctl("starts_with_windows", json!({})), Ok(json!(false)));
    assert_eq!(
        ctl("set_starts_with_windows", json!({ "enabled": true })),
        Ok(Value::Null)
    );
    assert_eq!(
        mocks.log.with("systemd EnableUnitFiles"),
        ["systemd EnableUnitFiles freeseriesd.service runtime=false force=false"]
    );
    assert_eq!(mocks.log.count("systemd Reload"), 1);
    assert_eq!(ctl("starts_with_windows", json!({})), Ok(json!(true)));
    assert_eq!(
        ctl("set_starts_with_windows", json!({ "enabled": false })),
        Ok(Value::Null)
    );
    assert_eq!(
        mocks.log.with("systemd DisableUnitFiles"),
        ["systemd DisableUnitFiles freeseriesd.service runtime=false"]
    );
    assert_eq!(ctl("starts_with_windows", json!({})), Ok(json!(false)));
    // A unit that is not installed is simply off.
    mocks.cmd("unit freeseriesd.service not-found inactive -");
    assert_eq!(ctl("starts_with_windows", json!({})), Ok(json!(false)));
    assert!(
        ctl("set_starts_with_windows", json!({})).is_err(),
        "enabled is required"
    );
}

/// What Plasma asks of the menu besides GetLayout: GetGroupProperties, GetProperty, a filtered and a
/// depth-limited GetLayout, AboutToShow(Group), EventGroup with an unknown id, and all 16 SNI properties.
/// Idle afterwards: one thread, no voluntary context switches.
#[test]
#[ignore]
fn the_menu_answers_what_plasma_asks() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, true, &[("REC", rec.to_str().unwrap())]);
    let daemon = start_daemon("dbus-menu.log", &ui, &rec, &[]);
    let service = format!("org.kde.StatusNotifierItem-{}-1", daemon.pid());
    mocks
        .log
        .wait(&format!("watcher Register {service}"), 1, SHORT);
    let host = Host::new(&service);
    let mut window = Window::open();
    let tree = json!([
        { "id": "outputs", "label": "Play on", "items": [item("output:pw:a", Some(true)), item("output:pw:b", Some(false))] },
        item("bypass", Some(true)),
    ]);
    window.send(json!({ "id": 1, "cmd": "set_tray_menu", "args": { "items": tree } }));
    assert!(window.wait(|v| v["id"] == 1, SHORT).get("err").is_none());

    assert_eq!(
        host.item_props().len(),
        16,
        "every KF6 property is served: {:?}",
        host.item_props()
    );
    let (_, layout) = host.menu_layout();
    let bypass = layout.find("bypass").unwrap().id;
    let outputs = layout.find("Play on").unwrap().id;

    // GetGroupProperties: unknown ids are skipped, and only the names asked for come back.
    let m = host
        .menu_msg("GetGroupProperties")
        .append2(vec![bypass, 9999], vec!["toggle-state".to_string()]);
    #[allow(clippy::type_complexity)]
    let rows: Vec<(i32, HashMap<String, Variant<Box<dyn RefArg>>>)> =
        host.raw(m).unwrap().read1().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, bypass);
    assert_eq!(rows[0].1["toggle-state"].0.as_i64(), Some(1));
    assert_eq!(rows[0].1.len(), 1);

    // GetProperty, and an unknown property or id is InvalidArgs.
    let m = host.menu_msg("GetProperty").append2(bypass, "label");
    assert_eq!(
        host.raw(m).unwrap().read1::<Variant<String>>().unwrap().0,
        "bypass"
    );
    for (id, name) in [(bypass, "nonsense"), (9999, "label")] {
        let err = host
            .raw(host.menu_msg("GetProperty").append2(id, name))
            .unwrap_err();
        assert_eq!(
            err.name(),
            Some("org.freedesktop.DBus.Error.InvalidArgs"),
            "{id} {name}"
        );
    }

    // GetLayout: depth 0 gives just the item, a property filter cuts the properties, an unknown id fails.
    let m = host
        .menu_msg("GetLayout")
        .append3(outputs, 0i32, vec!["label".to_string()]);
    let r = host.raw(m).unwrap();
    let text = format!("{:?}", r.get_items());
    assert!(
        text.contains("Play on") && !text.contains("output:pw:a"),
        "{text}"
    );
    let err = host
        .raw(
            host.menu_msg("GetLayout")
                .append3(9999i32, -1i32, Vec::<String>::new()),
        )
        .unwrap_err();
    assert_eq!(err.name(), Some("org.freedesktop.DBus.Error.InvalidArgs"));

    // AboutToShow says "no update needed"; AboutToShowGroup reports the unknown id.
    assert!(
        !host
            .raw(host.menu_msg("AboutToShow").append1(0i32))
            .unwrap()
            .read1::<bool>()
            .unwrap()
    );
    let (needed, errors): (Vec<i32>, Vec<i32>) = host
        .raw(
            host.menu_msg("AboutToShowGroup")
                .append1(vec![bypass, 9999]),
        )
        .unwrap()
        .read2()
        .unwrap();
    assert_eq!((needed, errors), (vec![], vec![9999]));

    // EventGroup: the known click arrives, the unknown id comes back as an error.
    let events = vec![
        (bypass, "clicked".to_string(), Variant(0i32), 0u32),
        (9999, "clicked".to_string(), Variant(0i32), 0u32),
    ];
    let errors: Vec<i32> = host
        .raw(host.menu_msg("EventGroup").append1(events))
        .unwrap()
        .read1()
        .unwrap();
    assert_eq!(errors, vec![9999]);
    assert_eq!(window.event("tray", SHORT), json!("bypass"));

    // Idle: one thread, no voluntary context switches.
    std::thread::sleep(Duration::from_millis(500));
    let read = |key: &str| -> u64 {
        let text = std::fs::read_to_string(format!("/proc/{}/status", daemon.pid())).unwrap();
        text.lines()
            .find(|l| l.starts_with(key))
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap()
    };
    // The main loop, plus the headset thread (WP13) that exists from start-up: nothing from the desktop side.
    let mut tasks: Vec<String> = std::fs::read_dir(format!("/proc/{}/task", daemon.pid()))
        .unwrap()
        .flatten()
        .map(|t| {
            std::fs::read_to_string(t.path().join("comm"))
                .unwrap_or_default()
                .trim()
                .to_string()
        })
        .collect();
    tasks.sort();
    assert_eq!(
        tasks,
        ["freeseriesd", "headset"],
        "no thread of the desktop side"
    );
    let before = read("voluntary_ctxt_switches");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        read("voluntary_ctxt_switches") - before,
        0,
        "idle wakeups in 3 s"
    );
}

/// A watcher that is absent at start opens the window; when it appears later the tray registers, and no
/// second UI starts.
#[test]
#[ignore]
fn a_watcher_that_appears_later_registers_without_a_second_ui() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let mocks = Mocks::start(&UNITS, true, &[("REC", rec.to_str().unwrap())]);
    mocks.cmd("watcher stop");
    std::thread::sleep(Duration::from_millis(200));
    let daemon = start_daemon("dbus-late-watcher.log", &ui, &rec, &[]);
    let run = recorded(&rec, 1, SHORT);
    assert_eq!(run[0], "ARGV ", "visible at start: {run:?}");
    mocks.cmd("watcher start");
    mocks.log.wait(
        &format!(
            "watcher Register org.kde.StatusNotifierItem-{}-1",
            daemon.pid()
        ),
        1,
        SHORT,
    );
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        mocks.log.count("systemd StartTransientUnit"),
        1,
        "no second UI"
    );
    assert_eq!(recorded(&rec, 1, SHORT).len(), 5);
}

/// No session bus at all: no tray, so the window opens at start (a direct spawn), visible, once. Stage 1
/// would otherwise leave the app invisible (plan §11.3).
#[test]
#[ignore]
fn no_session_bus_opens_the_window_at_start() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let _daemon = start_daemon_without(
        "dbus-nobus.log",
        &ui,
        &rec,
        &[],
        &["DBUS_SESSION_BUS_ADDRESS"],
    );
    let run = recorded(&rec, 1, SHORT);
    assert_eq!(run[0], "ARGV ", "visible, no --minimized: {run:?}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(recorded(&rec, 1, SHORT).len(), 5, "once");
}
