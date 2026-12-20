//! WP12 acceptance against the PipeWire sandbox: the mic path (`pw::mic`, `rpc::mic`).
//! Ignored by default; one test per sandbox:
//!
//! ```sh
//! for t in topology_idle_and_wake strength_zero_is_the_offline_voice rnnoise_lag_noise_and_no_rt_allocation \
//!          hold_at_unity_keeps_mute lost_source_retries_and_not_present hear_yourself_measurement_and_activity \
//!          external_link_removal_is_repaired daemon_rpc_roundtrip; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_mic -- --ignored --exact $t
//! done
//! ```
//!
//! The library pieces are used directly (`Pw`, `Links`, `MicPath`); the test plays the rest of the graph with
//! two RT `pw_filter`s on the daemon's own wrapper: a player that feeds a fixed signal into `test.mic` and a
//! SYNCHRONOUS recorder (pre-work mic correction 2: `pw-record` is async and adds a quantum to every
//! follower). Latency is measured in samples between channels of the recorder, which saw both in one cycle.
//! The sandbox machine is shared with other jobs: a recorder that misses a cycle costs 480 samples at most,
//! so the equality checks take a fraction of the samples, not all of them (correction 12), and the tests
//! run at quanta of 256 or more.
#![cfg(target_os = "linux")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use freeseries::engine::DeviceRole;
use freeseries::eq;
use freeseries::mic::{RNNOISE_RATE, Settings, Voice};
use freeseriesd::paths::Instance;
use freeseriesd::pw::filter::{Dir, Dsp, Filter, PortSpec, Ports};
use freeseriesd::pw::links::{LinkSet, Links, Want};
use freeseriesd::pw::mic::{MicError, MicPath, NOT_PRESENT, Route};
use freeseriesd::pw::{Event, Pw, nodes};
use pipewire as pw;
use pw::loop_::Timeout;
use pw::spa::sys::spa_io_position;
use serde_json::{Value, json};

// ---- an allocator that counts what the data thread does ----------------------------------------------

struct Counting;
/// The data-loop thread's tid once known (0 = not counting).
static RT_TID: AtomicI32 = AtomicI32::new(0);
static RT_ALLOCS: AtomicU64 = AtomicU64::new(0);
static RT_FREES: AtomicU64 = AtomicU64::new(0);

fn on_rt() -> bool {
    let t = RT_TID.load(Ordering::Relaxed);
    // SAFETY: gettid has no arguments and cannot fail.
    t != 0 && unsafe { libc::syscall(libc::SYS_gettid) } as i32 == t
}

// SAFETY: forwards to the system allocator, only counting.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if on_rt() {
            RT_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if on_rt() {
            RT_FREES.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        if on_rt() {
            RT_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.realloc(p, l, n) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// A log that remembers what was said, for "logs once".
struct Said;
static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
impl log::Log for Said {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }
    fn log(&self, r: &log::Record) {
        SAID.lock().unwrap().push(format!("{}", r.args()));
    }
    fn flush(&self) {}
}

// ---- the sandbox -------------------------------------------------------------------------------------

fn sandbox() -> PathBuf {
    let dir = std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh");
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    assert!(
        !run.starts_with("/run/user"),
        "refusing to run against the live session"
    );
    PathBuf::from(dir)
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
    serde_json::from_str(&run("pw-dump", &[])).unwrap()
}

fn node_obj(all: &[Value], name: &str) -> Option<Value> {
    all.iter()
        .find(|o| o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name)
        .cloned()
}

fn node_state(name: &str) -> String {
    node_obj(&dump(), name).map_or("absent".into(), |n| {
        n["info"]["state"].as_str().unwrap_or("?").to_string()
    })
}

fn node_id(name: &str) -> String {
    node_obj(&dump(), name).unwrap_or_else(|| panic!("no node {name}"))["id"].to_string()
}

/// The `direction:name` of every port of a node, sorted.
fn port_list(all: &[Value], id: u64) -> Vec<String> {
    let mut v: Vec<String> = all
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
    v.sort();
    v
}

/// Is `out_node:out_port -> in_node:in_port` a link in the server?
fn linked(out: &str, inp: &str) -> bool {
    let (a, b) = (out.split_once(':').unwrap(), inp.split_once(':').unwrap());
    let all = dump();
    let port = |node: &str, port: &str, dir: &str| -> Option<u64> {
        let id = node_obj(&all, node)?["id"].as_u64()?;
        all.iter()
            .find(|o| {
                o["type"] == "PipeWire:Interface:Port"
                    && o["info"]["props"]["node.id"] == id
                    && o["info"]["props"]["port.name"] == port
                    && o["info"]["direction"] == dir
            })
            .and_then(|o| o["id"].as_u64())
    };
    let (Some(o), Some(i)) = (port(a.0, a.1, "output"), port(b.0, b.1, "input")) else {
        return false;
    };
    all.iter().any(|l| {
        l["type"] == "PipeWire:Interface:Link"
            && l["info"]["output-port-id"] == o
            && l["info"]["input-port-id"] == i
    })
}

fn data_loop_tid() -> Option<i32> {
    for e in std::fs::read_dir("/proc/self/task").ok()?.flatten() {
        if std::fs::read_to_string(e.path().join("comm")).is_ok_and(|c| c.trim() == "data-loop.0") {
            return e.file_name().to_str()?.parse().ok();
        }
    }
    None
}

/// Voluntary and involuntary context switches of a thread of this process.
fn switches(tid: i32) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/self/task/{tid}/status")).unwrap();
    s.lines()
        .filter(|l| l.contains("ctxt_switches"))
        .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
        .sum()
}

// ---- the test's own RT filters -----------------------------------------------------------------------

/// Plays a fixed signal in a loop. No allocation in `process`.
struct Player {
    buf: Vec<f32>,
    at: usize,
}

impl Dsp for Player {
    fn process(&mut self, ports: &Ports<'_>, n: u32, _pos: &spa_io_position) {
        if let Some(out) = ports.output(0) {
            for o in out[..n as usize].iter_mut() {
                *o = self.buf[self.at];
                self.at = if self.at + 1 == self.buf.len() {
                    0
                } else {
                    self.at + 1
                };
            }
        }
    }
}

/// Records its inputs into preallocated per-channel buffers.
struct Recorder {
    chans: Vec<Vec<f32>>,
    cycles: u64,
}

impl Dsp for Recorder {
    fn process(&mut self, ports: &Ports<'_>, n: u32, _pos: &spa_io_position) {
        self.cycles += 1;
        for (c, buf) in self.chans.iter_mut().enumerate() {
            if buf.len() + n as usize > buf.capacity() {
                continue;
            }
            match ports.input(c) {
                Some(i) => buf.extend_from_slice(&i[..n as usize]),
                None => buf.resize(buf.len() + n as usize, 0.0),
            }
        }
    }
}

struct Env {
    ml: &'static pw::main_loop::MainLoopRc,
    pw: Pw,
    links: Rc<Links>,
    mic: Rc<MicPath>,
    /// The test's own proxy of `freeseries-dev.mic`.
    mic_node: RefCell<Option<pw::node::Node>>,
    errors: Rc<RefCell<Vec<String>>>,
}

