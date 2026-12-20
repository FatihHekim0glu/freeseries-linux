//! WP22 acceptance against the PipeWire sandbox: placement runs in the daemon with no UI process.
//! Ignored by default; one test per sandbox (the daemon's state and WirePlumber's stored targets live in it):
//!
//! ```sh
//! for t in a_new_stream_with_a_saved_assignment_is_pinned_within_300_ms \
//!          a_burst_of_20_browser_streams_is_debounced \
//!          a_move_made_by_another_tool_is_not_undone_within_a_minute \
//!          a_wireplumber_restored_move_of_another_tool_is_left_alone \
//!          stop_then_start_pins_the_app_again_at_once \
//!          a_second_channel_claims_the_dial \
//!          virtual_surround_re_pins_an_assigned_app_and_back \
//!          main_surround_takes_the_default_and_gives_it_back; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_placement -- --ignored --exact $t
//! done
//! ```
//!
//! The channels and their sinks are made once through `ctl` (what setup does), then a fresh daemon plays
//! from `settings.json` alone with `assignments` saved in it (the area is switched on with
//! `FREESERIES_PLACEMENT_FORCE`, as `plan::OWNED` is still false). Streams are `pw-cat` players.
#![cfg(target_os = "linux")]

#[path = "support/audio.rs"]
mod audio;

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
        .env("FREESERIES_DIAL_FORCE", "1")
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
                if line.contains("\"application.name\"")
                    || line.contains("\"target.object\"")
                    || line.contains("\"node.name\": \"browser-")
                {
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
    let monitor = Monitor::start();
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
    // Per stream: the n-th stream to appear against the n-th pin written (pins carry no name).
    let seen = monitor.seen.lock().unwrap();
    let mut appeared: Vec<Instant> = (0..20)
        .map(|i| {
            let name = format!("\"node.name\": \"browser-{i}\"");
            seen.iter()
                .find(|(_, l)| l.contains(&name))
                .map(|(t, _)| *t)
                .unwrap_or_else(|| panic!("stream {i} was not seen"))
        })
        .collect();
    appeared.sort();
    let mut pins: Vec<Instant> = seen
        .iter()
        .filter(|(_, l)| l.contains("\"target.object\""))
        .map(|(t, _)| *t)
        .collect();
    pins.sort();
    assert!(pins.len() >= 20, "{} pins seen", pins.len());
    let worst = appeared
        .iter()
        .zip(&pins)
        .map(|(a, p)| p.saturating_duration_since(*a))
        .max()
        .unwrap();
    eprintln!(
        "20 streams spawned in {spawned:?}: {rounds} pinning rounds, worst pin {worst:?} after its stream"
    );
    assert!(
        (1..=3).contains(&rounds),
        "a burst is a few rounds, not one per stream ({rounds})"
    );
    assert!(
        worst < Duration::from_millis(300),
        "a stream waited {worst:?}"
    );
    drop(seen);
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

fn move_stream(id: u64, sink: u64) {
    let st = Command::new("pw-metadata")
        .args([
            &id.to_string(),
            "target.object",
            &sink.to_string(),
            "Spa:Id",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(st.success());
}

/// Another tool's choice is respected per stream, also when WirePlumber restores it on a new stream of
/// the app (it remembers the last target of an app name): FreeSeries never pinned that stream, and it
/// does not fight the tool by pinning it.
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_wireplumber_restored_move_of_another_tool_is_left_alone() {
    let _d = daemon_with(json!({ "Foo": "media" }));
    let foo = player("Foo", "foo-1");
    wait_for("Foo is pinned", Duration::from_secs(5), || {
        pin_of(&dump(), "foo-1").is_some()
    });
    let all = dump();
    let speakers = serial(&all, "test.speakers");
    move_stream(node_id(&all, "foo-1").unwrap(), speakers);
    std::thread::sleep(Duration::from_millis(500));
    // Another process of the app opens a stream; WirePlumber puts it where the last move went.
    let foo2 = player("Foo", "foo-2");
    wait_for(
        "the new stream has a target",
        Duration::from_secs(5),
        || pin_of(&dump(), "foo-2").is_some(),
    );
    std::thread::sleep(Duration::from_secs(2));
    let all = dump();
    assert_eq!(pin_of(&all, "foo-2"), Some(speakers.to_string()));
    assert_eq!(pin_of(&all, "foo-1"), Some(speakers.to_string()));
    assert_eq!(pins_in_log(), 1, "one pin of ours, never a re-pin");
    kill(foo);
    kill(foo2);
}

/// Stop releases every pin; starting again pins at once (not a minute later).
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn stop_then_start_pins_the_app_again_at_once() {
    let d = daemon_with(json!({ "Foo": "media" }));
    let foo = player("Foo", "foo-stream");
    wait_for("Foo is pinned", Duration::from_secs(5), || {
        pin_of(&dump(), "foo-stream").is_some()
    });
    d.ctl("settings_patch", json!({ "patch": { "running": false } }))
        .unwrap();
    wait_for("the pin is released", Duration::from_secs(5), || {
        pin_of(&dump(), "foo-stream").is_none()
    });
    std::thread::sleep(Duration::from_secs(1));
    d.ctl("settings_patch", json!({ "patch": { "running": true } }))
        .unwrap();
    let t = Instant::now();
    wait_for("Foo is pinned again", Duration::from_secs(5), || {
        pin_of(&dump(), "foo-stream").is_some()
    });
    let waited = t.elapsed();
    eprintln!("pinned again {waited:?} after the start was requested");
    assert!(
        waited < Duration::from_secs(3),
        "pinned again after {waited:?}"
    );
    let all = dump();
    assert_eq!(
        pin_of(&all, "foo-stream"),
        Some(serial(&all, "freeseries.media").to_string())
    );
    assert_eq!(pins_in_log(), 2);
    kill(foo);
}

/// Voluntary context switches of the `headset` thread: each `set_dial` nudges it once.
fn headset_wakeups(pid: u32) -> u64 {
    std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .flatten()
        .filter(|t| {
            std::fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == "headset")
        })
        .filter_map(|t| std::fs::read_to_string(t.path().join("status")).ok())
        .flat_map(|s| {
            s.lines()
                .find_map(|l| {
                    l.strip_prefix("voluntary_ctxt_switches:")
                        .map(|v| v.trim().parse::<u64>().ok())
                })
                .flatten()
        })
        .sum()
}

/// The dial follows the channel count: a second channel claims it (the ports of the new sink arrive in
/// a later loop iteration than its node; no unrelated change may be needed).
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_second_channel_claims_the_dial() {
    let first = start();
    first.ctl("install_device", json!({})).unwrap();
    let file = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap())
        .join("freeseries/settings.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        settings(json!({}))
            .to_string()
            .replace("\"running\":true", "\"running\":false"),
    )
    .unwrap();
    drop(first);
    let d = start();
    let pid = d.child.id();
    std::thread::sleep(Duration::from_secs(2));
    let before = headset_wakeups(pid);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(headset_wakeups(pid), before, "the headset thread is idle");
    d.ctl("add_channel_device", json!({})).unwrap();
    wait_for("the dial is claimed", Duration::from_secs(3), || {
        headset_wakeups(pid) > before
    });
}

// ---- Level 2 virtual surround (G5) ----------------------------------------------------------------

/// A HeSuVi-layout HRIR where front-left and front-right each reach both ears at unity, so a stereo tone
/// comes out of the chain at about its own level.
fn write_front_hrir(path: &std::path::Path) {
    let mut s = vec![0f32; 512 * 14];
    for ch in [0, 1, 7, 8] {
        s[ch] = 1.0;
    }
    audio::write_wav(path, 48_000, 14, &s);
}

/// Is a link from the node `from` to the node `to` there?
fn linked(all: &[Value], from: &str, to: &str) -> bool {
    let (Some(f), Some(t)) = (node_id(all, from), node_id(all, to)) else {
        return false;
    };
    all.iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Link")
        .any(|o| o["info"]["output-node-id"] == f && o["info"]["input-node-id"] == t)
}

/// A 1 kHz tone at -12 dBFS, stereo, long enough for the test, played as app `app`.
fn tone_player(app: &str, node: &str) -> Child {
    let path = sandbox().join("tone.wav");
    audio::write_wav(
        &path,
        48_000,
        2,
        &audio::sine(48_000, 2, 40.0, 1000.0, -12.0),
    );
    Command::new("pw-cat")
        .args(["--playback", "--latency", "1024", "-P"])
        .arg(format!("{{ application.name=\"{app}\" application.process.binary=\"{app}\" node.name=\"{node}\" }}"))
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("pw-cat")
}

/// The level (dBFS RMS) of the monitor of `sink` over about a second.
fn monitor_level(sink: &str) -> f64 {
    let path = sandbox().join("level.wav");
    let _ = std::fs::remove_file(&path);
    let mut rec = Command::new("pw-record")
        .args(["-P", "stream.capture.sink=true", "--target", sink])
        .args([
            "--latency",
            "1024",
            "--format",
            "f32",
            "--rate",
            "48000",
            "--channels",
            "2",
        ])
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("pw-record");
    std::thread::sleep(Duration::from_millis(1400));
    // SAFETY: plain kill(2) on our own child.
    unsafe { libc::kill(rec.id() as i32, libc::SIGINT) };
    let _ = rec.wait();
    let w = audio::read_wav(&path);
    let x = w.channel(0);
    audio::rms_db(audio::steady(&x, 48_000, 1, 0.3))
}

/// An app assigned to Media is linked to `freeseries-surround.media` once Media's Virtual surround is on,
/// Is a port of node `from` linked to a port of node `to`? `pw-link -l` is much quicker than a full dump.
fn port_linked(from: &str, to: &str) -> bool {
    let Ok(out) = Command::new("pw-link")
        .arg("-l")
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let (f, t) = (format!("{from}:"), format!("{to}:"));
    let mut cur_is_from = false;
    for line in text.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("|->") {
            if cur_is_from && rest.trim_start().starts_with(&t) {
                return true;
            }
        } else if !line.trim_start().starts_with('|') {
            cur_is_from = line.starts_with(&f);
        }
    }
    false
}

