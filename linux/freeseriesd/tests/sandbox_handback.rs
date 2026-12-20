//! WP11 acceptance against the PipeWire sandbox: the default output follows the engine. Ignored by
//! default; one test per sandbox (the daemon's state, WirePlumber's stored defaults and the sandbox's
//! devices are changed):
//!
//! ```sh
//! for t in the_default_follows_the_engine kill_9_falls_back_and_the_restart_reselects_main \
//!          a_long_outage_hands_back_with_one_notification a_saved_hand_back_is_taken_back_at_the_next_start \
//!          the_idle_daemon_has_no_periodic_wakeup a_failing_mic_is_shown_and_told_once \
//!          a_daemon_started_before_wireplumber_still_takes_back sigterm_writes_no_default \
//!          a_quit_is_taken_back_with_the_restored_plan; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_handback -- --ignored --exact $t
//! done
//! ```
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freeseriesd::DesktopSink;
use freeseriesd::daemon::{self, Early};
use freeseriesd::ipc::client::Client;
use serde_json::{Value, json};

const HEADPHONES: &str = "pw:test.headphones";

fn runtime() -> PathBuf {
    let run = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR").expect("run inside tools/pw-sandbox/run.sh"),
    );
    assert!(
        !run.starts_with("/run/user"),
        "refusing to run against the live session"
    );
    run
}

fn sandbox() -> PathBuf {
    PathBuf::from(std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh"))
}

fn socket() -> PathBuf {
    runtime().join("freeseries/daemon.sock")
}

fn handback_file() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap()).join("freeseries/handback.json")
}

fn handback() -> Value {
    serde_json::from_slice(&std::fs::read(handback_file()).unwrap_or_default())
        .unwrap_or(Value::Null)
}

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn start(log: &str) -> Daemon {
    let file = std::fs::File::create(sandbox().join(log)).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(file)
        .spawn()
        .unwrap();
    let d = Daemon { child };
    wait_for("the daemon's socket", Duration::from_secs(10), || {
        Client::connect(&socket()).is_ok()
    });
    d
}

fn ctl(cmd: &str, args: Value) -> Result<Value, String> {
    let (mut c, _) = Client::connect(&socket()).map_err(|e| e.text().to_string())?;
    c.call(cmd, args).map_err(|e| e.text().to_string())
}

fn ok(cmd: &str, args: Value) -> Value {
    ctl(cmd, args).unwrap_or_else(|e| panic!("{cmd}: {e}"))
}

fn wait_for(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out: {what}");
}