impl Env {
    /// Connects, starts the mic path, creates `freeseries-dev.mic` (WP07 would).
    fn new(with_mic_node: bool) -> Env {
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
        let mic = MicPath::new(&pw, links.clone(), Instance::Dev);
        let env = Env {
            ml,
            pw,
            links,
            mic,
            mic_node: RefCell::new(None),
            errors,
        };
        assert!(
            env.pump_until(Duration::from_secs(10), || synced.get()),
            "no start-up sync"
        );
        if with_mic_node {
            env.create_mic_node();
        }
        env
    }

    fn create_mic_node(&self) {
        let props = nodes::node_props(Instance::Dev, DeviceRole::Mic).unwrap();
        let node: pw::node::Node = self
            .pw
            .core
            .create_object("adapter", &props)
            .expect("create freeseries-dev.mic");
        *self.mic_node.borrow_mut() = Some(node);
        assert!(
            self.pump_until(Duration::from_secs(5), || self.has_port(
                "freeseries-dev.mic",
                "input_MONO",
                false
            ) && self.has_port(
                "freeseries-dev.mic",
                "capture_MONO",
                true
            )),
            "freeseries-dev.mic got no ports"
        );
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

    fn has_port(&self, node: &str, port: &str, out: bool) -> bool {
        freeseriesd::pw::registry::lock(&self.pw.graph)
            .find_port(node, port, out)
            .is_some()
    }

    fn quantum(&self, q: u32) {
        run(
            "pw-metadata",
            &["-n", "settings", "0", "clock.force-quantum", &q.to_string()],
        );
        self.pump(Duration::from_millis(400));
    }

    /// A player feeding `signal` into `test.mic:input_MONO`.
    fn player(&self, signal: Vec<f32>) -> (Filter<Player>, LinkSet) {
        let props = pw::properties::properties! { "node.name" => "fs.test.player", "media.type" => "Audio", "media.category" => "Filter", "media.role" => "DSP", "node.autoconnect" => "false" };
        let f = Filter::new(
            &self.pw.core,
            "fs.test.player",
            props,
            &[PortSpec {
                dir: Dir::Out,
                name: "out_MONO",
                channel: "MONO",
            }],
            Player { buf: signal, at: 0 },
            None,
        )
        .unwrap();
        assert!(self.pump_until(Duration::from_secs(5), || self.has_port(
            "fs.test.player",
            "out_MONO",
            true
        )));
        let set = self.links.add(
            vec![Want::new(
                "fs.test.player",
                "out_MONO",
                "test.mic",
                "input_MONO",
            )],
            None,
        );
        assert!(
            self.pump_until(Duration::from_secs(5), || set.all_ok()),
            "player link: {}",
            set.describe()
        );
        (f, set)
    }

    /// A synchronous recorder of `secs` seconds with `n` inputs, linked from the given `node:port`s.
    fn recorder(&self, sources: &[(&str, &str)], secs: usize) -> (Filter<Recorder>, LinkSet) {
        let n = sources.len();
        let props = pw::properties::properties! { "node.name" => "fs.test.rec", "media.type" => "Audio", "media.category" => "Filter", "media.role" => "DSP", "node.autoconnect" => "false" };
        let names: Vec<String> = (0..n).map(|i| format!("in_{i}")).collect();
        let ports: Vec<PortSpec> = names
            .iter()
            .map(|p| PortSpec {
                dir: Dir::In,
                name: p,
                channel: "MONO",
            })
            .collect();
        let rec = Recorder {
            chans: (0..n)
                .map(|_| Vec::with_capacity(secs * 48_000 + 8192))
                .collect(),
            cycles: 0,
        };
        let f = Filter::new(&self.pw.core, "fs.test.rec", props, &ports, rec, None).unwrap();
        assert!(self.pump_until(Duration::from_secs(5), || self.has_port(
            "fs.test.rec",
            "in_0",
            false
        )));
        let wants = sources
            .iter()
            .enumerate()
            .map(|(i, (node, port))| Want::new(node, port, "fs.test.rec", &names[i]))
            .collect();
        let set = self.links.add(wants, None);
        assert!(
            self.pump_until(Duration::from_secs(5), || set.all_ok()),
            "recorder links: {}",
            set.describe()
        );
        (f, set)
    }

    /// Records for `secs` and returns the channels.
    fn record(&self, f: &Filter<Recorder>, secs: f64) -> Vec<Vec<f32>> {
        self.pump(Duration::from_secs_f64(secs));
        // `out` has its room already: nothing is allocated on the data thread.
        let mut out = Vec::with_capacity(8);
        assert!(f.invoke(|r| out.extend(r.chans.iter_mut().map(std::mem::take))));
        out
    }

    fn open(&self, from: &str, monitor: Option<&str>) -> Result<(), MicError> {
        self.mic.set_route(Some(Route {
            from: format!("pw:{from}"),
            monitor: monitor.map(|m| format!("pw:{m}")),
        }))
    }

    /// Waits until the voice's links are all negotiated.
    fn wait_chain(&self) {
        assert!(
            self.pump_until(Duration::from_secs(8), || self
                .mic
                .link_summary()
                .is_some_and(|(_, ok, want)| ok == want && want >= 2)),
            "the voice chain did not come up: {:?}",
            self.mic.link_summary()
        );
    }
}

/// Fresh recording buffers for `secs` seconds, in as many channels as the recorder has.
fn reset(rec: &Filter<Recorder>, secs: usize) {
    assert!(rec.invoke(|r| {
        let n = r.chans.len();
        r.chans = (0..n)
            .map(|_| Vec::with_capacity(secs * 48_000 + 8192))
            .collect();
    }));
}

// ---- signals and analysis ----------------------------------------------------------------------------

/// The pre-work's "voice": 0.5 s of a 210 Hz harmonic burst, 0.5 s pause, noise at -45 dBFS all through.
/// `secs` is a whole number so that the player's loop has no seam.
fn voice_signal(secs: usize) -> Vec<f32> {
    let mut seed = 0x1234_5678u32;
    let mut white = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed as f32 / u32::MAX as f32 - 0.5) * 2.0 * 3f32.sqrt()
    };
    (0..secs * 48_000)
        .map(|i| {
            let t = i as f32 / 48_000.0;
            let on = (i / 24_000) % 2 == 1;
            let v = if on {
                (1..8)
                    .map(|h| (2.0 * std::f32::consts::PI * 210.0 * h as f32 * t).sin() / h as f32)
                    .sum::<f32>()
                    * 0.12
            } else {
                0.0
            };
            v + white() * 10f32.powf(-45.0 / 20.0)
        })
        .collect()
}

fn rms(x: &[f32]) -> f64 {
    (x.iter().map(|&v| (v as f64) * (v as f64)).sum::<f64>() / x.len().max(1) as f64).sqrt()
}

