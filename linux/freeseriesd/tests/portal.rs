//! Hotkeys through the GlobalShortcuts portal and idle time (WP15 acceptance), against a fake portal on
//! the sandbox's private session bus. The fake follows the interface XML and the behaviour seen with the
//! real xdg-desktop-portal-kde (pre-work dbus-desktop): `Register` must come first and only once per
//! connection, the first `BindShortcuts` can wait for a dialog, closing the session cancels it, and
//! shortcuts bound without a key come back with an empty `trigger_description`. Ignored by default: run
//! inside `tools/pw-sandbox/run.sh`, one test at a time (they share bus names and the daemon's socket):
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test portal -- --ignored --test-threads=1
//! ```
//!
//! The two idle tests with `kwin` in their name FAIL unless `FSD_KWIN` names a private headless KWin
//! (a skipped acceptance test must never read as a pass); without one, run the rest with `--skip kwin`.
//!
//! The idle tests need a Wayland compositor with `ext_idle_notifier_v1` as well (a headless KWin started
//! inside the sandbox, never the user's session); see `idle_with_a_private_kwin`.
#![cfg(target_os = "linux")]
#![allow(clippy::type_complexity)]

mod dbus_support;

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dbus::Message;
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::channel::{BusType, Channel};
use dbus_crossroads::{Crossroads, IfaceBuilder, MethodErr};
use dbus_support::*;
use serde_json::{Value, json};

const SHORT: Duration = Duration::from_secs(10);
const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const UNITS: [(&str, &str, &str, &str); 1] =
    [("freeseriesd.service", "loaded", "active", "disabled")];

// ---- the fake portal -------------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Calls(Arc<Mutex<Vec<String>>>);

