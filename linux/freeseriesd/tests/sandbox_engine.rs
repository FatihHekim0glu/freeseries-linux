//! The engine against the PipeWire sandbox (WP09 acceptance). Ignored by default: run inside
//! `tools/pw-sandbox/run.sh`, one test per sandbox, because each starts its own daemon and some change the
//! sandbox's metadata or devices:
//!
//! ```sh
//! for t in levels_through_the_engine main_volume_is_ramped_and_mute_is_silence impulse_latency_is_at_most_a_quantum \
//!          output_failover_keeps_each_eq a_surround_loop_is_excluded a_forced_rate_change_reopens_the_session \
//!          sleep_mode_idles_the_output_and_wakes_on_a_stream a_stalled_daemon_is_counted_as_xruns \
//!          s1_budget_and_silence_cpu stage_one_commands a_hundred_failovers_do_not_grow_the_server; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_engine -- --ignored --exact $t
//! done
//! # The soak needs the allocation guard (a test build) and takes FS_SOAK_SECS (default 600):
//! tools/pw-sandbox/run.sh env FS_SOAK_SECS=600 cargo test --release -p freeseriesd --features rt-alloc-guard \
//!     --test sandbox_engine -- --ignored --exact soak_eq_edits_without_rt_allocation_or_xruns
//! ```
//!
//! Signals go through `pw-cat` and `pw-record` (the realistic path for an app and a recorder), measured by
//! `support/audio.rs`. Latency, which those two cannot tell (they are asynchronous clients and add a quantum
//! of their own, pre-work mic correction 2), and the soak use two real-time filters of the test's own, in the
//! same graph cycle as the engine.
#![cfg(target_os = "linux")]

#[path = "support/audio.rs"]
mod audio;

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use audio::*;
use freeseriesd::ipc::client::Client;
use freeseriesd::paths::Instance;
use freeseriesd::pw::filter::{Dir, Dsp, Filter, PortSpec, Ports};
use freeseriesd::pw::links::{LinkSet, Links, Want};
use freeseriesd::pw::{Event, Pw};
use pipewire as pw;
use pw::loop_::Timeout;
use pw::properties::{PropertiesBox, properties};
use pw::spa::sys::spa_io_position;
use serde_json::{Value, json};

const RATE: u32 = 48_000;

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

// ---- the daemon under test ---------------------------------------------------------------------------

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