fn db(x: f64) -> f64 {
    20.0 * x.max(1e-12).log10()
}

fn first_active(x: &[f32]) -> usize {
    x.iter().position(|v| v.abs() > 1e-6).unwrap_or(0)
}

/// The lag in 0..2048 that maximises the cross-correlation of y (later) against x.
fn best_lag(x: &[f32], y: &[f32], start: usize, len: usize) -> usize {
    (0..2048usize)
        .map(|lag| {
            (
                lag,
                (start..start + len)
                    .map(|i| x[i] as f64 * y[i + lag] as f64)
                    .sum::<f64>(),
            )
        })
        .max_by(|p, q| p.1.total_cmp(&q.1))
        .unwrap()
        .0
}

/// How many of `x[i]` and `y[i + lag]`, i in from..to, are bit-identical.
fn same_bits(x: &[f32], y: &[f32], lag: usize, from: usize, to: usize) -> (usize, usize) {
    let n = to - from;
    (
        (from..to)
            .filter(|&i| x[i].to_bits() == y[i + lag].to_bits())
            .count(),
        n,
    )
}

/// RMS in voiced blocks and in pauses (400 ms of silence before), input against output `lag` later.
fn segments(x: &[f32], y: &[f32], lag: usize) -> (f64, f64, f64, f64) {
    let b = 480usize;
    let start = first_active(x) + 48_000;
    let nb = (x.len().min(y.len()).saturating_sub(lag) - start) / b;
    let voiced: Vec<bool> = (0..nb)
        .map(|k| rms(&x[start + k * b..start + (k + 1) * b]) > 0.01)
        .collect();
    let (mut on_x, mut on_y, mut off_x, mut off_y) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for k in 40..nb.saturating_sub(2) {
        let (bx, by) = (
            &x[start + k * b..start + (k + 1) * b],
            &y[start + k * b + lag..start + (k + 1) * b + lag],
        );
        if voiced[k] && voiced[k - 1] && voiced[k + 1] {
            on_x.extend_from_slice(bx);
            on_y.extend_from_slice(by);
        } else if !voiced[k - 40..=k + 2].iter().any(|&v| v) {
            off_x.extend_from_slice(bx);
            off_y.extend_from_slice(by);
        }
    }
    (
        db(rms(&on_x)),
        db(rms(&on_y)),
        db(rms(&off_x)),
        db(rms(&off_y)),
    )
}

/// The Props pod `wpctl` would write: `channelVolumes` (mono) and `mute`.
fn set_props(node: &pw::node::Node, volume: Option<f32>, mute: Option<bool>) {
    use libspa::pod::serialize::PodSerializer;
    use libspa::pod::{Object, Property, Value as V, ValueArray};
    let mut list = Vec::new();
    if let Some(v) = volume {
        list.push(Property::new(
            libspa_sys::SPA_PROP_channelVolumes,
            V::ValueArray(ValueArray::Float(vec![v])),
        ));
    }
    if let Some(m) = mute {
        list.push(Property::new(libspa_sys::SPA_PROP_mute, V::Bool(m)));
    }
    let object = V::Object(Object {
        type_: libspa_sys::SPA_TYPE_OBJECT_Props,
        id: libspa_sys::SPA_PARAM_Props,
        properties: list,
    });
    let bytes = PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &object)
        .unwrap()
        .0
        .into_inner();
    node.set_param(
        pw::spa::param::ParamType::Props,
        0,
        libspa::pod::Pod::from_bytes(&bytes).unwrap(),
    );
}

/// `mic::Voice` run offline over `x` in blocks of 1024.
fn offline(x: &[f32], settings: &Settings, rate: u32, denoiser: bool) -> Vec<f32> {
    let mut v = Voice::new(settings, rate, denoiser.then(make_denoiser));
    v.update(settings);
    let mut out = vec![0f32; x.len()];
    for (i, o) in x.chunks(1024).zip(out.chunks_mut(1024)) {
        v.process(settings, Some(i), o);
    }
    out
}

type Denoise = <freeseries::mic::Denoiser as std::ops::Deref>::Target;

fn make_denoiser() -> freeseries::mic::Denoiser {
    Denoise::new()
}

// ---- the tests ---------------------------------------------------------------------------------------

#[test]
#[ignore]
fn topology_idle_and_wake() {
    let env = Env::new(true);
    // The voice is not open yet: the mic node exists and idles.
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    assert!(
        !env.mic.has_denoiser(),
        "the daemon's mic starts at strength 0: no RNNoise state until the UI asks"
    );
    env.pump(Duration::from_millis(500));
    let all = dump();
    // A. Properties and ports.
    let mic = node_obj(&all, "freeseries-dev.mic").unwrap();
    let p = &mic["info"]["props"];
    assert_eq!(p["media.class"], "Audio/Source/Virtual");
    assert_eq!(
        (
            p["monitor.channel-volumes"].clone(),
            p["priority.driver"].clone(),
            p["priority.session"].clone(),
            p["object.linger"].clone()
        ),
        (json!(true), json!(0), json!(0), json!(false)),
        "{p}"
    );
    assert_eq!(
        (p["node.description"].clone(), p["freeseries.role"].clone()),
        (json!("FreeSeries Mic (dev)"), json!("mic"))
    );
    assert_eq!(
        port_list(&all, mic["id"].as_u64().unwrap()),
        ["input:input_MONO", "output:capture_MONO"]
    );
    let voice = node_obj(&all, "freeseries-dev.voice").expect("the voice filter exists");
    let vp = &voice["info"]["props"];
    assert_eq!(
        port_list(&all, voice["id"].as_u64().unwrap()),
        ["input:in_MONO", "output:out_MONO"]
    );
    assert_eq!(vp["node.passive"], json!(true), "{vp}");
    assert!(
        vp.get("node.latency").is_none() && vp.get("node.always-process").is_none(),
        "D8: {vp}"
    );
    let me = std::process::id() as u64;
    let clients = all
        .iter()
        .filter(|o| {
            o["type"] == "PipeWire:Interface:Client"
                && o["info"]["props"]["pipewire.sec.pid"].as_u64() == Some(me)
        })
        .count();
    assert_eq!(
        clients, 1,
        "one client for this process, with the voice filter, the mic node and every link"
    );
    assert!(
        linked("test.mic:capture_MONO", "freeseries-dev.voice:in_MONO")
            && linked(
                "freeseries-dev.voice:out_MONO",
                "freeseries-dev.mic:input_MONO"
            )
    );
    for l in all
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Link")
    {
        if l["info"]["props"]["link.input.node"] == voice["id"]
            || l["info"]["props"]["link.output.node"] == voice["id"]
        {
            assert_eq!(l["info"]["props"]["object.linger"], json!(false), "{l}");
        }
    }
    let tid = data_loop_tid().expect("the data loop runs");

    // B. Idle: nothing records FreeSeries Mic. Nothing runs, and the data thread sleeps.
    let before = switches(tid);
    env.pump(Duration::from_secs(3));
    let (a, b, c) = (
        node_state("test.mic"),
        node_state("freeseries-dev.voice"),
        node_state("freeseries-dev.mic"),
    );
    assert!(
        a != "running" && b != "running" && c != "running",
        "idle chain: test.mic={a} voice={b} mic={c}"
    );
    let ctx = switches(tid) - before;
    assert_eq!(ctx, 0, "data-loop.0 context switches over 3 s idle");
    assert_eq!(
        env.mic.stats().unwrap().cycles.load(Ordering::Relaxed),
        0,
        "the voice's process() ran with no consumer"
    );

    // C. A recorder on FreeSeries Mic (plus a source) wakes the chain, and it idles again afterwards.
    let (player, _pl) = env.player(voice_signal(2));
    let (rec, rs) = env.recorder(&[("freeseries-dev.mic", "capture_MONO")], 4);
    env.pump(Duration::from_millis(1500));
    let (a, b, c) = (
        node_state("test.mic"),
        node_state("freeseries-dev.voice"),
        node_state("freeseries-dev.mic"),
    );
    assert!(
        a == "running" && b == "running" && c == "running",
        "recording: test.mic={a} voice={b} mic={c}"
    );
    let got = env.record(&rec, 1.0).remove(0);
    assert!(
        rms(&got) > 1e-4,
        "the recorder hears the voice: {}",
        db(rms(&got))
    );
    assert!(env.mic.stats().unwrap().cycles.load(Ordering::Relaxed) > 100);
    drop(rs);
    drop(rec);
    drop(player);
    env.pump(Duration::from_secs(3));
    let b = node_state("freeseries-dev.voice");
    assert_ne!(
        b, "running",
        "the voice idles again after the recorder left"
    );
    assert!(
        env.errors.borrow().is_empty(),
        "server errors: {:?}",
        env.errors.borrow()
    );
}