fn dump() -> Vec<Value> {
    let out = Command::new("pw-dump")
        .stderr(Stdio::null())
        .output()
        .expect("pw-dump");
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

fn default_metadata(all: &[Value], subject: u64, key: &str) -> Option<Value> {
    let md = all.iter().find(|o| {
        o["type"] == "PipeWire:Interface:Metadata" && o["props"]["metadata.name"] == "default"
    })?;
    md["metadata"]
        .as_array()?
        .iter()
        .find(|e| e["subject"] == subject && e["key"] == key)
        .map(|e| e["value"].clone())
}

/// `{"name":"x"}` as pw-dump shows it (parsed, or still text) is "x".
fn name_of(v: Value) -> Option<String> {
    let v = match v {
        Value::String(s) => serde_json::from_str(&s).ok()?,
        other => other,
    };
    v["name"].as_str().map(str::to_string)
}

fn configured() -> Option<String> {
    name_of(default_metadata(
        &dump(),
        0,
        "default.configured.audio.sink",
    )?)
}

fn effective() -> Option<String> {
    name_of(default_metadata(&dump(), 0, "default.audio.sink")?)
}

fn wait_configured(want: &str) {
    wait_for(
        &format!("configured default = {want} (now {:?})", configured()),
        Duration::from_secs(8),
        || configured().as_deref() == Some(want),
    );
}

fn wait_effective(want: &str) {
    wait_for(
        &format!("effective default = {want} (now {:?})", effective()),
        Duration::from_secs(8),
        || effective().as_deref() == Some(want),
    );
}

/// `default_output` is the daemon's own snapshot: WirePlumber's change reaches it a moment after pw-dump shows it.
fn wait_output(want: Value) {
    wait_for(
        &format!(
            "default_output = {want} (now {:?})",
            ctl("default_output", json!({}))
        ),
        Duration::from_secs(8),
        || ctl("default_output", json!({})).ok().as_ref() == Some(&want),
    );
}

fn node_id(all: &[Value], name: &str, stream: bool) -> Option<u64> {
    all.iter()
        .find(|o| {
            let p = &o["info"]["props"];
            o["type"] == "PipeWire:Interface:Node"
                && (p["node.name"] == name || (stream && p["application.name"] == name))
                && p["media.class"]
                    .as_str()
                    .is_some_and(|c| c.starts_with("Stream/") == stream)
        })
        .and_then(|o| o["id"].as_u64())
}

/// A stream's `target.object` (a serial) in the `default` metadata.
fn pin_of(app: &str) -> Option<String> {
    let all = dump();
    let stream = node_id(&all, app, true)?;
    default_metadata(&all, stream, "target.object")
        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
}

fn player(app: &str) -> Child {
    Command::new("pw-cat")
        .args(["--playback", "--raw", "--format", "s16", "--rate", "48000", "--channels", "2", "--latency", "1024", "-P"])
        .arg(format!("{{ application.name=\"{app}\" application.process.binary=\"{app}\" node.name=\"{app}\" }}"))
        .arg("-")
        .stdin(std::fs::File::open("/dev/zero").unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("pw-cat")
}

fn kill(mut c: Child) {
    let _ = c.kill();
    let _ = c.wait();
}

fn fake_device(action: &str) {
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/pw-sandbox/fake-device.sh");
    let st = Command::new(script)
        .args([action, "test.headphones"])
        .stdout(Stdio::null())
        .status()
        .expect("fake-device.sh");
    assert!(st.success(), "fake-device.sh {action}");
}

fn plan(outputs: &[&str]) -> Value {
    let channel = |id: &str| json!({ "id": id, "from": format!("pw:freeseries.{id}"), "volume": 1.0, "preset": { "preampDb": 0.0, "bands": [] } });
    json!({
        "channels": [channel("main"), channel("media"), channel("chat")],
        "outputs": outputs.iter().map(|id| json!({ "id": id, "preset": { "preampDb": 0.0, "bands": [] } })).collect::<Vec<_>>(),
    })
}

fn set_plan(outputs: Option<&[&str]>) {
    let plan = outputs.map_or(Value::Null, plan);
    ok("set_plan", json!({ "plan": plan }));
}

fn status() -> Value {
    ok("snapshot", json!({}))["status"].clone()
}

fn wait_running(output: &str) {
    wait_for(
        &format!("running on {output} (now {})", status()),
        Duration::from_secs(10),
        || {
            let s = status();
            s["state"] == "running" && s["output"] == output
        },
    );
}

fn install() {
    ok("install_device", json!({}));
    ok("add_channel_device", json!({}));
    ok("add_channel_device", json!({}));
    wait_for("freeseries.chat", Duration::from_secs(5), || {
        node_id(&dump(), "freeseries.chat", false).is_some()
    });
}

#[test]
#[ignore]
fn the_default_follows_the_engine() {
    let d = start("freeseriesd.log");
    install();
    let before = configured();
    assert_ne!(before.as_deref(), Some("freeseries.main"));
    wait_output(json!(format!("pw:{}", effective().unwrap())));

    // make_default writes the configured default (the Setup page's button) and the effective one follows.
    assert_eq!(ok("make_default", json!({})), Value::Null);
    wait_configured("freeseries.main");
    wait_effective("freeseries.main");
    wait_output(json!("pw:freeseries.main"));

    // Our pins (an app on Media) and a user's pin to a real device (an app on the speakers).
    let (foo, firefox) = (player("Foo"), player("Firefox"));
    wait_for("both streams listed", Duration::from_secs(5), || {
        let apps = ok("audio_apps", Value::Null);
        ["Foo", "Firefox"]
            .iter()
            .all(|n| apps.as_array().unwrap().iter().any(|a| a["name"] == *n))
    });
    ok(
        "assign_app",
        json!({ "pid": foo.id(), "device": "pw:freeseries.media" }),
    );
    ok(
        "assign_app",
        json!({ "pid": firefox.id(), "device": "pw:test.speakers" }),
    );
    wait_for("both pins", Duration::from_secs(3), || {
        pin_of("Foo").is_some() && pin_of("Firefox").is_some()
    });
    let speakers_pin = pin_of("Firefox");

    // Running: the configured default is Main, and the output is remembered for a crash.
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_for("handback.json", Duration::from_secs(3), || {
        handback()["fallback"] == HEADPHONES
    });
    assert_eq!(configured().as_deref(), Some("freeseries.main"));

    // Stop: the default goes back to the last output, our pin is released, the user's is kept.
    set_plan(None);
    wait_configured("test.headphones");
    wait_effective("test.headphones");
    wait_output(json!(HEADPHONES));
    wait_for("Foo's pin released", Duration::from_secs(3), || {
        pin_of("Foo").is_none()
    });
    assert_eq!(
        pin_of("Firefox"),
        speakers_pin,
        "the user's pin to a real device is kept"
    );
    let saved = handback();
    assert_eq!(saved["moved_to"], HEADPHONES, "{saved}");
    assert_eq!(
        saved["moved"],
        json!(["Console", "Multimedia", "Communications"])
    );

    // Start again: take_back.
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_configured("freeseries.main");
    assert_eq!(handback()["moved_to"], Value::Null);

    // Stop, then the user picks another default (wpctl set-default): the next start leaves it alone.
    set_plan(None);
    wait_configured("test.headphones");
    let speakers = node_id(&dump(), "test.speakers", false).unwrap();
    let st = Command::new("wpctl")
        .args(["set-default", &speakers.to_string()])
        .status()
        .expect("wpctl");
    assert!(st.success());
    wait_configured("test.speakers");
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        configured().as_deref(),
        Some("test.speakers"),
        "the user's choice is not overridden"
    );
    assert_eq!(handback()["moved_to"], Value::Null);
    kill(foo);
    kill(firefox);
    drop(d);
}

#[test]
#[ignore]
fn kill_9_falls_back_and_the_restart_reselects_main() {
    let mut d = start("freeseriesd.log");
    install();
    ok("make_default", json!({}));
    wait_effective("freeseries.main");
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_configured("freeseries.main");
    // state.json is written 0.5 s after a change: the restart restores the plan only if it is there.
    wait_for("the plan in state.json", Duration::from_secs(5), || {
        let file = PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap())
            .join("freeseries/state.json");
        std::fs::read_to_string(file).is_ok_and(|t| t.contains(HEADPHONES))
    });

    // kill -9: no hand-back runs. The sinks vanish and WirePlumber falls back by itself.
    d.child.kill().unwrap();
    d.child.wait().unwrap();
    wait_for("the sinks to vanish", Duration::from_secs(5), || {
        node_id(&dump(), "freeseries.main", false).is_none()
    });
    wait_for(
        &format!("WirePlumber falls back (now {:?})", effective()),
        Duration::from_secs(8),
        || effective().is_some_and(|n| !n.starts_with("freeseries")),
    );
    assert_eq!(
        configured().as_deref(),
        Some("freeseries.main"),
        "the configured default is still ours"
    );
    let _ = std::fs::remove_file(socket());

    // The restart re-creates the sinks, restores the plan, and WirePlumber re-selects Main.
    let _d2 = start("freeseriesd2.log");
    wait_effective("freeseries.main");
    wait_running(HEADPHONES);
    assert_eq!(configured().as_deref(), Some("freeseries.main"));
}

