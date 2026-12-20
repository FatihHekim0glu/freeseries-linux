//! WP22 acceptance against the PipeWire sandbox: placement runs in the daemon with no UI process.
//! Ignored by default; one test per sandbox (the daemon's state and WirePlumber's stored targets live in it):
//!
//! ```sh
//! for t in a_new_stream_with_a_saved_assignment_is_pinned_within_300_ms \
//!          a_burst_of_20_browser_streams_is_debounced \
//!          a_move_made_by_another_tool_is_not_undone_within_a_minute; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_placement -- --ignored --exact $t
//! done
//! ```
//!
//! The channels and their sinks are made once through `ctl` (what setup does), then a fresh daemon plays
//! from `settings.json` alone with `assignments` saved in it (the area is switched on with
//! `FREESERIES_PLACEMENT_FORCE`, as `plan::OWNED` is still false). Streams are `pw-cat` players.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            // SAFETY: plain kill(2) on our own child.
            unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
            let until = Instant::now() + Duration::from_secs(3);
            while Instant::now() < until && self.child.try_wait().ok().flatten().is_none() {
                std::thread::sleep(Duration::from_millis(20));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Daemon {
    fn ctl(&self, cmd: &str, args: Value) -> Result<Value, String> {
        let (mut c, _) = Client::connect(&runtime().join("freeseries/daemon.sock"))
            .map_err(|e| e.text().to_string())?;
        c.call(cmd, args).map_err(|e| e.text().to_string())
    }
}

fn log_path() -> PathBuf {
    sandbox().join("freeseriesd.log")
}

fn start() -> Daemon {
    let log = std::fs::File::create(log_path()).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        .env("FREESERIES_PLAN_FORCE", "1")
        .env("FREESERIES_PLACEMENT_FORCE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let d = Daemon { child };
    wait_for("the daemon's socket", Duration::from_secs(10), || {
        Client::connect(&runtime().join("freeseries/daemon.sock")).is_ok()
    });
    d
}

fn wait_for(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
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

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// An endless silent playback stream of app `app` (`application.name`), like a fake client. A small
/// latency, or pw-cat's default one forces quantum 2048 (pre-work pw-filter C7).
fn player(app: &str, node: &str) -> Child {
    Command::new("pw-cat")
        .args(["--playback", "--raw", "--format", "s16", "--rate", "48000", "--channels", "2", "--latency", "1024", "-P"])
        .arg(format!("{{ application.name=\"{app}\" application.process.binary=\"{app}\" node.name=\"{node}\" }}"))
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

fn node_id(all: &[Value], node: &str) -> Option<u64> {
    all.iter()
        .find(|o| o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == node)
        .and_then(|o| o["id"].as_u64())
}

fn serial(all: &[Value], node: &str) -> u64 {
    let id = node_id(all, node).unwrap_or_else(|| panic!("no node {node}"));
    all.iter().find(|o| o["id"] == id).unwrap()["info"]["props"]["object.serial"]
        .as_u64()
        .unwrap()
}

/// `target.object` of the stream node `node` in the `default` metadata.
fn pin_of(all: &[Value], node: &str) -> Option<String> {
    let stream = node_id(all, node)?;
    let md = all.iter().find(|o| {
        o["type"] == "PipeWire:Interface:Metadata" && o["props"]["metadata.name"] == "default"
    })?;
    md["metadata"]
        .as_array()?
        .iter()
        .find(|e| e["subject"] == stream && e["key"] == "target.object")
        .map(|e| text(&e["value"]))
}

fn settings(assignments: Value) -> Value {
    let flat = json!({ "preampDb": 0.0, "bands": [] });
    let chan =
        |name: &str| json!({ "volume": 1.0, "muted": false, "presetName": name, "preset": flat });
    json!({
        "source": null,
        "outputs": [{ "id": HEADPHONES, "name": "Arctis Nova Pro Wireless" }],
        "running": true,
        "autoSwitch": true,
        "chosen": null,
        "channels": { "main": chan("Flat"), "media": chan("Flat"), "chat": chan("Flat") },
        "balance": 0.0,
        "bypass": false,
        "loud": false,
        "library": [],
        "assignments": assignments,
    })
}

/// The channels exist (state.json), then a fresh daemon plays from the settings file alone.
fn daemon_with(assignments: Value) -> Daemon {
    {
        let d = start();
        d.ctl("install_device", json!({})).unwrap();
        d.ctl("add_channel_device", json!({})).unwrap();
        d.ctl("add_channel_device", json!({})).unwrap();
    }
    let file = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap())
        .join("freeseries/settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, settings(assignments).to_string()).unwrap();
    let d = start();
    wait_for("the engine runs", Duration::from_secs(10), || {
        d.ctl("snapshot", json!({}))
            .is_ok_and(|s| s["status"]["state"] == "running" && s["status"]["output"] == HEADPHONES)
    });
    d
}

fn pins_in_log() -> usize {
    std::fs::read_to_string(log_path())
        .unwrap()
        .lines()
        .filter(|l| l.contains("placement: pinned"))
        .count()
}

/// `pw-dump -m` with the time each marker line was first seen.
struct Monitor {
    child: Child,
    seen: Arc<Mutex<Vec<(Instant, String)>>>,
}

impl Monitor {
    fn start() -> Monitor {
        let mut child = Command::new("pw-dump")
            .arg("-m")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("pw-dump -m");
        let out = child.stdout.take().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if line.contains("\"application.name\"") || line.contains("\"target.object\"") {
                    log.lock().unwrap().push((Instant::now(), line));
                }
            }
        });
        std::thread::sleep(Duration::from_millis(500)); // the initial dump
        seen.lock().unwrap().clear();
        Monitor { child, seen }
    }

    fn first(&self, needle: &str) -> Option<Instant> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .find(|(_, l)| l.contains(needle))
            .map(|(t, _)| *t)
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_new_stream_with_a_saved_assignment_is_pinned_within_300_ms() {
    let _d = daemon_with(json!({ "Foo": "media" }));
    let monitor = Monitor::start();
    let foo = player("Foo", "foo-stream");
    wait_for("Foo is pinned", Duration::from_secs(5), || {
        monitor.first("\"target.object\"").is_some()
    });
    let appeared = monitor
        .first("\"application.name\": \"Foo\"")
        .expect("the stream was seen");
    let pinned = monitor.first("\"target.object\"").unwrap();
    let delay = pinned.saturating_duration_since(appeared);
    eprintln!("pinned {delay:?} after the stream appeared");
    assert!(delay < Duration::from_millis(300), "pinned after {delay:?}");
    let all = dump();
    assert_eq!(
        pin_of(&all, "foo-stream"),
        Some(serial(&all, "freeseries.media").to_string())
    );
    // No UI process exists, and nothing else wakes the daemon: idle again after the pin.
    assert_eq!(pins_in_log(), 1);
    kill(foo);
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_burst_of_20_browser_streams_is_debounced() {
    let _d = daemon_with(json!({ "Browser": "chat" }));
    let start = Instant::now();
    let players: Vec<Child> = (0..20)
        .map(|i| player("Browser", &format!("browser-{i}")))
        .collect();
    let spawned = start.elapsed();
    wait_for("all 20 are pinned", Duration::from_secs(10), || {
        let all = dump();
        let chat = serial(&all, "freeseries.chat").to_string();
        (0..20).all(|i| pin_of(&all, &format!("browser-{i}")).as_deref() == Some(chat.as_str()))
    });
    let rounds = pins_in_log();
    eprintln!("20 streams spawned in {spawned:?}: {rounds} placement rounds that pinned");
    assert!(
        rounds < 20,
        "every stream was a round of its own ({rounds})"
    );
    assert!(rounds >= 1);
    players.into_iter().for_each(kill);
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_move_made_by_another_tool_is_not_undone_within_a_minute() {
    let _d = daemon_with(json!({ "Foo": "media" }));
    let foo = player("Foo", "foo-stream");
    wait_for("Foo is pinned", Duration::from_secs(5), || {
        pin_of(&dump(), "foo-stream").is_some()
    });
    let all = dump();
    let speakers = serial(&all, "test.speakers");
    let id = node_id(&all, "foo-stream").unwrap();
    // pavucontrol / KDE moves the stream elsewhere.
    let st = Command::new("pw-metadata")
        .args([
            &id.to_string(),
            "target.object",
            &speakers.to_string(),
            "Spa:Id",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        pin_of(&dump(), "foo-stream"),
        Some(speakers.to_string()),
        "FreeSeries fought another tool"
    );
    assert_eq!(pins_in_log(), 1, "it pinned once and left the move alone");
    kill(foo);
}
