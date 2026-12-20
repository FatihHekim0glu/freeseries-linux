//! WP27 acceptance against the PipeWire sandbox: Level 2 spatial (the per-channel "Virtual surround").
//! Ignored by default; one test per sandbox:
//!
//! ```sh
//! for t in back_left_arrives_binaural_and_the_eq_still_shows spatial_is_reported_and_commands_are_checked \
//!          memory_returns_when_the_switch_goes_off sofa_chain_loads_and_survives_a_restart \
//!          the_helper_is_noticed_when_it_dies_and_never_outlives_the_daemon \
//!          every_speaker_reaches_the_right_ear an_idle_chain_costs_nothing_and_playing_starts_cleanly \
//!          an_unusable_hrir_is_reported_and_the_switch_reads_off get_state_reports_spatial_for_main; do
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

/// Two adjacent free ports, picked once per test process (installed = base, dev = base + 1): the sandbox shares
/// the host network, so the fixed 47630/47631 would collide with the user's FreeSeries and with a second run.
fn agent_base() -> u16 {
    static BASE: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
    *BASE.get_or_init(|| {
        loop {
            let a = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let p = a.local_addr().unwrap().port();
            if (1024..65535).contains(&p)
                && std::net::TcpListener::bind(("127.0.0.1", p + 1)).is_ok()
            {
                return p;
            }
        }
    })
}

fn start_daemon() -> Daemon {
    start_daemon_env(&[])
}

#[allow(clippy::zombie_processes)] // the child is waited for by `Daemon::drop` or killed below
fn start_daemon_env(env: &[(&str, &str)]) -> Daemon {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(sandbox().join("freeseriesd.log"))
        .unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        // The agent door (get_state_reports_spatial_for_main) must not take the host's 47630/47631.
        .env("FREESERIES_AGENT_PORT", agent_base().to_string())
        .envs(env.iter().copied())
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

/// Voluntary context switches over all threads of `pid`.
fn switches(pid: u32) -> u64 {
    std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .filter_map(|t| std::fs::read_to_string(t.ok()?.path().join("status")).ok())
        .filter_map(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
                .and_then(|v| v.trim().parse::<u64>().ok())
        })
        .sum()
}

/// utime + stime of the process, in clock ticks (1/100 s).
fn cpu_ticks(pid: u32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let f: Vec<&str> = s[s.rfind(')').unwrap() + 2..].split_whitespace().collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

fn rollup_kb(pid: u32, key: &str) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).unwrap();
    s.lines()
        .find_map(|l| l.strip_prefix(key))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse().ok())
        .unwrap_or_else(|| panic!("{key}"))
}

/// (context switches, cpu ticks) the process spent in `window`.
fn spent(pid: u32, window: Duration) -> (u64, u64) {
    let (s0, t0) = (switches(pid), cpu_ticks(pid));
    std::thread::sleep(window);
    (switches(pid) - s0, cpu_ticks(pid) - t0)
}

