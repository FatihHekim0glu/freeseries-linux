//! The daemon skeleton against the PipeWire sandbox (WP06 acceptance). Ignored by default: run inside
//! `tools/pw-sandbox/run.sh`, one test per sandbox, because some kill the sandbox's PipeWire and one runs
//! the daemon inside the test process:
//!
//! ```sh
//! for t in lists_outputs_and_ends_on_sigterm quit_from_ctl_exits_zero quit_flushes_the_exit_hooks_writes \
//!          many_clients_neither_spin_nor_flood pipewire_gone_exits_75; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_daemon -- --ignored --exact $t
//! done
//! ```
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use freeseriesd::daemon::{self, Early, ExitReason, ExitStage};
use freeseriesd::ipc::client::Client;
use freeseriesd::pw::metadata::Which;
use serde_json::{Value, json};

fn sandbox() -> PathBuf {
    let dir = std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh");
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    assert!(
        !run.starts_with("/run/user"),
        "refusing to run against the live session"
    );
    PathBuf::from(dir)
}

fn socket() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("freeseries/daemon.sock")
}

/// The daemon under test; killed if a test fails while it runs.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Starts the daemon binary, its stderr in `$SANDBOX_DIR/<log>`.
fn spawn(log: &str) -> Daemon {
    let log = std::fs::File::create(sandbox().join(log)).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    Daemon(child)
}

