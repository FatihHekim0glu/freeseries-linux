//! WP26 acceptance: the section 13 budgets and the "UI is only a window" claims, against the PipeWire sandbox.
//! Ignored by default; run each test in its own sandbox (they share the daemon's socket and state):
//!
//! ```sh
//! for t in s0_budget s1_s2_and_analyser ui_open_close_cycles; do
//!   tools/pw-sandbox/run.sh cargo test --profile dist -p freeseriesd --test sandbox_budget -- --ignored --exact $t
//! done
//! ```
//!
//! The numbers are NOT in this file: `tools/linux/budget-assert.sh` holds the section 13 limits (the soak-latency
//! pre-work's policy layer over `tools/budget.sh`) and the tests only say which state to assert. Every daemon
//! here is the Stage 2 daemon (every policy area runs in it), the largest one. Run them with
//! `--profile dist` (what ships: fat LTO, stripped): the plain release build is 0.1 MB of PSS over the S1 limit
//! (6240 kB against 6144 kB), the dist build 5.6 MB; a debug daemon is 5 MB bigger still.
//!
//! The UI is a stand-in here (a script that is not a WebKit process): what is measured is the daemon's side of
//! opening and closing it (a socket as `hello{client:"ui"}`, the analyser, the launch). The real window is
//! covered by `tools/linux/ui-budget.sh` (a headless KWin; see docs/linux-measurements.md).
#![cfg(target_os = "linux")]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use freeseriesd::ipc::client::Client;
use serde_json::{Value, json};

const HEADPHONES: &str = "pw:test.headphones";

fn sandbox() -> PathBuf {
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").expect("run inside run.sh"));
    assert!(!run.starts_with("/run/user"), "refusing the live session");
    PathBuf::from(std::env::var_os("SANDBOX_DIR").expect("run inside run.sh"))
}

fn socket() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("freeseries/daemon.sock")
}

fn tools() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tools/linux")
}

/// `budget-assert.sh <args>`: prints what it says and returns whether it passed.
fn assert_script(args: &[&str]) -> bool {
    let out = Command::new("bash")
        .arg(tools().join("budget-assert.sh"))
        .args(args)
        .output()
        .expect("budget-assert.sh");
    println!("{}", String::from_utf8_lossy(&out.stdout));
    eprintln!("{}", String::from_utf8_lossy(&out.stderr));
    out.status.success()
}

