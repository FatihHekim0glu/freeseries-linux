//! Arctis Sound Manager coexistence against a fake systemd on the sandbox's private session bus (WP14
//! acceptance): take over and give back run against fake systemd D-Bus objects. Ignored by default, like
//! the other D-Bus tests:
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test dbus_asm -- --ignored --test-threads=1
//! ```
//! Detection from a fixture `/proc` and unit list is a unit test in `src/asm.rs`.
#![cfg(target_os = "linux")]

mod dbus_support;

use std::path::PathBuf;
use std::time::Duration;

use dbus_support::*;
use serde_json::{Value, json};

const UNITS: [(&str, &str, &str, &str); 5] = [
    ("arctis-manager.service", "loaded", "active", "enabled"),
    ("arctis-video-router.service", "loaded", "active", "enabled"),
    (
        "arctis-stream-guard.service",
        "loaded",
        "inactive",
        "disabled",
    ),
    ("filter-chain.service", "loaded", "active", "enabled"),
    ("freeseriesd.service", "loaded", "active", "disabled"),
];

fn record_file() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap()).join("freeseries/asm-takeover.json")
}

fn unit<'a>(status: &'a Value, name: &str) -> &'a Value {
    status["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["name"] == name)
        .unwrap_or_else(|| panic!("{name} in {status}"))
}

#[test]
#[ignore]
fn take_over_records_exactly_what_it_changed_and_give_back_restores_it() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let _ = std::fs::remove_file(record_file());
    let mocks = Mocks::start(&UNITS, false, &[]);
    let _daemon = start_daemon("dbus-asm.log", &ui, &rec, &[]);

    // Coexist: ASM is there and running; nothing has been changed.
    let s = ctl("asm_status", json!({})).unwrap();
    assert_eq!(s["present"], json!(true));
    assert_eq!(s["running"], json!(true));
    assert_eq!(s["takenOver"], json!(false));
    assert_eq!(
        unit(&s, "arctis-manager.service")["active"],
        json!("active")
    );
    assert_eq!(
        unit(&s, "arctis-stream-guard.service")["file"],
        json!("disabled")
    );
    assert_eq!(mocks.log.count("systemd StopUnit"), 0);
    assert_eq!(
        ctl("asm_giveback", json!({})).unwrap_err(),
        "FreeSeries has not taken over Arctis Sound Manager"
    );

    // Take over: the running units stop in ASM's order, the enabled ones are disabled, filter-chain stays.
    let t = ctl("asm_takeover", json!({})).unwrap();
    assert_eq!(
        t["stopped"],
        json!(["arctis-manager.service", "arctis-video-router.service"])
    );
    assert_eq!(
        t["disabled"],
        json!(["arctis-manager.service", "arctis-video-router.service"])
    );
    assert_eq!(
        mocks.log.with("systemd StopUnit"),
        [
            "systemd StopUnit arctis-manager.service replace",
            "systemd StopUnit arctis-video-router.service replace"
        ]
    );
    assert_eq!(
        mocks.log.with("systemd DisableUnitFiles"),
        [
            "systemd DisableUnitFiles arctis-manager.service,arctis-video-router.service runtime=false"
        ]
    );
    assert_eq!(mocks.log.count("systemd Reload"), 1);
    assert!(
        mocks.log.lines().iter().all(|l| !l.contains("filter-chain")
            || l.contains("ListUnits")
            || l.contains("GetUnitFileState")),
        "the surround chain is left alone"
    );
    // Recorded on disk, exactly.
    let on_disk: Value = serde_json::from_slice(&std::fs::read(record_file()).unwrap()).unwrap();
    assert_eq!(
        on_disk,
        json!({ "stopped": ["arctis-manager.service", "arctis-video-router.service"], "disabled": ["arctis-manager.service", "arctis-video-router.service"] })
    );
    let s = ctl("asm_status", json!({})).unwrap();
    assert_eq!(s["takenOver"], json!(true));
    assert_eq!(
        unit(&s, "arctis-manager.service")["active"],
        json!("inactive")
    );
    assert_eq!(unit(&s, "filter-chain.service")["active"], json!("active"));

    // Taking over again changes nothing more, and keeps the record.
    let t2 = ctl("asm_takeover", json!({})).unwrap();
    assert_eq!(t2["stopped"], json!([]));
    assert_eq!(t2["record"], on_disk);
    assert_eq!(mocks.log.count("systemd StopUnit"), 2);

    // Give back: enable, reload, start, exactly the recorded units, in order; the record goes.
    let before = mocks.log.lines().len();
    assert_eq!(
        ctl("asm_giveback", json!({})).unwrap()["started"],
        json!(["arctis-manager.service", "arctis-video-router.service"])
    );
    let after: Vec<String> = mocks.log.lines()[before..].to_vec();
    assert_eq!(
        after
            .iter()
            .filter(|l| !l.contains("GetUnitFileState") && !l.contains("ListUnits"))
            .cloned()
            .collect::<Vec<_>>(),
        [
            "systemd EnableUnitFiles arctis-manager.service,arctis-video-router.service runtime=false force=false",
            "systemd Reload",
            "systemd StartUnit arctis-manager.service replace",
            "systemd StartUnit arctis-video-router.service replace",
        ]
    );
    assert!(!record_file().exists());
    let s = ctl("asm_status", json!({})).unwrap();
    assert_eq!(s["takenOver"], json!(false));
    assert_eq!(
        unit(&s, "arctis-manager.service")["active"],
        json!("active")
    );
    assert_eq!(unit(&s, "arctis-manager.service")["file"], json!("enabled"));
    assert!(
        ctl("asm_giveback", json!({})).is_err(),
        "nothing left to give back"
    );
}

#[test]
#[ignore]
fn the_virtual_surround_chain_is_stopped_only_when_asked() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let _ = std::fs::remove_file(record_file());
    let mocks = Mocks::start(&UNITS, false, &[]);
    let _daemon = start_daemon("dbus-asm2.log", &ui, &rec, &[]);
    let t = ctl("asm_takeover", json!({ "surround": true })).unwrap();
    assert!(
        t["stopped"]
            .as_array()
            .unwrap()
            .contains(&json!("filter-chain.service")),
        "{t}"
    );
    assert!(
        t["disabled"]
            .as_array()
            .unwrap()
            .contains(&json!("filter-chain.service")),
        "{t}"
    );
    assert!(
        mocks
            .log
            .with("systemd StopUnit")
            .iter()
            .any(|l| l.contains("filter-chain.service"))
    );
    ctl("asm_giveback", json!({})).unwrap();
    assert!(
        mocks
            .log
            .with("systemd StartUnit")
            .iter()
            .any(|l| l.contains("filter-chain.service"))
    );
    std::thread::sleep(Duration::from_millis(100));
    assert!(!record_file().exists());
}

/// A takeover that stopped halfway still knows what to give back: the record is written before anything stops.
#[test]
#[ignore]
fn a_recorded_takeover_survives_a_daemon_restart() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let _ = std::fs::remove_file(record_file());
    let mocks = Mocks::start(&UNITS, false, &[]);
    {
        let _daemon = start_daemon("dbus-asm3.log", &ui, &rec, &[]);
        ctl("asm_takeover", json!({})).unwrap();
    }
    let _daemon = start_daemon("dbus-asm3b.log", &ui, &rec, &[]);
    assert_eq!(
        ctl("asm_status", json!({})).unwrap()["takenOver"],
        json!(true)
    );
    ctl("asm_giveback", json!({})).unwrap();
    assert_eq!(mocks.log.count("systemd StartUnit"), 2);
}
