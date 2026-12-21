//! The plan is derived by the daemon from settings.json alone (WP21 acceptance), against the PipeWire sandbox.
//! Ignored by default; one test per sandbox:
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_plan -- --ignored --exact settings_file_alone_plays_with_the_expected_gains
//! ```
//!
//! No UI process exists in the test: the channels and their sinks are made once through `ctl` (what setup
//! does), the daemon is stopped, `settings.json` is written, and a fresh daemon must start playing by
//! itself. Levels are measured through `pw-cat` and `pw-record`, as in `sandbox_engine.rs`.
#![cfg(target_os = "linux")]
#![allow(dead_code)]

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

    fn status(&mut self) -> Value {
        self.ok("snapshot", json!({}))["status"].clone()
    }

    fn stats(&mut self) -> Value {
        self.ok("engine_stats", json!({}))
    }

    /// Waits until the engine is running on `output`.
    fn wait_running(&mut self, output: &str, limit: Duration) -> Duration {
        let start = Instant::now();
        loop {
            let st = self.status();
            if st["state"] == "running" && st["output"] == output {
                return start.elapsed();
            }
            assert!(
                start.elapsed() < limit,
                "not running on {output} within {limit:?}: {st}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The reply to `ctl list_outputs`, as ids.
    fn output_ids(&mut self) -> Vec<String> {
        self.ok("list_outputs", json!({}))
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["id"].as_str().unwrap().to_string())
            .collect()
    }
}

fn start_daemon() -> Daemon {
    let log = std::fs::File::create(sandbox().join("freeseriesd.log")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    let child = cmd.spawn().unwrap();
    let socket = runtime().join("freeseries/daemon.sock");
    let until = Instant::now() + Duration::from_secs(10);
    let mut child = Some(child);
    while Instant::now() < until {
        if let Ok((ctl, _)) = Client::connect(&socket) {
            return Daemon {
                child: child.take().unwrap(),
                ctl,
            };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = child.take().unwrap().kill();
    panic!("the daemon did not answer within 10 s");
}

// ---- PipeWire tools ----------------------------------------------------------------------------------

fn run(prog: &str, args: &[&str]) -> String {
    let out = Command::new(prog)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("{prog}: {e}"));
    assert!(out.status.success(), "{prog} {args:?} failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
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

/// An app plays `wav` into `into` while `pw-record` records the monitor of `record`: what an app and a
/// recorder do. Returns the recording.
struct Recording {
    child: Child,
    path: PathBuf,
}

fn record(sink: &str, name: &str) -> Recording {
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
    std::thread::sleep(Duration::from_millis(700)); // the recorder is linked and running
    Recording { child, path }
}

impl Recording {
    fn finish(self) -> Wav {
        std::thread::sleep(Duration::from_millis(300));
        interrupt(self.child);
        read_wav(&self.path)
    }
}

fn player(into: &str, wav: &Path) -> Child {
    spawn(
        Command::new("pw-cat")
            .args(["-p", "--target", into, "--latency", "1024"])
            .arg(wav),
    )
}

fn wait_player(mut c: Child) {
    let _ = c.wait();
}

/// Plays `wav` into the Media channel and records `sink`'s monitor meanwhile.
fn through(sink: &str, wav: &Path, name: &str) -> Wav {
    let rec = record(sink, name);
    wait_player(player("freeseries.media", wav));
    rec.finish()
}

fn tone_file(name: &str, seconds: f32, hz: f64, peak_db: f64) -> PathBuf {
    let path = sandbox().join(name);
    write_wav(&path, RATE, 2, &sine(RATE, 2, seconds, hz, peak_db));
    path
}

/// The 1 kHz level (dBFS peak) of the steady part of channel 0.
fn level_1k(w: &Wav) -> f64 {
    let ch = w.channel(0);
    let x = steady(&ch, RATE, 1, 1.0);
    goertzel_db(&x[..x.len() / 48 * 48], RATE, 1000.0)
}

fn close(what: &str, got: f64, want: f64, tol: f64) {
    assert!(
        (got - want).abs() <= tol,
        "{what}: {got:.3} dB, wanted {want:.3} +- {tol}"
    );
}

fn settings_file() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("freeseries/settings.json")
}

fn flat() -> Value {
    json!({ "preampDb": 0.0, "bands": [] })
}

fn channel(volume: f64, muted: bool, preset: Value) -> Value {
    json!({ "volume": volume, "muted": muted, "presetName": "Flat", "preset": preset })
}

fn settings(media: Value) -> Value {
    json!({
        "source": null,
        "outputs": [{ "id": HEADPHONES, "name": "Arctis Nova Pro Wireless" }],
        "running": true,
        "autoSwitch": true,
        "chosen": null,
        "channels": { "main": channel(1.0, false, flat()), "media": media, "chat": channel(1.0, false, flat()) },
        "balance": 0.0,
        "bypass": false,
        "loud": false,
        "library": [],
    })
}

/// Plays a -20 dBFS 1 kHz tone into Media and returns what arrives at the headphones.
fn media_level(name: &str) -> f64 {
    let tone = tone_file("tone-20.wav", 5.0, 1000.0, -20.0);
    level_1k(&through("test.headphones", &tone, name))
}

fn patch(d: &mut Daemon, patch: Value) {
    d.ok("settings_patch", json!({ "patch": patch }));
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn settings_file_alone_plays_with_the_expected_gains() {
    // Setup, once: the channel sinks exist (state.json). No plan is ever sent.
    {
        let mut d = start_daemon();
        d.ok("install_device", json!({}));
        d.ok("add_channel_device", json!({}));
        d.ok("add_channel_device", json!({}));
    }
    // The settings file alone: Media at slider 0.5 (gain 0.25 = -12.04 dB) with a +6 dB peak at 1 kHz.
    let peak = json!({ "preampDb": 0.0, "bands": [{ "kind": "peak", "fc": 1000.0, "gainDb": 6.0, "q": 1.0 }] });
    let file = settings_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    // The headphones have a rule: when they play, Chat loads "Late night" (follow-output).
    let mut first = settings(channel(0.5, false, peak.clone()));
    first["outputs"][0]["presets"] = json!({ "chat": "Late night" });
    std::fs::write(&file, first.to_string()).unwrap();
    let mut d = start_daemon();
    d.wait_running(HEADPHONES, Duration::from_secs(8));
    wait_for(
        "follow-output loads the rule",
        Duration::from_secs(5),
        || {
            let st: Value =
                serde_json::from_str(&d.ok("state_get", json!({})).to_string()).unwrap();
            st["channels"]["chat"]["presetName"] == "Late night"
                || st["settings"]["channels"]["chat"]["presetName"] == "Late night"
        },
    );
    let want = -20.0 + 20.0 * 0.25f64.log10() + 6.0;
    close("media at 0.5 with +6 dB", media_level("a.wav"), want, 0.3);

    // A settings change reaches the engine with no UI: the slider to 1.0 is unity gain, +6 dB.
    patch(
        &mut d,
        json!({ "channels": settings(channel(1.0, false, peak.clone()))["channels"] }),
    );
    wait_for("the new volume plays", Duration::from_secs(5), || {
        (media_level("b.wav") - (-14.0)).abs() < 0.3
    });
    // Mute is silence.
    patch(
        &mut d,
        json!({ "channels": settings(channel(1.0, true, peak))["channels"] }),
    );
    std::thread::sleep(Duration::from_millis(400));
    assert!(media_level("c.wav") < -80.0, "muted channel is silent");
    // The mic switch alone (no `set_mic`) opens the voice path: the cable's input is derived.
    patch(
        &mut d,
        json!({ "mic": { "device": "pw:test.mic", "on": true, "strength": 0.0, "volumeDb": 0.0,
                          "eq": flat(), "monitor": false } }),
    );
    wait_for("the mic route opens", Duration::from_secs(8), || {
        d.ok("mic_snapshot", json!({}))["running"] == json!(true)
    });
    assert!(
        run("pw-link", &["-l"]).contains("freeseries.voice"),
        "freeseries.voice is linked"
    );
    // Stopping (`running: false`) stops the engine.
    patch(&mut d, json!({ "running": false }));
    wait_for("the engine stops", Duration::from_secs(5), || {
        d.status()["state"] == "stopped"
    });
}

/// What a window connected as `ui` hears: the lines the daemon sends it, read without blocking for long.
struct Window {
    r: std::io::BufReader<std::os::unix::net::UnixStream>,
    /// Lines read while waiting for a reply (events), handed out by the next `lines`.
    kept: Vec<Value>,
}

impl Window {
    fn connect() -> Window {
        use std::io::Write;
        let mut s =
            std::os::unix::net::UnixStream::connect(runtime().join("freeseries/daemon.sock"))
                .unwrap();
        s.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        s.write_all(b"{\"id\":1,\"cmd\":\"hello\",\"args\":{\"client\":\"ui\"}}\n")
            .unwrap();
        let mut w = Window {
            r: std::io::BufReader::new(s),
            kept: Vec::new(),
        };
        w.lines(); // the hello reply
        w
    }

    /// Every line that arrives within a short while.
    fn lines(&mut self) -> Vec<Value> {
        use std::io::BufRead;
        let mut out = std::mem::take(&mut self.kept);
        let mut buf = String::new();
        loop {
            buf.clear();
            match self.r.read_line(&mut buf) {
                Ok(n) if n > 0 => out.push(serde_json::from_str(&buf).unwrap()),
                _ => return out,
            }
        }
    }

    /// One command over this connection (as the window sends it); the reply's `ok` value.
    fn call(&mut self, cmd: &str, args: Value) -> Value {
        use std::io::Write;
        let line = json!({ "id": 7, "cmd": cmd, "args": args }).to_string();
        self.r
            .get_mut()
            .write_all(format!("{line}\n").as_bytes())
            .unwrap();
        for _ in 0..25 {
            for l in self.lines() {
                if l["id"] == 7 {
                    return l;
                }
                self.kept.push(l);
            }
        }
        panic!("no reply to {cmd}");
    }

    /// The data of the `comparison` events so far.
    fn comparisons(&mut self) -> Vec<Value> {
        self.lines()
            .into_iter()
            .filter(|l| l["event"] == "comparison")
            .map(|l| l["data"].clone())
            .collect()
    }
}

/// G1.2: the comparison RPCs drive the plan area; the engine plays `presets[playing]` (level-matched), keeping
/// one loads it into the channel, and the window is told after every change.
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn comparison_rpcs_drive_the_channel_eq() {
    {
        let mut d = start_daemon();
        d.ok("install_device", json!({}));
        d.ok("add_channel_device", json!({}));
        d.ok("add_channel_device", json!({}));
    }
    let file = settings_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, settings(channel(1.0, false, flat())).to_string()).unwrap();
    let mut d = start_daemon();
    d.wait_running(HEADPHONES, Duration::from_secs(8));
    let mut window = Window::connect();
    wait_for("flat media plays at unity", Duration::from_secs(8), || {
        (media_level("flat.wav") - -20.0).abs() < 0.3
    });

    let a = json!({ "name": "Peaky", "preset": { "preampDb": 0.0,
        "bands": [{ "kind": "peak", "fc": 1000.0, "gainDb": 6.0, "q": 1.0 }] } });
    let b = json!({ "name": "Plain", "preset": flat() });
    // `random` 0.0 keeps the order: presets[0] is A.
    let c = d.ok(
        "begin_comparison",
        json!({ "channel": "media", "a": a, "b": b, "random": 0.0 }),
    );
    assert_eq!(c["channel"], "media");
    assert_eq!(c["playing"], 0);
    assert_eq!(c["revealed"], false);
    assert_eq!(c["presets"][0]["name"], "Peaky");
    assert_eq!(c["presets"][1]["name"], "Plain");
    assert_eq!(d.ok("comparison", json!({})), c);
    wait_for("preset 0 plays", Duration::from_secs(5), || {
        media_level("p0.wav") > -19.0
    });
    let at0 = media_level("p0b.wav");
    assert_eq!(
        d.ok("update_comparison", json!({ "playing": 1 })),
        Value::Null
    );
    wait_for("preset 1 plays", Duration::from_secs(5), || {
        (media_level("p1.wav") - -20.0).abs() < 0.3
    });
    assert!(at0 > -20.0 + 1.5, "the peak plays louder at 1 kHz: {at0}");
    // Keeping 1 (as heard) loads "Plain" into the channel.
    let r = d.ok("finish_comparison", json!({ "keep": 1 }));
    assert_eq!(
        r,
        json!({ "one": "Peaky", "two": "Plain", "kept": "Plain" })
    );
    assert_eq!(d.ok("comparison", json!({})), Value::Null);
    assert_eq!(
        d.ok("finish_comparison", json!({ "keep": null })),
        Value::Null
    );
    let st: Value = serde_json::from_str(&d.ok("state_get", json!({})).to_string()).unwrap();
    assert_eq!(st["channels"]["media"]["presetName"], "Plain");
    close("kept sound", media_level("kept.wav"), -20.0, 0.3);

    let events = window.comparisons();
    assert!(events.len() >= 2, "{events:?}");
    assert_eq!(events[0]["presets"][0]["name"], "Peaky");
    assert_eq!(events[1]["playing"], 1, "{events:?}");
    assert_eq!(events.last().unwrap(), &Value::Null, "{events:?}");
    assert!(
        d.call("begin_comparison", json!({ "channel": "media" }))
            .is_err()
    );
}

/// S7/P7: `compare_state` carries the offsets and the audio state and is pushed as event `compare`; a blind test the
/// window began ends when the window's connection drops, one the agent began does not (BL-12).
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_blind_test_started_by_the_window_ends_with_the_window() {
    {
        let mut d = start_daemon();
        d.ok("install_device", json!({}));
        d.ok("add_channel_device", json!({}));
        d.ok("add_channel_device", json!({}));
    }
    let file = settings_file();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, settings(channel(1.0, false, flat())).to_string()).unwrap();
    let mut d = start_daemon();
    d.wait_running(HEADPHONES, Duration::from_secs(8));
    let a = json!({ "name": "Peaky", "preset": { "preampDb": 0.0,
        "bands": [{ "kind": "peak", "fc": 1000.0, "gainDb": 6.0, "q": 1.0 }] } });
    let b = json!({ "name": "Plain", "preset": flat() });
    let begin = json!({ "channel": "media", "a": a, "b": b, "random": 0.0 });

    // The agent's test survives a window that comes and goes.
    d.ok("begin_comparison", begin.clone());
    let mut window = Window::connect();
    let st = window.call("compare_state", json!({}));
    assert_eq!(st["ok"]["presets"][0]["name"], "Peaky", "{st}");
    assert_eq!(st["ok"]["audioRunning"], true, "{st}");
    assert_eq!(
        st["ok"]["matchDb"].as_array().map(Vec::len),
        Some(2),
        "{st}"
    );
    drop(window);
    std::thread::sleep(Duration::from_millis(500));
    assert_ne!(
        d.ok("comparison", json!({})),
        Value::Null,
        "the agent's test stays"
    );
    d.ok("finish_comparison", json!({ "keep": null }));

    // A window command that fails does not make the agent's test the window's.
    d.ok("begin_comparison", begin.clone());
    let mut window = Window::connect();
    let r = window.call(
        "preset_compare",
        json!({ "channel": "media", "a": "Flat", "b": "NoSuchPreset" }),
    );
    assert!(r.get("err").is_some(), "{r}");
    drop(window);
    std::thread::sleep(Duration::from_millis(500));
    assert_ne!(
        d.ok("comparison", json!({})),
        Value::Null,
        "the agent's test stays after a failed window command"
    );
    d.ok("finish_comparison", json!({ "keep": null }));

    // The window's own test ends with it, and the other window-less client hears no more of it.
    let mut window = Window::connect();
    let r = window.call("begin_comparison", begin);
    assert!(r.get("ok").is_some(), "{r}");
    assert_ne!(d.ok("comparison", json!({})), Value::Null);
    let events: Vec<Value> = window
        .lines()
        .into_iter()
        .filter(|l| l["event"] == "compare")
        .collect();
    assert!(!events.is_empty(), "event compare after begin");
    drop(window);
    wait_for(
        "the test ends with the window",
        Duration::from_secs(5),
        || d.ok("comparison", json!({})) == Value::Null,
    );
}