/// and back to `freeseries.media` when it is off; the channel's monitor keeps its level throughout.
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn virtual_surround_re_pins_an_assigned_app_and_back() {
    let d = daemon_with(json!({ "Foo": "media" }));
    let foo = tone_player("Foo", "foo-stream");
    wait_for("Foo plays into Media", Duration::from_secs(5), || {
        linked(&dump(), "foo-stream", "freeseries.media")
    });
    let plain = monitor_level("freeseries.media");
    eprintln!("plain: {plain:.1} dBFS");
    assert!(plain > -40.0, "no level before the surround: {plain}");

    let hrir = sandbox().join("front.wav");
    write_front_hrir(&hrir);
    d.ctl("spatial_hrir", json!({ "path": hrir })).unwrap();
    let t = Instant::now();
    d.ctl("spatial_set", json!({ "channel": "media", "on": true }))
        .unwrap();
    wait_for(
        "Foo is linked to the 7.1 sink",
        Duration::from_secs(5),
        || port_linked("foo-stream", "freeseries-surround.media"),
    );
    let took = t.elapsed();
    eprintln!("linked to the surround sink {took:?} after the switch");
    assert!(
        took < Duration::from_millis(300),
        "linked {took:?} after spatial_set (300 ms)"
    );
    let all = dump();
    assert!(!linked(&all, "foo-stream", "freeseries.media"));
    assert_eq!(
        pin_of(&all, "foo-stream"),
        Some(serial(&all, "freeseries-surround.media").to_string())
    );
    let level = monitor_level("freeseries.media");
    eprintln!("through the surround: {level:.1} dBFS");
    assert!(level > -40.0, "the channel monitor went quiet: {level}");

    let t = Instant::now();
    d.ctl("spatial_set", json!({ "channel": "media", "on": false }))
        .unwrap();
    wait_for("Foo is back on Media", Duration::from_secs(5), || {
        port_linked("foo-stream", "freeseries.media")
    });
    eprintln!("back on Media {:?} after the switch went off", t.elapsed());
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "{:?}",
        t.elapsed()
    );
    let all = dump();
    assert_eq!(
        pin_of(&all, "foo-stream"),
        Some(serial(&all, "freeseries.media").to_string())
    );
    let level = monitor_level("freeseries.media");
    assert!(level > -40.0, "the channel monitor went quiet: {level}");
    kill(foo);
}