#[derive(Default)]
struct Seen {
    notes: Vec<(String, String)>,
    tooltips: Vec<Vec<String>>,
}

struct Fake(Arc<Mutex<Seen>>);

impl DesktopSink for Fake {
    fn tooltip(&self, lines: &[String]) {
        self.0.lock().unwrap().tooltips.push(lines.to_vec());
    }
    fn notify(&self, summary: &str, body: &str) {
        self.0
            .lock()
            .unwrap()
            .notes
            .push((summary.to_string(), body.to_string()));
    }
}

/// The daemon in this process (on a thread named "main"), with a desktop that remembers what it was told.
fn start_in_process() -> (Arc<Mutex<Seen>>, std::thread::JoinHandle<i32>) {
    sandbox();
    assert!(std::env::var_os("FREESERIES_INSTANCE").is_none());
    let seen = Arc::new(Mutex::new(Seen::default()));
    let daemon = std::thread::Builder::new()
        .name("main".into()) // pipewire-rs adds signal sources only on a thread named "main"
        .spawn({
            let seen = seen.clone();
            move || {
                daemon::run_with(
                    Early {
                        notify_socket: None,
                    },
                    move |cx| cx.set_desktop(Some(Rc::new(Fake(seen)))),
                )
            }
        })
        .unwrap();
    wait_for("the daemon's socket", Duration::from_secs(10), || {
        Client::connect(&socket()).is_ok()
    });
    (seen, daemon)
}

