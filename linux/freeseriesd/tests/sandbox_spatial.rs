//! WP27 acceptance against the PipeWire sandbox: Level 2 spatial (the per-channel "Virtual surround").
//! Ignored by default; one test per sandbox:
//!
//! ```sh
//! for t in back_left_arrives_binaural_and_the_eq_still_shows spatial_is_reported_and_commands_are_checked \
//!          memory_returns_when_the_switch_goes_off sofa_chain_loads_and_survives_a_restart \
//!          the_helper_is_noticed_when_it_dies_and_never_outlives_the_daemon; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_spatial -- --ignored --exact $t
//! done
//! ```
//!
//! No HRIR ships, so the tests write their own HeSuVi-layout WAV: only the rear-left speaker has an
//! impulse response (an impulse at frame 0 for the left ear, half as loud and 24 frames later for the
//! right ear). A tone sent to the 7.1 sink's rear-left channel must then arrive in both ears of the
//! channel's monitor (the engine's input), 6 dB and 24 frames apart.
#![cfg(target_os = "linux")]

#[path = "support/audio.rs"]
mod audio;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use audio::*;
use freeseriesd::ipc::client::Client;
use serde_json::{Value, json};

const RATE: u32 = 48_000;
const HEADPHONES: &str = "pw:test.headphones";

fn sandbox() -> PathBuf {
    let run = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR").expect("run inside tools/pw-sandbox/run.sh"),
    );
    assert!(
        !run.starts_with("/run/user"),
        "refusing to run against the live session"
    );
    PathBuf::from(std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh"))
}

fn runtime() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap())
}

