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

use dbus::Message;
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::channel::{BusType, Channel};
use dbus_crossroads::{Crossroads, IfaceBuilder};
use dbus_support::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, mpsc};

const UNITS: [(&str, &str, &str, &str); 1] =
    [("freeseriesd.service", "loaded", "active", "disabled")];
const SHORT: Duration = Duration::from_secs(10);
const HEADPHONES: &str = "pw:test.headphones";
const SPEAKERS: &str = "pw:test.speakers";

// ---- a minimal GlobalShortcuts portal (the full one, with KDE's quirks, is in tests/portal.rs) ----------

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";

#[derive(Default)]
struct Portal {
    calls: Arc<Mutex<Vec<String>>>,
    sessions: Vec<(String, String)>,
}

struct FakePortal {
    calls: Arc<Mutex<Vec<String>>>,
    tx: mpsc::Sender<String>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn pv(p: &PropMap, k: &str) -> String {
    p.get(k)
        .and_then(|v| v.0.as_str())
        .unwrap_or("")
        .to_string()
}

fn response(path: &str, dest: &str, code: u32, results: PropMap) -> Message {
    let mut m = Message::new_signal(path, "org.freedesktop.portal.Request", "Response")
        .unwrap()
        .append2(code, results);
    m.set_destination(Some(dest.into()));
    m
}

impl FakePortal {
    fn start() -> FakePortal {
        let calls: Arc<Mutex<Vec<String>>> = Arc::default();
        let (tx, rx) = mpsc::channel::<String>();
        let (ready_tx, ready) = mpsc::channel();
        let portal = Portal {
            calls: calls.clone(),
            ..Default::default()
        };
        let thread = std::thread::spawn(move || {
            let ch = Channel::get_private(BusType::Session).expect("session bus");
            let m = Message::new_method_call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "RequestName",
            )
            .unwrap()
            .append2(PORTAL, 4u32);
            let r = ch
                .send_with_reply_and_block(m, Duration::from_secs(5))
                .unwrap();
            assert_eq!(r.read1::<u32>().unwrap(), 1, "could not own {PORTAL}");
            let mut cr = Crossroads::new();
            let registry = cr.register(
                "org.freedesktop.host.portal.Registry",
                |b: &mut IfaceBuilder<Portal>| {
                    b.method(
                        "Register",
                        ("app_id", "options"),
                        (),
                        |_, p: &mut Portal, (app, _): (String, PropMap)| {
                            p.calls.lock().unwrap().push(format!("Register {app}"));
                            Ok(())
                        },
                    );
                },
            );
            let session_iface = cr.register(
                "org.freedesktop.portal.Session",
                |b: &mut IfaceBuilder<()>| {
                    b.method_with_cr("Close", (), (), |ctx, cr, ()| {
                        let path = ctx.path().clone();
                        let p: &mut Portal = cr.data_mut(&PORTAL_PATH.into()).unwrap();
                        p.calls.lock().unwrap().push("Session.Close".into());
                        p.sessions.retain(|s| s.0 != *path);
                        cr.remove::<()>(&path);
                        Ok(())
                    });
                },
            );
            let shortcuts = cr.register(
                "org.freedesktop.portal.GlobalShortcuts",
                move |b: &mut IfaceBuilder<Portal>| {
                    b.property("version").get(|_, _| Ok(2u32));
                    b.method_with_cr(
                        "CreateSession",
                        ("options",),
                        ("handle",),
                        move |ctx, cr, (o,): (PropMap,)| {
                            let sender = ctx.message().sender().unwrap().to_string();
                            let (token, stoken) =
                                (pv(&o, "handle_token"), pv(&o, "session_handle_token"));
                            let esc = sender.trim_start_matches(':').replace('.', "_");
                            let req = format!("{PORTAL_PATH}/request/{esc}/{token}");
                            let session = format!("{PORTAL_PATH}/session/{esc}/{stoken}");
                            let p: &mut Portal = cr.data_mut(ctx.path()).unwrap();
                            p.calls.lock().unwrap().push("CreateSession".into());
                            p.sessions.push((session.clone(), sender.clone()));
                            let mut results = PropMap::new();
                            results.insert(
                                "session_handle".into(),
                                Variant(Box::new(session.clone()) as Box<dyn RefArg>),
                            );
                            ctx.push_msg(response(&req, &sender, 0, results));
                            cr.insert(session, &[session_iface], ());
                            Ok((dbus::Path::from(req),))
                        },
                    );
                    b.method_with_cr("BindShortcuts", (), ("request_handle",), |ctx, cr, ()| {
                        let mut it = ctx.message().iter_init();
                        let _session: dbus::Path = it
                            .read()
                            .map_err(|e| dbus_crossroads::MethodErr::invalid_arg(&e))?;
                        let list: Vec<(String, PropMap)> = it
                            .read()
                            .map_err(|e| dbus_crossroads::MethodErr::invalid_arg(&e))?;
                        let _parent: String = it
                            .read()
                            .map_err(|e| dbus_crossroads::MethodErr::invalid_arg(&e))?;
                        let o: PropMap = it
                            .read()
                            .map_err(|e| dbus_crossroads::MethodErr::invalid_arg(&e))?;
                        let sender = ctx.message().sender().unwrap().to_string();
                        let esc = sender.trim_start_matches(':').replace('.', "_");
                        let req = format!("{PORTAL_PATH}/request/{esc}/{}", pv(&o, "handle_token"));
                        let p: &mut Portal = cr.data_mut(ctx.path()).unwrap();
                        let ids: Vec<&str> = list.iter().map(|(id, _)| id.as_str()).collect();
                        p.calls
                            .lock()
                            .unwrap()
                            .push(format!("BindShortcuts {}", ids.join(",")));
                        let bound: Vec<(String, PropMap)> = list
                            .iter()
                            .map(|(id, props)| {
                                let mut out = PropMap::new();
                                out.insert(
                                    "description".into(),
                                    Variant(Box::new(pv(props, "description")) as Box<dyn RefArg>),
                                );
                                out.insert(
                                    "trigger_description".into(),
                                    Variant(
                                        Box::new(pv(props, "preferred_trigger")) as Box<dyn RefArg>
                                    ),
                                );
                                (id.clone(), out)
                            })
                            .collect();
                        let mut results = PropMap::new();
                        results.insert(
                            "shortcuts".into(),
                            Variant(Box::new(bound) as Box<dyn RefArg>),
                        );
                        ctx.push_msg(response(&req, &sender, 0, results));
                        Ok((dbus::Path::from(req),))
                    });
                },
            );
            cr.insert(PORTAL_PATH, &[registry, shortcuts], portal);
            ready_tx.send(()).unwrap();
            loop {
                if ch.read_write(Some(Duration::from_millis(20))).is_err() {
                    return;
                }
                while let Some(msg) = ch.pop_message() {
                    if msg.msg_type() == dbus::MessageType::MethodCall {
                        let _ = cr.handle_message(msg, &ch);
                    }
                }
                while let Ok(cmd) = rx.try_recv() {
                    let p: &mut Portal = cr.data_mut(&PORTAL_PATH.into()).unwrap();
                    if cmd == "exit" {
                        return;
                    }
                    if let Some(id) = cmd.strip_prefix("fire ") {
                        for (session, owner) in &p.sessions {
                            let mut m = Message::new_signal(
                                PORTAL_PATH,
                                "org.freedesktop.portal.GlobalShortcuts",
                                "Activated",
                            )
                            .unwrap()
                            .append3(dbus::Path::from(session.clone()), id, 12345u64)
                            .append1(PropMap::new());
                            m.set_destination(Some(owner.as_str().into()));
                            let _ = ch.send(m);
                        }
                    }
                }
                ch.flush();
            }
        });
        ready.recv().unwrap();
        FakePortal {
            calls,
            tx,
            thread: Some(thread),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn fire(&self, id: &str) {
        self.tx.send(format!("fire {id}")).unwrap();
    }
}

impl Drop for FakePortal {
    fn drop(&mut self) {
        let _ = self.tx.send("exit".into());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn status_state() -> Value {
    ctl("snapshot", json!({})).unwrap()["status"]["state"].clone()
}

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
            "hotkeys": true,
            "mic": { "on": true, "device": "pw:test.mic" },
        })
        .to_string(),
    )
    .unwrap();
    let portal = FakePortal::start();
    let daemon = start_daemon(
        "tray.log",
        &ui,
        &rec,
        &[
            ("FREESERIES_TRAY_FORCE", "1"),
            ("FREESERIES_HOTKEYS_FORCE", "1"),
            // The tray and the hotkeys only patch the settings; the plan area applies them.
            ("FREESERIES_PLAN_FORCE", "1"),
        ],
    );
    let host = Host::new(&format!("org.kde.StatusNotifierItem-{}-1", daemon.pid()));
    let layout = || host.menu_layout().1;
    // Before Setup: a microphone is picked, but the cable (`freeseries.mic`) does not exist, so trayState
    // gives micOn null and the menu has no Mic item.
    wait("the tray menu is built from the settings", || {
        layout()
            .outline()
            .iter()
            .any(|l| l == "Play on")
            .then_some(())
    });
    assert!(
        !layout().outline().iter().any(|l| l.starts_with("Mic on")),
        "{:?}",
        layout().outline()
    );
    // The channels exist (what setup does); no window ever connects.
    ctl("install_device", json!({})).unwrap();
    ctl("add_channel_device", json!({})).unwrap();
    ctl("add_channel_device", json!({})).unwrap();
    // With the cable made, the Mic item is there.
    wait("Mic on after Setup", || layout().find("Mic on").map(|_| ()));
    let outline = layout().outline();
    // The model of tray.ts: Play on / Sound / EQ on / Mic on / Audio processing.
    assert_eq!(outline[0], "Open FreeSeries");
    assert_eq!(outline[2], "Play on");
    assert_eq!(outline[3], "  Arctis Nova Pro Wireless [x]");
    assert_eq!(outline[4], "  Test Speakers [ ]", "short names, no counter");
    assert!(outline.iter().any(|l| l == "Sound"), "{outline:?}");
    assert!(outline.iter().any(|l| l == "EQ on [x]"), "{outline:?}");
    assert!(outline.iter().any(|l| l == "Audio processing [x]"));
    assert!(outline.iter().any(|l| l == "Mic on [x]"), "{outline:?}");
    // The channel starts on "Flat", which is not in the list, so no sound is checked.
    assert!(
        outline.iter().any(|l| l == "  Bass boost [ ]"),
        "{outline:?}"
    );