#[test]
#[ignore]
fn a_long_outage_hands_back_with_one_notification() {
    let (seen, daemon) = start_in_process();
    install();
    ok("make_default", json!({}));
    wait_configured("freeseries.main");
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_configured("freeseries.main");
    {
        let s = seen.lock().unwrap();
        assert!(
            s.notes.is_empty() && s.tooltips.is_empty(),
            "quiet while it plays"
        );
    }

    // The headset goes away: a hiccup first, which changes nothing...
    fake_device("stop");
    wait_for("reconnecting", Duration::from_secs(5), || {
        status()["state"] == "reconnecting"
    });
    let t0 = Instant::now();
    std::thread::sleep(Duration::from_secs(6));
    assert_eq!(
        configured().as_deref(),
        Some("freeseries.main"),
        "a hiccup keeps the default"
    );
    assert!(seen.lock().unwrap().notes.is_empty(), "and says nothing");

    // ... then, after 10 s, one notification. The output the default would be handed back to is gone,
    // so the hand-back writes nothing (WirePlumber's history would keep Main anyway, and a `moved_to`
    // for a vanished sink could never be taken back): the default stays on Main, no `moved_to`.
    wait_for("the notification", Duration::from_secs(10), || {
        !seen.lock().unwrap().notes.is_empty()
    });
    let lasted = t0.elapsed();
    assert!(
        lasted >= Duration::from_secs(9) && lasted <= Duration::from_secs(12),
        "told {lasted:?} after the outage was seen (it must be 10 s)"
    );
    std::thread::sleep(Duration::from_secs(3));
    {
        let s = seen.lock().unwrap();
        assert_eq!(s.notes.len(), 1, "{:?}", s.notes);
        assert_eq!(s.notes[0].0, "FreeSeries");
        assert!(s.notes[0].1.starts_with("No sound: "), "{:?}", s.notes);
        let last = s.tooltips.last().unwrap();
        assert_eq!(last.len(), 2, "{last:?}");
        assert_eq!(last[0], "FreeSeries");
        assert!(last[1].starts_with("No sound: "));
        assert_eq!(s.tooltips.len(), 1, "the tooltip changes once");
    }
    assert_eq!(configured().as_deref(), Some("freeseries.main"));
    assert_eq!(handback()["moved_to"], Value::Null, "{}", handback());

    // It comes back: the default is (still) Main for good, whatever WirePlumber does next, and the tooltip clears.
    fake_device("start");
    wait_running(HEADPHONES);
    wait_for("the tooltip clears", Duration::from_secs(3), || {
        seen.lock()
            .unwrap()
            .tooltips
            .last()
            .is_some_and(|l| l.len() == 1)
    });
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(configured().as_deref(), Some("freeseries.main"));
    assert_eq!(effective().as_deref(), Some("freeseries.main"));
    wait_output(json!("pw:freeseries.main"));
    assert_eq!(seen.lock().unwrap().notes.len(), 1);

    // Quit runs the full hand-back before the process ends.
    ok("quit", json!({}));
    assert_eq!(daemon.join().unwrap(), 0);
    assert_eq!(configured().as_deref(), Some("test.headphones"));
}