struct Daemon {
    child: Child,
    ctl: Client,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

fn stop(child: &mut Child) {
    if child.try_wait().ok().flatten().is_none() {
        // SAFETY: plain kill(2) on our own child.
        unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until && child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Daemon {
    fn pid(&self) -> u32 {
        self.child.id()
    }
    fn call(&mut self, cmd: &str, args: Value) -> Result<Value, String> {
        self.ctl.call(cmd, args).map_err(|e| e.text().to_string())
    }
    fn ok(&mut self, cmd: &str, args: Value) -> Value {
        self.call(cmd, args)
            .unwrap_or_else(|e| panic!("{cmd}: {e}"))
    }
    fn restart(self) -> Daemon {
        drop(self);
        start_daemon()
    }
}

#[allow(clippy::zombie_processes)] // the child is waited for by `Daemon::drop` or killed below
fn start_daemon() -> Daemon {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(sandbox().join("freeseriesd.log"))
        .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    let mut child = cmd.spawn().unwrap();
    let socket = runtime().join("freeseries/daemon.sock");
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Ok((ctl, _)) = Client::connect(&socket) {
            return Daemon { child, ctl };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    panic!("the daemon did not answer within 10 s");
}

fn plan(preset: Value) -> Value {
    let channel = |id: &str| json!({ "id": id, "from": format!("pw:freeseries.{id}"), "volume": 1.0, "preset": preset });
    json!({
        "channels": [channel("main"), channel("media"), channel("chat")],
        "outputs": [{ "id": HEADPHONES, "preset": { "preampDb": 0.0, "bands": [] } }],
    })
}

fn flat() -> Value {
    json!({ "preampDb": 0.0, "bands": [] })
}

fn daemon_with_plan(preset: Value) -> Daemon {
    let mut d = start_daemon();
    d.ok("install_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("set_plan", json!({ "plan": plan(preset) }));
    d
}

fn run(prog: &str, args: &[&str]) -> String {
    let out = Command::new(prog)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("{prog}: {e}"));
    assert!(out.status.success(), "{prog} {args:?} failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn dump() -> Vec<Value> {
    serde_json::from_str(&run("pw-dump", &[])).expect("pw-dump JSON")
}

fn node_id(name: &str) -> Option<u64> {
    dump()
        .into_iter()
        .find(|o| o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name)
        .and_then(|o| o["id"].as_u64())
}

fn ports_of(name: &str) -> Vec<String> {
    let all = dump();
    let Some(id) = all
        .iter()
        .find(|o| o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name)
        .and_then(|o| o["id"].as_u64())
    else {
        return Vec::new();
    };
    let mut p: Vec<String> = all
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Port" && o["info"]["props"]["node.id"] == id)
        .map(|o| {
            format!(
                "{}:{}",
                o["info"]["direction"].as_str().unwrap(),
                o["info"]["props"]["port.name"].as_str().unwrap()
            )
        })
        .collect();
    p.sort();
    p
}

/// Is there a link from a port of node `from` to a port of node `to`?
fn linked(from: &str, to: &str) -> bool {
    let all = dump();
    let id = |n: &str| {
        all.iter()
            .find(|o| {
                o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == n
            })
            .and_then(|o| o["id"].as_u64())
    };
    let (Some(f), Some(t)) = (id(from), id(to)) else {
        return false;
    };
    all.iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Link")
        .any(|o| o["info"]["output-node-id"] == f && o["info"]["input-node-id"] == t)
}

fn wait_for(what: &str, limit: Duration, mut f: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while start.elapsed() < limit {
        if f() {
            return start.elapsed();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out ({limit:?}): {what}");
}

fn spawn(cmd: &mut Command) -> Child {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn")
}

fn interrupt(mut c: Child) {
    // SAFETY: plain kill(2) on our own child.
    unsafe { libc::kill(c.id() as i32, libc::SIGINT) };
    let _ = c.wait();
}

/// Records the monitor of `sink` (what the engine reads) as stereo float.
fn record(sink: &str, name: &str) -> (Child, PathBuf) {
    let path = sandbox().join(name);
    let _ = std::fs::remove_file(&path);
    let child = spawn(
        Command::new("pw-record")
            .args([
                "-P",
                "stream.capture.sink=true",
                "--target",
                sink,
                "--latency",
                "1024",
                "--format",
                "f32",
                "--rate",
                "48000",
                "--channels",
                "2",
            ])
            .arg(&path),
    );
    std::thread::sleep(Duration::from_millis(700));
    (child, path)
}

/// Plays an 8-channel `wav` into the 7.1 sink `into` and records `monitor_of`'s monitor meanwhile.
fn through(into: &str, monitor_of: &str, wav: &Path, name: &str) -> Wav {
    let (rec, path) = record(monitor_of, name);
    let mut p = spawn(
        Command::new("pw-cat")
            .args(["-p", "--target", into, "--latency", "1024"])
            .arg(wav),
    );
    let _ = p.wait();
    std::thread::sleep(Duration::from_millis(400));
    interrupt(rec);
    read_wav(&path)
}

/// A HeSuVi-layout (14 channels) HRIR with a response for the rear-left speaker only: left ear (channel 4)
/// an impulse at frame 0, right ear (channel 5) half as loud at frame `LAG`.
const LAG: usize = 24;

fn write_hrir(path: &Path) {
    let frames = 512;
    let mut s = vec![0f32; frames * 14];
    s[4] = 1.0;
    s[LAG * 14 + 5] = 0.5;
    write_wav(path, RATE, 14, &s);
}

/// 7.1 (FL FR FC LFE RL RR SL SR) with `signal` on rear-left only.
fn rear_left_only(signal: &[f32]) -> Vec<f32> {
    let mut out = vec![0f32; signal.len() * 8];
    for (i, v) in signal.iter().enumerate() {
        out[i * 8 + 4] = *v;
    }
    out
}

fn private_dirty_kb(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap();
    s.lines()
        .find_map(|l| l.strip_prefix("Private_Dirty:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .expect("Private_Dirty")
}

/// Private_Dirty per mapping name (anonymous memory is "[anon]", the heap "[heap]", else the file).
fn dirty_by_mapping(pid: u32) -> std::collections::BTreeMap<String, u64> {
    let s = std::fs::read_to_string(format!("/proc/{pid}/smaps")).unwrap();
    let mut out = std::collections::BTreeMap::new();
    let mut name = String::new();
    for l in s.lines() {
        if let Some(v) = l.strip_prefix("Private_Dirty:") {
            let kb: u64 = v.split_whitespace().next().unwrap().parse().unwrap();
            *out.entry(name.clone()).or_insert(0) += kb;
        } else if l.as_bytes().first().is_some_and(|c| c.is_ascii_hexdigit()) && l.contains('-') {
            let mut f = l.split_whitespace();
            let rest: Vec<&str> = f.by_ref().skip(5).collect();
            name = if rest.is_empty() {
                "[anon]".into()
            } else {
                rest.join(" ")
            };
        }
    }
    out
}

fn rss_kb(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap();
    s.lines()
        .find_map(|l| l.strip_prefix("Rss:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .expect("Rss")
}

fn spatial_flag(d: &mut Daemon, id: &str) -> Option<bool> {
    d.ok("list_outputs", json!({}))
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == id)
        .map(|o| o["spatial"].as_bool().unwrap_or(false))
}

fn turn_on(d: &mut Daemon, hrir: &Path, channel: &str) {
    d.ok("spatial_hrir", json!({ "path": hrir }));
    d.ok("spatial_set", json!({ "channel": channel, "on": true }));
    let sink = format!("freeseries-surround.{channel}");
    wait_for("the 7.1 sink has its ports", Duration::from_secs(5), || {
        ports_of(&sink)
            .iter()
            .filter(|p| p.starts_with("input:"))
            .count()
            == 8
    });
    wait_for(
        "the stereo output is linked into the channel",
        Duration::from_secs(5),
        || linked(&format!("{sink}.out"), &format!("freeseries.{channel}")),
    );
}

#[test]
#[ignore]
fn back_left_arrives_binaural_and_the_eq_still_shows() {
    let hrir = sandbox().join("hrir.wav");
    write_hrir(&hrir);
    // A +12 dB bell at 1 kHz on every channel.
    let eq = json!({ "preampDb": 0.0, "bands": [{ "kind": "peak", "fc": 1000.0, "gainDb": 12.0, "q": 1.4 }] });
    let mut d = daemon_with_plan(eq);
    turn_on(&mut d, &hrir, "main");

    // 1. A rear-left tone arrives in both ears, the right one 6 dB down.
    let tone: Vec<f32> = sine(RATE, 1, 3.0, 1000.0, -20.0);
    let wav = sandbox().join("rl-tone.wav");
    write_wav(&wav, RATE, 8, &rear_left_only(&tone));
    let got = through(
        "freeseries-surround.main",
        "freeseries.main",
        &wav,
        "rl-tone-rec.wav",
    );
    let (l, r) = (got.channel(0), got.channel(1));
    let (l, r) = (steady(&l, RATE, 1, 0.8), steady(&r, RATE, 1, 0.8));
    let (gl, gr) = (goertzel_db(l, RATE, 1000.0), goertzel_db(r, RATE, 1000.0));
    eprintln!("left ear {gl:.2} dBFS, right ear {gr:.2} dBFS");
    assert!((gl - -20.0).abs() < 1.0, "left ear carries the tone: {gl}");
    assert!(
        ((gl - gr) - 6.02).abs() < 1.0,
        "the right ear is 6 dB down: {gl} vs {gr}"
    );

    // 2. The same speaker's impulse: the right ear lags by the HRIR's delay.
    let imp = sandbox().join("rl-impulse.wav");
    let mut s = vec![0f32; 48_000 * 8];
    s[24_000 * 8 + 4] = 1.0;
    write_wav(&imp, RATE, 8, &s);
    let got = through(
        "freeseries-surround.main",
        "freeseries.main",
        &imp,
        "rl-imp-rec.wav",
    );
    let (l, r) = (got.channel(0), got.channel(1));
    assert_eq!(impulse_lag(&l, &r), Some(LAG as i64), "interaural delay");

    // 3. A front-right speaker has no response in this HRIR: silence in both ears.
    let mut fr = vec![0f32; tone.len() * 8];
    for (i, v) in tone.iter().enumerate() {
        fr[i * 8 + 1] = *v;
    }
    let wav = sandbox().join("fr-tone.wav");
    write_wav(&wav, RATE, 8, &fr);
    let got = through(
        "freeseries-surround.main",
        "freeseries.main",
        &wav,
        "fr-tone-rec.wav",
    );
    assert!(
        peak(&got.channel(0)) < 1e-4 && peak(&got.channel(1)) < 1e-4,
        "FR has no HRIR"
    );

    // 4. The EQ after the spatializer: the channel's spectrum after its EQ shows the +12 dB bell.
    d.ok("set_analysing", json!({ "on": true }));
    let tone2 = sandbox().join("rl-tone-long.wav");
    write_wav(
        &tone2,
        RATE,
        8,
        &rear_left_only(&sine(RATE, 1, 5.0, 1000.0, -30.0)),
    );
    let mut p = spawn(
        Command::new("pw-cat")
            .args([
                "-p",
                "--target",
                "freeseries-surround.main",
                "--latency",
                "1024",
            ])
            .arg(&tone2),
    );
    std::thread::sleep(Duration::from_millis(2500));
    let mut top = |after: bool| -> f64 {
        let v = d.ok(
            "channel_spectrum",
            json!({ "channel": "main", "afterEq": after, "bands": 64 }),
        );
        v.as_array()
            .unwrap_or_else(|| panic!("no spectrum (after {after}): {v}"))
            .iter()
            .map(|x| x.as_f64().unwrap())
            .fold(f64::MIN, f64::max)
    };
    let (before, after) = (top(false), top(true));
    eprintln!("channel spectrum peak before EQ {before:.2}, after EQ {after:.2}");
    assert!(
        (after - before - 12.0).abs() < 3.0,
        "the EQ shows after the spatializer: before {before}, after {after}"
    );
    let _ = p.kill();
    let _ = p.wait();
    d.ok("set_analysing", json!({ "on": false }));
}

#[test]
#[ignore]
fn spatial_is_reported_and_commands_are_checked() {
    let hrir = sandbox().join("hrir.wav");
    write_hrir(&hrir);
    let mut d = daemon_with_plan(flat());
    let st = d.ok("spatial_state", json!({}));
    assert_eq!(st["available"], true, "{st}");
    assert_eq!(st["hrir"], Value::Null);
    assert_eq!(
        st["channels"],
        json!({ "main": false, "media": false, "chat": false })
    );
    wait_for("the channels are listed", Duration::from_secs(5), || {
        spatial_flag(&mut d, "pw:freeseries.main") == Some(false)
    });
    assert!(
        node_id("freeseries-surround.main").is_none(),
        "nothing loaded while off"
    );

    // Errors: no HRIR yet, a bad file, a wrong channel count, an unknown channel.
    let e = d
        .call("spatial_set", json!({ "channel": "main", "on": true }))
        .unwrap_err();
    assert!(e.contains("HRIR"), "{e}");
    assert!(
        d.call("spatial_hrir", json!({ "path": "/nonexistent/h.wav" }))
            .is_err()
    );
    assert!(
        d.call("spatial_hrir", json!({ "path": "relative.wav" }))
            .is_err()
    );
    let stereo = sandbox().join("stereo.wav");
    write_wav(&stereo, RATE, 2, &[0.0; 64]);
    let e = d
        .call("spatial_hrir", json!({ "path": stereo }))
        .unwrap_err();
    assert!(e.contains("14"), "{e}");
    d.ok("spatial_hrir", json!({ "path": hrir }));
    assert!(
        d.call("spatial_set", json!({ "channel": "nope", "on": true }))
            .is_err()
    );
    assert!(d.call("spatial_set", json!({ "on": true })).is_err());

    turn_on(&mut d, &hrir, "main");
    wait_for(
        "spatial=true in list_outputs",
        Duration::from_secs(5),
        || spatial_flag(&mut d, "pw:freeseries.main") == Some(true),
    );
    assert_eq!(spatial_flag(&mut d, "pw:freeseries.media"), Some(false));
    // The 7.1 sink is not listed (it is not an output, and it is not a channel), and the engine can still run.
    let ids: Vec<String> = d
        .ok("list_outputs", json!({}))
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_string())
        .collect();
    eprintln!("list_outputs ids: {ids:?}");
    assert!(
        ids.iter().all(|i| !i.contains("surround")),
        "the 7.1 sink is not an output or a channel: {ids:?}"
    );
    let st = d.ok("spatial_state", json!({}));
    assert_eq!(st["channels"]["main"], true, "{st}");
    assert_eq!(st["kind"], "wav");

    // Off: the nodes are gone and spatial is false again.
    d.ok("spatial_set", json!({ "channel": "main", "on": false }));
    wait_for("the chain is gone", Duration::from_secs(5), || {
        node_id("freeseries-surround.main").is_none()
            && node_id("freeseries-surround.main.out").is_none()
    });
    wait_for("spatial=false again", Duration::from_secs(5), || {
        spatial_flag(&mut d, "pw:freeseries.main") == Some(false)
    });
    // Turning it on twice and off twice is harmless.
    d.ok("spatial_set", json!({ "channel": "main", "on": false }));
    d.ok("spatial_set", json!({ "channel": "media", "on": true }));
    d.ok("spatial_set", json!({ "channel": "media", "on": true }));
    wait_for("media chain", Duration::from_secs(5), || {
        node_id("freeseries-surround.media").is_some()
    });
    // Forgetting the HRIR switches everything off.
    d.ok("spatial_hrir", json!({ "path": Value::Null }));
    wait_for("media chain gone", Duration::from_secs(5), || {
        node_id("freeseries-surround.media").is_none()
    });
    assert_eq!(d.ok("spatial_state", json!({}))["hrir"], Value::Null);
}

#[test]
#[ignore]
fn memory_returns_when_the_switch_goes_off() {
    let hrir = sandbox().join("hrir.wav");
    write_hrir(&hrir);
    let hrir = std::env::var_os("FS_HRIR").map_or(hrir, PathBuf::from);
    let mut d = daemon_with_plan(flat());
    std::thread::sleep(Duration::from_millis(1500));
    let pid = d.pid();
    let s1 = (private_dirty_kb(pid), rss_kb(pid));
    eprintln!(
        "S1 (switch never on): Private_Dirty {} kB, Rss {} kB",
        s1.0, s1.1
    );
    let map1 = dirty_by_mapping(pid);
    d.ok("spatial_hrir", json!({ "path": hrir }));
    let mut after_cycles = Vec::new();
    let cycles: usize = std::env::var("FS_CYCLES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(4);
    for i in 0..cycles {
        turn_on(&mut d, &hrir, "main");
        std::thread::sleep(Duration::from_millis(1500));
        let on = (private_dirty_kb(pid), rss_kb(pid));
        d.ok("spatial_set", json!({ "channel": "main", "on": false }));
        wait_for("gone", Duration::from_secs(5), || {
            node_id("freeseries-surround.main").is_none()
        });
        std::thread::sleep(Duration::from_millis(1500));
        let off = (private_dirty_kb(pid), rss_kb(pid));
        eprintln!(
            "cycle {i}: on Private_Dirty {} kB (Rss {}), off Private_Dirty {} kB (Rss {})",
            on.0, on.1, off.0, off.1
        );
        after_cycles.push(off.0);
    }
    let map2 = dirty_by_mapping(pid);
    for (k, v) in &map2 {
        let was = map1.get(k).copied().unwrap_or(0);
        if v.abs_diff(was) >= 16 {
            eprintln!("  mapping {k}: {was} -> {v} kB");
        }
    }
    let last = *after_cycles.last().unwrap();
    assert!(
        last <= s1.0 + 100,
        "Private_Dirty after switching off ({last} kB) is within 100 kB of S1 ({} kB)",
        s1.0
    );
}

#[test]
#[ignore]
fn sofa_chain_loads_and_survives_a_restart() {
    let sofa = PathBuf::from("/usr/share/libmysofa/MIT_KEMAR_normal_pinna.sofa");
    if !sofa.exists() {
        eprintln!("no SOFA file on this machine: skipped");
        return;
    }
    let mut d = daemon_with_plan(flat());
    turn_on(&mut d, &sofa, "chat");
    assert_eq!(d.ok("spatial_state", json!({}))["kind"], "sofa");
    // A tone on the front-left speaker comes out in both ears, louder on the left (SOFA, azimuth 30).
    let mut fl = vec![0f32; 48_000 * 3 * 8];
    for (i, v) in sine(RATE, 1, 3.0, 1000.0, -20.0).iter().enumerate() {
        fl[i * 8] = *v;
    }
    let wav = sandbox().join("fl-tone.wav");
    write_wav(&wav, RATE, 8, &fl);
    let got = through(
        "freeseries-surround.chat",
        "freeseries.chat",
        &wav,
        "sofa-rec.wav",
    );
    let (l, r) = (got.channel(0), got.channel(1));
    let (gl, gr) = (
        goertzel_db(steady(&l, RATE, 1, 0.8), RATE, 1000.0),
        goertzel_db(steady(&r, RATE, 1, 0.8), RATE, 1000.0),
    );
    eprintln!("SOFA front-left: left {gl:.1} dBFS, right {gr:.1} dBFS");
    assert!(gl > -40.0 && gr > -40.0, "both ears hear it");
    assert!(gl > gr + 1.0, "the left ear is louder");

    // A restart brings the chain back from spatial.json.
    let mut d = d.restart();
    wait_for("the chain is back", Duration::from_secs(10), || {
        node_id("freeseries-surround.chat").is_some()
    });
    assert_eq!(d.ok("spatial_state", json!({}))["channels"]["chat"], true);
    // And a daemon that dies takes the chain with it.
    let pid = d.pid();
    // SAFETY: plain kill(2) on our own child.
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    let _ = d.child.wait();
    wait_for(
        "the chain dies with the daemon",
        Duration::from_secs(5),
        || node_id("freeseries-surround.chat").is_none(),
    );
}

/// The helper processes (`pipewire -c .../spatial-<channel>.conf`) that are alive, by pid.
fn helpers() -> Vec<u32> {
    let out = Command::new("pgrep")
        .args(["-f", &format!("{}/.*/spatial-.*conf", runtime().display())])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

#[test]
#[ignore]
fn the_helper_is_noticed_when_it_dies_and_never_outlives_the_daemon() {
    let hrir = sandbox().join("hrir.wav");
    write_hrir(&hrir);
    assert!(helpers().is_empty(), "no helper before the test");
    let mut d = daemon_with_plan(flat());
    turn_on(&mut d, &hrir, "main");
    let h = helpers();
    assert_eq!(h.len(), 1, "one helper per channel that is on: {h:?}");
    // Someone kills it: the nodes go, the switch reads off and says why.
    // SAFETY: plain kill(2) on the helper this test just found.
    unsafe { libc::kill(h[0] as i32, libc::SIGKILL) };
    wait_for("the nodes are gone", Duration::from_secs(5), || {
        node_id("freeseries-surround.main").is_none()
    });
    wait_for("the daemon noticed", Duration::from_secs(5), || {
        let st = d.ok("spatial_state", json!({}));
        st["channels"]["main"] == false
            && st["error"].as_str().is_some_and(|e| e.contains("stopped"))
    });
    // Switching on again works.
    d.ok("spatial_set", json!({ "channel": "main", "on": true }));
    wait_for("back", Duration::from_secs(5), || {
        node_id("freeseries-surround.main").is_some()
    });
    assert_eq!(helpers().len(), 1);
    // Off ends the helper; a second channel gets its own.
    d.ok("spatial_set", json!({ "channel": "main", "on": false }));
    wait_for("helper gone", Duration::from_secs(3), || {
        helpers().is_empty()
    });
    d.ok("spatial_set", json!({ "channel": "media", "on": true }));
    d.ok("spatial_set", json!({ "channel": "chat", "on": true }));
    wait_for("two helpers", Duration::from_secs(3), || {
        helpers().len() == 2
    });
    // The daemon dies hard: its helpers die with it (PR_SET_PDEATHSIG) and so do their nodes.
    // SAFETY: plain kill(2) on our own child.
    unsafe { libc::kill(d.pid() as i32, libc::SIGKILL) };
    let _ = d.child.wait();
    wait_for("no helper survives", Duration::from_secs(3), || {
        helpers().is_empty()
    });
    assert!(node_id("freeseries-surround.media").is_none());
}