    // A tray click acts with no UI: bypass, the menu follows.
    host.menu_click(layout().find("EQ on").unwrap().id);
    wait("bypass on", || (settings()["bypass"] == true).then_some(()));
    // ... and it reaches the engine (the plan area applies it).
    wait("the engine is bypassed", || {
        (ctl("snapshot", json!({})).unwrap()["bypass"] == true).then_some(())
    });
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

    // `settings.hotkeys` is on, so the daemon bound the shortcuts itself (no window ever called
    // `set_hotkeys`).
    wait("CreateSession and BindShortcuts", || {
        let c = portal.calls();
        (c.iter().any(|l| l == "CreateSession")
            && c.iter()
                .any(|l| l == "BindShortcuts previous-sound,next-sound,bypass"))
        .then_some(())
    });
    // A window that opens after the bind asks for what the `hotkeys` event said (G1.4).
    let state = wait("hotkeys_state lists the bound triggers", || {
        let s = ctl("hotkeys_state", json!({})).unwrap();
        (s["bound"].as_array().is_some_and(|b| b.len() == 3)).then_some(s)
    });
    let ids: Vec<&str> = state["bound"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["previous-sound", "next-sound", "bypass"], "{state}");
    assert!(state["bound"][0]["trigger"].is_string(), "{state}");
    assert_eq!(state["refused"], json!([]), "{state}");
    // Real hotkeys, as the portal sends them: next and previous sound, and bypass back off.
    portal.fire("next-sound");
    wait("next sound", || {
        (settings()["channels"]["main"]["presetName"] == sound_name(2).as_str()).then_some(())
    });
    portal.fire("previous-sound");
    wait("previous sound", || {
        (settings()["channels"]["main"]["presetName"] == bass.as_str()).then_some(())
    });
    portal.fire("bypass");
    wait("bypass off", || {
        (settings()["bypass"] == false).then_some(())
    });
    wait("the engine plays through the EQ again", || {
        (ctl("snapshot", json!({})).unwrap()["bypass"] == false).then_some(())
    });
    // `freeseriesd action <id>` (compositors without the portal) does the same.
    ctl("action", json!({ "id": "bypass" })).unwrap();
    wait("bypass on again", || {
        (settings()["bypass"] == true).then_some(())
    });
    ctl("action", json!({ "id": "bypass" })).unwrap();
    wait("bypass off again", || {
        (settings()["bypass"] == false).then_some(())
    });
    assert!(ctl("action", json!({ "id": "dance" })).is_err());

    // Audio processing off from the tray.
    host.menu_click(layout().find("Audio processing").unwrap().id);
    wait("running off", || {
        (settings()["running"] == false).then_some(())
    });
    wait("the engine stops", || {
        (status_state() != "running").then_some(())
    });

    // Switching hotkeys off in the settings releases the portal session.
    ctl("settings_patch", json!({ "patch": { "hotkeys": false } })).unwrap();
    wait("Session.Close", || {
        portal
            .calls()
            .iter()
            .any(|l| l == "Session.Close")
            .then_some(())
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