#[test]
#[ignore]
fn a_failing_mic_is_shown_and_told_once() {
    let (seen, daemon) = start_in_process();
    install();
    // A source that is not there: the path keeps the route and retries every 2 s (WP12).
    ok(
        "set_mic",
        json!({ "from": "pw:no.such.mic", "into": "pw:freeseries.mic", "monitor": null }),
    );
    assert_eq!(ok("mic_snapshot", json!({}))["running"], false);
    std::thread::sleep(Duration::from_secs(5));
    assert!(
        seen.lock().unwrap().notes.is_empty(),
        "a hiccup says nothing"
    );
    wait_for("Mic off", Duration::from_secs(10), || {
        !seen.lock().unwrap().notes.is_empty()
    });
    std::thread::sleep(Duration::from_secs(5));
    {
        let s = seen.lock().unwrap();
        assert_eq!(s.notes.len(), 1, "{:?}", s.notes);
        assert!(s.notes[0].1.starts_with("Mic off: "), "{:?}", s.notes);
        let last = s.tooltips.last().unwrap();
        assert_eq!(last.len(), 2, "{last:?}");
        assert!(last[1].starts_with("Mic off: "));
    }
    // Switched off: the line goes.
    ok(
        "set_mic",
        json!({ "from": null, "into": null, "monitor": null }),
    );
    wait_for("the tooltip clears", Duration::from_secs(3), || {
        seen.lock()
            .unwrap()
            .tooltips
            .last()
            .is_some_and(|l| l.len() == 1)
    });
    assert_eq!(seen.lock().unwrap().notes.len(), 1);
    ok("quit", json!({}));
    assert_eq!(daemon.join().unwrap(), 0);
}

#[test]
#[ignore]
fn a_saved_hand_back_is_taken_back_at_the_next_start() {
    // The state a previous quit left: the default was handed to the headphones, and `moved_to` says so.
    let dir = PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap()).join("freeseries");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("handback.json"),
        json!({ "fallback": HEADPHONES, "moved": ["Console", "Multimedia", "Communications"], "moved_to": HEADPHONES }).to_string(),
    )
    .unwrap();
    let d = start("freeseriesd.log");
    install();
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    // take_back ran once WirePlumber had published its default (the deferral itself is a unit test in follow.rs:
    // `running_waits_for_wireplumbers_default`), and
    // it found the default on the headphones: Main again.
    wait_configured("freeseries.main");
    assert_eq!(handback()["moved_to"], Value::Null);
    drop(d);
}

/// Voluntary and involuntary context switches of every task of `pid` except the named ones, and the
/// number of tasks. (A thread of ours that woke every second would show up here, not only the main one.)
fn switches(pid: u32, except: &[&str]) -> (u64, usize) {
    let (mut n, mut tasks) = (0, 0);
    for t in std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .flatten()
    {
        let dir = t.path();
        let comm = std::fs::read_to_string(dir.join("comm")).unwrap_or_default();
        tasks += 1;
        if except.iter().any(|e| comm.trim().starts_with(e)) {
            continue;
        }
        let s = std::fs::read_to_string(dir.join("status")).unwrap_or_default();
        n += s
            .lines()
            .filter(|l| l.contains("ctxt_switches"))
            .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
            .sum::<u64>();
    }
    (n, tasks)
}

fn quiet_for(d: &Daemon, what: &str) {
    // The data loop and the engine's own thread are WP09's and WP10's; everything else must be quiet.
    let except = ["data-loop", "engine"];
    let pid = d.child.id();
    let (a, tasks_a) = switches(pid, &except);
    let t = Instant::now();
    std::thread::sleep(Duration::from_secs(12));
    let (b, tasks_b) = switches(pid, &except);
    eprintln!(
        "{what}: {} context switches in {:?}, {tasks_b} threads",
        b - a,
        t.elapsed()
    );
    assert_eq!(tasks_a, tasks_b, "{what}: no thread came or went");
    assert!(
        b - a <= 3,
        "{} wakeups of the daemon's threads in 12 s ({what})",
        b - a
    );
}

#[test]
#[ignore]
fn the_idle_daemon_has_no_periodic_wakeup() {
    let d = start("freeseriesd.log");
    install();
    ok("make_default", json!({}));
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_configured("freeseries.main");
    // Let start-up traffic settle, then count the wakeups of every thread but the audio ones: a 1 Hz
    // follower thread or timer would make 12 or more.
    std::thread::sleep(Duration::from_secs(3));
    quiet_for(&d, "running");
    // And while the output is gone, once the failure is old enough to have been told: the one-shot timer
    // has fired and nothing replaces it.
    fake_device("stop");
    wait_for("reconnecting", Duration::from_secs(5), || {
        status()["state"] == "reconnecting"
    });
    std::thread::sleep(Duration::from_secs(12));
    quiet_for(&d, "reconnecting, after the notification");
    fake_device("start");
}

