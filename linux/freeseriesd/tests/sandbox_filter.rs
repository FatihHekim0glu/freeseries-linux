//! The `pw_filter` wrapper and the link reconciler against the PipeWire sandbox (WP08 acceptance).
//! Ignored by default: run inside `tools/pw-sandbox/run.sh`, one test per sandbox:
//!
//! ```sh
//! for t in passthrough_tone_one_client_ftz_daz links_follow_late_ports_and_drop \
//!          links_removed_by_others_come_back passive_toggle_is_visible_and_relink_applies_it \
//!          two_filters_with_one_name_each_get_their_own_links refused_link_is_reported_as_error; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_filter -- --ignored --exact $t
//! done
//! ```
//!
//! The daemon's own pieces are used (`Pw`, `Links`, `Filter`); the test plays the engine's part: it
//! creates a null sink, a passthrough filter, and the links between them and `test.headphones`.
#![cfg(target_os = "linux")]

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use freeseriesd::paths::Instance;
use freeseriesd::pw::filter::{Dir, Dsp, Filter, PortSpec, Ports, State, ftz_daz, mxcsr};
use freeseriesd::pw::links::{End, LinkSet, LinkStatus, Links, Stats, Want};
use freeseriesd::pw::{Event, Pw};
use pipewire as pw;
use pw::loop_::Timeout;
use pw::properties::{PropertiesBox, properties};
use pw::spa::sys::spa_io_position;
use serde_json::Value;

fn sandbox() -> PathBuf {
    let dir = std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh");
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    assert!(
        !run.starts_with("/run/user"),
        "refusing to run against the live session"
    );
    PathBuf::from(dir)
}

struct Env {
    ml: &'static pw::main_loop::MainLoopRc,
    pw: Pw,
    links: Rc<Links>,
    /// `Event::Error`s seen (server refusals on our proxies).
    errors: Rc<RefCell<Vec<String>>>,
}

impl Env {
    fn new() -> Env {
        sandbox();
        pw::init();
        let ml: &'static pw::main_loop::MainLoopRc =
            Box::leak(Box::new(pw::main_loop::MainLoopRc::new(None).unwrap()));
        let pw = Pw::connect(ml, Instance::Dev).expect("connect to the sandbox's PipeWire");
        let synced = Rc::new(Cell::new(false));
        let errors = Rc::new(RefCell::new(Vec::new()));
        pw.observe({
            let (synced, errors) = (synced.clone(), errors.clone());
            move |ev| match ev {
                Event::Synced => synced.set(true),
                Event::Error {
                    id, res, message, ..
                } => errors
                    .borrow_mut()
                    .push(format!("id {id} res {res}: {message}")),
                _ => {}
            }
        });
        pw.start();
        let links = Links::new(&pw);
        let env = Env {
            ml,
            pw,
            links,
            errors,
        };
        assert!(
            env.pump_until(Duration::from_secs(10), || synced.get()),
            "no start-up sync"
        );
        env
    }

    /// Iterates the loop until `cond` or `limit`.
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
                .iterate(Timeout::Finite(left.min(Duration::from_millis(20))));
        }
    }

    fn pump(&self, d: Duration) {
        self.pump_until(d, || false);
    }

    fn has_node(&self, name: &str) -> bool {
        freeseriesd::pw::registry::lock(&self.pw.graph)
            .node_by_name(name)
            .is_some()
    }

    fn has_port(&self, node: &str, port: &str, out: bool) -> bool {
        freeseriesd::pw::registry::lock(&self.pw.graph)
            .find_port(node, port, out)
            .is_some()
    }

    /// A null sink like the plan's channel sinks (§6.1).
    fn null_sink(&self, name: &str) -> pw::node::Node {
        let props = properties! {
            "factory.name" => "support.null-audio-sink",
            "media.class" => "Audio/Sink",
            "audio.position" => "[ FL FR ]",
            "node.name" => name,
            "node.virtual" => "true",
            "monitor.channel-volumes" => "false",
            "priority.session" => "0",
            "priority.driver" => "0",
            "object.linger" => "false",
        };
        let node = self
            .pw
            .core
            .create_object::<pw::node::Node>("adapter", &props)
            .expect("create the null sink");
        assert!(
            self.pump_until(Duration::from_secs(5), || self.has_port(
                name,
                "monitor_FL",
                true
            ) && self.has_port(
                name,
                "playback_FL",
                false
            )),
            "{name} got no ports"
        );
        node
    }
}