#[test]
#[ignore]
fn strength_zero_is_the_offline_voice() {
    let env = Env::new(true);
    assert!(env.open("test.mic", None).is_ok());
    env.mic.set_strength(0.0);
    env.wait_chain();
    assert!(
        !env.mic.has_denoiser(),
        "no RNNoise state while the strength is 0"
    );
    // A 1 kHz tone at -12 dBFS plus the voice signal's noise: any signal does for an identity path.
    let signal = voice_signal(2);
    let (player, _pl) = env.player(signal);
    let (rec, _rs) = env.recorder(
        &[
            ("test.mic", "capture_MONO"),
            ("freeseries-dev.mic", "capture_MONO"),
        ],
        8,
    );
    let mut worst = (0usize, 0usize);
    for q in [256u32, 1024] {
        env.quantum(q);
        env.pump(Duration::from_millis(500));
        reset(&rec, 4);
        let c = env.record(&rec, 3.0);
        let (x, y) = (&c[0], &c[1]);
        let start = first_active(x).max(first_active(y)) + 24_000;
        let lag = best_lag(x, y, start, 96_000);
        let (same, n) = same_bits(x, y, 480, start, x.len() - 480);
        eprintln!("q={q}: lag {lag}, {same} of {n} samples bit-identical at 480");
        assert_eq!(
            lag, 480,
            "added latency at quantum {q}: exactly the FIFO's 480 samples"
        );
        assert!(
            same * 100 >= n * 97,
            "q={q}: strength 0 must be the raw mic 480 samples later: {same} of {n} (a recorder that missed cycles costs 480 each)"
        );
        worst = (worst.0.max(n - same), n);
    }
    eprintln!("worst case differing samples: {worst:?}");

    // Gain +6 dB and a two-band EQ at strength 0: equals mic::Voice run offline on the captured input.
    env.quantum(256);
    env.mic.set_volume_db(6.0);
    env.mic.settings().eq.set(eq::parse("Preamp: -2 dB\nFilter 1: ON PK Fc 1000 Hz Gain 6 dB Q 1.0\nFilter 2: ON HSC Fc 6000 Hz Gain -3 dB Q 0.7\n"));
    env.pump(Duration::from_millis(500));
    reset(&rec, 5);
    let c = env.record(&rec, 4.0);
    let (x, y) = (&c[0], &c[1]);
    let off_settings = Settings::default();
    off_settings.set_strength(0.0);
    off_settings.set_volume_db(6.0);
    off_settings.eq.set(eq::parse("Preamp: -2 dB\nFilter 1: ON PK Fc 1000 Hz Gain 6 dB Q 1.0\nFilter 2: ON HSC Fc 6000 Hz Gain -3 dB Q 0.7\n"));
    let start = first_active(x).max(first_active(y));
    let o = offline(&x[start..], &off_settings, RNNOISE_RATE, false);
    let y = &y[start..];
    let from = o.len() / 2;
    let lag = best_lag(&o, y, from, 48_000);
    let close = (from..o.len() - lag)
        .filter(|&i| (o[i] - y[i + lag]).abs() < 1e-5)
        .count();
    let n = o.len() - lag - from;
    eprintln!("gain+EQ: graph lag {lag} beyond Voice's own 480, {close} of {n} within 1e-5");
    assert_eq!(lag, 0, "the online voice and the offline Voice line up");
    assert!(
        close * 100 >= n * 90,
        "online equals offline Voice: {close} of {n}"
    );
    env.quantum(0);
    drop(player);
}

#[test]
#[ignore]
fn rnnoise_lag_noise_and_no_rt_allocation() {
    let tid = {
        // The data loop exists only once a filter is connected; the Env creates it with the first one.
        None::<i32>
    };
    let _ = tid;
    let env = Env::new(true);
    env.mic.set_strength(1.0); // before the session: the state is created with it
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    assert!(env.mic.has_denoiser(), "RNNoise state at strength 1");
    let tid = data_loop_tid().expect("the data loop runs");
    RT_ALLOCS.store(0, Ordering::Relaxed);
    RT_FREES.store(0, Ordering::Relaxed);
    RT_TID.store(tid, Ordering::Relaxed);

    let (player, _pl) = env.player(voice_signal(2));
    let (rec, _rs) = env.recorder(
        &[
            ("test.mic", "capture_MONO"),
            ("freeseries-dev.mic", "capture_MONO"),
        ],
        14,
    );
    env.quantum(1024);
    env.pump(Duration::from_millis(300));
    let c = env.record(&rec, 10.0);
    let (x, y) = (&c[0], &c[1]);
    let start = first_active(x).max(first_active(y)) + 48_000;
    let lag = best_lag(x, y, start, 96_000);
    eprintln!("strength 1: lag {lag} samples");
    assert!(
        (956..=964).contains(&lag),
        "RNNoise 480 +/-4 on top of the FIFO's 480: {lag}"
    );
    assert!(lag <= 1024 + 960, "latency <= quantum + 960");
    let (von, vout, poff, pout) = segments(x, y, lag);
    eprintln!("voice {von:.1} -> {vout:.1} dBFS; pauses {poff:.1} -> {pout:.1} dBFS");
    assert!(
        pout < poff - 6.0,
        "noise is reduced at strength 1: {poff:.1} -> {pout:.1} dBFS"
    );
    assert!(
        vout > von - 6.0,
        "the voice stays: {von:.1} -> {vout:.1} dBFS"
    );
    let allocs = RT_ALLOCS.load(Ordering::Relaxed);
    let frees = RT_FREES.load(Ordering::Relaxed);
    assert_eq!(
        (allocs, frees),
        (0, 0),
        "the data thread allocated {allocs} and freed {frees} times over the run (strength 1, quanta 1024)"
    );

    // Strength changes while it runs: still nothing on the data thread, and the state follows the strength.
    for q in [256u32, 128] {
        env.quantum(q);
        for s in [0.4f32, 0.0, 1.0, 0.0] {
            env.mic.set_strength(s);
            assert_eq!(
                env.mic.has_denoiser(),
                s > 0.0,
                "RNNoise state exists exactly while strength > 0 (strength {s})"
            );
            env.pump(Duration::from_millis(250));
        }
    }
    env.quantum(0);
    assert_eq!(
        (
            RT_ALLOCS.load(Ordering::Relaxed),
            RT_FREES.load(Ordering::Relaxed)
        ),
        (0, 0),
        "no allocation while strength and quantum change"
    );
    // And with the voice at strength 0 from the start.
    env.mic.set_strength(0.0);
    env.open("test.mic", None).unwrap();
    env.wait_chain();
    assert!(
        !env.mic.has_denoiser(),
        "a session opened at strength 0 holds no RNNoise state"
    );
    RT_TID.store(0, Ordering::Relaxed);
    drop(player);
}