/// `kill -<signal> <pid>`.
fn signal(child: &Child, sig: &str) {
    let st = Command::new("kill")
        .args([&format!("-{sig}"), &child.id().to_string()])
        .status()
        .unwrap();
    assert!(st.success());
}

#[test]
#[ignore]
fn sigterm_writes_no_default() {
    let mut d = start("freeseriesd.log");
    install();
    ok("make_default", json!({}));
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_configured("freeseries.main");
    signal(&d.child, "TERM");
    let st = d.child.wait().unwrap();
    assert_eq!(st.code(), Some(0), "{st:?}");
    // Logout: WirePlumber falls back by itself, next start re-selects Main; nothing was written.
    assert_eq!(configured().as_deref(), Some("freeseries.main"));
    assert_eq!(handback()["moved_to"], Value::Null, "{}", handback());
}

#[test]
#[ignore]
fn a_quit_is_taken_back_with_the_restored_plan() {
    let mut d = start("freeseriesd.log");
    install();
    ok("make_default", json!({}));
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_for("the plan in state.json", Duration::from_secs(5), || {
        let file = PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap())
            .join("freeseries/state.json");
        std::fs::read_to_string(file).is_ok_and(|t| t.contains(HEADPHONES))
    });
    ok("quit", json!({}));
    assert_eq!(d.child.wait().unwrap().code(), Some(0));
    wait_configured("test.headphones");
    assert_eq!(handback()["moved_to"], HEADPHONES, "{}", handback());
    let _ = std::fs::remove_file(socket());

    // The next login: no set_plan. The restored plan plays and the default goes back to Main.
    let _d2 = start("freeseriesd2.log");
    wait_running(HEADPHONES);
    wait_configured("freeseries.main");
    wait_for("moved_to cleared", Duration::from_secs(3), || {
        handback()["moved_to"] == Value::Null
    });
}

/// WirePlumber as the sandbox started it, started again; killed when dropped.
struct Wireplumber(Option<Child>);

impl Drop for Wireplumber {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[test]
#[ignore]
fn a_daemon_started_before_wireplumber_still_takes_back() {
    // Pre-work V3: the `default` metadata object lives in WirePlumber and goes with it. Run 1 quits (the
    // default is handed to the headphones, `moved_to` says so). Run 2 starts while WirePlumber is down.
    let mut d = start("freeseriesd.log");
    install();
    ok("make_default", json!({}));
    set_plan(Some(&[HEADPHONES]));
    wait_running(HEADPHONES);
    wait_for("the plan in state.json", Duration::from_secs(5), || {
        let file = PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap())
            .join("freeseries/state.json");
        std::fs::read_to_string(file).is_ok_and(|t| t.contains(HEADPHONES))
    });
    ok("quit", json!({}));
    assert_eq!(d.child.wait().unwrap().code(), Some(0));
    wait_configured("test.headphones");
    assert_eq!(handback()["moved_to"], HEADPHONES);
    let _ = std::fs::remove_file(socket());

    let wp: u32 = std::env::var("SANDBOX_WP_PID")
        .expect("SANDBOX_WP_PID")
        .parse()
        .unwrap();
    let st = Command::new("kill").arg(wp.to_string()).status().unwrap();
    assert!(st.success());
    wait_for(
        "the default metadata to go with WirePlumber",
        Duration::from_secs(5),
        || {
            !dump().iter().any(|o| {
                o["type"] == "PipeWire:Interface:Metadata"
                    && o["props"]["metadata.name"] == "default"
            })
        },
    );

    let _d2 = start("freeseriesd2.log");
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(
        handback()["moved_to"],
        HEADPHONES,
        "nothing to take back with: the hand-back is kept, not dropped"
    );
    let log = std::fs::File::create(sandbox().join("wireplumber2.log")).unwrap();
    let _wp = Wireplumber(Some(
        Command::new("wireplumber")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("wireplumber"),
    ));
    wait_running(HEADPHONES);
    wait_configured("freeseries.main");
    wait_for("moved_to cleared", Duration::from_secs(3), || {
        handback()["moved_to"] == Value::Null
    });
    wait_effective("freeseries.main");
}