fn default_output(d: &Daemon) -> String {
    text(&d.ctl("default_output", json!({})).unwrap())
}

/// The effective `default.audio.sink` as WirePlumber has it (a node name), straight from the metadata.
fn effective_sink() -> String {
    let out = Command::new("pw-metadata")
        .args(["-n", "default", "0", "default.audio.sink"])
        .stderr(Stdio::null())
        .output()
        .expect("pw-metadata");
    let t = String::from_utf8_lossy(&out.stdout).into_owned();
    t.split("\"name\":\"")
        .nth(1)
        .and_then(|r| r.split('"').next())
        .unwrap_or("")
        .to_string()
}

/// With Main's surround on, the default output is its 7.1 sink; off, Main again; stopping hands it back.
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn main_surround_takes_the_default_and_gives_it_back() {
    let d = daemon_with(json!({}));
    d.ctl("make_default", json!({})).unwrap();
    wait_for("Main is the default", Duration::from_secs(5), || {
        default_output(&d) == "pw:freeseries.main"
    });
    let hrir = sandbox().join("front.wav");
    write_front_hrir(&hrir);
    d.ctl("spatial_hrir", json!({ "path": hrir })).unwrap();
    d.ctl("spatial_set", json!({ "channel": "main", "on": true }))
        .unwrap();
    wait_for(
        "the default is the 7.1 sink",
        Duration::from_secs(5),
        || effective_sink() == "freeseries-surround.main",
    );
    // The window still sees Main (the Default badge), not an output it does not list.
    assert_eq!(default_output(&d), "pw:freeseries.main");
    d.ctl("spatial_set", json!({ "channel": "main", "on": false }))
        .unwrap();
    wait_for("the default is Main again", Duration::from_secs(5), || {
        effective_sink() == "freeseries.main"
    });
    d.ctl("spatial_set", json!({ "channel": "main", "on": true }))
        .unwrap();
    wait_for(
        "the default is the 7.1 sink again",
        Duration::from_secs(5),
        || effective_sink() == "freeseries-surround.main",
    );
    d.ctl("settings_patch", json!({ "patch": { "running": false } }))
        .unwrap();
    wait_for("the default is handed back", Duration::from_secs(5), || {
        default_output(&d) == HEADPHONES
    });
    d.ctl("settings_patch", json!({ "patch": { "running": true } }))
        .unwrap();
    wait_for(
        "the default is the 7.1 sink once more",
        Duration::from_secs(5),
        || effective_sink() == "freeseries-surround.main",
    );
}