#[test]
#[ignore]
fn warm_up_is_what_keeps_the_first_frame_from_allocating() {
    // The negative control: with the warm-up skipped, the first RNNoise frame on the data thread allocates.
    let env = Env::new(true);
    env.mic.set_strength(1.0);
    freeseriesd::pw::mic::SKIP_WARM_UP.store(true, Ordering::Relaxed);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    let tid = data_loop_tid().expect("the data loop runs");
    RT_ALLOCS.store(0, Ordering::Relaxed);
    RT_TID.store(tid, Ordering::Relaxed);
    let (player, _pl) = env.player(voice_signal(2));
    let (rec, _rs) = env.recorder(&[("freeseries-dev.mic", "capture_MONO")], 4);
    let _ = env.record(&rec, 1.5);
    let n = RT_ALLOCS.load(Ordering::Relaxed);
    RT_TID.store(0, Ordering::Relaxed);
    assert!(
        n > 0,
        "without the warm-up the first RNNoise frame allocates on the data thread (counted {n})"
    );
    eprintln!("negative control: {n} allocations without the warm-up");
    drop(player);
}

#[test]
#[ignore]
fn hold_at_unity_keeps_mute() {
    log::set_logger(&Said).unwrap();
    log::set_max_level(log::LevelFilter::Info);
    let env = Env::new(true);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    // Watch the node's Props from the test's side, with timestamps.
    type Seen = Rc<RefCell<Vec<(Instant, f32, Option<bool>)>>>;
    let events: Seen = Rc::default();
    let node = env.mic_node.borrow();
    let node = node.as_ref().unwrap();
    let _l = node
        .add_listener_local()
        .param({
            let events = events.clone();
            move |_s, id, _i, _n, pod| {
                if id != pw::spa::param::ParamType::Props {
                    return;
                }
                if let Some(u) = pod.and_then(|p| freeseriesd::pw::props::parse(p.as_bytes())) {
                    events.borrow_mut().push((
                        Instant::now(),
                        u.channel_volume.unwrap_or(f32::NAN),
                        u.mute,
                    ));
                }
            }
        })
        .register();
    node.subscribe_params(&[pw::spa::param::ParamType::Props]);
    env.pump(Duration::from_millis(300));
    let set = |vol: Option<f32>, mute: Option<bool>| {
        set_props(node, vol, mute);
    };
    events.borrow_mut().clear();
    let t0 = Instant::now();
    set(Some(0.3), None);
    assert!(
        env.pump_until(Duration::from_secs(2), || events
            .borrow()
            .iter()
            .any(|e| e.1 == 0.3)
            && events
                .borrow()
                .iter()
                .any(|e| (e.1 - 1.0).abs() < 1e-6 && e.0 > t0)),
        "volume was not put back: {:?}",
        events.borrow().iter().map(|e| e.1).collect::<Vec<_>>()
    );
    let ev = events.borrow();
    let low = ev.iter().find(|e| e.1 == 0.3).unwrap().0;
    let back = ev
        .iter()
        .find(|e| (e.1 - 1.0).abs() < 1e-6 && e.0 > low)
        .unwrap()
        .0;
    let took = back.duration_since(low);
    eprintln!("0.3 seen, 1.0 back after {took:?}");
    let since_set = back.duration_since(t0);
    eprintln!("set at t0, 1.0 back {since_set:?} later");
    assert!(
        since_set < Duration::from_millis(100),
        "hold at unity within 100 ms of the change: {since_set:?}"
    );
    drop(ev);
    // Mute is the user's: muted + lowered volume comes back to 1.0 and stays muted.
    set(Some(0.5), Some(true));
    env.pump(Duration::from_millis(500));
    let last = events
        .borrow()
        .iter()
        .rev()
        .find(|e| !e.1.is_nan())
        .copied()
        .unwrap();
    assert!(
        (last.1 - 1.0).abs() < 1e-6,
        "volume back at 1.0: {}",
        last.1
    );
    let all = dump();
    let mic = node_obj(&all, "freeseries-dev.mic").unwrap();
    let props = mic["info"]["params"]["Props"][0].clone();
    assert_eq!(props["mute"], json!(true), "mute stays: {props}");
    // wpctl, as KDE's volume keys would: the slider goes back to 100 %.
    let id = node_id("freeseries-dev.mic");
    run("wpctl", &["set-volume", &id, "0.4"]);
    let ok = env.pump_until(Duration::from_secs(2), || {
        let v = run("wpctl", &["get-volume", &id]);
        v.contains("1.00")
    });
    assert!(
        ok,
        "wpctl get-volume after set-volume 0.4: {}",
        run("wpctl", &["get-volume", &id])
    );
    run("wpctl", &["set-mute", &id, "0"]);
    let held = SAID
        .lock()
        .unwrap()
        .iter()
        .filter(|m| m.contains("held at 100"))
        .count();
    assert_eq!(held, 1, "logged once, said: {:?}", SAID.lock().unwrap());
}