/// A stream that plays `wav` into the 7.1 sink `into` until killed.
fn play(into: &str, wav: &Path) -> Child {
    spawn(
        Command::new("pw-cat")
            .args(["-p", "--target", into, "--latency", "1024"])
            .arg(wav),
    )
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
    // The sound starts cleanly: the output is linked in as the stream arrives, so no more than a few
    // milliseconds of the 3 s tone may be missing at its start.
    let (first, last) = (
        first_over(&l, 0.02).expect("sound in the left ear"),
        l.iter().rposition(|x| x.abs() > 0.02).unwrap(),
    );
    eprintln!(
        "the 3 s tone spans {} frames at the engine input",
        last - first
    );
    assert!(
        last - first >= 3 * RATE as usize - 480,
        "the tone starts and ends cleanly: {} frames",
        last - first
    );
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
    // Idle, the chain's output is not linked into the channel (it would cost wakeups), so the flag is off;
    // while a stream plays into the 7.1 sink it is on.
    assert_eq!(spatial_flag(&mut d, "pw:freeseries.main"), Some(false));
    let wav = sandbox().join("rl-flag.wav");
    write_wav(
        &wav,
        RATE,
        8,
        &rear_left_only(&sine(RATE, 1, 30.0, 1000.0, -30.0)),
    );
    let mut p = play("freeseries-surround.main", &wav);
    wait_for(
        "spatial=true in list_outputs",
        Duration::from_secs(5),
        || spatial_flag(&mut d, "pw:freeseries.main") == Some(true),
    );
    assert_eq!(spatial_flag(&mut d, "pw:freeseries.media"), Some(false));
    let _ = p.kill();
    let _ = p.wait();
    wait_for(
        "spatial=false when it stops",
        Duration::from_secs(5),
        || spatial_flag(&mut d, "pw:freeseries.main") == Some(false),
    );
    let mut p = play("freeseries-surround.main", &wav);
    wait_for("spatial=true again", Duration::from_secs(5), || {
        spatial_flag(&mut d, "pw:freeseries.main") == Some(true)
    });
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
    let _ = p.kill();
    let _ = p.wait();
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
    // S1 as §13 has it: flat EQ, no music into Media (nothing plays until the chain is on).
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
    let wav = sandbox().join("rl-mem.wav");
    write_wav(
        &wav,
        RATE,
        8,
        &rear_left_only(&sine(RATE, 1, 30.0, 1000.0, -30.0)),
    );
    for i in 0..cycles {
        turn_on(&mut d, &hrir, "main");
        // Audio flows through the chain while it is on.
        let mut p = play("freeseries-surround.main", &wav);
        std::thread::sleep(Duration::from_millis(1500));
        let on = (private_dirty_kb(pid), rss_kb(pid));
        let _ = p.kill();
        let _ = p.wait();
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
        // CI sets FS_REQUIRE_SOFA=1: a missing file must not count as a pass there.
        assert!(
            std::env::var_os("FS_REQUIRE_SOFA").is_none_or(|v| v != "1"),
            "FS_REQUIRE_SOFA=1 but {} is missing",
            sofa.display()
        );
        eprintln!("SKIP: no SOFA file on this machine ({})", sofa.display());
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
    // The helper starts with the daemon's signal mask cleared: no HUP (bit 0) or CHLD (bit 16) blocked
    // (pipewire itself blocks INT and TERM for its signalfd).
    let blk = std::fs::read_to_string(format!("/proc/{}/status", h[0]))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("SigBlk:").map(|v| v.trim().to_owned()))
        .map(|v| u64::from_str_radix(&v, 16).unwrap())
        .expect("SigBlk");
    assert_eq!(blk & ((1 << 0) | (1 << 16)), 0, "helper SigBlk {blk:#x}");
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

/// A HeSuVi-layout HRIR where HRIR channel `c` is one impulse of height `(c + 1) / 16` at frame `3 c`: the
/// height says which HRIR channel an ear got, the frame its delay.
fn write_coded_hrir(path: &Path) {
    let frames = 64;
    let mut s = vec![0f32; frames * 14];
    for c in 0..14 {
        s[3 * c * 14 + c] = (c + 1) as f32 / 16.0;
    }
    write_wav(path, RATE, 14, &s);
}

#[test]
#[ignore]
fn every_speaker_reaches_the_right_ear() {
    let hrir = sandbox().join("coded.wav");
    write_coded_hrir(&hrir);
    let mut d = daemon_with_plan(flat());
    turn_on(&mut d, &hrir, "main");
    // The 7.1 order the sink has, and (left ear, right ear) HRIR channels of each position as
    // /usr/share/pipewire/filter-chain/sink-virtual-surround-7.1-hesuvi.conf wires them (LFE as FC).
    let expect: [(&str, usize, usize); 8] = [
        ("FL", 0, 1),
        ("FR", 8, 7),
        ("FC", 6, 13),
        ("LFE", 6, 13),
        ("RL", 4, 5),
        ("RR", 12, 11),
        ("SL", 2, 3),
        ("SR", 10, 9),
    ];
    // One impulse per speaker, half a second apart.
    let frames = RATE as usize * 5;
    let mut s = vec![0f32; frames * 8];
    for p in 0..8 {
        s[(RATE as usize / 2 * (p + 1) + 1000) * 8 + p] = 1.0;
    }
    let wav = sandbox().join("all-speakers.wav");
    write_wav(&wav, RATE, 8, &s);
    let got = through(
        "freeseries-surround.main",
        "freeseries.main",
        &wav,
        "all-speakers-rec.wav",
    );
    let (l, r) = (got.channel(0), got.channel(1));
    // Walk the recording: a burst starts at the first sample over 0.01 in either ear and lasts 200 frames.
    let mut at = 0;
    let mut found = Vec::new();
    while at < l.len() {
        if l[at].abs() > 0.01 || r[at].abs() > 0.01 {
            let end = (at + 200).min(l.len());
            let top = |x: &[f32]| {
                x[at..end]
                    .iter()
                    .enumerate()
                    .fold(
                        (0usize, 0f32),
                        |b, (i, v)| if v.abs() > b.1 { (i, v.abs()) } else { b },
                    )
            };
            found.push((top(&l), top(&r)));
            at = end;
        } else {
            at += 1;
        }
    }
    assert_eq!(found.len(), 8, "one burst per speaker: {found:?}");
    for ((name, el, er), ((li, lv), (ri, rv))) in expect.iter().zip(&found) {
        let (gl, gr) = (
            (lv * 16.0).round() as usize - 1,
            (rv * 16.0).round() as usize - 1,
        );
        eprintln!(
            "{name}: left ear HRIR channel {gl}, right ear {gr}, right lags {} frames",
            *ri as i64 - *li as i64
        );
        assert_eq!((gl, gr), (*el, *er), "{name}: HRIR channels per ear");
        assert_eq!(
            *ri as i64 - *li as i64,
            3 * (*er as i64 - *el as i64),
            "{name}: interaural delay"
        );
    }
}

/// A 14-channel HRIR of `taps` frames of decaying noise: the load of a real HeSuVi file.
fn write_noise_hrir(path: &Path, taps: usize) {
    let mut seed = 12345u32;
    let mut s = vec![0f32; taps * 14];
    for (i, v) in s.iter_mut().enumerate() {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let decay = 1.0 - (i / 14) as f32 / taps as f32;
        *v = ((seed >> 8) as f32 / (1 << 24) as f32 - 0.5) * 0.1 * decay;
    }
    write_wav(path, RATE, 14, &s);
}

#[test]
#[ignore]
fn an_idle_chain_costs_nothing_and_playing_starts_cleanly() {
    let hrir = sandbox().join("noise.wav");
    write_noise_hrir(&hrir, 1024);
    let mut d = daemon_with_plan(flat());
    turn_on(&mut d, &hrir, "main");
    std::thread::sleep(Duration::from_secs(3));
    let h = helpers();
    assert_eq!(h.len(), 1, "{h:?}");
    let pid = h[0];
    assert!(
        !linked("freeseries-surround.main.out", "freeseries.main"),
        "idle: the output is not linked into the channel"
    );
    let mem = |what: &str| {
        eprintln!(
            "helper {what}: Rss {} kB, Pss {} kB, Private_Dirty {} kB",
            rollup_kb(pid, "Rss:"),
            rollup_kb(pid, "Pss:"),
            rollup_kb(pid, "Private_Dirty:")
        )
    };
    mem("idle");
    let (sw, ticks) = spent(pid, Duration::from_secs(10));
    eprintln!("helper idle, 10 s: {sw} voluntary context switches, {ticks} cpu ticks");
    assert!(sw <= 20, "an idle chain wakes about never: {sw} in 10 s");
    assert!(
        ticks <= 1,
        "an idle chain uses no cpu: {ticks} ticks in 10 s"
    );

    // Playing: the output is linked, the graph runs every quantum.
    let wav = sandbox().join("rl-long.wav");
    write_wav(
        &wav,
        RATE,
        8,
        &rear_left_only(&sine(RATE, 1, 30.0, 1000.0, -30.0)),
    );
    let mut p = play("freeseries-surround.main", &wav);
    wait_for("linked while playing", Duration::from_secs(5), || {
        linked("freeseries-surround.main.out", "freeseries.main")
    });
    std::thread::sleep(Duration::from_secs(1));
    mem("playing");
    let (sw, ticks) = spent(pid, Duration::from_secs(10));
    eprintln!("helper playing, 10 s: {sw} voluntary context switches, {ticks} cpu ticks");
    assert!(sw > 100, "the graph runs while a stream plays: {sw}");
    let _ = p.kill();
    let _ = p.wait();

    // Stopped again: the link goes, and the helper is quiet again.
    wait_for(
        "unlinked after the stream ended",
        Duration::from_secs(5),
        || !linked("freeseries-surround.main.out", "freeseries.main"),
    );
    std::thread::sleep(Duration::from_secs(1));
    let (sw, ticks) = spent(pid, Duration::from_secs(10));
    eprintln!("helper idle again, 10 s: {sw} voluntary context switches, {ticks} cpu ticks");
    assert!(
        sw <= 20 && ticks <= 1,
        "quiet again: {sw} switches, {ticks} ticks"
    );
}

#[test]
#[ignore]
fn an_unusable_hrir_is_reported_and_the_switch_reads_off() {
    let mut d = daemon_with_plan(flat());
    // Not HDF5: refused before anything starts.
    let junk = sandbox().join("junk.sofa");
    std::fs::write(&junk, "this is not a SOFA file\n").unwrap();
    let e = d.call("spatial_hrir", json!({ "path": junk })).unwrap_err();
    assert!(e.contains("SOFA"), "{e}");
    assert!(helpers().is_empty());
    // HDF5 by its first bytes, but not a SOFA file: the plugin cannot load it. The helper's own error
    // is what turns the switch off again, with a reason.
    let bad = sandbox().join("bad.sofa");
    let mut bytes = b"\x89HDF\r\n\x1a\n".to_vec();
    bytes.extend_from_slice(&[0u8; 512]);
    std::fs::write(&bad, bytes).unwrap();
    d.ok("spatial_hrir", json!({ "path": bad }));
    let r = d.call("spatial_set", json!({ "channel": "chat", "on": true }));
    eprintln!("spatial_set on a bad SOFA: {r:?}");
    // Something may have to play for the graph to be activated: play into the sink while it exists.
    let wav = sandbox().join("rl-bad.wav");
    write_wav(
        &wav,
        RATE,
        8,
        &rear_left_only(&sine(RATE, 1, 10.0, 1000.0, -30.0)),
    );
    let mut p = None;
    wait_for(
        "the switch reads off with a reason",
        Duration::from_secs(10),
        || {
            let st = d.ok("spatial_state", json!({}));
            if p.is_none() && st["channels"]["chat"] == true {
                p = Some(play("freeseries-surround.chat", &wav));
            }
            st["channels"]["chat"] == false
                && st["error"]
                    .as_str()
                    .is_some_and(|e| e.contains("[E]") || e.contains("could not"))
        },
    );
    if let Some(mut p) = p {
        let _ = p.kill();
        let _ = p.wait();
    }
    let st = d.ok("spatial_state", json!({}));
    eprintln!("state after the failure: {st}");
    wait_for("the helper is stopped", Duration::from_secs(3), || {
        helpers().is_empty() && node_id("freeseries-surround.chat").is_none()
    });
}

#[test]
#[ignore]
fn get_state_reports_spatial_for_main() {
    const TOKEN: &str = "0123456789abcdef0123456789abcdef";
    let hrir = sandbox().join("hrir.wav");
    write_hrir(&hrir);
    let ui = sandbox().join("fake-ui.sh");
    std::fs::write(&ui, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&ui, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let settings = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap())
        .join("freeseries/settings.json");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let ch = json!({"volume": 1.0, "muted": false, "presetName": "Flat", "preset": flat()});
    std::fs::write(
        &settings,
        json!({
            "source": null,
            "outputs": [{ "id": HEADPHONES, "name": "Test Headphones" }],
            "running": true, "autoSwitch": true, "chosen": null,
            "channels": { "main": ch, "media": ch, "chat": ch },
            "balance": 0.0, "bypass": false, "loud": false, "library": [],
        })
        .to_string(),
    )
    .unwrap();
    // The daemon with the MCP door.
    let mut d = start_daemon_env(&[("FREESERIES_UI", ui.to_str().unwrap())]);
    d.ok("install_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("set_plan", json!({ "plan": plan(flat()) }));
    let url = d
        .ok("set_agent", json!({"enabled": true, "token": TOKEN}))
        .as_str()
        .unwrap()
        .to_string();
    let get_state = || -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "get_state", "arguments": {}}})
        .to_string();
        let out = run(
            "curl",
            &[
                "-s",
                "-m",
                "20",
                "-H",
                &format!("Authorization: Bearer {TOKEN}"),
                "-X",
                "POST",
                "--data-binary",
                &body,
                &url,
            ],
        );
        let v: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
        serde_json::from_str(
            v["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_else(|| panic!("{v}")),
        )
        .unwrap()
    };
    let spatial = |st: &Value| {
        st["freeseries_device"]["spatial_sound"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(spatial(&get_state()).starts_with("off"), "{}", get_state());
    turn_on(&mut d, &hrir, "main");
    let wav = sandbox().join("rl-state.wav");
    write_wav(
        &wav,
        RATE,
        8,
        &rear_left_only(&sine(RATE, 1, 30.0, 1000.0, -30.0)),
    );
    let mut p = play("freeseries-surround.main", &wav);
    wait_for("get_state says spatial", Duration::from_secs(8), || {
        spatial(&get_state()).starts_with("on")
    });
    eprintln!(
        "get_state freeseries_device: {}",
        get_state()["freeseries_device"]
    );
    let _ = p.kill();
    let _ = p.wait();
}