impl Calls {
    fn say(&self, line: String) {
        // The activated fake portal (another process) logs into a file the test reads.
        if let Some(f) = std::env::var_os("FSD_CALLS_FILE") {
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(f)
            {
                let _ = writeln!(f, "{line}");
            }
        }
        self.0.lock().unwrap().push(line);
    }
    fn with(&self, prefix: &str) -> Vec<String> {
        let all = self.0.lock().unwrap().clone();
        all.into_iter().filter(|l| l.starts_with(prefix)).collect()
    }
    fn wait(&self, prefix: &str, n: usize) -> Vec<String> {
        let until = Instant::now() + SHORT;
        loop {
            let got = self.with(prefix);
            if got.len() >= n {
                return got;
            }
            assert!(
                Instant::now() < until,
                "waited for {n} x {prefix:?}; calls so far:\n{}",
                self.0.lock().unwrap().join("\n")
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[derive(Default)]
struct Portal {
    calls: Calls,
    registered: Vec<String>,
    called: Vec<String>,
    /// (session path, owner unique name)
    sessions: Vec<(String, String)>,
    /// Ids the portal leaves unbound.
    refuse: Vec<String>,
    /// Ids it binds without a key (KDE after a cancelled dialog).
    nokey: Vec<String>,
    /// KDE's first BindShortcuts waits for the user.
    dialog: bool,
    held: Vec<(String, String, String, Vec<(String, String, String)>)>,
}

fn sv(p: &PropMap, k: &str) -> String {
    p.get(k)
        .and_then(|v| v.0.as_str())
        .unwrap_or("")
        .to_string()
}

fn esc(s: &str) -> String {
    s.trim_start_matches(':').replace('.', "_")
}

fn response(path: &str, dest: &str, code: u32, results: PropMap) -> Message {
    let mut m = Message::new_signal(path, "org.freedesktop.portal.Request", "Response")
        .unwrap()
        .append2(code, results);
    m.set_destination(Some(dest.into()));
    m
}

fn bound_results(bound: &[(String, String, String)]) -> PropMap {
    let list: Vec<(String, PropMap)> = bound
        .iter()
        .map(|(id, desc, trigger)| {
            let mut out = PropMap::new();
            out.insert(
                "description".into(),
                Variant(Box::new(desc.clone()) as Box<dyn RefArg>),
            );
            out.insert(
                "trigger_description".into(),
                Variant(Box::new(trigger.clone()) as Box<dyn RefArg>),
            );
            (id.clone(), out)
        })
        .collect();
    let mut results = PropMap::new();
    results.insert(
        "shortcuts".into(),
        Variant(Box::new(list) as Box<dyn RefArg>),
    );
    results
}

fn connect() -> Channel {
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
        .expect("RequestName");
    assert_eq!(r.read1::<u32>().unwrap(), 1, "could not own {PORTAL}");
    ch
}

/// The fake portal on its own thread, like xdg-desktop-portal. Dropping it ends it (its name is released).
struct FakePortal {
    calls: Calls,
    tx: mpsc::Sender<String>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakePortal {
    fn start(refuse: &[&str], nokey: &[&str], dialog: bool) -> FakePortal {
        let calls = Calls::default();
        let (tx, rx) = mpsc::channel::<String>();
        let (ready_tx, ready) = mpsc::channel();
        let portal = Portal {
            calls: calls.clone(),
            refuse: refuse.iter().map(|s| s.to_string()).collect(),
            nokey: nokey.iter().map(|s| s.to_string()).collect(),
            dialog,
            ..Default::default()
        };
        let thread = std::thread::spawn(move || {
            let mut ch = connect();
            let mut cr = Crossroads::new();
            let registry = cr.register(
                "org.freedesktop.host.portal.Registry",
                |b: &mut IfaceBuilder<Portal>| {
                    b.method(
                        "Register",
                        ("app_id", "options"),
                        (),
                        |ctx, p: &mut Portal, (app, _): (String, PropMap)| {
                            let sender = ctx.message().sender().unwrap().to_string();
                            p.calls.say(format!("Register {app}"));
                            if p.registered.contains(&sender) {
                                return Err(MethodErr::from((
                                    "org.freedesktop.portal.Error.Failed",
                                    "Connection already associated with an application ID",
                                )));
                            }
                            if p.called.contains(&sender) {
                                return Err(MethodErr::from((
                                    "org.freedesktop.portal.Error.Failed",
                                    "Register must come before any portal call",
                                )));
                            }
                            p.registered.push(sender);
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
                        p.calls.say(format!("Session.Close {}", short(&path)));
                        let (gone, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut p.held)
                            .into_iter()
                            .partition(|h| *h.0 == *path);
                        p.held = keep;
                        for (_, req, owner, _) in gone {
                            p.calls.say("dialog cancelled".into());
                            ctx.push_msg(response(&req, &owner, 1, PropMap::new()));
                        }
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
                                (sv(&o, "handle_token"), sv(&o, "session_handle_token"));
                            let req = format!("{PORTAL_PATH}/request/{}/{token}", esc(&sender));
                            let session = format!("{PORTAL_PATH}/session/{}/{stoken}", esc(&sender));
                            let p: &mut Portal = cr.data_mut(ctx.path()).unwrap();
                            p.calls.say(format!(
                                "CreateSession handle_token={token} session_handle_token={stoken}"
                            ));
                            p.called.push(sender.clone());
                            p.sessions.push((session.clone(), sender.clone()));
                            let mut results = PropMap::new();
                            // `s`, as the portal's quirk has it.
                            results.insert(
                                "session_handle".into(),
                                Variant(Box::new(session.clone()) as Box<dyn RefArg>),
                            );
                            ctx.push_msg(response(&req, &sender, 0, results));
                            cr.insert(session, &[session_iface], ());
                            Ok((dbus::Path::from(req),))
                        },
                    );
                    // Read by hand: `dbus::Path` cannot be a crossroads input type.
                    b.method_with_cr("BindShortcuts", (), ("request_handle",), |ctx, cr, ()| {
                        let mut it = ctx.message().iter_init();
                        let session: String = it
                            .read::<dbus::Path>()
                            .map_err(|e| MethodErr::invalid_arg(&e))?
                            .to_string();
                        let list: Vec<(String, PropMap)> =
                            it.read().map_err(|e| MethodErr::invalid_arg(&e))?;
                        let parent: String = it.read().map_err(|e| MethodErr::invalid_arg(&e))?;
                        let o: PropMap = it.read().map_err(|e| MethodErr::invalid_arg(&e))?;
                        let sender = ctx.message().sender().unwrap().to_string();
                        let token = sv(&o, "handle_token");
                        let wanted: Vec<String> = list
                            .iter()
                            .map(|(id, p)| format!("{id}:{}", sv(p, "preferred_trigger")))
                            .collect();
                        let descs: Vec<String> =
                            list.iter().map(|(_, p)| sv(p, "description")).collect();
                        let req = format!("{PORTAL_PATH}/request/{}/{token}", esc(&sender));
                        let p: &mut Portal = cr.data_mut(ctx.path()).unwrap();
                        p.calls.say(format!(
                            "BindShortcuts session={} shortcuts={} descriptions={} parent={parent:?}",
                            short(&session),
                            wanted.join(","),
                            descs.join("|"),
                        ));
                        p.called.push(sender.clone());
                        let bound: Vec<(String, String, String)> = list
                            .into_iter()
                            .filter(|(id, _)| !p.refuse.contains(id))
                            .map(|(id, props)| {
                                let trigger = if p.nokey.contains(&id) {
                                    String::new()
                                } else {
                                    pretty(&sv(&props, "preferred_trigger"))
                                };
                                (id, sv(&props, "description"), trigger)
                            })
                            .collect();
                        if p.dialog {
                            p.calls.say("dialog open".into());
                            p.held.push((session, req.clone(), sender, bound));
                        } else {
                            ctx.push_msg(response(&req, &sender, 0, bound_results(&bound)));
                        }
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
                    } else if let Some(id) = cmd.strip_prefix("fire ") {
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
                        p.calls.say(format!("fired {id}"));
                    } else if cmd == "approve" {
                        for (_, req, owner, bound) in std::mem::take(&mut p.held) {
                            let _ = ch.send(response(&req, &owner, 0, bound_results(&bound)));
                            p.calls.say("dialog approved".into());
                        }
                    } else if let Some(rest) = cmd.strip_prefix("rekey ") {
                        // The user sets a key in System Settings: ShortcutsChanged with the real trigger.
                        let (id, trigger) = rest.split_once(' ').unwrap();
                        for (session, owner) in &p.sessions {
                            let bound = [(id.to_string(), String::new(), trigger.to_string())];
                            let list: Vec<(String, PropMap)> = match bound_results(&bound)
                                .get("shortcuts")
                                .map(|_| ())
                            {
                                Some(()) => vec![{
                                    let mut m = PropMap::new();
                                    m.insert(
                                        "trigger_description".into(),
                                        Variant(Box::new(trigger.to_string()) as Box<dyn RefArg>),
                                    );
                                    (id.to_string(), m)
                                }],
                                None => vec![],
                            };
                            let mut m = Message::new_signal(
                                PORTAL_PATH,
                                "org.freedesktop.portal.GlobalShortcuts",
                                "ShortcutsChanged",
                            )
                            .unwrap()
                            .append2(dbus::Path::from(session.clone()), list);
                            m.set_destination(Some(owner.as_str().into()));
                            let _ = ch.send(m);
                        }
                    } else if cmd == "restart" {
                        // A new portal instance: the name goes away and comes back, all state is forgotten.
                        let rel = Message::new_method_call(
                            "org.freedesktop.DBus",
                            "/org/freedesktop/DBus",
                            "org.freedesktop.DBus",
                            "ReleaseName",
                        )
                        .unwrap()
                        .append1(PORTAL);
                        let _ = ch.send_with_reply_and_block(rel, Duration::from_secs(5));
                        let (refuse, nokey) =
                            (std::mem::take(&mut p.refuse), std::mem::take(&mut p.nokey));
                        let calls = p.calls.clone();
                        *p = Portal {
                            calls: calls.clone(),
                            refuse,
                            nokey,
                            dialog: p.dialog,
                            ..Default::default()
                        };
                        drop(ch);
                        ch = connect();
                        calls.say("restarted".into());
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

    fn send(&self, cmd: &str) {
        self.tx.send(cmd.to_string()).unwrap();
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

/// A session path without the sender part, which differs per run.
fn short(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

fn pretty(t: &str) -> String {
    t.split('+')
        .map(|p| match p {
            "CTRL" => "Ctrl".to_string(),
            "SHIFT" => "Shift".to_string(),
            other => other.to_string(),
        })
        .collect::<Vec<_>>()
        .join("+")
}

// ---- the daemon -----------------------------------------------------------------------------------

struct Setup {
    _mocks: Mocks,
    _daemon: Daemon,
    window: Window,
    next: u64,
}

impl Setup {
    fn start(log: &str, env: &[(&str, &str)]) -> Setup {
        let dir = sandbox();
        let (ui, rec) = recorder(&dir);
        let mocks = Mocks::start(&UNITS, false, &[]);
        let daemon = start_daemon(log, &ui, &rec, env);
        let window = Window::open();
        Setup {
            _mocks: mocks,
            _daemon: daemon,
            window,
            next: 100,
        }
    }

    fn id(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Sends a command without waiting for the answer.
    fn send(&mut self, cmd: &str, args: Value) -> u64 {
        let id = self.id();
        self.window
            .send(json!({ "id": id, "cmd": cmd, "args": args }));
        id
    }

    fn reply(&mut self, id: u64, limit: Duration) -> Value {
        self.window.wait(|v| v["id"] == id, limit)
    }

    fn set_hotkeys(&mut self, enabled: bool) -> Value {
        let id = self.send("set_hotkeys", json!({ "enabled": enabled }));
        self.reply(id, SHORT)
    }

    /// Stage 2: the daemon binds from `settings.hotkeys` by itself; a window only edits the setting.
    fn patch(&mut self, patch: Value) {
        let id = self.send("settings_patch", json!({ "patch": patch }));
        let r = self.reply(id, SHORT);
        assert!(r.get("err").is_none(), "{r}");
    }

    /// `hotkeys_state` (the payload of the last `hotkeys` event), asked until `ok` accepts it.
    fn state_until(&mut self, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let until = Instant::now() + SHORT;
        loop {
            let id = self.send("hotkeys_state", json!({}));
            let r = self.reply(id, SHORT);
            if ok(&r["ok"]) {
                return r["ok"].clone();
            }
            assert!(Instant::now() < until, "{what}: last state {r}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The daemon's effective `bypass`, told to the window as `settings-changed` when an action flips it.
    fn bypass_became(&mut self, want: bool) {
        let ev = self.window.wait(
            |v| v["event"] == "settings-changed" && v["data"]["bypass"] == json!(want),
            SHORT,
        );
        assert_eq!(ev["data"]["bypass"], json!(want));
    }
}

fn bound_count(st: &Value) -> usize {
    st["bound"].as_array().map_or(0, Vec::len)
}

const BIND: &str = "BindShortcuts session=freeseries1 shortcuts=previous-sound:CTRL+SHIFT+F9,next-sound:CTRL+SHIFT+F10,bypass:CTRL+SHIFT+F11 descriptions=Previous sound|Next sound|EQ on or off parent=\"\"";

// ---- tests ----------------------------------------------------------------------------------------

/// Stage 2: the daemon starts the flow by itself from `settings.hotkeys` (default on): Register,
/// CreateSession and BindShortcuts with the three ids and their triggers, with no window. An Activated
/// runs the action in the daemon (bypass flips and the window is told `settings-changed`); unbound
/// shortcuts are `refused`; `settings.hotkeys` off closes the session and on binds again.
#[test]
#[ignore]
fn the_portal_flow_binds_the_three_shortcuts_and_forwards_activations() {
    let portal = FakePortal::start(&["previous-sound"], &[], false);
    let mut s = Setup::start("portal-flow.log", &[]);

    portal.calls.wait("BindShortcuts", 1);
    assert_eq!(
        portal.calls.with(""),
        [
            "Register dev.freeseries.app",
            "CreateSession handle_token=freeseries1 session_handle_token=freeseries1",
            BIND,
        ]
    );

    // What the portal really bound (the real trigger_description) is `hotkeys_state`.
    let ev = s.state_until("bound", |st| bound_count(st) == 2);
    assert_eq!(
        ev["bound"],
        json!([
            { "id": "next-sound", "trigger": "Ctrl+Shift+F10" },
            { "id": "bypass", "trigger": "Ctrl+Shift+F11" },
        ])
    );
    assert_eq!(ev["refused"], json!(["Ctrl+Shift+F9"]));

    // An activation is the daemon's own action: bypass flips, and nothing is emitted as `hotkey`.
    portal.send("fire bypass");
    s.bypass_became(true);
    portal.send("fire bypass");
    s.bypass_became(false);

    // `set_hotkeys on` (still an RPC) reuses the session: no second Register, CreateSession or bind.
    let r = s.set_hotkeys(true);
    assert_eq!(r["ok"], json!(["Ctrl+Shift+F9"]));
    assert_eq!(portal.calls.count_of("CreateSession"), 1);

    // Off (the setting): the session is closed, and activations no longer do anything.
    s.patch(json!({ "hotkeys": false }));
    portal.calls.wait("Session.Close freeseries1", 1);
    portal.send("fire bypass");
    portal.calls.wait("fired bypass", 3);
    assert!(
        s.window
            .within(Duration::from_millis(300))
            .iter()
            .all(|v| v["event"] != "hotkey" && v["event"] != "settings-changed"),
        "no action once switched off"
    );

    // On again: a new session on the same registration.
    s.patch(json!({ "hotkeys": true }));
    portal
        .calls
        .wait("CreateSession handle_token=freeseries3", 1);
    assert_eq!(portal.calls.count_of("Register"), 1, "once per connection");
    s.state_until("bound again", |st| bound_count(st) == 2);
    portal.send("fire bypass");
    s.bypass_became(true);
}

impl Calls {
    fn count_of(&self, prefix: &str) -> usize {
        self.with(prefix).len()
    }
}

/// Shortcuts the portal leaves unbound, or binds with an empty trigger (KDE after a cancelled dialog), are
/// all `refused`, and an empty one carries a hint for the system settings. A key set later arrives as
/// ShortcutsChanged.
#[test]
#[ignore]
fn unbound_and_keyless_shortcuts_are_refused_until_the_user_sets_a_key() {
    let portal = FakePortal::start(&["previous-sound"], &["bypass"], false);
    let mut s = Setup::start("portal-nokey.log", &[]);
    let ev = s.state_until("refused", |st| {
        st["refused"] == json!(["Ctrl+Shift+F9", "Ctrl+Shift+F11"])
    });
    assert!(
        ev["hint"].as_str().unwrap().contains("System Settings"),
        "{ev}"
    );

    portal.send("rekey bypass Meta+B");
    let ev = s.window.wait(
        |v| v["event"] == "hotkeys" && v["data"]["refused"] == json!(["Ctrl+Shift+F9"]),
        SHORT,
    );
    assert!(
        ev["data"]["bound"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["id"] == "bypass" && b["trigger"] == "Meta+B"),
        "{ev}"
    );
    portal.send("fire bypass");
    s.bypass_became(true);
}

/// KDE's first BindShortcuts waits for a dialog with no timeout: the daemon's start must not block on it,
/// switching `settings.hotkeys` off cancels the dialog, and a later on works.
#[test]
#[ignore]
fn a_waiting_dialog_never_blocks_and_off_answers_the_pending_call() {
    let portal = FakePortal::start(&[], &[], true);
    let mut s = Setup::start("portal-dialog.log", &[]);
    portal.calls.wait("dialog open", 1);

    // The daemon still answers everything else while the dialog is up.
    assert_eq!(ctl("idle_seconds", json!({})), Ok(json!(0)));
    s.patch(json!({ "hotkeys": false }));
    portal.calls.wait("dialog cancelled", 1);

    // The cancelled answer arrives stale and is dropped; switching on again starts a fresh flow.
    s.patch(json!({ "hotkeys": true }));
    portal.calls.wait("dialog open", 2);
    portal.send("approve");
    s.state_until("bound after approval", |st| bound_count(st) == 3);
    assert_eq!(portal.calls.count_of("Register"), 1);
    portal.send("fire bypass");
    s.bypass_became(true);
}

/// A portal that does not work (the name has an owner that knows no portal interfaces, so nothing is
/// activated either): every shortcut is refused and nothing hangs. A real portal taking the name over
/// later is registered and bound by itself, and a portal restart registers and binds again.
#[test]
#[ignore]
fn a_broken_portal_refuses_everything_and_a_restarted_portal_is_bound_again() {
    // Owns the name but implements nothing. (With no owner at all the bus would try to activate the real
    // xdg-desktop-portal, which must not happen in a test.) It is there before the daemon starts, which
    // binds at once.
    let dummy = connect_dummy();
    let mut s = Setup::start("portal-gone.log", &[]);
    s.state_until("all refused", |st| {
        st["refused"] == json!(["Ctrl+Shift+F9", "Ctrl+Shift+F10", "Ctrl+Shift+F11"])
    });

    drop(dummy);
    let portal = FakePortal::start(&[], &[], false);
    // Wanted, and a portal showed up: the daemon registers and binds by itself.
    portal.calls.wait("Register dev.freeseries.app", 1);
    portal.calls.wait("BindShortcuts", 1);
    s.state_until("bound", |st| bound_count(st) == 3);
    portal.send("fire bypass");
    s.bypass_became(true);

    // A new portal instance knows nothing about us.
    portal.send("restart");
    portal.calls.wait("restarted", 1);
    portal.calls.wait("Register dev.freeseries.app", 2);
    portal.calls.wait("BindShortcuts", 2);
    portal.send("fire bypass");
    s.bypass_became(false);
}

/// A connection that owns the portal's name and answers every call with UnknownMethod.
struct Dummy(
    Arc<std::sync::atomic::AtomicBool>,
    Option<std::thread::JoinHandle<()>>,
);

fn connect_dummy() -> Dummy {
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stop.clone();
    let (tx, rx) = mpsc::channel();
    let t = std::thread::spawn(move || {
        let ch = connect();
        tx.send(()).unwrap();
        while !flag.load(std::sync::atomic::Ordering::Relaxed) {
            if ch.read_write(Some(Duration::from_millis(20))).is_err() {
                return;
            }
            while let Some(m) = ch.pop_message() {
                if m.msg_type() == dbus::MessageType::MethodCall {
                    let e = m.error(
                        &"org.freedesktop.DBus.Error.UnknownMethod".into(),
                        &std::ffi::CString::new("not a portal").unwrap(),
                    );
                    let _ = ch.send(e);
                }
            }
            ch.flush();
        }
    });
    rx.recv().unwrap();
    Dummy(stop, Some(t))
}

impl Drop for Dummy {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}

/// `freeseriesd action bypass` is the fallback for desktops without the portal: the daemon runs the same
/// action itself (Stage 2), and a window hears the settings change, not a `hotkey` event. With no window
/// it works as well.
#[test]
#[ignore]
fn freeseriesd_action_reaches_the_window() {
    let mut s = Setup::start("portal-action.log", &[]);
    assert_eq!(ctl("action", json!({ "id": "bypass" })), Ok(Value::Null));
    s.bypass_became(true);
    // The real command line, too.
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .args(["action", "bypass"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    s.bypass_became(false);
    // The two preset actions are accepted, and nobody is sent a `hotkey` event.
    assert_eq!(
        ctl("action", json!({ "id": "next-sound" })),
        Ok(Value::Null)
    );
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .args(["action", "previous-sound"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        s.window
            .within(Duration::from_millis(300))
            .iter()
            .all(|v| v["event"] != "hotkey"),
        "Stage 2 sends the window no hotkey event"
    );

    // With no window the action still runs in the daemon.
    drop(s.window);
    assert_eq!(ctl("action", json!({ "id": "bypass" })), Ok(Value::Null));
    let mut again = Window::open();
    assert_eq!(ctl("action", json!({ "id": "bypass" })), Ok(Value::Null));
    let ev = again.wait(
        |v| v["event"] == "settings-changed" && v["data"]["bypass"].is_boolean(),
        SHORT,
    );
    assert_eq!(
        ev["data"]["bypass"],
        json!(false),
        "the no-window action took effect: {ev}"
    );
    // An id that is no action is an error when there is nobody to tell.
    assert!(ctl("action", json!({ "id": "dance" })).is_err());
}

/// Count of open sockets of a process: the bus, the UI socket and its clients, PipeWire, and (only while
/// watching) Wayland.
fn sockets(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .filter_map(|e| std::fs::read_link(e.ok()?.path()).ok())
        .filter(|l| l.to_string_lossy().starts_with("socket:"))
        .count()
}

/// The count once start-up has finished opening its sockets (the bus connection can complete after the
/// control socket already answers).
fn settled_sockets(pid: u32) -> usize {
    let mut n = sockets(pid);
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let m = sockets(pid);
        if m == n {
            return n;
        }
        n = m;
    }
}

/// The count reaches `want` within a moment (a closed control connection takes a loop iteration to vanish).
fn expect_sockets(pid: u32, want: usize, why: &str) {
    let until = Instant::now() + Duration::from_secs(2);
    while sockets(pid) != want && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(sockets(pid), want, "{why}");
}

/// Without `WAYLAND_DISPLAY` the idle time is 0 and no Wayland socket ever opens, however often it is asked.
#[test]
#[ignore]
fn idle_without_wayland_is_zero_and_opens_no_socket() {
    let s = Setup::start("idle-none.log", &[]);
    let pid = s._daemon.pid();
    let before = settled_sockets(pid);
    for _ in 0..5 {
        assert_eq!(ctl("idle_seconds", json!({})), Ok(json!(0)));
    }
    expect_sockets(pid, before, "no Wayland fd unless needed");
}

/// Idle time against a private headless KWin, which must not share anything with the user's session:
/// start it with the pre-work's `headless-kwin.sh` (its own bus without service activation, its own
/// runtime dir, `--virtual`), keep it running, and give the daemon its socket by absolute path:
///
/// ```sh
/// headless-kwin.sh sleep 200 &   # prints "headless-kwin: pid N, socket <dir>/run/kwin.X/rt/wayland-fsd"
/// FSD_KWIN=<that socket> tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test portal \
///     -- --ignored idle_with_a_private_kwin
/// ```
///
/// A virtual KWin never sees input, so the user is idle from the start and `idle_seconds` must reach the
/// Stage 1 threshold (60 s) after about a minute, then keep counting.
#[test]
#[ignore]
fn idle_with_a_private_kwin() {
    let sock = std::env::var_os("FSD_KWIN")
        .expect("FSD_KWIN is not set: this test needs the private headless KWin (see above); without one, pass `--skip kwin`");
    let text = sock.to_string_lossy().to_string();
    assert!(
        text.contains("/run/kwin.") && text.ends_with("/wayland-fsd"),
        "refusing {text}: only the private headless KWin"
    );
    let s = Setup::start("idle-kwin.log", &[("WAYLAND_DISPLAY", &text)]);
    let pid = s._daemon.pid();
    let before = settled_sockets(pid);
    assert_eq!(ctl("idle_seconds", json!({})), Ok(json!(0)));
    expect_sockets(pid, before + 1, "one Wayland socket once asked");
    let threads = std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .count();
    assert!(threads <= 4, "no thread for Wayland: {threads}");
    let t0 = Instant::now();
    let idled_after = loop {
        std::thread::sleep(Duration::from_millis(500));
        let secs = ctl("idle_seconds", json!({})).unwrap().as_u64().unwrap();
        if secs > 0 {
            assert!(secs >= 60, "T first: {secs}");
            break t0.elapsed();
        }
        assert!(t0.elapsed() < Duration::from_secs(80), "never idled");
    };
    eprintln!("idled after {idled_after:?}");
    assert!(idled_after >= Duration::from_secs(59), "{idled_after:?}");
    std::thread::sleep(Duration::from_secs(3));
    let later = ctl("idle_seconds", json!({})).unwrap().as_u64().unwrap();
    assert!((62..=66).contains(&later), "T + (now - idled_at): {later}");
    expect_sockets(pid, before + 1, "still the same one connection");
}

/// Re-arming replaces the Wayland connection (the new socket usually gets the old fd number, and the
/// loop must still watch it), disarming closes it, and the idle time follows the new threshold. Same
/// setup as `idle_with_a_private_kwin`, but with short thresholds, so it takes seconds.
#[test]
#[ignore]
fn idle_rearm_and_disarm_with_a_private_kwin() {
    let sock = std::env::var_os("FSD_KWIN")
        .expect("FSD_KWIN is not set: this test needs the private headless KWin (see above); without one, pass `--skip kwin`");
    let text = sock.to_string_lossy().to_string();
    assert!(
        text.contains("/run/kwin.") && text.ends_with("/wayland-fsd"),
        "refusing {text}: only the private headless KWin"
    );
    let s = Setup::start("idle-rearm.log", &[("WAYLAND_DISPLAY", &text)]);
    let pid = s._daemon.pid();
    let before = settled_sockets(pid);
    let arm = |ms: Value| ctl("idle_watch", json!({ "thresholdMs": ms })).unwrap();
    arm(json!(60000));
    expect_sockets(pid, before + 1, "armed: one Wayland socket");
    std::thread::sleep(Duration::from_millis(200)); // let the loop take the first socket
    let t0 = Instant::now();
    arm(json!(1000));
    expect_sockets(
        pid,
        before + 1,
        "exactly one Wayland socket after re-arming",
    );
    let idled_after = loop {
        std::thread::sleep(Duration::from_millis(50));
        if ctl("idle_seconds", json!({})).unwrap().as_u64().unwrap() >= 1 {
            break t0.elapsed();
        }
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "never idled after re-arming"
        );
    };
    assert!(idled_after < Duration::from_millis(2500), "{idled_after:?}");
    // Same threshold again keeps the connection (and the idle state).
    arm(json!(1000));
    assert!(ctl("idle_seconds", json!({})).unwrap().as_u64().unwrap() >= 1);
    // Off: the socket is closed (one iteration later) and the answer is 0 again... until a question
    // arms the Stage 1 watch, which is a fresh connection.
    arm(Value::Null);
    std::thread::sleep(Duration::from_millis(300));
    expect_sockets(pid, before, "Wayland socket closed");
    assert_eq!(ctl("idle_seconds", json!({})), Ok(json!(0)));
    expect_sockets(pid, before + 1, "a question arms it again");
}

/// Not a test (CI skips `helper_*`): the activated service of `activation_starts_one_flow_only`. The private bus starts this
/// binary (with FSD_FAKE_PORTAL_SERVICE) when somebody calls the portal's name, and the call waits for it.
#[test]
#[ignore]
fn helper_activated_fake_portal_service() {
    if std::env::var_os("FSD_FAKE_PORTAL_SERVICE").is_none() {
        return;
    }
    if let Some(f) = std::env::var_os("FSD_PID_FILE") {
        let _ = std::fs::write(f, std::process::id().to_string());
    }
    let _portal = FakePortal::start(&[], &[], false);
    std::thread::sleep(Duration::from_secs(60));
}

/// D-Bus activation announces the new owner (`NameOwnerChanged("", new)`) BEFORE the activated portal
/// answers the queued `Register`. The daemon must keep that one flow: one Register, one CreateSession,
/// one BindShortcuts, and switching off closes every session. The private bus has exactly one servicedir
/// (this fake), so no real portal can start.
#[test]
#[ignore]
fn activation_starts_one_flow_only() {
    use std::io::Write;
    if std::env::var_os("FSD_FAKE_PORTAL_SERVICE").is_some() {
        return;
    }
    let dir = sandbox().join("activation");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("services")).unwrap();
    let addr = format!("unix:path={}/bus", dir.display());
    let calls_file = dir.join("calls");
    let exe = std::env::current_exe().unwrap();
    std::fs::write(
        dir.join("services/portal.service"),
        format!(
            "[D-BUS Service]\nName={PORTAL}\nExec=/usr/bin/env FSD_FAKE_PORTAL_SERVICE=1 FSD_CALLS_FILE={} FSD_PID_FILE={}/fake.pid DBUS_SESSION_BUS_ADDRESS={addr} {} --ignored --exact helper_activated_fake_portal_service --test-threads=1\n",
            calls_file.display(),
            dir.display(),
            exe.display()
        ),
    )
    .unwrap();
    let mut conf = std::fs::File::create(dir.join("bus.conf")).unwrap();
    write!(
        conf,
        "<busconfig><type>session</type><listen>{addr}</listen><servicedir>{}/services</servicedir>\
         <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/>\
         <allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
        dir.display()
    )
    .unwrap();
    drop(conf);
    struct Bus(
        std::process::Child,
        std::path::PathBuf,
        Option<std::ffi::OsString>,
    );
    impl Drop for Bus {
        fn drop(&mut self) {
            // The activated fake wrote its pid into the calls file's sibling; kill what we started.
            if let Ok(p) = std::fs::read_to_string(&self.1)
                && let Ok(pid) = p.trim().parse::<i32>()
            {
                // SAFETY: signals the fake portal this test started.
                unsafe { libc::kill(pid, libc::SIGTERM) };
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
            unsafe {
                match &self.2 {
                    Some(v) => std::env::set_var("DBUS_SESSION_BUS_ADDRESS", v),
                    None => std::env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
                }
            }
        }
    }
    let child = std::process::Command::new("dbus-daemon")
        .arg(format!("--config-file={}/bus.conf", dir.display()))
        .arg("--nofork")
        .stdin(std::process::Stdio::null())
        .spawn()
        .expect("dbus-daemon");
    let _bus = Bus(
        child,
        dir.join("fake.pid"),
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS"),
    );
    let sock = dir.join("bus");
    let until = Instant::now() + SHORT;
    while !sock.exists() {
        assert!(Instant::now() < until, "the private bus did not start");
        std::thread::sleep(Duration::from_millis(20));
    }
    unsafe { std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &addr) };

    let mut s = Setup::start("portal-activation.log", &[]);
    let r = s.set_hotkeys(true);
    assert_eq!(r["ok"], json!([]), "{r}");
    let lines = std::fs::read_to_string(&calls_file).unwrap_or_default();
    let count = |p: &str| lines.lines().filter(|l| l.starts_with(p)).count();
    assert_eq!(count("Register"), 1, "{lines}");
    assert_eq!(count("CreateSession"), 1, "{lines}");
    assert_eq!(count("BindShortcuts"), 1, "{lines}");
    let r = s.set_hotkeys(false);
    assert_eq!(r["ok"], json!([]), "{r}");
    let until = Instant::now() + SHORT;
    loop {
        let lines = std::fs::read_to_string(&calls_file).unwrap_or_default();
        let closes = lines
            .lines()
            .filter(|l| l.starts_with("Session.Close"))
            .count();
        if closes == 1 {
            break;
        }
        assert!(
            Instant::now() < until,
            "off must close the session:\n{lines}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