/// Copies input to output and records MXCSR, like the engine's `process()` will.
struct Passthrough {
    mxcsr: Arc<AtomicU32>,
    cycles: Arc<AtomicU64>,
}

impl Dsp for Passthrough {
    fn process(&mut self, ports: &Ports<'_>, n: u32, _pos: &spa_io_position) {
        self.mxcsr.store(mxcsr(), Ordering::Relaxed);
        self.cycles.fetch_add(1, Ordering::Relaxed);
        // Two accesses per port, as the plan's per-block loop does (pre-work F2).
        for ch in 0..2 {
            let _ = ports.input(ch);
            if let Some(out) = ports.output(ch) {
                match ports.input(ch) {
                    Some(inp) => out[..n as usize].copy_from_slice(&inp[..n as usize]),
                    None => out[..n as usize].fill(0.0),
                }
            }
        }
    }
}

fn filter_props(name: &str, passive: bool) -> PropertiesBox {
    // §6.1: no node.latency and no node.always-process.
    properties! {
        "node.name" => name,
        "node.description" => name,
        "media.type" => "Audio",
        "media.category" => "Filter",
        "media.role" => "DSP",
        "node.autoconnect" => "false",
        "node.passive" => if passive { "true" } else { "false" },
        "freeseries.role" => "engine",
    }
}

const PORTS: [PortSpec<'static>; 4] = [
    PortSpec {
        dir: Dir::In,
        name: "in_FL",
        channel: "FL",
    },
    PortSpec {
        dir: Dir::In,
        name: "in_FR",
        channel: "FR",
    },
    PortSpec {
        dir: Dir::Out,
        name: "out_FL",
        channel: "FL",
    },
    PortSpec {
        dir: Dir::Out,
        name: "out_FR",
        channel: "FR",
    },
];

struct Rig {
    filter: Filter<Passthrough>,
    mxcsr: Arc<AtomicU32>,
    cycles: Arc<AtomicU64>,
}

fn make_filter(env: &Env, name: &str, passive: bool) -> Rig {
    let mxcsr = Arc::new(AtomicU32::new(0));
    let cycles = Arc::new(AtomicU64::new(0));
    let dsp = Passthrough {
        mxcsr: mxcsr.clone(),
        cycles: cycles.clone(),
    };
    let filter = Filter::new(
        &env.pw.core,
        name,
        filter_props(name, passive),
        &PORTS,
        dsp,
        None,
    )
    .expect("create the filter");
    assert!(
        env.pump_until(Duration::from_secs(5), || env
            .has_port(name, "in_FL", false)
            && env.has_port(name, "out_FR", true)),
        "the filter got no ports"
    );
    Rig {
        filter,
        mxcsr,
        cycles,
    }
}

fn chain_wants(src: &str, filter: &str, sink: &str) -> Vec<Want> {
    let mut w = Vec::new();
    for ch in ["FL", "FR"] {
        w.push(Want::new(
            src,
            &format!("monitor_{ch}"),
            filter,
            &format!("in_{ch}"),
        ));
        w.push(Want::new(
            filter,
            &format!("out_{ch}"),
            sink,
            &format!("playback_{ch}"),
        ));
    }
    w
}

fn pw_dump() -> Vec<Value> {
    let out = Command::new("pw-dump").output().expect("pw-dump");
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).expect("pw-dump JSON")
}

/// pw-dump prints booleans and numbers as JSON values: compare them as the strings PipeWire stores.
fn prop_str(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

fn node_prop(dump: &[Value], node_name: &str, key: &str) -> Option<String> {
    dump.iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Node")
        .find(|o| o["info"]["props"]["node.name"] == node_name)
        .and_then(|o| prop_str(&o["info"]["props"][key]))
}

/// `pw-link -l`: is `out` linked to `inp` (`node:port` each)?
fn pw_linked(out: &str, inp: &str) -> bool {
    let text = String::from_utf8(
        Command::new("pw-link")
            .arg("-l")
            .output()
            .expect("pw-link")
            .stdout,
    )
    .unwrap();
    let mut cur = "";
    for line in text.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("|->") {
            if cur == out && rest.trim() == inp {
                return true;
            }
        } else if !line.starts_with(' ') {
            cur = line.trim();
        }
    }
    false
}