#[test]
#[ignore]
fn lost_source_retries_and_not_present() {
    let env = Env::new(true);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    assert_eq!(env.mic.snapshot(), (true, None));
    // The source disappears: on_lost within 1 s.
    let id = node_id("test.mic");
    let t0 = Instant::now();
    run("pw-cli", &["destroy", &id]);
    assert!(
        env.pump_until(Duration::from_secs(1), || !env.mic.snapshot().0),
        "on_lost did not close the path within 1 s"
    );
    eprintln!("closed {:?} after the source went", t0.elapsed());
    assert_eq!(env.mic.snapshot(), (false, Some(NOT_PRESENT.to_string())));
    assert_eq!(
        node_state("freeseries-dev.voice"),
        "absent",
        "the voice filter is gone with the session"
    );
    // set_mic with the source absent says NotPresent, keeps the route and does not retry on a timer.
    assert_eq!(env.open("test.mic", None), Err(MicError::NotPresent));
    let n0 = env.mic.open_attempts();
    env.pump(Duration::from_millis(4600));
    let tried = env.mic.open_attempts() - n0;
    assert!(
        tried <= 1,
        "no timed retry for an absent source: {tried} attempts in 4.6 s"
    );
    assert!(env.mic.route().is_some());
    // The source comes back: the node and port events poke the open.
    run(
        "pw-cli",
        &[
            "create-node",
            "adapter",
            "{ factory.name=support.null-audio-sink node.name=test.mic node.description=\"Test Microphone\" media.class=Audio/Source/Virtual audio.position=[MONO] object.linger=true priority.driver=9000 priority.session=9000 node.driver=true }",
        ],
    );
    let t1 = Instant::now();
    assert!(
        env.pump_until(Duration::from_secs(5), || env.mic.snapshot().0),
        "not reopened"
    );
    eprintln!("reopened {:?} after the source returned", t1.elapsed());
    env.wait_chain();
    assert_eq!(env.mic.snapshot(), (true, None));
    assert!(linked(
        "test.mic:capture_MONO",
        "freeseries-dev.voice:in_MONO"
    ));
    // set_mic(None) stops the path and the retries.
    env.mic.set_route(None).unwrap();
    assert_eq!(env.mic.snapshot(), (false, None));
    let n1 = env.mic.open_attempts();
    env.pump(Duration::from_millis(2600));
    assert_eq!(env.mic.open_attempts(), n1, "no retry once the mic is off");
}

/// Something destroys the voice node each time it appears: the reopen gaps grow (2 s, 4 s, ...), they
/// do not stay at 2 s forever.
#[test]
#[ignore]
fn a_loss_that_comes_back_after_each_reopen_backs_off() {
    let env = Env::new(true);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    let mut gaps = Vec::new();
    for _ in 0..3 {
        assert!(env.pump_until(Duration::from_secs(5), || env.mic.snapshot().0));
        env.wait_chain();
        let id = node_id("freeseries-dev.voice");
        run("pw-cli", &["destroy", &id]);
        assert!(env.pump_until(Duration::from_secs(2), || !env.mic.snapshot().0));
        let t = Instant::now();
        assert!(
            env.pump_until(Duration::from_secs(12), || env.mic.snapshot().0),
            "not reopened"
        );
        gaps.push(t.elapsed());
    }
    env.wait_chain();
    eprintln!("reopen gaps {gaps:?}");
    assert!(
        gaps.len() < 3
            || gaps[1] > gaps[0] + Duration::from_millis(1000)
                && gaps[2] > gaps[1] + Duration::from_millis(2000),
        "the gaps must grow: {gaps:?}"
    );
}

#[test]
#[ignore]
fn hear_yourself_measurement_and_activity() {
    let env = Env::new(true);
    // Hear yourself: two links to the sink's playback ports, and the voice runs without a recorder.
    assert!(env.open("test.mic", Some("test.headphones")).is_ok());
    assert!(
        env.pump_until(Duration::from_secs(8), || env
            .mic
            .link_summary()
            .is_some_and(|(_, ok, want)| want == 4 && ok == want)),
        "{:?}",
        env.mic.link_summary()
    );
    env.pump(Duration::from_millis(500));
    assert!(
        linked(
            "freeseries-dev.voice:out_MONO",
            "test.headphones:playback_FL"
        ) && linked(
            "freeseries-dev.voice:out_MONO",
            "test.headphones:playback_FR"
        ),
        "hear-yourself links"
    );
    assert!(linked(
        "freeseries-dev.voice:out_MONO",
        "freeseries-dev.mic:input_MONO"
    ));
    let voice = node_obj(&dump(), "freeseries-dev.voice").unwrap();
    assert_eq!(
        voice["info"]["props"]["node.passive"],
        json!(false),
        "hear yourself needs the voice active"
    );
    assert_eq!(
        voice["info"]["state"],
        json!("running"),
        "the voice runs for the monitor with no recorder"
    );
    // Without it: passive and idle again, and the links are remade (4 -> 3).
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    env.pump(Duration::from_secs(2));
    assert!(!linked(
        "freeseries-dev.voice:out_MONO",
        "test.headphones:playback_FL"
    ));
    assert_ne!(node_state("freeseries-dev.voice"), "running");

    // The analyser and a meter keep it active, and give it back.
    env.mic.set_analysing(true);
    assert!(env.pump_until(Duration::from_secs(5), || env.mic.is_active()));
    assert!(
        env.pump_until(Duration::from_secs(5), || node_state(
            "freeseries-dev.voice"
        ) == "running"),
        "the analyser runs the voice"
    );
    env.mic.set_analysing(false);
    assert!(env.pump_until(Duration::from_secs(5), || !env.mic.is_active()));
    env.pump(Duration::from_secs(2));
    assert_ne!(node_state("freeseries-dev.voice"), "running");
    let _ = env.mic.level();
    assert!(env.mic.is_active(), "a meter call keeps the voice active");
    assert!(
        env.pump_until(Duration::from_secs(6), || !env.mic.is_active()),
        "the meter lease ends"
    );

    // Measurement mode: a sink's monitor_FL feeds the voice (`o<n>` on Windows).
    assert!(env.open("test.speakers", None).is_ok());
    env.wait_chain();
    assert!(
        linked("test.speakers:monitor_FL", "freeseries-dev.voice:in_MONO"),
        "measurement mode link"
    );
    // Play a signal into the speakers, record what comes out of FreeSeries Mic, compared with the monitor.
    let props = pw::properties::properties! { "node.name" => "fs.test.player", "media.type" => "Audio", "media.category" => "Filter", "media.role" => "DSP", "node.autoconnect" => "false" };
    env.mic.set_strength(0.0);
    let sig = voice_signal(2);
    let player = Filter::new(
        &env.pw.core,
        "fs.test.player",
        props,
        &[PortSpec {
            dir: Dir::Out,
            name: "out_MONO",
            channel: "MONO",
        }],
        Player { buf: sig, at: 0 },
        None,
    )
    .unwrap();
    assert!(env.pump_until(Duration::from_secs(5), || env.has_port(
        "fs.test.player",
        "out_MONO",
        true
    )));
    let pl = env.links.add(
        vec![Want::new(
            "fs.test.player",
            "out_MONO",
            "test.speakers",
            "playback_FL",
        )],
        None,
    );
    assert!(env.pump_until(Duration::from_secs(5), || pl.all_ok()));
    let (rec, _rs) = env.recorder(
        &[
            ("test.speakers", "monitor_FL"),
            ("freeseries-dev.mic", "capture_MONO"),
        ],
        6,
    );
    env.quantum(256);
    let c = env.record(&rec, 3.0);
    let (x, y) = (&c[0], &c[1]);
    let start = first_active(x).max(first_active(y)) + 24_000;
    let lag = best_lag(x, y, start, 48_000);
    eprintln!(
        "measurement mode: lag {lag}, in {:.1} dBFS out {:.1} dBFS",
        db(rms(&x[start..])),
        db(rms(&y[start..]))
    );
    assert_eq!(
        lag, 480,
        "measurement mode adds the FIFO's 480 samples and nothing else"
    );
    assert!(
        (db(rms(&y[start..])) - db(rms(&x[start..]))).abs() < 0.5,
        "unity gain through measurement mode"
    );
    env.quantum(0);
    drop(player);
}