/// A daemon with the three channels (and the mic) and a plan over `outputs`: each `(device id, preset)`.
fn daemon_with_plan(outputs: &[(&str, Value)]) -> Daemon {
    let mut d = start_daemon();
    d.ok("install_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("set_plan", json!({ "plan": plan(outputs, flat()) }));
    d
}

fn flat() -> Value {
    json!({ "preampDb": 0.0, "bands": [] })
}

fn band(kind: &str, fc: f64, gain_db: f64, q: f64) -> Value {
    json!({ "kind": kind, "fc": fc, "gainDb": gain_db, "q": q })
}

fn plan(outputs: &[(&str, Value)], channel_preset: Value) -> Value {
    let channel = |id: &str| json!({ "id": id, "from": format!("pw:freeseries.{id}"), "volume": 1.0, "preset": channel_preset });
    json!({
        "channels": [channel("main"), channel("media"), channel("chat")],
        "outputs": outputs.iter().map(|(id, preset)| json!({ "id": id, "preset": preset })).collect::<Vec<_>>(),
    })
}

const HEADPHONES: &str = "pw:test.headphones";
const SPEAKERS: &str = "pw:test.speakers";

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

fn dump() -> Vec<Value> {
    serde_json::from_str(&run("pw-dump", &[])).expect("pw-dump JSON")
}

fn node_obj(name: &str) -> Option<Value> {
    dump()
        .into_iter()
        .find(|o| o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name)
}

fn node_id(name: &str) -> u32 {
    node_obj(name).unwrap_or_else(|| panic!("no node {name}"))["id"]
        .as_u64()
        .unwrap() as u32
}

fn node_state(name: &str) -> String {
    node_obj(name).map_or("absent".into(), |o| {
        o["info"]["state"].as_str().unwrap_or("?").to_string()
    })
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

/// What `wpctl`, KDE's volume keys and the taskbar slider write: the sink's Props.
fn set_sink_props(node: &str, props: &str) {
    run(
        "pw-cli",
        &["set-param", &node_id(node).to_string(), "Props", props],
    );
}

fn set_gain(node: &str, linear: f32) {
    set_sink_props(
        node,
        &format!("{{ channelVolumes: [ {linear}, {linear} ] }}"),
    );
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

/// How far the steady part of `w` is from a pure 1 kHz sine, in dB below that sine's level.
fn sine_residual_db(w: &Wav) -> f64 {
    let ch = w.channel(0);
    let x = steady(&ch, RATE, 1, 1.0);
    let x = &x[..x.len() / 48 * 48]; // whole cycles: the projections below are exact then
    let (a, b) = (goertzel_cos(x, 1000.0), goertzel_sin(x, 1000.0));
    let resid: Vec<f32> = x
        .iter()
        .enumerate()
        .map(|(i, s)| {
            *s - (a * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / RATE as f64).cos()
                + b * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / RATE as f64).sin())
                as f32
        })
        .collect();
    rms_db(&resid) - rms_db(x)
}

fn goertzel_cos(x: &[f32], hz: f64) -> f64 {
    2.0 * x
        .iter()
        .enumerate()
        .map(|(i, s)| *s as f64 * (2.0 * std::f64::consts::PI * hz * i as f64 / RATE as f64).cos())
        .sum::<f64>()
        / x.len() as f64
}

fn goertzel_sin(x: &[f32], hz: f64) -> f64 {
    2.0 * x
        .iter()
        .enumerate()
        .map(|(i, s)| *s as f64 * (2.0 * std::f64::consts::PI * hz * i as f64 / RATE as f64).sin())
        .sum::<f64>()
        / x.len() as f64
}

fn close(what: &str, got: f64, want: f64, tol: f64) {
    assert!(
        (got - want).abs() <= tol,
        "{what}: {got:.3} dB, wanted {want:.3} +- {tol}"
    );
}

// ---- the in-process real-time rig ----------------------------------------------------------------------

struct Env {
    ml: &'static pw::main_loop::MainLoopRc,
    pw: Pw,
    links: Rc<Links>,
}

impl Env {
    fn new() -> Env {
        sandbox();
        pw::init();
        let ml: &'static pw::main_loop::MainLoopRc =
            Box::leak(Box::new(pw::main_loop::MainLoopRc::new(None).unwrap()));
        let pw = Pw::connect(ml, Instance::Dev).expect("connect to the sandbox's PipeWire");
        let synced = Rc::new(Cell::new(false));
        pw.observe({
            let synced = synced.clone();
            move |ev| {
                if let Event::Synced = ev {
                    synced.set(true)
                }
            }
        });
        pw.start();
        let links = Links::new(&pw);
        let env = Env { ml, pw, links };
        assert!(
            env.pump_until(Duration::from_secs(10), || synced.get()),
            "no start-up sync"
        );
        env
    }

    fn pump_until(&self, limit: Duration, cond: impl Fn() -> bool) -> bool {
        let end = Instant::now() + limit;
        loop {
            if cond() {
                return true;
            }
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            self.ml
                .loop_()
                .iterate(Timeout::Finite(left.min(Duration::from_millis(10))));
        }
    }

    fn pump(&self, d: Duration) {
        self.pump_until(d, || false);
    }
}

fn rig_props(name: &str) -> PropertiesBox {
    properties! {
        "node.name" => name,
        "node.description" => name,
        "media.type" => "Audio",
        "media.category" => "Filter",
        "media.role" => "DSP",
        "node.autoconnect" => "false",
    }
}

/// What the generator does, set from the test thread.
#[derive(Default)]
struct GenCtl {
    /// f32 bits: the sine's peak amplitude, 0 for silence.
    amp: AtomicU32,
    /// A one-sample impulse (1.0) at frame 100 of the next cycle.
    fire: AtomicBool,
    /// The graph position of the impulse.
    fired_at: AtomicI64,
}

struct Gen {
    ctl: Arc<GenCtl>,
    phase: f64,
}

impl Dsp for Gen {
    fn process(&mut self, ports: &Ports<'_>, n: u32, pos: &spa_io_position) {
        let Some(out) = ports.output(0) else { return };
        let n = n as usize;
        if self.ctl.fire.swap(false, Ordering::Relaxed) {
            out[..n].fill(0.0);
            out[100] = 1.0;
            self.ctl
                .fired_at
                .store(pos.clock.position as i64 + 100, Ordering::Relaxed);
            return;
        }
        let amp = f32::from_bits(self.ctl.amp.load(Ordering::Relaxed)) as f64;
        if amp == 0.0 {
            out[..n].fill(0.0);
            return;
        }
        let step = 2.0 * std::f64::consts::PI * 1000.0 / RATE as f64;
        for s in out[..n].iter_mut() {
            *s = (amp * self.phase.sin()) as f32;
            self.phase += step;
        }
        self.phase %= 2.0 * std::f64::consts::PI;
    }
}

/// What the recorder saw on its two inputs.
#[derive(Default)]
struct RecCtl {
    /// Graph position of the first sample over 0.25 on each input (-1 until then).
    first: [AtomicI64; 2],
    /// Sum of squares and count per input (f64 bits; one writer).
    sumsq: [AtomicU64; 2],
    count: [AtomicU64; 2],
    peak: [AtomicU32; 2],
    duration: AtomicU32,
    cycles: AtomicU64,
}

impl RecCtl {
    fn reset(&self) {
        for i in 0..2 {
            self.first[i].store(-1, Ordering::Relaxed);
            self.sumsq[i].store(0, Ordering::Relaxed);
            self.count[i].store(0, Ordering::Relaxed);
            self.peak[i].store(0, Ordering::Relaxed);
        }
    }

    fn rms_db(&self, i: usize) -> f64 {
        let n = self.count[i].load(Ordering::Relaxed).max(1) as f64;
        10.0 * (f64::from_bits(self.sumsq[i].load(Ordering::Relaxed)) / n)
            .max(1e-24)
            .log10()
    }

    fn peak(&self, i: usize) -> f32 {
        f32::from_bits(self.peak[i].load(Ordering::Relaxed))
    }
}

struct Rec(Arc<RecCtl>);

impl Dsp for Rec {
    fn process(&mut self, ports: &Ports<'_>, n: u32, pos: &spa_io_position) {
        let c = &*self.0;
        c.duration.store(n, Ordering::Relaxed);
        c.cycles.fetch_add(1, Ordering::Relaxed);
        for i in 0..2 {
            let Some(x) = ports.input(i) else { continue };
            let x = &x[..n as usize];
            if c.first[i].load(Ordering::Relaxed) < 0
                && let Some(at) = x.iter().position(|s| s.abs() > 0.25)
            {
                c.first[i].store(pos.clock.position as i64 + at as i64, Ordering::Relaxed);
            }
            let e: f64 = x.iter().map(|s| (*s as f64) * (*s as f64)).sum();
            c.sumsq[i].store(
                (f64::from_bits(c.sumsq[i].load(Ordering::Relaxed)) + e).to_bits(),
                Ordering::Relaxed,
            );
            c.count[i].fetch_add(n as u64, Ordering::Relaxed);
            let p = x.iter().fold(0f32, |m, s| m.max(s.abs()));
            if p > f32::from_bits(c.peak[i].load(Ordering::Relaxed)) {
                c.peak[i].store(p.to_bits(), Ordering::Relaxed);
            }
        }
    }
}

/// The generator into FreeSeries Media's input, and the recorder on Media's monitor (input 0) and the
/// monitor of `sink` (input 1).
struct Rig {
    _gen: Filter<Gen>,
    _rec: Filter<Rec>,
    _links: LinkSet,
    src: Arc<GenCtl>,
    rec: Arc<RecCtl>,
}

fn make_rig(env: &Env, sink: &str) -> Rig {
    let src = Arc::new(GenCtl::default());
    let rec = Arc::new(RecCtl::default());
    rec.reset();
    let g = Filter::new(
        &env.pw.core,
        "fstest.gen",
        rig_props("fstest.gen"),
        &[PortSpec {
            dir: Dir::Out,
            name: "out_FL",
            channel: "FL",
        }],
        Gen {
            ctl: src.clone(),
            phase: 0.0,
        },
        None,
    )
    .expect("generator filter");
    let r = Filter::new(
        &env.pw.core,
        "fstest.rec",
        rig_props("fstest.rec"),
        &[
            PortSpec {
                dir: Dir::In,
                name: "in_a",
                channel: "FL",
            },
            PortSpec {
                dir: Dir::In,
                name: "in_b",
                channel: "FL",
            },
        ],
        Rec(rec.clone()),
        None,
    )
    .expect("recorder filter");
    let links = env.links.add(
        vec![
            Want::new("fstest.gen", "out_FL", "freeseries.media", "playback_FL"),
            Want::new("freeseries.media", "monitor_FL", "fstest.rec", "in_a"),
            Want::new(sink, "monitor_FL", "fstest.rec", "in_b"),
        ],
        None,
    );
    assert!(
        env.pump_until(Duration::from_secs(10), || links.all_ok()),
        "the rig's links did not negotiate:\n{}",
        links.describe()
    );
    Rig {
        _gen: g,
        _rec: r,
        _links: links,
        src,
        rec,
    }
}

// ---- the tests ---------------------------------------------------------------------------------------

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn levels_through_the_engine() {
    let peak_eq = band("peak", 1000.0, 6.0, 1.0);
    let mut d = daemon_with_plan(&[(HEADPHONES, flat())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    let tone = tone_file("tone-20.wav", 5.0, 1000.0, -20.0);

    // Unity: -20 dBFS at 1 kHz into Media arrives at -20 dBFS.
    let w = through("test.headphones", &tone, "unity.wav");
    let unity = level_1k(&w);
    close("unity", unity, -20.0, 0.1);
    assert!(
        sine_residual_db(&w) < -80.0,
        "the tone arrives clean: {} dB residual",
        sine_residual_db(&w)
    );

    // A +6 dB peak band at 1 kHz: -14.
    d.ok(
        "set_preset",
        json!({ "preset": { "preampDb": 0.0, "bands": [peak_eq.clone()] } }),
    );
    std::thread::sleep(Duration::from_millis(300));
    let boosted = level_1k(&through("test.headphones", &tone, "boost.wav"));
    close("+6 dB peak", boosted, -14.0, 0.2);

    // Bypass is exact: the EQ's +6 dB is gone, and nothing else touched the signal.
    d.ok("set_bypass", json!({ "bypass": true }));
    assert_eq!(d.ok("snapshot", json!({}))["bypass"], true);
    let w = through("test.headphones", &tone, "bypass.wav");
    close("bypass", level_1k(&w), -20.0, 0.001);
    assert!(
        sine_residual_db(&w) < -90.0,
        "bypass is a copy: {} dB residual",
        sine_residual_db(&w)
    );
    d.ok("set_bypass", json!({ "bypass": false }));

    // Loud: a preamp cut for the boost plays without the cut, so it is louder by exactly the cut.
    d.ok(
        "set_preset",
        json!({ "preset": { "preampDb": -6.0, "bands": [peak_eq.clone()] } }),
    );
    d.ok("set_loud", json!({ "loud": false }));
    std::thread::sleep(Duration::from_millis(300));
    let quiet = level_1k(&through("test.headphones", &tone, "loud-off.wav"));
    close("preamp -6 with +6 band", quiet, -20.0, 0.2);
    d.ok("set_loud", json!({ "loud": true }));
    std::thread::sleep(Duration::from_millis(300));
    let loud = level_1k(&through("test.headphones", &tone, "loud-on.wav"));
    close("loud", loud, -14.0, 0.2);
    d.ok("set_loud", json!({ "loud": false }));

    // The limiter keeps the peaks at or below -1 dBFS: -3 dBFS in, +12 dB of boost.
    d.ok(
        "set_preset",
        json!({ "preset": { "preampDb": 0.0, "bands": [band("peak", 1000.0, 12.0, 1.0)] } }),
    );
    std::thread::sleep(Duration::from_millis(300));
    let hot = tone_file("tone-3.wav", 4.0, 1000.0, -3.0);
    let w = through("test.headphones", &hot, "limited.wav");
    let p = peak(w.samples.as_slice());
    assert!(p <= 0.8915, "peak {p} is above -1 dBFS");
    assert!(
        p >= 0.85,
        "the limiter holds the peak near the ceiling, it does not mute: {p}"
    );
    d.ok("set_preset", json!({ "preset": flat() }));

    // The ear test replaces the mix, and Main's volume does not scale it. Whole cycles of its pattern (2 s)
    // are compared, so the energy does not depend on where the recording starts.
    let media_3k = tone_file("tone-3k.wav", 7.0, 3000.0, -20.0);
    let probe = json!({ "tone": { "hz": 500.0, "db": -30.0, "referenceDb": -30.0 } });
    d.ok("set_probe", probe.clone());
    let silent = sandbox().join("silence.wav");
    write_wav(&silent, RATE, 2, &vec![0.0; 2 * RATE as usize * 6]);
    let alone = through("test.headphones", &silent, "probe-alone.wav");
    let cycles = |w: &Wav| rms_db(&steady(&w.channel(0), RATE, 1, 1.0)[..(4 * RATE) as usize]);
    let alone_db = cycles(&alone);
    assert!(
        alone_db > -50.0,
        "the tone plays over silence: {alone_db} dB"
    );
    let with_media = through("test.headphones", &media_3k, "probe-media.wav");
    let ch = with_media.channel(0);
    let media_in_probe = goertzel_db(steady(&ch, RATE, 1, 1.0), RATE, 3000.0);
    assert!(
        media_in_probe < -60.0,
        "the mix is replaced, Media's 3 kHz tone is gone: {media_in_probe} dB"
    );
    close(
        "the probe with an app playing",
        cycles(&with_media),
        alone_db,
        0.6,
    );
    set_gain("freeseries.main", 0.5);
    std::thread::sleep(Duration::from_millis(300));
    let half = through("test.headphones", &silent, "probe-half-main.wav");
    close(
        "the probe with Main at 0.5 (not -6 dB)",
        cycles(&half),
        alone_db,
        0.6,
    );
    d.ok("set_probe", json!({ "tone": null }));
    set_gain("freeseries.main", 1.0);
    std::thread::sleep(Duration::from_millis(300));

    // Main at 0.5 gives -6.02 dB on Media.
    set_gain("freeseries.main", 0.5);
    std::thread::sleep(Duration::from_millis(300));
    let w = through("test.headphones", &tone, "main-half.wav");
    close("Media with Main at 0.5", level_1k(&w), unity - 6.0206, 0.1);
    set_gain("freeseries.main", 1.0);
    std::thread::sleep(Duration::from_millis(300));
    close(
        "Media with Main back at 1",
        level_1k(&through("test.headphones", &tone, "main-one.wav")),
        unity,
        0.1,
    );

    // Media's own slider moves only Media.
    set_gain("freeseries.media", 0.5);
    std::thread::sleep(Duration::from_millis(300));
    close(
        "Media's own slider",
        level_1k(&through("test.headphones", &tone, "media-half.wav")),
        unity - 6.0206,
        0.1,
    );
    set_gain("freeseries.media", 1.0);
    let stats = d.stats();
    assert_eq!(stats["xruns"], 0, "{stats}");
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn main_volume_is_ramped_and_mute_is_silence() {
    let mut d = daemon_with_plan(&[(HEADPHONES, flat())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));

    // A constant, so a step in the volume is a step in the samples.
    let path = sandbox().join("dc.wav");
    write_wav(&path, RATE, 2, &dc(2, 5 * RATE as usize, 0.2));
    let rec = record("test.headphones", "ramp.wav");
    let p = player("freeseries.media", &path);
    std::thread::sleep(Duration::from_millis(1800));
    set_gain("freeseries.main", 0.5);
    wait_player(p);
    let w = rec.finish();
    let x = w.channel(0);
    let start = x
        .iter()
        .position(|s| *s > 0.15)
        .expect("the signal arrived");
    let body = &x[start + 2000..];
    let drop_at = body
        .iter()
        .position(|s| *s < 0.15)
        .expect("the volume change arrived");
    let steps: Vec<f32> = body[drop_at.saturating_sub(300)..body.len().min(drop_at + 1500)]
        .windows(2)
        .map(|p| (p[1] - p[0]).abs())
        .collect();
    let biggest = steps.iter().cloned().fold(0f32, f32::max);
    assert!(
        biggest < 0.004,
        "a step of {biggest} between samples: the volume change is not ramped"
    );
    assert!(
        body[drop_at + 1200..drop_at + 1300]
            .iter()
            .all(|s| (s - 0.1).abs() < 0.001),
        "settled at the new level: {:?}",
        &body[drop_at + 1200..drop_at + 1204]
    );
    // Monotonic: a ramp, not a wobble.
    assert!(
        body[drop_at.saturating_sub(300)..drop_at + 1000]
            .windows(2)
            .all(|p| p[1] <= p[0] + 1e-6),
        "the fall is monotonic"
    );
    let ramp_len = body[drop_at.saturating_sub(300)..]
        .iter()
        .take_while(|s| **s > 0.1005)
        .count();
    assert!(
        ramp_len >= 100,
        "the ramp is a block long, not one sample: {ramp_len}"
    );
    set_gain("freeseries.main", 1.0);

    // Mute gives silence, and unmute gives the sound back.
    let tone = tone_file("tone-20.wav", 4.0, 1000.0, -20.0);
    set_sink_props("freeseries.main", "{ mute: true }");
    std::thread::sleep(Duration::from_millis(400));
    let w = through("test.headphones", &tone, "muted.wav");
    let muted = peak(steady(&w.channel(0), RATE, 1, 0.8));
    assert!(muted < 1e-6, "muted peak {muted}");
    set_sink_props("freeseries.main", "{ mute: false }");
    std::thread::sleep(Duration::from_millis(400));
    close(
        "unmuted",
        level_1k(&through("test.headphones", &tone, "unmuted.wav")),
        -20.0,
        0.1,
    );
    // A muted channel of its own (Media) silences Media only.
    set_sink_props("freeseries.media", "{ mute: true }");
    std::thread::sleep(Duration::from_millis(400));
    let w = through("test.headphones", &tone, "media-muted.wav");
    assert!(peak(steady(&w.channel(0), RATE, 1, 0.8)) < 1e-6);
    set_sink_props("freeseries.media", "{ mute: false }");
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn impulse_latency_is_at_most_a_quantum() {
    // No plan yet: first the baseline, an app playing straight into the real sink.
    let mut d = start_daemon();
    d.ok("install_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("add_channel_device", json!({}));
    let env = Env::new();
    let rig = make_rig(&env, "test.headphones");
    let direct = env.links.add(
        vec![Want::new(
            "fstest.gen",
            "out_FL",
            "test.headphones",
            "playback_FL",
        )],
        None,
    );
    assert!(
        env.pump_until(Duration::from_secs(10), || direct.all_ok()),
        "{}",
        direct.describe()
    );
    env.pump(Duration::from_millis(1500));
    assert!(
        rig.rec.cycles.load(Ordering::Relaxed) > 20,
        "the recorder runs"
    );
    let quantum = rig.rec.duration.load(Ordering::Relaxed) as i64;
    let fire = |rig: &Rig| -> (i64, i64) {
        rig.rec.reset();
        rig.src.fire.store(true, Ordering::Relaxed);
        assert!(
            env.pump_until(Duration::from_secs(3), || rig.rec.first[0]
                .load(Ordering::Relaxed)
                >= 0
                && rig.rec.first[1].load(Ordering::Relaxed) >= 0),
            "the impulse did not arrive on both monitors"
        );
        let fired = rig.src.fired_at.load(Ordering::Relaxed);
        let (media, out) = (
            rig.rec.first[0].load(Ordering::Relaxed),
            rig.rec.first[1].load(Ordering::Relaxed),
        );
        env.pump(Duration::from_millis(300));
        (media - fired, out - fired)
    };
    let baseline: Vec<i64> = (0..6).map(|_| fire(&rig).1).collect();
    assert!(
        baseline.windows(2).all(|w| w[0] == w[1]),
        "the baseline is steady: {baseline:?}"
    );
    let base = baseline[0];
    drop(direct);
    env.pump(Duration::from_millis(500));

    // Through the engine: Media's null sink, the engine, the real sink.
    d.ok(
        "set_plan",
        json!({ "plan": plan(&[(HEADPHONES, flat())], flat()) }),
    );
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    env.pump(Duration::from_millis(1500));
    let mut lags = Vec::new();
    for _ in 0..8 {
        let (media, out) = fire(&rig);
        assert_eq!(
            media, 0,
            "the impulse reaches Media's monitor in its own cycle"
        );
        lags.push(out - base);
    }
    println!(
        "quantum {quantum}; straight into the real sink the monitor shows the impulse {base} samples late; the engine adds {lags:?} samples"
    );
    assert!(
        lags.iter().all(|l| (0..=quantum).contains(l)),
        "added latency {lags:?} exceeds a quantum of {quantum}"
    );
    assert!(
        lags.iter().all(|l| *l == 0),
        "expected 0 added samples when the real sink drives, got {lags:?}"
    );
    let _ = d.stats();
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn output_failover_keeps_each_eq() {
    // Headphones +6 dB at 1 kHz; speakers -4 dB across the board.
    let mut d = daemon_with_plan(&[
        (
            HEADPHONES,
            json!({ "preampDb": 0.0, "bands": [band("peak", 1000.0, 6.0, 1.0)] }),
        ),
        (SPEAKERS, json!({ "preampDb": -4.0, "bands": [] })),
    ]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    let tone = tone_file("tone-20.wav", 4.0, 1000.0, -20.0);
    close(
        "headphones",
        level_1k(&through("test.headphones", &tone, "hp-1.wav")),
        -14.0,
        0.2,
    );

    // The headset is switched off: the node goes away.
    let started = Instant::now();
    fake_device("stop");
    d.wait_running(SPEAKERS, Duration::from_secs(5));
    let took = started.elapsed(); // includes the script's wait for the node to be gone
    println!("running on the speakers {took:?} after killing the headset");
    assert!(
        took <= Duration::from_millis(2500),
        "moved to the speakers after {took:?}"
    );
    close(
        "speakers",
        level_1k(&through("test.speakers", &tone, "sp.wav")),
        -24.0,
        0.2,
    );

    // And back: the better output returns, with its own EQ.
    let started = Instant::now();
    fake_device("start");
    d.wait_running(HEADPHONES, Duration::from_secs(10));
    let back = started.elapsed();
    println!("back on the headphones {back:?} after the headset returned");
    close(
        "headphones again",
        level_1k(&through("test.headphones", &tone, "hp-2.wav")),
        -14.0,
        0.2,
    );
    assert!(d.stats()["openedTotal"].as_u64().unwrap() >= 3);
}

/// A kB figure of `/proc/<pid>/smaps_rollup`.
fn rollup_kb(pid: u32, key: &str) -> i64 {
    std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}:")))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .expect(key)
}

/// Pre-work C6: link churn must not keep growing the PipeWire server. 100 failovers (the headset
/// unplugged and back); after the first 10 the server's Private_Dirty may grow by less than 1 MB.
///
/// The server's Private_Dirty is read after every failover from the 10th to the 19th and from the 91st to the
/// 100th, and each end is its smallest reading. One reading is not stable: in 1 of 9 dist runs the 10th
/// read 26528 kB (the other readings of that run: 15.4-15.9 MB), a transient of the server that went away
/// again by itself (a pool or allocator burst, not link churn), which failed or blinded the old single-reading
/// comparison. Growth that stays (a leak) lifts every reading, so it lifts the smallest one too.
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_hundred_failovers_do_not_grow_the_server() {
    let server: u32 = std::env::var("SANDBOX_PW_PID")
        .expect("run inside tools/pw-sandbox/run.sh")
        .parse()
        .unwrap();
    let mut d = daemon_with_plan(&[(HEADPHONES, flat()), (SPEAKERS, flat())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    let (mut early, mut late) = (Vec::new(), Vec::new());
    let mut worst_gap = Duration::ZERO;
    for i in 1..=100 {
        fake_device("stop");
        worst_gap = worst_gap.max(d.wait_running(SPEAKERS, Duration::from_secs(5)));
        fake_device("start");
        d.wait_running(HEADPHONES, Duration::from_secs(10));
        if (10..20).contains(&i) || i > 90 {
            let pd = rollup_kb(server, "Private_Dirty");
            if i < 20 { &mut early } else { &mut late }.push(pd);
        }
        if i % 10 == 0 {
            println!(
                "failover {i}: server Private_Dirty {} kB, Rss {} kB",
                rollup_kb(server, "Private_Dirty"),
                rollup_kb(server, "Rss")
            );
        }
    }
    let (after_10, after_100) = (*early.iter().min().unwrap(), *late.iter().min().unwrap());
    println!(
        "server Private_Dirty, smallest reading of failovers 10-19: {after_10} kB, of 91-100: {after_100} kB \
         (all: {early:?} {late:?})"
    );
    println!("longest failover gap: {worst_gap:?}");
    assert!(
        after_100 - after_10 < 1024,
        "the server grew by {} kB over 90 failovers (limit 1024 kB)",
        after_100 - after_10
    );
    assert!(d.stats()["openedTotal"].as_u64().unwrap() >= 201);
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_surround_loop_is_excluded() {
    // HeSuVi-like: a sink whose paired output stream has no target and follows the default sink.
    let looper = spawn(Command::new("pw-loopback").args([
        "-n",
        "hesuvi-test",
        "-g",
        "hesuvi-test",
        "-i",
        "media.class=Audio/Sink node.name=effect_input.test node.description=HeSuViTest",
        "-o",
        "node.name=effect_output.test node.passive=true",
    ]));
    struct Kill(Option<Child>);
    impl Drop for Kill {
        fn drop(&mut self) {
            if let Some(c) = self.0.take() {
                interrupt(c);
            }
        }
    }
    let _kill = Kill(Some(looper));
    wait_for(
        "the surround stand-in's ports",
        Duration::from_secs(10),
        || {
            let all = dump();
            all.iter()
                .filter(|o| {
                    o["type"] == "PipeWire:Interface:Port"
                        && o["info"]["props"]["node.id"]
                            == node_obj("effect_input.test")
                                .map_or(Value::Null, |n| n["id"].clone())
                })
                .count()
                >= 2
        },
    );
    const SURROUND: &str = "pw:effect_input.test";
    let mut d = daemon_with_plan(&[(SURROUND, flat()), (SPEAKERS, flat())]);

    // While the default is a real sink the stand-in is a fine output.
    assert!(
        d.output_ids().contains(&SURROUND.to_string()),
        "{:?}",
        d.output_ids()
    );
    d.wait_running(SURROUND, Duration::from_secs(5));

    // The default becomes FreeSeries Main: the stand-in's output stream follows it, and the stand-in is a
    // loop. It leaves the list, and the engine, which was playing into it, moves to the next output.
    run(
        "pw-metadata",
        &[
            "-n",
            "default",
            "0",
            "default.configured.audio.sink",
            r#"{"name":"freeseries.main"}"#,
            "Spa:String:JSON",
        ],
    );
    let t = d.wait_running(SPEAKERS, Duration::from_secs(10));
    println!("left the loop after {t:?}");
    assert!(
        !d.output_ids().contains(&SURROUND.to_string()),
        "{:?}",
        d.output_ids()
    );
    // With the loop as the only output there is nothing to play on: the engine waits, it does not loop.
    d.ok(
        "set_plan",
        json!({ "plan": plan(&[(SURROUND, flat())], flat()) }),
    );
    wait_for("nothing usable", Duration::from_secs(5), || {
        d.status()["state"] == "reconnecting"
    });
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(d.status()["state"], "reconnecting");
    assert_eq!(d.stats()["sessions"], 0);
    // The default returns to a real sink: the stand-in is usable again.
    run(
        "pw-metadata",
        &[
            "-n",
            "default",
            "0",
            "default.configured.audio.sink",
            r#"{"name":"test.headphones"}"#,
            "Spa:String:JSON",
        ],
    );
    d.wait_running(SURROUND, Duration::from_secs(10));
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_forced_rate_change_reopens_the_session() {
    let mut d = daemon_with_plan(&[(HEADPHONES, flat()), (SPEAKERS, flat())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    let before = d.stats();
    assert_eq!(before["rate"], 48_000);
    // The sandbox allows only 48 kHz, as this machine does (§6.6); a forced rate needs the other allowed.
    run(
        "pw-metadata",
        &[
            "-n",
            "settings",
            "0",
            "clock.allowed-rates",
            "[ 44100 48000 ]",
        ],
    );
    run(
        "pw-metadata",
        &["-n", "settings", "0", "clock.force-rate", "44100"],
    );
    wait_for("the session at 44.1 kHz", Duration::from_secs(10), || {
        let s = d.stats();
        s["rate"] == 44_100
            && s["opened"] == 1
            && s["openedTotal"].as_u64() > before["openedTotal"].as_u64()
    });
    assert_eq!(d.status()["state"], "running");
    // Audio still flows at the new rate.
    let tone = sandbox().join("tone44.wav");
    write_wav(&tone, 44_100, 2, &sine(44_100, 2, 3.0, 1000.0, -20.0));
    let rec = record("test.headphones", "rate-44.wav");
    wait_player(player("freeseries.media", &tone));
    let w = rec.finish();
    assert_eq!(
        w.rate, 48_000,
        "pw-record asked for 48 kHz and the graph resamples it"
    );
    close(
        "the level of the tone at 44.1 kHz",
        level_1k(&w),
        -20.0,
        0.3,
    );
    run(
        "pw-metadata",
        &["-n", "settings", "0", "clock.force-rate", "0"],
    );
    run(
        "pw-metadata",
        &["-n", "settings", "0", "clock.allowed-rates", "[ 48000 ]"],
    );
    wait_for(
        "the session back at 48 kHz",
        Duration::from_secs(10),
        || d.stats()["rate"] == 48_000 && d.stats()["opened"] == 1,
    );
    assert_eq!(d.status()["state"], "running");
    let tone = tone_file("tone-20.wav", 4.0, 1000.0, -20.0);
    close(
        "level after the rate returned",
        level_1k(&through("test.headphones", &tone, "rate-48.wav")),
        -20.0,
        0.1,
    );
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn sleep_mode_idles_the_output_and_wakes_on_a_stream() {
    let mut d = daemon_with_plan(&[(HEADPHONES, flat())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    // Active by default: the engine keeps the real sink running, as Windows' keep-awake does.
    wait_for(
        "the output runs with the active engine",
        Duration::from_secs(5),
        || node_state("test.headphones") == "running",
    );
    assert_eq!(d.stats()["passive"], false);

    d.ok("set_sleep", json!({ "on": true }));
    wait_for("the engine is passive", Duration::from_secs(5), || {
        let s = d.stats();
        s["passive"] == true && s["opened"] == 1 && s["sessions"] == 1
    });
    assert_eq!(
        node_obj("freeseries.engine").unwrap()["info"]["props"]["node.passive"]
            .to_string()
            .trim_matches('"'),
        "true"
    );
    let idle = wait_for("test.headphones goes idle", Duration::from_secs(10), || {
        matches!(node_state("test.headphones").as_str(), "idle" | "suspended")
    });
    println!("test.headphones idle after {idle:?}");
    assert_eq!(
        d.status()["state"],
        "running",
        "the engine session stays open while it sleeps"
    );

    // A stream into Media wakes the chain: the output runs and the sound arrives.
    let tone = tone_file("tone-20.wav", 5.0, 1000.0, -20.0);
    let rec = record("test.headphones", "sleep-wake.wav");
    let p = player("freeseries.media", &tone);
    let woke = wait_for(
        "test.headphones runs while a stream plays",
        Duration::from_secs(4),
        || node_state("test.headphones") == "running",
    );
    println!("woke after {woke:?}");
    wait_player(p);
    let w = rec.finish();
    close("the sound after waking", level_1k(&w), -20.0, 0.1);
    wait_for(
        "idle again once the stream ends",
        Duration::from_secs(10),
        || matches!(node_state("test.headphones").as_str(), "idle" | "suspended"),
    );

    // The ear test with nothing playing: a passive engine would stay silent, so the session is reopened active
    // while the probe plays and passive again afterwards.
    let before = d.stats()["openedTotal"].as_u64().unwrap();
    d.ok(
        "set_probe",
        json!({ "tone": { "hz": 500.0, "db": -20.0, "referenceDb": -20.0 } }),
    );
    wait_for("the probe is heard", Duration::from_secs(6), || {
        let s = d.stats();
        let out = d.ok("levels", json!({}))["out"].as_f64().unwrap_or(0.0);
        s["passive"] == false
            && s["opened"] == 1
            && s["sessions"] == 1
            && s["cycles"].as_u64().unwrap_or(0) > 20
            && out > 0.1
    });
    assert!(d.stats()["openedTotal"].as_u64().unwrap() > before);
    d.ok("set_probe", json!({ "tone": null }));
    wait_for(
        "passive again after the ear test",
        Duration::from_secs(6),
        || {
            let s = d.stats();
            s["passive"] == true && s["opened"] == 1 && s["sessions"] == 1
        },
    );
    wait_for("idle after the ear test", Duration::from_secs(10), || {
        matches!(node_state("test.headphones").as_str(), "idle" | "suspended")
    });

    // Awake again.
    d.ok("set_sleep", json!({ "on": false }));
    wait_for(
        "running with the active engine again",
        Duration::from_secs(8),
        || node_state("test.headphones") == "running" && d.stats()["passive"] == false,
    );
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_stalled_daemon_is_counted_as_xruns() {
    // Positive control for the glitch accounting (§6.4): stop the whole daemon for 300 ms, as a starved
    // machine would. The graph carries on without us, our clock jumps, and `xruns` and the log must say so.
    let mut d = daemon_with_plan(&[(HEADPHONES, flat())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    wait_for("cycles", Duration::from_secs(5), || {
        d.stats()["cycles"].as_u64().unwrap_or(0) > 100
    });
    std::thread::sleep(Duration::from_secs(2));
    let quiet = d.stats();
    assert_eq!(quiet["xruns"], 0, "no xruns before the stall: {quiet}");
    let pid = d.pid() as i32;
    for round in 1..=3u64 {
        // SAFETY: plain signals to our own child.
        unsafe { libc::kill(pid, libc::SIGSTOP) };
        std::thread::sleep(Duration::from_millis(300));
        unsafe { libc::kill(pid, libc::SIGCONT) };
        wait_for("the count follows", Duration::from_secs(3), || {
            d.stats()["xruns"].as_u64().unwrap_or(0) >= round
        });
        std::thread::sleep(Duration::from_millis(1200));
    }
    let after = d.stats();
    println!("after three stalls: {after}");
    assert!(after["xruns"].as_u64().unwrap() >= 3, "{after}");
    assert!(
        after["xruns"].as_u64().unwrap() <= 6,
        "one count per stall, not one per missed cycle: {after}"
    );
    let log = std::fs::read_to_string(sandbox().join("freeseriesd.log")).unwrap();
    assert!(
        log.contains("audio glitches on"),
        "the rate-limited glitch line was not logged:\n{log}"
    );
    assert_eq!(d.status()["state"], "running");
}

/// CPU seconds of a process, from the scheduler's per-thread run time (nanoseconds, so a 0.1 % limit over a
/// window of seconds is measurable; `/proc/<pid>/stat` counts in 10 ms ticks).
fn cpu_seconds(pid: u32) -> f64 {
    let mut ns = 0u64;
    for t in std::fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .flatten()
    {
        if let Ok(s) = std::fs::read_to_string(t.path().join("schedstat")) {
            ns += s
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
        }
    }
    ns as f64 / 1e9
}

fn cpu_percent(pid: u32, window: Duration) -> f64 {
    let (a, t) = (cpu_seconds(pid), Instant::now());
    std::thread::sleep(window);
    100.0 * (cpu_seconds(pid) - a) / t.elapsed().as_secs_f64()
}

fn ten_bands() -> Value {
    let bands: Vec<Value> = (0..10)
        .map(|i| {
            band(
                ["peak", "lowShelf", "highShelf"][i % 3],
                60.0 * 1.6f64.powi(i as i32),
                if i % 2 == 0 { 2.0 } else { -2.0 },
                0.9,
            )
        })
        .collect();
    json!({ "preampDb": -3.0, "bands": bands })
}

/// The engine's port buffers are sized for the client's `default.clock.quantum-limit`, not for the graph's
/// quantum. With the limit at 2048 and a forced quantum of 4096 the unclamped daemon wrote past its output
/// buffers and died with SIGSEGV (mem-trim heap measurer); the cycle is now cut to the limit.
#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn a_forced_quantum_above_the_buffer_limit_does_not_crash_the_daemon() {
    let conf = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("sandbox XDG_CONFIG_HOME"))
        .join("pipewire/client.conf.d");
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::write(
        conf.join("50-quantum-limit.conf"),
        "context.properties = {\n    default.clock.quantum-limit = 2048\n}\n",
    )
    .unwrap();
    let mut d = daemon_with_plan(&[(HEADPHONES, ten_bands())]);
    d.ok(
        "set_plan",
        json!({ "plan": plan(&[(HEADPHONES, ten_bands())], ten_bands()) }),
    );
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    let env = Env::new();
    let rig = make_rig(&env, "test.headphones");
    rig.src.amp.store(0.1f32.to_bits(), Ordering::Relaxed);
    env.pump(Duration::from_secs(2));
    let force = |q: u32| {
        run(
            "pw-metadata",
            &["-n", "settings", "0", "clock.force-quantum", &q.to_string()],
        );
        env.pump(Duration::from_millis(1500));
    };
    force(4096);
    assert!(
        d.child.try_wait().unwrap().is_none(),
        "the daemon died at a forced quantum of 4096 with quantum-limit 2048"
    );
    assert_eq!(d.status()["state"], "running");
    force(0);
    assert!(
        d.child.try_wait().unwrap().is_none(),
        "the daemon died when the quantum came back"
    );
    drop(rig);
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn s1_budget_and_silence_cpu() {
    let mut d = daemon_with_plan(&[(HEADPHONES, ten_bands())]);
    d.ok(
        "set_plan",
        json!({ "plan": plan(&[(HEADPHONES, ten_bands())], ten_bands()) }),
    );
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    let env = Env::new();
    let rig = make_rig(&env, "test.headphones");
    rig.src.amp.store(0.1f32.to_bits(), Ordering::Relaxed);
    env.pump(Duration::from_secs(3));
    let pid = d.pid();

    // S1: music into Media, 10-band EQs on every channel and the output. The rig's pumping is this thread's;
    // the daemon is measured from the outside.
    let budget = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/budget.sh");
    let out = std::thread::scope(|s| {
        let h = s.spawn(|| {
            Command::new(&budget)
                .args([
                    &pid.to_string(),
                    "30",
                    "--check",
                    "rss_kb=14336",
                    "pss_kb=6144",
                    "private_dirty_kb=4096",
                    // The trim gates (tools/linux/budget-assert.sh): stable where PSS is not.
                    "private_dirty_kb=1900",
                    "pss_shmem_kb=270",
                    "threads=4",
                    // §13: engine 1 per 30 s, main at most 1 per 10 s (3 over the 30 s window).
                    "wakeups.engine=1",
                    "wakeups.freeseriesd=3",
                ])
                .output()
                .unwrap()
        });
        env.pump(Duration::from_secs(31));
        h.join().unwrap()
    });
    println!("{}", String::from_utf8_lossy(&out.stdout));
    println!("{}", String::from_utf8_lossy(&out.stderr));
    let playing = std::thread::scope(|s| {
        let h = s.spawn(|| cpu_percent(pid, Duration::from_secs(20)));
        env.pump(Duration::from_secs(21));
        h.join().unwrap()
    });
    println!("CPU, music playing, active engine: {playing:.2} % of one core");

    // The rig's own recorder would keep the graph running: take it away, as a player closing would.
    drop(rig);
    env.pump(Duration::from_secs(6)); // past the settle time of the chains' tails
    let silent = std::thread::scope(|s| {
        let h = s.spawn(|| cpu_percent(pid, Duration::from_secs(20)));
        env.pump(Duration::from_secs(21));
        h.join().unwrap()
    });
    println!("CPU, silence, active engine: {silent:.2} % of one core");

    d.ok("set_sleep", json!({ "on": true }));
    env.pump(Duration::from_secs(12)); // the output idles
    let asleep = std::thread::scope(|s| {
        let h = s.spawn(|| cpu_percent(pid, Duration::from_secs(20)));
        env.pump(Duration::from_secs(21));
        h.join().unwrap()
    });
    println!("CPU, silence, sleeping engine: {asleep:.2} % of one core");
    assert!(
        out.status.success(),
        "the S1 budget failed:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    // The same limit as budget-assert.sh (0.5 % unless FS_S1_CPU_MILLI overrides it, in thousandths of a percent).
    let limit = std::env::var("FS_S1_CPU_MILLI")
        .ok()
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(500.0)
        / 1000.0;
    assert!(
        playing <= limit,
        "S1 CPU {playing:.2} % is over {limit:.2} %"
    );
    assert!(
        asleep <= 0.1,
        "silence with a sleeping engine {asleep:.2} % is over 0.1 %"
    );
    // The active engine's silence is the graph's scheduling floor (pre-work C5): reported, bounded loosely.
    assert!(
        silent <= 0.5,
        "silence with an active engine {silent:.2} % is over 0.5 %"
    );
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh and --features rt-alloc-guard"]
fn soak_eq_edits_without_rt_allocation_or_xruns() {
    let secs: u64 = std::env::var("FS_SOAK_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600);
    let mut d = daemon_with_plan(&[(HEADPHONES, ten_bands())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));
    assert_eq!(
        d.stats()["rtGuard"],
        true,
        "build the test with --features rt-alloc-guard"
    );
    let env = Env::new();
    let rig = make_rig(&env, "test.headphones");
    rig.src.amp.store(0.1f32.to_bits(), Ordering::Relaxed);
    env.pump(Duration::from_secs(2));
    rig.rec.reset();

    let (mut edits, mut n) = (0u64, 0u32);
    let end = Instant::now() + Duration::from_secs(secs);
    let mut next = Instant::now();
    while Instant::now() < end {
        n += 1;
        // The output's EQ, live, every 50 ms; the channels' EQs and the plan once a second.
        let bands: Vec<Value> = (0..10)
            .map(|i| {
                band(
                    "peak",
                    80.0 * 1.5f64.powi(i),
                    ((n as i32 + i) % 9 - 4) as f64 * 0.5,
                    0.7 + 0.1 * (n % 5) as f64,
                )
            })
            .collect();
        d.ok(
            "set_preset",
            json!({ "preset": { "preampDb": -3.0, "bands": bands } }),
        );
        edits += 1;
        if n % 20 == 0 {
            let ch: Vec<Value> = (0..(n / 20) % 33)
                .map(|i| band("peak", 100.0 + 50.0 * i as f64, 1.0, 1.0))
                .collect();
            d.ok("set_plan", json!({ "plan": plan(&[(HEADPHONES, ten_bands())], json!({ "preampDb": -2.0, "bands": ch })) }));
        }
        if n % 200 == 0 {
            d.ok("set_loud", json!({ "loud": n % 400 == 0 }));
            d.ok("set_analysing", json!({ "on": n % 400 == 0 }));
        }
        next += Duration::from_millis(50);
        env.pump_until(next.saturating_duration_since(Instant::now()), || false);
        assert!(
            d.child.try_wait().unwrap().is_none(),
            "the daemon died after {edits} edits (an RT allocation aborts it)"
        );
    }
    let stats = d.stats();
    println!("{edits} EQ edits in {secs} s: {stats}");
    assert_eq!(stats["rtAllocs"], 0);
    assert_eq!(stats["xruns"], 0, "xruns: {stats}");
    assert_eq!(stats["opened"], 1);
    assert_eq!(stats["openedTotal"], 1, "the session was never reopened");
    // The sound kept coming through: the tone at -20 dBFS peak is about -23 dB RMS, less the preamp.
    assert!(
        rig.rec.rms_db(1) > -45.0,
        "output level {}",
        rig.rec.rms_db(1)
    );
    assert!(rig.rec.peak(1) <= 0.8915, "limited");
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn stage_one_commands() {
    let mut d = daemon_with_plan(&[(HEADPHONES, flat())]);
    d.wait_running(HEADPHONES, Duration::from_secs(5));

    // list_outputs: our channels with their roles, the real sinks, nothing else.
    let outs = d.ok("list_outputs", json!({}));
    let by_id = |id: &str| {
        outs.as_array()
            .unwrap()
            .iter()
            .find(|o| o["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} not in {outs}"))
    };
    assert_eq!(by_id("pw:freeseries.main")["role"], "main");
    assert_eq!(by_id("pw:freeseries.media")["role"], "media");
    assert_eq!(by_id("pw:freeseries.chat")["role"], "chat");
    assert_eq!(by_id(HEADPHONES)["name"], "Arctis Nova Pro Wireless");
    assert!(
        outs.as_array()
            .unwrap()
            .iter()
            .all(|o| !o["id"].as_str().unwrap().contains("engine")),
        "the engine filter is not an output"
    );

    // snapshot
    assert_eq!(
        d.ok("snapshot", json!({})),
        json!({ "status": { "state": "running", "output": HEADPHONES }, "bypass": false })
    );

    // parse_preset
    let p = d.ok(
        "parse_preset",
        json!({ "text": "Preamp: -6.2 dB\nFilter 1: ON PK Fc 2500 Hz Gain -2.5 dB Q 1.41\n" }),
    );
    assert_eq!(
        p,
        json!({ "preampDb": -6.2, "bands": [{ "kind": "peak", "fc": 2500.0, "gainDb": -2.5, "q": 1.41 }] })
    );

    // The analyser: off by default, on gives spectra (a channel's before and after its EQ), off frees them.
    assert_eq!(d.ok("spectrum", json!({ "bands": 32 })), Value::Null);
    let tone = tone_file("tone-20.wav", 4.0, 1000.0, -20.0);
    d.ok("set_analysing", json!({ "on": true }));
    let rec = record("test.headphones", "analyser.wav");
    let p = player("freeseries.media", &tone);
    std::thread::sleep(Duration::from_millis(1500));
    let spec = d.ok("spectrum", json!({ "bands": 64 }));
    let spec: Vec<f64> = spec
        .as_array()
        .expect("a spectrum while analysing")
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(spec.len(), 64);
    let top = spec.iter().cloned().fold(f64::MIN, f64::max);
    assert!(top > -40.0, "the 1 kHz tone shows: {top}");
    for after in [false, true] {
        let ch = d.ok(
            "channel_spectrum",
            json!({ "channel": "media", "afterEq": after, "bands": 64 }),
        );
        assert!(ch.is_array(), "channel spectrum (after {after}): {ch}");
    }
    let levels = d.ok("levels", json!({}));
    assert!(
        levels["media"].as_f64().unwrap() > 0.05 && levels["out"].as_f64().unwrap() > 0.05,
        "{levels}"
    );
    wait_player(p);
    let _ = rec.finish();
    d.ok("set_analysing", json!({ "on": false }));
    assert_eq!(d.ok("spectrum", json!({ "bands": 64 })), Value::Null);
    // The taps of a channel that was never set up, and bad arguments.
    assert_eq!(
        d.ok(
            "channel_spectrum",
            json!({ "channel": "nope", "afterEq": true, "bands": 16 })
        ),
        Value::Null
    );
    assert!(d.call("set_bypass", json!({})).is_err());
    assert!(
        d.call("set_plan", json!({ "plan": { "channels": 3 } }))
            .is_err()
    );

    // Stage 2: a restart does not resurrect the plan state.json holds (settings.json derives the plan, and
    // there is none here), so the engine stays stopped; sandbox_plan covers the restart from settings.
    let state =
        PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap()).join("freeseries/state.json");
    // The daemon no longer writes a Stage 1 plan at all: nothing of this session's plan reaches state.json.
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        !std::fs::read_to_string(&state).is_ok_and(|s| s.contains("pw:test.headphones")),
        "the plan was written to state.json"
    );
    drop(d);
    let mut d = start_daemon();
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(d.status()["state"], "stopped", "a stale plan came back");
}