fn count_passive_links() -> usize {
    pw_dump()
        .iter()
        .filter(|o| {
            o["type"] == "PipeWire:Interface:Link"
                && prop_str(&o["info"]["props"]["link.passive"]).as_deref() == Some("true")
        })
        .count()
}

fn fake_device(action: &str, name: &str) {
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/pw-sandbox/fake-device.sh");
    let st = Command::new(script)
        .args([action, name])
        .stdout(Stdio::null())
        .status()
        .expect("fake-device.sh");
    assert!(st.success(), "fake-device.sh {action} {name}");
}

fn sine_wav(path: &std::path::Path, hz: f32, rms_db: f32, secs: f32) {
    let rate = 48_000u32;
    let amp = 10f32.powf(rms_db / 20.0) * std::f32::consts::SQRT_2;
    let n = (secs * rate as f32) as usize;
    let mut data = Vec::with_capacity(n * 8);
    for i in 0..n {
        let v = amp * (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin();
        data.extend_from_slice(&v.to_le_bytes());
        data.extend_from_slice(&v.to_le_bytes());
    }
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&3u16.to_le_bytes());
    fmt.extend_from_slice(&2u16.to_le_bytes());
    fmt.extend_from_slice(&rate.to_le_bytes());
    fmt.extend_from_slice(&(rate * 8).to_le_bytes());
    fmt.extend_from_slice(&8u16.to_le_bytes());
    fmt.extend_from_slice(&32u16.to_le_bytes());
    let mut body = b"WAVE".to_vec();
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
    body.extend_from_slice(&fmt);
    body.extend_from_slice(b"fact");
    body.extend_from_slice(&4u32.to_le_bytes());
    body.extend_from_slice(&(n as u32).to_le_bytes());
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(data.len() as u32).to_le_bytes());
    body.extend_from_slice(&data);
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&(body.len() as u32).to_le_bytes());
    file.extend_from_slice(&body);
    std::fs::write(path, file).unwrap();
}