fn snap(pid: u32) -> PathBuf {
    let out = Command::new("bash")
        .arg(tools().join("budget-assert.sh"))
        .args(["snap", &pid.to_string()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let path = sandbox().join(format!("snap-{pid}-{:?}", Instant::now()).replace([' ', ':'], "_"));
    std::fs::write(&path, &out.stdout).unwrap();
    println!(
        "snapshot: {}",
        String::from_utf8_lossy(&out.stdout).replace('\n', " ")
    );
    path
}

fn rollup(pid: u32, key: &str) -> i64 {
    std::fs::read_to_string(format!("/proc/{pid}/smaps_rollup"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix(&format!("{key}:")))
        .and_then(|v| v.split_whitespace().next()?.parse().ok())
        .unwrap()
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

    fn ok(&mut self, cmd: &str, args: Value) -> Value {
        self.ctl
            .call(cmd, args)
            .unwrap_or_else(|e| panic!("{cmd}: {}", e.text()))
    }

    fn wait_running(&mut self, output: &str) {
        let until = Instant::now() + Duration::from_secs(8);
        loop {
            let st = self.ok("snapshot", json!({}))["status"].clone();
            if st["state"] == "running" && st["output"] == output {
                return;
            }
            assert!(Instant::now() < until, "not running on {output}: {st}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

/// Two adjacent free ports, picked once per test process (installed = base, dev = base + 1).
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

/// The daemon with every policy area running in it, and `ui` as the UI binary.
fn start_daemon(ui: Option<&str>) -> Daemon {
    let log = std::fs::File::create(sandbox().join("freeseriesd.log")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("FREESERIES_INSTANCE")
        // A free agent-port pair of its own: the sandbox shares the host network, 47630 is the live FreeSeries'.
        .env("FREESERIES_AGENT_PORT", agent_base().to_string())
        .env_remove("JOURNAL_STREAM")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    if let Some(ui) = ui {
        cmd.env("FREESERIES_UI", ui);
    }
    let mut child = Some(cmd.spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if let Ok((ctl, _)) = Client::connect(&socket()) {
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

fn band(kind: &str, fc: f64, gain_db: f64) -> Value {
    json!({ "kind": kind, "fc": fc, "gainDb": gain_db, "q": 0.9 })
}

fn ten_bands() -> Value {
    let bands: Vec<Value> = (0..10)
        .map(|i| {
            band(
                ["peak", "lowShelf", "highShelf"][i % 3],
                60.0 * 1.6f64.powi(i as i32),
                if i % 2 == 0 { 2.0 } else { -2.0 },
            )
        })
        .collect();
    json!({ "preampDb": -3.0, "bands": bands })
}

fn ten_band_plan() -> Value {
    let channel = |id: &str| json!({ "id": id, "from": format!("pw:freeseries.{id}"), "volume": 1.0, "preset": ten_bands() });
    json!({
        "channels": [channel("main"), channel("media"), channel("chat")],
        "outputs": [{ "id": HEADPHONES, "preset": ten_bands() }],
    })
}

/// An app playing a quiet 440 Hz tone into Media until dropped: `pw-cat` reading raw samples from a pipe.
struct Music {
    child: Child,
    stop: Arc<AtomicBool>,
    feeder: Option<std::thread::JoinHandle<()>>,
}

impl Music {
    fn start() -> Music {
        let mut child = Command::new("pw-cat")
            .args([
                "-p",
                "--raw",
                "--target",
                "freeseries.media",
                "--latency",
                "1024",
                "--rate",
                "48000",
                "--channels",
                "2",
                "--format",
                "f32",
                "-",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let feeder = std::thread::spawn(move || {
            let mut n = 0u64;
            while !flag.load(Ordering::Relaxed) {
                let mut block = Vec::with_capacity(4800 * 8);
                for _ in 0..4800 {
                    let s =
                        (0.1 * (std::f64::consts::TAU * 440.0 * n as f64 / 48000.0).sin()) as f32;
                    n += 1;
                    block.extend_from_slice(&s.to_le_bytes());
                    block.extend_from_slice(&s.to_le_bytes());
                }
                // A full pipe blocks: the pace is pw-cat's, which reads in real time.
                if stdin.write_all(&block).is_err() {
                    break;
                }
            }
        });
        Music {
            child,
            stop,
            feeder: Some(feeder),
        }
    }
}

impl Drop for Music {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(f) = self.feeder.take() {
            let _ = f.join();
        }
    }
}

/// CPU time of each thread over `secs`, in percent of one core: where the S1 time goes. The scheduler's run
/// time in total, then the kernel's tick accounting split into user and system time (10 ms resolution, so
/// read it over a long window) and the wakeups per second.
fn cpu_by_thread(pid: u32, secs: u64) {
    // (comm, run ns, utime ticks, stime ticks, voluntary switches)
    let read = || -> Vec<(String, u64, u64, u64, u64)> {
        let mut v = Vec::new();
        for t in std::fs::read_dir(format!("/proc/{pid}/task"))
            .unwrap()
            .flatten()
        {
            let p = t.path();
            let comm = std::fs::read_to_string(p.join("comm")).unwrap_or_default();
            let ns = std::fs::read_to_string(p.join("schedstat"))
                .ok()
                .and_then(|s| s.split_whitespace().next()?.parse().ok())
                .unwrap_or(0);
            // After the "(comm)" field: state is field 3, utime 14 and stime 15 (1-based).
            let stat = std::fs::read_to_string(p.join("stat")).unwrap_or_default();
            let f: Vec<u64> = stat
                .rsplit_once(')')
                .map(|(_, r)| r.split_whitespace().skip(11).take(2))
                .into_iter()
                .flatten()
                .filter_map(|x| x.parse().ok())
                .collect();
            let sw = std::fs::read_to_string(p.join("status"))
                .unwrap_or_default()
                .lines()
                .find_map(|l| {
                    l.strip_prefix("voluntary_ctxt_switches:")?
                        .trim()
                        .parse()
                        .ok()
                })
                .unwrap_or(0);
            v.push((
                comm.trim().to_string(),
                ns,
                f.first().copied().unwrap_or(0),
                f.get(1).copied().unwrap_or(0),
                sw,
            ));
        }
        v.sort();
        v
    };
    let a = read();
    std::thread::sleep(Duration::from_secs(secs));
    let b = read();
    let tick = 1.0 / 100.0; // CLK_TCK is 100 on Linux
    for (x, y) in a.iter().zip(b.iter()) {
        let w = secs as f64;
        println!(
            "cpu {}: {:.3} % (user {:.3} %, system {:.3} %), {:.1} wakeups/s",
            x.0,
            (y.1 - x.1) as f64 / (w * 1e9) * 100.0,
            (y.2 - x.2) as f64 * tick / w * 100.0,
            (y.3 - x.3) as f64 * tick / w * 100.0,
            (y.4 - x.4) as f64 / w
        );
    }
}

// ---- S0: stopped ------------------------------------------------------------------------------------

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn s0_budget() {
    // Private_Dirty is fixed per process (904-932 kB from one start to the next, and once 3.7 MB right after a
    // rebuild), so the tight limit is judged on the median of three daemon starts (budget-assert.sh median);
    // every other row must hold in each start.
    let mut kb = Vec::new();
    for i in 0..3 {
        let d = start_daemon(None);
        std::thread::sleep(Duration::from_secs(3)); // start-up settles; malloc_trim has run
        let pid = d.pid();
        if i == 0 {
            // The full 30 s window once: a timer that first fires late (an engine watch, say) must still fail a row.
            assert!(
                assert_script(&[
                    "state",
                    "S0",
                    &pid.to_string(),
                    "--secs",
                    "30",
                    "--skip-tight"
                ]),
                "the S0 budget failed (plan 13)"
            );
        }
        kb.push(rollup(pid, "Private_Dirty").to_string());
        drop(d);
    }
    let mut args = vec!["median", "S0"];
    args.extend(kb.iter().map(String::as_str));
    assert!(assert_script(&args), "the S0 Private_Dirty median failed");
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn s1_s2_and_analyser() {
    let mut d = start_daemon(None);
    d.ok("install_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("set_plan", json!({ "plan": ten_band_plan() }));
    d.wait_running(HEADPHONES);
    let music = Music::start();
    std::thread::sleep(Duration::from_secs(4));
    let pid = d.pid();
    let p = pid.to_string();

    // The analyser's first use faults in code and data pages that stay in RSS, so one on/off round runs BEFORE
    // the S1 snapshot: the release below measures the steady state, not that one-off (the review of WP26
    // saw 192 kB over the 100 kB limit without it).
    let spectrum = |d: &mut Daemon| {
        d.ok("set_analysing", json!({ "on": true }));
        for _ in 0..10 {
            d.ok(
                "channel_spectrum",
                json!({ "channel": "media", "afterEq": true, "bands": 32 }),
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    spectrum(&mut d);
    d.ok("set_analysing", json!({ "on": false }));
    std::thread::sleep(Duration::from_secs(3));

    // The S1 CPU limit can fail on a loaded sandbox (budget-assert.sh: 0.7 % unless FS_S1_CPU_MILLI says
    // otherwise); the rest of the test still runs, and the failures are asserted together at the end.
    let mut failed: Vec<&str> = Vec::new();
    if let Some(runs) = std::env::var("FS_S1_PROFILE")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
    {
        // Profile only: FS_S1_PROFILE=<runs> prints the per-thread CPU of that many 20 s windows with the
        // music playing, then ends (no budget rows).
        for _ in 0..runs {
            cpu_by_thread(pid, 20);
        }
        return;
    }
    cpu_by_thread(pid, 20);
    // S1: three channels, music into Media, 10-band EQs (the plan's "agent on" is the next row).
    if !assert_script(&["state", "S1", &p, "--secs", "30", "--quantum", "1024"]) {
        failed.push("the S1 budget (plan 13)");
    }
    // Analyser on (the UI is open) costs a little (+0.5 MB transient); off, the pages go back within 100 KB
    // after 10 s.
    let s1 = snap(pid);
    spectrum(&mut d);
    println!("analyser on: Rss {} kB", rollup(pid, "Rss"));
    if !assert_script(&["delta", &p, s1.to_str().unwrap(), "rss_kb=512"]) {
        failed.push("the analyser transient (+0.5 MB while on)");
    }
    d.ok("set_analysing", json!({ "on": false }));
    std::thread::sleep(Duration::from_secs(10));
    if !assert_script(&["delta", &p, s1.to_str().unwrap(), "rss_kb=100"]) {
        failed.push("the analyser release (back within 100 KB)");
    }

    // Agent on: +1 thread, <= +0.2 MB (the MCP endpoint), then off again for S2.
    d.ok(
        "set_agent",
        json!({ "enabled": true, "token": "budget-test-token-0123456789" }),
    );
    std::thread::sleep(Duration::from_secs(3));
    if !assert_script(&[
        "state",
        "S1",
        &p,
        "--secs",
        "20",
        "--quantum",
        "1024",
        "--agent",
    ]) {
        failed.push("the S1 budget with the agent on");
    }
    d.ok("set_agent", json!({ "enabled": false, "token": "" }));
    std::thread::sleep(Duration::from_secs(2));

    // S2: a recorder on FreeSeries Mic at strength 1 (RNNoise + voice filter).
    d.ok("set_mic_strength", json!({ "strength": 1.0 }));
    d.ok(
        "set_mic",
        json!({ "from": "pw:test.mic", "into": "pw:freeseries.mic", "monitor": null }),
    );
    let mut rec = Command::new("pw-record")
        .args([
            "--target",
            "freeseries.mic",
            "--latency",
            "1024",
            "--rate",
            "48000",
            "--channels",
            "1",
        ])
        .arg(sandbox().join("mic.wav"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(5));
    let s2 = assert_script(&["state", "S2", &p, "--secs", "20", "--quantum", "1024"]);
    // SAFETY: SIGINT to our own child so the WAV is finished.
    unsafe { libc::kill(rec.id() as i32, libc::SIGINT) };
    let _ = rec.wait();
    drop(music);
    if !s2 {
        failed.push("the S2 budget (plan 13)");
    }
    assert!(failed.is_empty(), "failed: {failed:?}");
}

// ---- UI open and close -------------------------------------------------------------------------------

/// A stand-in for `/usr/bin/freeseries`: a shell script of that name (so `ui-closed` finds it by comm) that
/// lives half a second and exits, like a window that is closed.
fn fake_ui() -> String {
    let dir = sandbox().join("ui");
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("freeseries");
    std::fs::write(&exe, "#!/bin/sh\necho \"$@\" >> \"$0.log\"\nsleep 0.6\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    exe.display().to_string()
}

/// One window's life as the daemon sees it: it connects, says `hello` as the UI, polls the analyser, and
/// closes (the socket goes away).
fn window_cycle() {
    let (mut c, _) = Client::connect(&socket()).expect("connect");
    let hello = c
        .call(
            "hello",
            json!({ "client": "ui", "pid": std::process::id() }),
        )
        .expect("hello as ui");
    assert_eq!(hello["protocol"], 1);
    c.call("state_get", json!({})).unwrap();
    c.call("set_analysing", json!({ "on": true })).unwrap();
    for _ in 0..5 {
        c.call(
            "channel_spectrum",
            json!({ "channel": "media", "afterEq": true, "bands": 32 }),
        )
        .unwrap();
        c.call("levels", json!({})).unwrap();
    }
    c.call("set_analysing", json!({ "on": false })).unwrap();
}

fn running_ui(root: u32) -> bool {
    // A negative control for `ui-closed`: it must see the stand-in while it lives.
    !assert_script(&["ui-closed", "--within", "0", "--of-pid", &root.to_string()])
}

#[test]
#[ignore = "needs tools/pw-sandbox/run.sh"]
fn ui_open_close_cycles() {
    let ui = fake_ui();
    let mut d = start_daemon(Some(&ui));
    d.ok("install_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("add_channel_device", json!({}));
    d.ok("set_plan", json!({ "plan": ten_band_plan() }));
    d.wait_running(HEADPHONES);
    let music = Music::start();
    std::thread::sleep(Duration::from_secs(3));
    let me = std::process::id();
    let pid = d.pid();

    // Each cycle: the daemon launches the UI on demand (open_ui), the window connects, uses the analyser,
    // and closes; the stand-in process ends by itself.
    // open_ui first asks systemd for a surviving unit (an async call), so the launch follows the reply: wait
    // for the stand-in's log line before the "window" connects, or a window that connects first is raised
    // instead of launched (correct for the daemon, but not one launch per request).
    let launched = || std::fs::read_to_string(format!("{ui}.log")).map_or(0, |s| s.lines().count());
    let cycle = |d: &mut Daemon| {
        let n = launched();
        d.ok("open_ui", json!({}));
        let until = Instant::now() + Duration::from_secs(5);
        while launched() == n && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        window_cycle();
    };
    // The negative control: ui-closed sees a UI that is running (a long-lived stand-in of the same name).
    let long_dir = sandbox().join("ui-long");
    std::fs::create_dir_all(&long_dir).unwrap();
    let long = long_dir.join("freeseries");
    std::fs::write(&long, "#!/bin/sh\nsleep 20\n").unwrap();
    std::fs::set_permissions(&long, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut running = Command::new(&long).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let seen = running_ui(me);
    let _ = running.kill();
    let _ = running.wait();
    assert!(
        seen,
        "ui-closed did not see a running stand-in: the check could not fail"
    );
    cycle(&mut d);
    std::thread::sleep(Duration::from_secs(2));
    cycle(&mut d); // warm-up: the first connection grows the lazy tables
    std::thread::sleep(Duration::from_secs(2));
    let before = snap(pid);
    let stats0 = d.ok("engine_stats", json!({}));
    let begun = Instant::now();
    for _ in 0..20 {
        cycle(&mut d);
        std::thread::sleep(Duration::from_millis(700)); // the stand-in is gone before the next launch
    }
    println!("20 open/close cycles in {:?}", begun.elapsed());
    std::thread::sleep(Duration::from_secs(10));
    // UI closed = zero processes within 2 s (plan 13).
    assert!(
        assert_script(&["ui-closed", "--within", "2", "--of-pid", &me.to_string()]),
        "a UI process outlived its window"
    );
    assert!(
        assert_script(&[
            "delta",
            &pid.to_string(),
            before.to_str().unwrap(),
            "private_dirty_kb=200"
        ]),
        "20 open/close cycles grew the daemon's Private_Dirty by more than 200 KB"
    );
    let launches = std::fs::read_to_string(format!("{ui}.log"))
        .unwrap()
        .lines()
        .count();
    // One per open_ui (22), plus the start-up window the daemon opens when no tray host exists (the sandbox has
    // no StatusNotifierWatcher; plan 11.3: the app is never invisible). Never a hidden launch.
    assert!(
        (22..=23).contains(&launches),
        "the daemon launched the UI {launches} times for 22 requests"
    );
    // The audio went on throughout (plan 17): the engine kept running on the same output, its cycles kept
    // counting at the graph rate, and no xrun was added by opening and closing windows.
    let st = d.ok("snapshot", json!({}))["status"].clone();
    assert_eq!(st["state"], "running", "{st}");
    let stats1 = d.ok("engine_stats", json!({}));
    println!("engine_stats before the cycles: {stats0}\nengine_stats after: {stats1}");
    assert_eq!(
        stats1["xruns"], stats0["xruns"],
        "a window opening or closing caused an xrun"
    );
    let cycles = stats1["cycles"].as_u64().unwrap() - stats0["cycles"].as_u64().unwrap();
    let expected = (begun.elapsed().as_secs_f64() * 47.0) as u64;
    assert!(
        cycles * 10 >= expected * 9,
        "the engine ran {cycles} cycles in the time of {expected}: the audio paused"
    );
    drop(music);
}