/// Starts the daemon and waits until it answers: it binds its socket before it connects to PipeWire,
/// and answers only once the registry roundtrips are done.
fn start() -> Daemon {
    let d = spawn("freeseriesd.log");
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if Client::connect(&socket()).is_ok() {
            return d;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the daemon did not answer within 10 s");
}

fn wait(d: &mut Daemon, limit: Duration) -> Option<(ExitStatus, Duration)> {
    let t0 = Instant::now();
    while t0.elapsed() < limit {
        if let Some(status) = d.0.try_wait().unwrap() {
            return Some((status, t0.elapsed()));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

fn signal(pid: u32, sig: i32) {
    assert_eq!(unsafe { libc::kill(pid as i32, sig) }, 0);
}

/// user + system CPU time of a process, in clock ticks (`/proc/<pid>/stat` fields 14 and 15).
fn cpu_ticks(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let rest = &stat[stat.rfind(')').unwrap() + 2..];
    let f: Vec<&str> = rest.split_whitespace().collect();
    f[11].parse::<u64>().unwrap() + f[12].parse::<u64>().unwrap()
}

fn open_fds(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .count()
}

/// Sets another process's soft RLIMIT_NOFILE; returns the old limit.
fn set_nofile(pid: u32, soft: u64) -> libc::rlimit {
    let mut old = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    assert_eq!(
        unsafe { libc::prlimit(pid as i32, libc::RLIMIT_NOFILE, std::ptr::null(), &mut old) },
        0
    );
    let new = libc::rlimit {
        rlim_cur: soft,
        rlim_max: old.rlim_max,
    };
    assert_eq!(
        unsafe { libc::prlimit(pid as i32, libc::RLIMIT_NOFILE, &new, std::ptr::null_mut()) },
        0
    );
    old
}

/// A raw socket client that sees events too.
struct Raw(BufReader<UnixStream>, UnixStream);

impl Raw {
    fn new() -> Raw {
        let s = UnixStream::connect(socket()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        Raw(BufReader::new(s.try_clone().unwrap()), s)
    }
    fn send(&mut self, v: Value) {
        self.1.write_all(format!("{v}\n").as_bytes()).unwrap();
    }
    /// Everything until the daemon closes the connection.
    fn rest(&mut self) -> String {
        let mut all = String::new();
        self.0.read_to_string(&mut all).unwrap();
        all
    }
    fn next(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }
    /// Every message that arrives within `d`.
    fn within(&mut self, d: Duration) -> Vec<Value> {
        let until = Instant::now() + d;
        let mut got = Vec::new();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            self.1.set_read_timeout(Some(left)).unwrap();
            let mut line = String::new();
            match self.0.read_line(&mut line) {
                Ok(0) => break,
                Ok(_) => got
                    .push(serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(e) => panic!("{e}"),
            }
        }
        self.1
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        got
    }
}

fn event_names(msgs: &[Value]) -> Vec<String> {
    msgs.iter()
        .filter_map(|m| m["event"].as_str().map(str::to_string))
        .collect()
}

#[test]
#[ignore]
fn lists_outputs_and_ends_on_sigterm() {
    let mut d = start();

    let (mut ctl, hello) = Client::connect(&socket()).unwrap();
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["platform"], "linux");
    assert_eq!(hello["instance"], "release");
    assert_eq!(
        hello["owns"],
        json!([
            "settings",
            "plan",
            "placement",
            "dial",
            "tray",
            "hotkeys",
            "screen",
            "agent",
            "autoeq"
        ])
    );
    assert_eq!(hello["virtualMic"], true);

    let outputs = ctl.call("list_outputs", json!({})).unwrap();
    let ids: Vec<&str> = outputs
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&"pw:test.headphones") && ids.contains(&"pw:test.speakers"),
        "{outputs:#}"
    );
    let hp = outputs
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == "pw:test.headphones")
        .unwrap();
    assert_eq!(
        (
            hp["name"].as_str(),
            hp["channels"].as_u64(),
            hp["sampleRate"].as_u64()
        ),
        (Some("Arctis Nova Pro Wireless"), Some(2), Some(48_000))
    );
    assert!(hp.get("role").is_none() && hp.get("usb").is_none(), "{hp}");
    assert!(
        ctl.call("no_such_command", json!({}))
            .unwrap_err()
            .contains("unknown command")
    );

    // A peer that writes its requests and shuts down its side still gets every reply (`socat`-style),
    // far more than the socket buffer holds; the last line may lack its newline.
    const BURST: usize = 3000;
    let mut once = UnixStream::connect(socket()).unwrap();
    let mut req = String::from("{\"id\":1,\"cmd\":\"hello\",\"args\":{\"client\":\"ctl\"}}\n");
    for id in 2..2 + BURST {
        req.push_str(&format!("{{\"id\":{id},\"cmd\":\"list_outputs\"}}\n"));
    }
    req.push_str("not json\n");
    req.push_str(&format!(
        "{{\"id\":{},\"cmd\":\"list_outputs\"}}",
        BURST + 2
    ));
    let writer = {
        let mut w = once.try_clone().unwrap();
        std::thread::spawn(move || {
            w.write_all(req.as_bytes()).unwrap();
            w.shutdown(std::net::Shutdown::Write).unwrap();
        })
    };
    let mut replies = String::new();
    once.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    once.read_to_string(&mut replies).unwrap();
    writer.join().unwrap();
    eprintln!("half-closed burst: {} reply bytes", replies.len());
    let replies: Vec<Value> = replies
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        replies.len(),
        BURST + 3,
        "every reply arrives before the daemon closes"
    );
    assert_eq!(replies[0]["id"], 1);
    for (i, r) in replies[1..=BURST].iter().enumerate() {
        assert_eq!(r["id"], json!(i + 2));
        assert!(r["ok"].is_array(), "{r}");
    }
    assert!(
        replies[BURST + 1]["id"].is_null()
            && replies[BURST + 1]["err"]
                .as_str()
                .unwrap()
                .starts_with("not JSON")
    );
    assert_eq!(
        replies[BURST + 2]["id"],
        json!(BURST + 2),
        "the unterminated last line is answered at EOF"
    );

    // A line over 1 MiB gets the protocol error, then the connection is closed.
    let mut big = UnixStream::connect(socket()).unwrap();
    let writer = {
        let mut w = big.try_clone().unwrap();
        std::thread::spawn(move || {
            let mut line = vec![b'x'; freeseriesd::ipc::MAX_LINE + 1];
            line.push(b'\n');
            let _ = w.write_all(&line);
        })
    };
    big.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut answer = String::new();
    big.read_to_string(&mut answer).unwrap();
    writer.join().unwrap();
    let answer: Value = serde_json::from_str(answer.trim_end()).unwrap();
    assert!(
        answer["id"].is_null()
            && answer["err"]
                .as_str()
                .unwrap()
                .starts_with("protocol: a line is longer"),
        "{answer}"
    );

    // One window: a second UI's hello is refused and the first is raised.
    let mut ui1 = Raw::new();
    ui1.send(json!({ "id": 1, "cmd": "hello", "args": { "client": "ui", "pid": 1 } }));
    assert_eq!(ui1.next()["id"], 1);
    let mut ui2 = Raw::new();
    ui2.send(json!({ "id": 9, "cmd": "hello", "args": { "client": "ui", "pid": 2, "token": "t0k", "page": "mixer" } }));
    assert_eq!(ui2.next(), json!({ "id": 9, "err": "already-open" }));
    assert_eq!(
        ui1.next(),
        json!({ "event": "raise", "data": { "token": "t0k", "page": "mixer" } })
    );
    drop(ui2);
    // What start-up changed reaches a window that connected within the coalescing window: let it pass.
    ui1.within(Duration::from_millis(300));

    // An app that starts or stops playing changes the apps, not the outputs.
    let mut cat = Command::new("pw-cat")
        .args(["-p", "--raw", "--target", "test.speakers", "-"])
        .stdin(std::fs::File::open("/dev/zero").unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let started = event_names(&ui1.within(Duration::from_millis(1500)));
    let _ = cat.kill();
    let _ = cat.wait();
    let stopped = event_names(&ui1.within(Duration::from_millis(1500)));
    eprintln!("pw-cat started: {started:?}, stopped: {stopped:?}");
    assert!(
        started.contains(&"apps".to_string()) && !started.contains(&"devices".to_string()),
        "{started:?}"
    );
    assert!(
        stopped.contains(&"apps".to_string()) && !stopped.contains(&"devices".to_string()),
        "{stopped:?}"
    );

    // Unplugging the headset tells the window, once per burst (the node and its ports go together).
    let fake = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tools/pw-sandbox/fake-device.sh"
    );
    assert!(
        Command::new(fake)
            .arg("stop")
            .stdout(Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    assert_eq!(ui1.next(), json!({ "event": "devices", "data": null }));
    let outputs = ctl.call("list_outputs", json!({})).unwrap();
    assert!(
        !outputs.to_string().contains("pw:test.headphones"),
        "{outputs}"
    );

    // A change of the system default output is told once too (one coalesced `devices`), so the window's Devices and
    // Setup pages do not poll `default_output`. Writing the same value again changes nothing.
    ui1.within(Duration::from_millis(300));
    let set_default = |name: &str| {
        assert!(
            Command::new("pw-metadata")
                .args([
                    "-n",
                    "default",
                    "0",
                    "default.configured.audio.sink",
                    &format!(r#"{{"name":"{name}"}}"#),
                    "Spa:String:JSON"
                ])
                .stdout(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    };
    set_default("test.speakers");
    set_default("test.elsewhere");
    let told = event_names(&ui1.within(Duration::from_millis(1500)));
    assert_eq!(
        told.iter().filter(|n| *n == "devices").count(),
        1,
        "{told:?}"
    );
    set_default("test.elsewhere");
    let told = event_names(&ui1.within(Duration::from_millis(700)));
    assert!(!told.contains(&"devices".to_string()), "{told:?}");

    // A second daemon of the same instance stops at once.
    let second = Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .arg("run")
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(second.code(), Some(1));

    signal(d.0.id(), libc::SIGTERM);
    let (status, took) =
        wait(&mut d, Duration::from_secs(1)).expect("SIGTERM: still running after 1 s");
    assert_eq!(status.code(), Some(0), "{status:?}");
    eprintln!("SIGTERM to exit: {took:?}");
    assert!(!socket().exists(), "the socket file is removed");
    assert_eq!(
        ui1.rest(),
        "",
        "no quit event at session end, just the end of the stream"
    );
}

#[test]
#[ignore]
fn quit_from_ctl_exits_zero() {
    let mut d = start();
    let mut ui = Raw::new();
    ui.send(json!({ "id": 1, "cmd": "hello", "args": { "client": "ui", "pid": 1 } }));
    assert_eq!(ui.next()["id"], 1);
    let (mut ctl, _) = Client::connect(&socket()).unwrap();
    assert_eq!(ctl.call("quit", json!({})), Ok(Value::Null));
    assert_eq!(
        ui.next(),
        json!({ "event": "quit", "data": null }),
        "the window is told to close"
    );
    let (status, _) = wait(&mut d, Duration::from_secs(1)).expect("quit: still running after 1 s");
    assert_eq!(status.code(), Some(0));

    // Requests from a peer that closed both directions still run, after more than one read's worth.
    let mut d = start();
    let mut peer = UnixStream::connect(socket()).unwrap();
    let mut req = String::new();
    for id in 0..5000 {
        req.push_str(&format!("{{\"id\":{id},\"cmd\":\"list_outputs\"}}\n"));
    }
    req.push_str("{\"id\":\"last\",\"cmd\":\"quit\"}\n");
    assert!(req.len() > 150_000);
    peer.write_all(req.as_bytes()).unwrap();
    drop(peer);
    let (status, _) =
        wait(&mut d, Duration::from_secs(2)).expect("the quit after the burst did not run");
    assert_eq!(status.code(), Some(0));

    // Not running any more: `ctl` says so with its own exit code.
    let out = Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .args(["ctl", "list_outputs"])
        .env_remove("FREESERIES_INSTANCE")
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The `default` metadata's subject-0 value for `key`, as `pw-dump` shows it.
fn default_metadata(key: &str) -> Option<String> {
    let out = Command::new("pw-dump")
        .stderr(Stdio::null())
        .output()
        .unwrap();
    let dump: Vec<Value> = serde_json::from_slice(&out.stdout).unwrap();
    let md = dump.iter().find(|o| {
        o["type"] == "PipeWire:Interface:Metadata" && o["props"]["metadata.name"] == "default"
    })?;
    md["metadata"]
        .as_array()?
        .iter()
        .find(|e| e["subject"] == 0 && e["key"] == key)
        .map(|e| match &e["value"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
}

/// The exit hooks' PipeWire writes reach the server although the loop stops: the daemon runs in this
/// process (`run_with`), and after it returns nothing iterates its loop again, so what `pw-dump` then
/// shows was sent before `run_with` returned.
#[test]
#[ignore]
fn quit_flushes_the_exit_hooks_writes() {
    sandbox();
    assert!(std::env::var_os("FREESERIES_INSTANCE").is_none());
    let tag = format!("quit-{}", std::process::id());
    let (apps_key, defaults_key) = ("freeseries.test.apps", "freeseries.test.defaults");
    assert_eq!(default_metadata(apps_key), None);

    let quitter = std::thread::spawn(|| {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            match Client::connect(&socket()) {
                Ok((mut ctl, _)) => return ctl.call("quit", json!({})),
                Err(e) if Instant::now() > until => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    });
    // pipewire-rs adds signal sources only on a thread named "main" (signalfds block per thread); the
    // test harness runs each test on its own thread, and this test sends no signal.
    let daemon = std::thread::Builder::new()
        .name("main".into())
        .spawn({
            let tag = tag.clone();
            move || {
                let stages: Rc<RefCell<Vec<(ExitStage, ExitReason)>>> = Rc::default();
                let code = daemon::run_with(
                    Early {
                        notify_socket: None,
                    },
                    |cx| {
                        for (stage, key) in [
                            (ExitStage::Apps, apps_key),
                            (ExitStage::Defaults, defaults_key),
                        ] {
                            let (stages, tag) = (stages.clone(), tag.clone());
                            cx.on_exit(stage, move |reason| {
                                stages.borrow_mut().push((stage, reason));
                                let wrote = daemon::cx().pw.with_metadata(Which::Default, |md| {
                                    md.set_property(0, key, None, Some(&tag))
                                });
                                assert!(wrote.is_some(), "the default metadata is bound");
                            });
                        }
                        let stages = stages.clone();
                        cx.on_exit(ExitStage::Last, move |reason| {
                            stages.borrow_mut().push((ExitStage::Last, reason))
                        });
                    },
                );
                let stages = stages.borrow().clone();
                // Nothing iterates the daemon's loop from here on: what reached the server is what was sent.
                let seen = (default_metadata(apps_key), default_metadata(defaults_key));
                (code, stages, seen)
            }
        })
        .unwrap();
    let (code, stages, (apps, defaults)) = daemon.join().unwrap();
    assert_eq!(quitter.join().unwrap(), Ok(Value::Null));
    assert_eq!(code, 0);
    assert_eq!(
        stages,
        [
            (ExitStage::Apps, ExitReason::Quit),
            (ExitStage::Defaults, ExitReason::Quit),
            (ExitStage::Last, ExitReason::Quit)
        ]
    );
    eprintln!("after run_with returned: {apps_key}={apps:?} {defaults_key}={defaults:?}");
    assert_eq!(
        apps.as_deref(),
        Some(tag.as_str()),
        "the Apps hook's write reached the server"
    );
    assert_eq!(
        defaults.as_deref(),
        Some(tag.as_str()),
        "the Defaults hook's write reached the server"
    );
    assert!(!socket().exists());
}

/// Out of fds, or at the client cap, the listener neither spins nor floods the log, and it serves again
/// once clients leave.
#[test]
#[ignore]
fn many_clients_neither_spin_nor_flood() {
    let mut d = start();
    let pid = d.0.id();
    // start()'s probe client has left; let the daemon reap it now, because a reap re-arms the log-once
    // flag and would let a second "accept failed" line appear in the middle of the burst below.
    std::thread::sleep(Duration::from_millis(300));
    let log = sandbox().join("freeseriesd.log");
    let lines = |what: &str| {
        std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter(|l| l.contains(what))
            .count()
    };

    // Out of fds: a few clients fit, the rest wait in the backlog.
    let base = open_fds(pid);
    let old = set_nofile(pid, base as u64 + 6);
    let mut held: Vec<UnixStream> = (0..100)
        .map(|_| UnixStream::connect(socket()).unwrap())
        .collect();
    let (t0, size0) = (cpu_ticks(pid), std::fs::metadata(&log).unwrap().len());
    std::thread::sleep(Duration::from_secs(2));
    let (ticks, grown) = (
        cpu_ticks(pid) - t0,
        std::fs::metadata(&log).unwrap().len() - size0,
    );
    eprintln!(
        "out of fds for 2 s: {ticks} CPU ticks, log +{grown} bytes, {} accept-failure lines",
        lines("accept failed")
    );
    assert!(ticks <= 10, "the daemon spins: {ticks} ticks in 2 s");
    assert_eq!(lines("accept failed"), 1, "logged once");
    // The ones it took are served meanwhile.
    held[0]
        .write_all(b"{\"id\":1,\"cmd\":\"list_outputs\"}\n")
        .unwrap();
    held[0]
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut line = String::new();
    BufReader::new(held[0].try_clone().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.starts_with("{\"id\":1,\"ok\":["), "{line}");
    // They leave: the backlog drains and a new client is served, under the same limit.
    drop(held);
    let until = Instant::now() + Duration::from_secs(5);
    let mut served = None;
    while Instant::now() < until && served.is_none() {
        served = Client::connect(&socket())
            .ok()
            .and_then(|(mut c, _)| c.call("list_outputs", json!({})).ok());
    }
    assert!(served.is_some(), "served again after the clients left");
    set_nofile(pid, old.rlim_cur);
    std::thread::sleep(Duration::from_millis(300)); // every client that left is reaped

    // The client cap: 32 are kept, the rest closed at once.
    let mut conns: Vec<UnixStream> = (0..40)
        .map(|_| UnixStream::connect(socket()).unwrap())
        .collect();
    let mut kept = 0;
    for (i, c) in conns.iter_mut().enumerate() {
        c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let _ = c.write_all(
            format!("{{\"id\":{i},\"cmd\":\"hello\",\"args\":{{\"client\":\"ctl\"}}}}\n")
                .as_bytes(),
        );
        let mut line = String::new();
        if BufReader::new(c.try_clone().unwrap())
            .read_line(&mut line)
            .is_ok_and(|n| n > 0)
        {
            kept += 1;
        }
    }
    assert_eq!(kept, freeseriesd::ipc::MAX_CLIENTS, "kept {kept} of 40");
    assert_eq!(lines("clients connected"), 1, "the cap is logged once");
    drop(conns);

    signal(pid, libc::SIGTERM);
    let (status, _) =
        wait(&mut d, Duration::from_secs(1)).expect("SIGTERM: still running after 1 s");
    assert_eq!(status.code(), Some(0));
}

#[test]
#[ignore]
fn pipewire_gone_exits_75() {
    let mut d = start();
    let pw: u32 = std::env::var("SANDBOX_PW_PID").unwrap().parse().unwrap();
    signal(pw, libc::SIGKILL);
    let (status, took) =
        wait(&mut d, Duration::from_secs(2)).expect("still running 2 s after PipeWire died");
    assert_eq!(status.code(), Some(75), "{status:?}");
    eprintln!("PipeWire killed to exit: {took:?}");
    assert!(!socket().exists());

    // Without PipeWire, start-up retries for 10 s; SIGTERM meanwhile is still a session end (exit 0).
    let mut d = spawn("freeseriesd-retry-term.log");
    let until = Instant::now() + Duration::from_secs(2);
    while !socket().exists() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        socket().exists(),
        "the socket is bound before PipeWire is reached"
    );
    std::thread::sleep(Duration::from_secs(1));
    signal(d.0.id(), libc::SIGTERM);
    let (status, took) = wait(&mut d, Duration::from_millis(500))
        .expect("SIGTERM during the connect retry: still running after 500 ms");
    assert_eq!(status.code(), Some(0), "{status:?}");
    eprintln!("SIGTERM during the connect retry to exit: {took:?}");
    assert!(!socket().exists(), "the socket file is removed");

    // Left alone, it gives up after 10 s with 75.
    let mut d = spawn("freeseriesd-retry-75.log");
    let (status, took) =
        wait(&mut d, Duration::from_secs(13)).expect("still running 13 s without PipeWire");
    assert_eq!(status.code(), Some(75), "{status:?}");
    assert!(took >= Duration::from_secs(9), "gave up after {took:?}");
    eprintln!("no PipeWire to exit 75: {took:?}");
    assert!(!socket().exists());
}
