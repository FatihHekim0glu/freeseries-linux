//! WP23 acceptance against the PipeWire sandbox and a private session bus: with no UI process, the tray
//! menu equals the model built from the settings, a tray click and a hotkey act on the settings, and the
//! menu follows. Ignored by default:
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_tray -- --ignored --test-threads=1
//! ```
#![cfg(target_os = "linux")]

mod dbus_support;

use std::time::{Duration, Instant};

use dbus_support::*;
use serde_json::{Value, json};

const UNITS: [(&str, &str, &str, &str); 1] =
    [("freeseriesd.service", "loaded", "active", "disabled")];
const SHORT: Duration = Duration::from_secs(10);
const HEADPHONES: &str = "pw:test.headphones";
const SPEAKERS: &str = "pw:test.speakers";

fn settings() -> Value {
    let v = ctl("state_get", json!({})).unwrap();
    v.get("settings").cloned().unwrap_or(v)
}

fn wait<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + SHORT;
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(
            Instant::now() < until,
            "timed out: {what}; settings {}",
            settings()
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn sound_name(i: usize) -> String {
    freeseriesd::policy::plan::builtin()[i].name.clone()
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn the_tray_and_the_hotkeys_work_with_no_ui() {
    let dir = sandbox();
    let (ui, rec) = recorder(&dir);
    let _mocks = Mocks::start(&UNITS, true, &[("REC", rec.to_str().unwrap())]);
    // A settings file, so `state_get` answers (a first start waits for the window's upload).
    let file = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap())
        .join("freeseries/settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        json!({
            "outputs": [
                { "id": HEADPHONES, "name": "Arctis Nova Pro Wireless" },
                { "id": SPEAKERS, "name": "Speakers (3- Test Speakers)" },
            ],
            "running": true,
            "bypass": false,
        })
        .to_string(),
    )
    .unwrap();
    let daemon = start_daemon(
        "tray.log",
        &ui,
        &rec,
        &[
            ("FREESERIES_TRAY_FORCE", "1"),
            ("FREESERIES_HOTKEYS_FORCE", "1"),
        ],
    );
    // The channels exist (what setup does); no window ever connects.
    ctl("install_device", json!({})).unwrap();
    ctl("add_channel_device", json!({})).unwrap();
    ctl("add_channel_device", json!({})).unwrap();
    let host = Host::new(&format!("org.kde.StatusNotifierItem-{}-1", daemon.pid()));
    let layout = || host.menu_layout().1;
    let outline = wait("the tray menu is built from the settings", || {
        let o = layout().outline();
        o.iter().any(|l| l == "Play on").then_some(o)
    });
    // The model of tray.ts: Play on / Sound / EQ on / Audio processing (no mic picked: no Mic item).
    assert_eq!(outline[0], "Open FreeSeries");
    assert_eq!(outline[2], "Play on");
    assert_eq!(outline[3], "  Arctis Nova Pro Wireless [x]");
    assert_eq!(outline[4], "  Test Speakers [ ]", "short names, no counter");
    assert!(outline.iter().any(|l| l == "Sound"), "{outline:?}");
    assert!(outline.iter().any(|l| l == "EQ on [x]"), "{outline:?}");
    assert!(outline.iter().any(|l| l == "Audio processing [x]"));
    assert!(!outline.iter().any(|l| l.starts_with("Mic on")));
    // The channel starts on "Flat", which is not in the list, so no sound is checked.
    assert!(
        outline.iter().any(|l| l == "  Bass boost [ ]"),
        "{outline:?}"
    );

    // A tray click acts with no UI: bypass, the menu follows.
    host.menu_click(layout().find("EQ on").unwrap().id);
    wait("bypass on", || (settings()["bypass"] == true).then_some(()));
    wait("the menu shows it", || {
        (layout().find("EQ on").unwrap().toggle == Some(0)).then_some(())
    });
    // A sound pick changes the main channel's preset.
    let bass = sound_name(1);
    host.menu_click(layout().find(&bass).unwrap().id);
    wait("sound picked", || {
        (settings()["channels"]["main"]["presetName"] == bass.as_str()).then_some(())
    });
    wait("the menu checks it", || {
        (layout().find(&bass).unwrap().toggle == Some(1)).then_some(())
    });
    // An output pick sets the chosen output and the check mark moves.
    host.menu_click(layout().find("Test Speakers").unwrap().id);
    wait("output chosen", || {
        (settings()["chosen"] == SPEAKERS).then_some(())
    });
    wait("the check moved", || {
        (layout().find("Test Speakers").unwrap().toggle == Some(1)).then_some(())
    });

    // Hotkeys (`freeseriesd action <id>`): next and previous sound, and bypass back off.
    ctl("action", json!({ "id": "next-sound" })).unwrap();
    wait("next sound", || {
        (settings()["channels"]["main"]["presetName"] == sound_name(2).as_str()).then_some(())
    });
    ctl("action", json!({ "id": "previous-sound" })).unwrap();
    wait("previous sound", || {
        (settings()["channels"]["main"]["presetName"] == bass.as_str()).then_some(())
    });
    ctl("action", json!({ "id": "bypass" })).unwrap();
    wait("bypass off", || {
        (settings()["bypass"] == false).then_some(())
    });
    assert!(ctl("action", json!({ "id": "dance" })).is_err());

    // Audio processing off from the tray.
    host.menu_click(layout().find("Audio processing").unwrap().id);
    wait("running off", || {
        (settings()["running"] == false).then_some(())
    });

    // No UI process was ever needed: the fake UI ran only for the Stage 1 launch (never a window), and
    // nothing else of ours is running besides the daemon.
    assert!(
        std::fs::read_to_string(&rec)
            .unwrap_or_default()
            .matches("ARGV")
            .count()
            <= 1
    );
}