/// Per-channel RMS in dB over the active region (first to last sample above 1e-4), trimmed 0.25 s each end.
fn wav_rms_db(path: &std::path::Path) -> [f64; 2] {
    let b = std::fs::read(path).unwrap();
    assert_eq!(&b[..4], b"RIFF");
    let (mut pos, mut ch, mut data) = (12usize, 2usize, None);
    while pos + 8 <= b.len() {
        let size = u32::from_le_bytes(b[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let end = (pos + 8 + size).min(b.len());
        match &b[pos..pos + 4] {
            b"fmt " => ch = u16::from_le_bytes(b[pos + 10..pos + 12].try_into().unwrap()) as usize,
            b"data" => data = Some(&b[pos + 8..end]),
            _ => {}
        }
        pos = end + (size & 1);
    }
    let x: Vec<f32> = data
        .expect("no data chunk")
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    let frames = x.len() / ch;
    let active = |f: usize| (0..ch).any(|c| x[f * ch + c].abs() > 1e-4);
    let first = (0..frames)
        .find(|&f| active(f))
        .expect("the recording is silent");
    let last = (0..frames).rev().find(|&f| active(f)).unwrap();
    let skip = 12_000;
    assert!(
        last - first > 4 * skip,
        "the active region is too short ({} frames)",
        last - first
    );
    let mut out = [0f64; 2];
    for (c, o) in out.iter_mut().enumerate().take(ch.min(2)) {
        let (mut s, mut n) = (0f64, 0usize);
        for f in first + skip..last - skip {
            let v = x[f * ch + c] as f64;
            s += v * v;
            n += 1;
        }
        *o = 10.0 * (s / n as f64).log10();
    }
    out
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

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn passthrough_tone_one_client_ftz_daz() {
    let env = Env::new();
    let _src = env.null_sink("wp08.src");
    assert!(
        env.has_node("test.headphones"),
        "the sandbox has no test.headphones"
    );
    let rig = make_filter(&env, "wp08.filter", false);
    let set = env.links.add(
        chain_wants("wp08.src", "wp08.filter", "test.headphones"),
        None,
    );
    assert!(
        env.pump_until(Duration::from_secs(10), || set.all_ok()),
        "links did not negotiate:\n{}",
        set.describe()
    );
    assert_eq!(
        rig.filter.state(),
        State::Streaming,
        "the filter is not streaming"
    );
    // The filter is in the path: src -> filter -> headphones, per channel (a fallback of pw-cat to the
    // default sink would not show here).
    for ch in ["FL", "FR"] {
        assert!(
            env.pump_until(Duration::from_secs(5), || pw_linked(
                &format!("wp08.src:monitor_{ch}"),
                &format!("wp08.filter:in_{ch}")
            ) && pw_linked(
                &format!("wp08.filter:out_{ch}"),
                &format!("test.headphones:playback_{ch}")
            )),
            "the filter is not linked into the path on {ch}"
        );
    }

    // A 1 kHz tone at -20 dBFS RMS into the null sink; record test.headphones' monitor.
    let dir = sandbox();
    let tone = dir.join("wp08-tone.wav");
    let rec = dir.join("wp08-rec.wav");
    let _ = std::fs::remove_file(&rec);
    sine_wav(&tone, 1000.0, -20.0, 3.0);
    let recorder = spawn(
        Command::new("pw-record")
            .args([
                "--target",
                "test.headphones",
                "-P",
                "stream.capture.sink=true",
                "--format",
                "f32",
                "--rate",
                "48000",
                "--channels",
                "2",
            ])
            .arg(&rec),
    );
    env.pump(Duration::from_millis(600));
    let mut player = spawn(
        Command::new("pw-cat")
            .args(["-p", "--latency", "1024", "--target", "wp08.src"])
            .arg(&tone),
    );
    // The loop must keep running while the tone plays (link and port events), then wait for the player.
    let t0 = Instant::now();
    while player.try_wait().unwrap().is_none() && t0.elapsed() < Duration::from_secs(15) {
        env.pump(Duration::from_millis(50));
    }
    env.pump(Duration::from_millis(300));
    interrupt(recorder);
    let _ = player.kill();

    let inp = wav_rms_db(&tone);
    let out = wav_rms_db(&rec);
    println!("input  RMS dB: {inp:?}\noutput RMS dB: {out:?}");
    for c in 0..2 {
        assert!(
            (out[c] - inp[c]).abs() <= 0.01,
            "channel {c}: {} dB in, {} dB out",
            inp[c],
            out[c]
        );
    }

    // Exactly one Client for our pid (pw_filter_new on the shared core, never pw_filter_new_simple).
    let pid = std::process::id().to_string();
    let dump = pw_dump();
    let clients: Vec<_> = dump
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Client")
        .filter(|o| {
            o["info"]["props"]["pipewire.sec.pid"]
                .as_u64()
                .map(|p| p.to_string())
                .as_deref()
                == Some(pid.as_str())
        })
        .collect();
    assert_eq!(clients.len(), 1, "clients for pid {pid}: {}", clients.len());

    // MXCSR read inside process(): FTZ and DAZ set by the context's cpu.zero.denormals.
    let m = rig.mxcsr.load(Ordering::Relaxed);
    println!("mxcsr={m:#x} cycles={}", rig.cycles.load(Ordering::Relaxed));
    assert!(
        rig.cycles.load(Ordering::Relaxed) > 0,
        "process() never ran"
    );
    assert!(ftz_daz(m), "FTZ/DAZ not set inside process(): mxcsr={m:#x}");
    drop(set);

    // `invoke` runs on the data thread, and waits for it.
    let main = std::thread::current().id();
    let mut elsewhere = false;
    assert!(
        rig.filter.invoke(|d| elsewhere =
            std::thread::current().id() != main && d.cycles.load(Ordering::Relaxed) > 0)
    );
    assert!(elsewhere, "invoke ran on the main thread");

    // Dropping a filter does not fire its on_state callback (no spurious "lost" on a deliberate drop).
    let fired = Rc::new(Cell::new(0u32));
    let counter = fired.clone();
    let dsp = Passthrough {
        mxcsr: Arc::new(AtomicU32::new(0)),
        cycles: Arc::new(AtomicU64::new(0)),
    };
    let f2 = Filter::new(
        &env.pw.core,
        "wp08.cb",
        filter_props("wp08.cb", false),
        &PORTS,
        dsp,
        Some(Box::new(move |_, _| counter.set(counter.get() + 1))),
    )
    .unwrap();
    assert!(
        env.pump_until(Duration::from_secs(5), || fired.get() > 0),
        "on_state never fired"
    );
    let before = fired.get();
    drop(f2);
    assert_eq!(fired.get(), before, "on_state fired inside Drop");
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn links_follow_late_ports_and_drop() {
    let env = Env::new();
    let _src = env.null_sink("wp08.src");
    let wants = vec![
        Want::new("wp08.src", "monitor_FL", "wp08.late", "playback_FL"),
        Want::new("wp08.src", "monitor_FR", "wp08.late", "playback_FR"),
    ];
    let set = env.links.add(wants, None);
    env.pump(Duration::from_millis(800));
    assert_eq!(
        set.summary().0,
        0,
        "links were made before the target existed"
    );
    assert!(!pw_linked("wp08.src:monitor_FL", "wp08.late:playback_FL"));

    // The target appears late.
    let late = env.null_sink("wp08.late");
    assert!(
        env.pump_until(Duration::from_secs(5), || set.summary().0 == 2),
        "links not made after the port appeared:\n{}",
        set.describe()
    );
    assert!(
        env.pump_until(Duration::from_secs(5), || pw_linked(
            "wp08.src:monitor_FL",
            "wp08.late:playback_FL"
        ) && pw_linked(
            "wp08.src:monitor_FR",
            "wp08.late:playback_FR"
        )),
        "pw-link -l does not show the links"
    );
    assert_eq!(set.stats().created, 2);

    // The target disappears: our proxies go, nothing dangles, and nothing is made again.
    drop(late);
    assert!(
        env.pump_until(Duration::from_secs(5), || set.summary().0 == 0),
        "links kept after the port went:\n{}",
        set.describe()
    );
    env.pump(Duration::from_millis(500));
    // A going node is not a link someone else destroyed, and nothing is asked of ports already gone.
    assert_eq!(
        set.stats(),
        Stats {
            created: 2,
            dropped: 2,
            lost: 0
        },
        "owner drop:\n{}",
        set.describe()
    );
    assert!(
        env.errors.borrow().is_empty(),
        "server errors after the owner dropped the target: {:?}",
        env.errors.borrow()
    );
    assert!(!pw_linked("wp08.src:monitor_FL", "wp08.late:playback_FL"));

    // It comes back: made again. Then dropping the set removes the links.
    let _late = env.null_sink("wp08.late");
    assert!(
        env.pump_until(Duration::from_secs(5), || set.summary().0 == 2),
        "links not made after the port came back"
    );
    assert!(env.pump_until(Duration::from_secs(5), || pw_linked(
        "wp08.src:monitor_FL",
        "wp08.late:playback_FL"
    )));
    drop(set);
    assert!(
        env.pump_until(Duration::from_secs(5), || !pw_linked(
            "wp08.src:monitor_FL",
            "wp08.late:playback_FL"
        ) && !pw_linked(
            "wp08.src:monitor_FR",
            "wp08.late:playback_FR"
        )),
        "links stay after the set is dropped"
    );

    // The owning client dies (an unplug, fake-device.sh stop): the same, with the links removed first.
    fake_device("start", "wp08.dead");
    assert!(
        env.pump_until(Duration::from_secs(5), || env.has_port(
            "wp08.dead",
            "playback_FL",
            false
        ) && env.has_port(
            "wp08.dead",
            "playback_FR",
            false
        )),
        "wp08.dead got no ports"
    );
    let wants = vec![
        Want::new("wp08.src", "monitor_FL", "wp08.dead", "playback_FL"),
        Want::new("wp08.src", "monitor_FR", "wp08.dead", "playback_FR"),
    ];
    let set = env.links.add(wants, None);
    assert!(
        env.pump_until(Duration::from_secs(5), || set.all_ok()),
        "links to the fake device not negotiated:\n{}",
        set.describe()
    );
    fake_device("stop", "wp08.dead");
    assert!(
        env.pump_until(Duration::from_secs(5), || set.summary().0 == 0
            && !env.has_node("wp08.dead")),
        "links kept after the client died:\n{}",
        set.describe()
    );
    env.pump(Duration::from_millis(500));
    assert_eq!(
        set.stats(),
        Stats {
            created: 2,
            dropped: 2,
            lost: 0
        },
        "client death:\n{}",
        set.describe()
    );
    assert!(
        env.errors.borrow().is_empty(),
        "server errors after the owning client died: {:?}",
        env.errors.borrow()
    );
}

fn node_id_ready(env: &Env, id: u32) -> bool {
    id != u32::MAX
        && freeseriesd::pw::registry::lock(&env.pw.graph)
            .nodes
            .contains_key(&id)
}

/// Links of the pw-dump whose output or input node is `id`.
fn links_touching(id: u32) -> usize {
    pw_dump()
        .iter()
        .filter(|o| {
            o["type"] == "PipeWire:Interface:Link"
                && (o["info"]["output-node-id"] == id || o["info"]["input-node-id"] == id)
        })
        .count()
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn two_filters_with_one_name_each_get_their_own_links() {
    let env = Env::new();
    let _src = env.null_sink("wp08.src");
    // §6.3: the new session's filter exists while the old one still does, both named alike.
    let a = make_filter(&env, "wp08.dup", false);
    assert!(env.pump_until(Duration::from_secs(5), || node_id_ready(
        &env,
        a.filter.node_id()
    )));
    let a_id = a.filter.node_id();
    let wants = |id: u32| {
        let mut w = Vec::new();
        for ch in ["FL", "FR"] {
            w.push(Want::on_nodes(
                End::Name("wp08.src".into()),
                &format!("monitor_{ch}"),
                End::Id(id),
                &format!("in_{ch}"),
            ));
            w.push(Want::on_nodes(
                End::Id(id),
                &format!("out_{ch}"),
                End::Name("test.headphones".into()),
                &format!("playback_{ch}"),
            ));
        }
        w
    };
    let set_a = env.links.add(wants(a_id), None);
    assert!(
        env.pump_until(Duration::from_secs(10), || set_a.all_ok()),
        "{}",
        set_a.describe()
    );

    let b = make_filter(&env, "wp08.dup", false);
    assert!(env.pump_until(Duration::from_secs(5), || node_id_ready(
        &env,
        b.filter.node_id()
    )));
    let b_id = b.filter.node_id();
    assert_ne!(a_id, b_id);
    let set_b = env.links.add(wants(b_id), None);
    assert!(
        env.pump_until(Duration::from_secs(10), || set_b.all_ok()),
        "set B did not negotiate:\n{}\n{:?}",
        set_b.describe(),
        set_b.stats()
    );
    env.pump(Duration::from_millis(300));
    assert!(
        env.errors.borrow().is_empty(),
        "link-factory refused something: {:?}",
        env.errors.borrow()
    );
    assert_eq!(
        set_a.stats(),
        Stats {
            created: 4,
            dropped: 0,
            lost: 0
        }
    );
    assert_eq!(
        set_b.stats(),
        Stats {
            created: 4,
            dropped: 0,
            lost: 0
        }
    );
    assert_eq!(links_touching(a_id), 4, "A's links");
    assert_eq!(links_touching(b_id), 4, "B's links");

    // The old session goes: B is untouched.
    drop(set_a);
    drop(a);
    env.pump(Duration::from_millis(500));
    assert!(set_b.all_ok());
    assert_eq!(
        set_b.stats(),
        Stats {
            created: 4,
            dropped: 0,
            lost: 0
        }
    );
    assert_eq!(links_touching(b_id), 4);
    drop(set_b);
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn refused_link_is_reported_as_error() {
    let env = Env::new();
    let _src = env.null_sink("wp08.src");
    let _dst = env.null_sink("wp08.dst");
    // A real refusal: link the same pair through a second set while the first one's link exists (EEXIST).
    let wants = || {
        vec![Want::new(
            "wp08.src",
            "monitor_FL",
            "wp08.dst",
            "playback_FL",
        )]
    };
    let first = env.links.add(wants(), None);
    assert!(
        env.pump_until(Duration::from_secs(5), || first.all_ok()),
        "{}",
        first.describe()
    );
    let second = env.links.add(wants(), None);
    assert!(
        env.pump_until(Duration::from_secs(5), || second.any_error()),
        "the refusal never reached the set:\n{}",
        second.describe()
    );
    assert_eq!(second.status(0), Some(LinkStatus::Error));
    assert!(!first.any_error());
    drop(second);
    drop(first);
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn links_removed_by_others_come_back() {
    let env = Env::new();
    let _src = env.null_sink("wp08.src");
    let _dst = env.null_sink("wp08.dst");
    let wants = vec![
        Want::new("wp08.src", "monitor_FL", "wp08.dst", "playback_FL"),
        Want::new("wp08.src", "monitor_FR", "wp08.dst", "playback_FR"),
    ];
    let set = env.links.add(wants, None);
    assert!(env.pump_until(Duration::from_secs(5), || pw_linked(
        "wp08.src:monitor_FL",
        "wp08.dst:playback_FL"
    )));
    assert!(
        env.pump_until(Duration::from_secs(5), || set.all_ok()),
        "{}",
        set.describe()
    );

    // Someone else destroys one link (pw-link -d): ports are unchanged, the link must still come back.
    let st = Command::new("pw-link")
        .args(["-d", "wp08.src:monitor_FL", "wp08.dst:playback_FL"])
        .status()
        .unwrap();
    assert!(st.success());
    assert!(
        env.pump_until(Duration::from_secs(5), || set.stats().lost == 1),
        "the removal was not noticed:\n{}",
        set.describe()
    );
    assert!(
        env.pump_until(Duration::from_secs(5), || set.stats().created == 3
            && pw_linked("wp08.src:monitor_FL", "wp08.dst:playback_FL")),
        "the link did not come back:\n{}",
        set.describe()
    );
    assert!(pw_linked("wp08.src:monitor_FR", "wp08.dst:playback_FR"));
    // No duplicates: exactly the two links of ours exist between the two nodes.
    let text =
        String::from_utf8(Command::new("pw-link").arg("-l").output().unwrap().stdout).unwrap();
    assert_eq!(text.matches("|-> wp08.dst:playback_").count(), 2, "{text}");
    drop(set);
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn passive_toggle_is_visible_and_relink_applies_it() {
    let env = Env::new();
    let _src = env.null_sink("wp08.src");
    let rig = make_filter(&env, "wp08.filter", false);
    let set = env.links.add(
        chain_wants("wp08.src", "wp08.filter", "test.headphones"),
        None,
    );
    assert!(
        env.pump_until(Duration::from_secs(10), || set.all_ok()),
        "{}",
        set.describe()
    );
    assert_eq!(
        node_prop(&pw_dump(), "wp08.filter", "node.passive").as_deref(),
        Some("false")
    );
    assert_eq!(rig.filter.prop("node.passive").as_deref(), Some("false"));
    // None of the §6.1 "no" properties is set.
    let d = pw_dump();
    assert_eq!(node_prop(&d, "wp08.filter", "node.latency"), None);
    assert_eq!(node_prop(&d, "wp08.filter", "node.always-process"), None);

    assert!(rig.filter.set_passive(true) >= 0);
    assert!(
        env.pump_until(Duration::from_secs(5), || node_prop(
            &pw_dump(),
            "wp08.filter",
            "node.passive"
        )
        .as_deref()
            == Some("true")),
        "node.passive=true is not visible in pw-dump"
    );
    // The existing links keep their passivity until they are made again (C2).
    env.pump(Duration::from_millis(300));
    assert_eq!(
        count_passive_links(),
        0,
        "set_passive alone changed existing links"
    );
    let made_before = set.stats().created;
    set.relink();
    assert!(
        env.pump_until(Duration::from_secs(10), || set.all_ok()
            && set.stats().created == made_before + 4),
        "{}\n{:?}",
        set.describe(),
        set.stats()
    );
    let passive_links = count_passive_links();
    println!("links with link.passive=true after relink: {passive_links}");
    assert_eq!(
        passive_links, 4,
        "relink did not apply the passive property to the 4 links"
    );

    assert!(rig.filter.set_passive(false) >= 0);
    assert!(env.pump_until(Duration::from_secs(5), || {
        node_prop(&pw_dump(), "wp08.filter", "node.passive").as_deref() == Some("false")
    }));
    drop(set);
}

#[allow(dead_code)]
fn _link_set_is_not_send(_: &LinkSet) {}