#[test]
#[ignore]
fn a_forced_rate_the_server_ignores_does_not_bypass_the_voice() {
    // The sandbox allows 48 kHz only: `clock.force-rate=44100` reaches the metadata (and the snapshot)
    // but the graph keeps running at 48 kHz. What the data thread sees decides (`rate_change`), so the
    // voice stays on RNNoise and nothing is bypassed. (A rate the server does honour: `rate_change_reopens_with_the_ui_closed`.)
    let env = Env::new(true);
    env.mic.set_strength(1.0);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    let (player, _pl) = env.player(voice_signal(2));
    let (rec, _rs) = env.recorder(&[("freeseries-dev.mic", "capture_MONO")], 12);
    env.pump(Duration::from_secs(1));
    let st = env.mic.stats().unwrap();
    assert_eq!(st.rate.load(Ordering::Relaxed), 48_000);
    run(
        "pw-metadata",
        &["-n", "settings", "0", "clock.force-rate", "44100"],
    );
    env.pump(Duration::from_secs(1));
    assert_eq!(
        freeseriesd::pw::registry::lock(&env.pw.graph).rate(),
        44_100,
        "the snapshot believes the forced rate"
    );
    let _ = env.mic.snapshot();
    let st2 = env.mic.stats().unwrap();
    assert!(
        Arc::ptr_eq(&st, &st2),
        "no reopen: the data thread still sees 48 kHz"
    );
    assert_eq!(st2.rate_mismatch.load(Ordering::Relaxed), 0);
    assert!(env.mic.has_denoiser());
    let c = env.record(&rec, 0.5);
    assert!(rms(&c[0]) > 1e-4, "FreeSeries Mic still carries the voice");
    run(
        "pw-metadata",
        &["-n", "settings", "0", "clock.force-rate", "0"],
    );
    drop(player);
}

#[test]
#[ignore]
fn a_destroyed_voice_node_is_a_loss_and_is_reopened() {
    let env = Env::new(true);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    assert_eq!(env.mic.snapshot(), (true, None));
    run("pw-cli", &["destroy", &node_id("freeseries-dev.voice")]);
    assert!(
        env.pump_until(Duration::from_secs(1), || !env.mic.snapshot().0),
        "the loss of the voice node was not noticed"
    );
    let (_, err) = env.mic.snapshot();
    assert_eq!(
        err.as_deref(),
        Some("the voice filter was removed"),
        "not 'plug in the mic': the mic is there"
    );
    // The retry builds a new voice and its links.
    assert!(
        env.pump_until(Duration::from_secs(5), || env.mic.snapshot().0),
        "not reopened"
    );
    env.wait_chain();
    assert_eq!(env.mic.snapshot(), (true, None));
}

/// Runs a copy of the sandbox whose graph may run at 44.1 kHz too, with `test` inside.
#[test]
#[ignore]
fn rate_change_reopens_with_the_ui_closed() {
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/pw-sandbox");
    let copy = sandbox().join("pw-rates");
    let _ = std::fs::remove_dir_all(&copy);
    let st = Command::new("cp")
        .arg("-r")
        .arg(&src)
        .arg(&copy)
        .status()
        .unwrap();
    assert!(st.success());
    let conf = copy.join("sandbox/pipewire.conf");
    let text = std::fs::read_to_string(&conf).unwrap();
    assert!(text.contains("default.clock.rate          = 48000"));
    let text = text.replace(
        "default.clock.rate          = 48000",
        "default.clock.rate          = 48000\n    default.clock.allowed-rates = [ 44100 48000 ]",
    );
    std::fs::write(&conf, text).unwrap();
    let exe = std::env::current_exe().unwrap();
    let out = Command::new(copy.join("run.sh"))
        .arg(&exe)
        .args(["--ignored", "--exact", "rate_change_inner", "--nocapture"])
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&copy);
    eprintln!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "the inner test failed");
}

/// Does nothing outside the `pw-rates` sandbox of the test above.
#[test]
#[ignore]
fn rate_change_inner() {
    let pid = std::env::var("SANDBOX_PW_PID").unwrap_or_default();
    let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    if !String::from_utf8_lossy(&cmd).contains("pw-rates") {
        return;
    }
    let env = Env::new(true);
    env.mic.set_strength(1.0);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    assert!(env.mic.has_denoiser());
    let (player, _pl) = env.player(voice_signal(2));
    let (rec, _rs) = env.recorder(&[("freeseries-dev.mic", "capture_MONO")], 12);
    env.pump(Duration::from_secs(1));
    let st = env.mic.stats().unwrap();
    assert_eq!(st.rate.load(Ordering::Relaxed), 48_000);
    // Nobody calls mic_snapshot: the data thread's signal alone must reopen the voice.
    run(
        "pw-metadata",
        &["-n", "settings", "0", "clock.force-rate", "44100"],
    );
    let t0 = Instant::now();
    assert!(
        env.pump_until(Duration::from_secs(3), || env
            .mic
            .stats()
            .is_some_and(|s| !Arc::ptr_eq(&s, &st))),
        "no reopen after the graph moved to 44.1 kHz"
    );
    eprintln!("reopened {:?} after the rate change", t0.elapsed());
    env.wait_chain();
    let st2 = env.mic.stats().unwrap();
    env.pump(Duration::from_millis(500));
    assert_eq!(st2.rate.load(Ordering::Relaxed), 44_100);
    assert_eq!(st2.rate_mismatch.load(Ordering::Relaxed), 0);
    assert!(!env.mic.has_denoiser(), "RNNoise needs 48 kHz");
    assert_eq!(env.mic.notice(), Some("Noise reduction needs 48 kHz"));
    let c = env.record(&rec, 0.5);
    assert!(
        rms(&c[0]) > 1e-4,
        "FreeSeries Mic carries the voice at 44.1 kHz"
    );
    // And back: RNNoise returns.
    run(
        "pw-metadata",
        &["-n", "settings", "0", "clock.force-rate", "0"],
    );
    assert!(
        env.pump_until(Duration::from_secs(3), || env
            .mic
            .stats()
            .is_some_and(|s| !Arc::ptr_eq(&s, &st2))),
        "no reopen after the graph went back to 48 kHz"
    );
    env.wait_chain();
    assert!(env.mic.has_denoiser());
    assert_eq!(env.mic.notice(), None);
    drop(player);
}

#[test]
#[ignore]
fn external_link_removal_is_repaired() {
    let env = Env::new(true);
    assert!(env.open("test.mic", None).is_ok());
    env.wait_chain();
    env.pump(Duration::from_millis(500));
    assert!(linked(
        "freeseries-dev.voice:out_MONO",
        "freeseries-dev.mic:input_MONO"
    ));
    run(
        "pw-link",
        &[
            "-d",
            "freeseries-dev.voice:out_MONO",
            "freeseries-dev.mic:input_MONO",
        ],
    );
    assert!(
        env.pump_until(Duration::from_secs(3), || linked(
            "freeseries-dev.voice:out_MONO",
            "freeseries-dev.mic:input_MONO"
        )),
        "the destroyed link was not made again"
    );
    run(
        "pw-link",
        &[
            "-d",
            "test.mic:capture_MONO",
            "freeseries-dev.voice:in_MONO",
        ],
    );
    assert!(
        env.pump_until(Duration::from_secs(3), || linked(
            "test.mic:capture_MONO",
            "freeseries-dev.voice:in_MONO"
        )),
        "the destroyed source link was not made again"
    );
    assert!(env.mic.snapshot().0, "the session stayed open");
}

// ---- through the daemon ------------------------------------------------------------------------------

struct Daemon {
    child: Child,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
#[ignore]
fn daemon_rpc_roundtrip() {
    use freeseriesd::ipc::client::Client;
    let run_dir = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR").expect("run inside tools/pw-sandbox/run.sh"),
    );
    assert!(!run_dir.starts_with("/run/user"));
    let log = std::fs::File::create(sandbox().join("freeseriesd.log")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("JOURNAL_STREAM")
        .env("FREESERIES_INSTANCE", "dev")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    let d = Daemon {
        child: cmd.spawn().unwrap(),
    };
    let socket = run_dir.join("freeseries-dev").join("daemon.sock");
    let until = Instant::now() + Duration::from_secs(10);
    while Client::connect(&socket).is_err() {
        assert!(Instant::now() < until, "the daemon did not answer");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ctl = |cmd: &str, args: Value| -> Result<Value, String> {
        let (mut c, _) = Client::connect(&socket).map_err(|e| e.text().to_string())?;
        c.call(cmd, args).map_err(|e| e.text().to_string())
    };
    let wait = |what: &str, mut f: Box<dyn FnMut() -> bool>| {
        let until = Instant::now() + Duration::from_secs(8);
        while Instant::now() < until {
            if f() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out: {what}");
    };
    // Setup creates freeseries.mic (dev names); list_mics shows test.mic and then it with its role.
    ctl("install_device", json!({})).unwrap();
    let mics = ctl("list_mics", json!({})).unwrap();
    let ids: Vec<&str> = mics
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&"pw:test.mic") && ids.contains(&"pw:freeseries-dev.mic"),
        "{mics}"
    );
    let own = mics
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == "pw:freeseries-dev.mic")
        .unwrap();
    assert_eq!(own["role"], "mic");
    assert!(
        mics.as_array()
            .unwrap()
            .iter()
            .filter(|m| m["id"] != "pw:freeseries-dev.mic")
            .all(|m| m.get("role").is_none())
    );
    assert_eq!(
        ctl("open_cable_site", json!({})).unwrap(),
        json!(freeseriesd::rpc::mic::DOCS_PAGE)
    );
    assert_eq!(
        ctl("mic_snapshot", json!({})).unwrap(),
        json!({ "running": false, "error": null, "notice": null })
    );
    ctl("set_mic_strength", json!({ "strength": 0.0 })).unwrap();
    ctl("set_mic_volume", json!({ "db": 3.0 })).unwrap();
    ctl(
        "set_mic_eq",
        json!({ "preset": { "preampDb": -1.0, "bands": [] } }),
    )
    .unwrap();
    // An absent source: not an error of the command, an error in the snapshot.
    ctl(
        "set_mic",
        json!({ "from": "pw:no.such.mic", "into": "pw:freeseries-dev.mic", "monitor": null }),
    )
    .unwrap();
    let snap = ctl("mic_snapshot", json!({})).unwrap();
    assert_eq!(
        snap,
        json!({ "running": false, "error": NOT_PRESENT, "notice": null })
    );
    // The real one: the path opens and audio flows.
    ctl(
        "set_mic",
        json!({ "from": "pw:test.mic", "into": "pw:freeseries-dev.mic", "monitor": null }),
    )
    .unwrap();
    wait(
        "running",
        Box::new(|| ctl("mic_snapshot", json!({})).unwrap()["running"] == json!(true)),
    );
    wait(
        "links",
        Box::new(|| {
            linked("test.mic:capture_MONO", "freeseries-dev.voice:in_MONO")
                && linked(
                    "freeseries-dev.voice:out_MONO",
                    "freeseries-dev.mic:input_MONO",
                )
        }),
    );
    assert_eq!(
        ctl("mic_snapshot", json!({})).unwrap(),
        json!({ "running": true, "error": null, "notice": null })
    );
    // The S2 budget (§13) with the mic open and nobody recording: the UI sends set_mic first, strength
    // later, so the daemon must have started without RNNoise.
    let pid = d.child.id().to_string();
    let budget = Command::new("bash")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tools/budget.sh"
        ))
        .args([
            pid.as_str(),
            "2",
            "--check",
            "rss_kb=15872",
            "private_dirty_kb=5120",
            "threads=4",
        ])
        .output()
        .unwrap();
    assert!(
        budget.status.success(),
        "S2 budget: {}",
        String::from_utf8_lossy(&budget.stdout)
    );
    eprintln!("{}", String::from_utf8_lossy(&budget.stdout));
    assert_eq!(
        ctl("mic_spectrum", json!({ "bands": 16 })).unwrap(),
        Value::Null,
        "analyser off"
    );
    ctl("set_mic_analysing", json!({ "on": true })).unwrap();
    wait(
        "the analyser runs the voice",
        Box::new(|| node_state("freeseries-dev.voice") == "running"),
    );
    let spec = ctl("mic_spectrum", json!({ "bands": 16 })).unwrap();
    assert!(spec.is_array() || spec.is_null());
    ctl("set_mic_analysing", json!({ "on": false })).unwrap();
    let level = ctl("mic_level", json!({})).unwrap();
    assert!(level.is_number());
    // Either argument missing stops it (as on Windows).
    ctl(
        "set_mic",
        json!({ "from": "pw:test.mic", "into": null, "monitor": null }),
    )
    .unwrap();
    assert_eq!(
        ctl("mic_snapshot", json!({})).unwrap(),
        json!({ "running": false, "error": null, "notice": null })
    );
    wait(
        "voice gone",
        Box::new(|| node_state("freeseries-dev.voice") == "absent"),
    );
    // A client that sends nonsense gets an error, not a crash.
    assert!(ctl("set_mic_strength", json!({ "strength": "loud" })).is_err());
    drop(d);
}
