//! The daemon skeleton against the PipeWire sandbox (WP06 acceptance). Ignored by default: run inside
//! `tools/pw-sandbox/run.sh`, one test per sandbox, because the last one kills the sandbox's PipeWire:
//!
//! ```sh
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_daemon -- --ignored --exact lists_outputs_and_ends_on_sigterm
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_daemon -- --ignored --exact quit_from_ctl_exits_zero
//! tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_daemon -- --ignored --exact pipewire_gone_exits_75
//! ```
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use freeseriesd::ipc::client::Client;
use serde_json::{Value, json};

fn sandbox() -> PathBuf {
    let dir = std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh");
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    assert!(!run.starts_with("/run/user"), "refusing to run against the live session");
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

/// Starts the daemon and waits until it answers: it binds its socket before it connects to PipeWire,
/// and answers only once the registry roundtrips are done.
fn start() -> Daemon {
    let dir = sandbox();
    let log = std::fs::File::create(dir.join("freeseriesd.log")).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_freeseriesd"))
        .arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    let d = Daemon(child);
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
        std::io::Read::read_to_string(&mut self.0, &mut all).unwrap();
        all
    }
    fn next(&mut self) -> Value {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line:?}"))
    }
}

#[test]
#[ignore]
fn lists_outputs_and_ends_on_sigterm() {
    let mut d = start();

    let (mut ctl, hello) = Client::connect(&socket()).unwrap();
    assert_eq!(hello["protocol"], 1);
    assert_eq!(hello["platform"], "linux");
    assert_eq!(hello["instance"], "release");
    assert_eq!(hello["owns"], json!([]));
    assert_eq!(hello["virtualMic"], true);

    let outputs = ctl.call("list_outputs", json!({})).unwrap();
    let ids: Vec<&str> = outputs.as_array().unwrap().iter().map(|d| d["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&"pw:test.headphones") && ids.contains(&"pw:test.speakers"), "{outputs:#}");
    let hp = outputs.as_array().unwrap().iter().find(|d| d["id"] == "pw:test.headphones").unwrap();
    assert_eq!((hp["name"].as_str(), hp["channels"].as_u64(), hp["sampleRate"].as_u64()), (Some("Arctis Nova Pro Wireless"), Some(2), Some(48_000)));
    assert!(hp.get("role").is_none() && hp.get("usb").is_none(), "{hp}");
    assert!(ctl.call("no_such_command", json!({})).unwrap_err().contains("unknown command"));

    // A peer that writes its requests and shuts down its side still gets every reply (`socat`-style).
    let mut once = UnixStream::connect(socket()).unwrap();
    once.write_all(b"{\"id\":1,\"cmd\":\"hello\",\"args\":{\"client\":\"ctl\"}}\n{\"id\":2,\"cmd\":\"list_outputs\"}\nnot json\n").unwrap();
    once.shutdown(std::net::Shutdown::Write).unwrap();
    let mut replies = String::new();
    std::io::Read::read_to_string(&mut once, &mut replies).unwrap();
    let replies: Vec<Value> = replies.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(replies.len(), 3, "{replies:?}");
    assert_eq!((replies[0]["id"].clone(), replies[1]["id"].clone(), replies[2]["id"].clone()), (json!(1), json!(2), Value::Null));
    assert!(replies[1]["ok"].is_array() && replies[2]["err"].as_str().unwrap().starts_with("not JSON"));

    // One window: a second UI's hello is refused and the first is raised.
    let mut ui1 = Raw::new();
    ui1.send(json!({ "id": 1, "cmd": "hello", "args": { "client": "ui", "pid": 1 } }));
    assert_eq!(ui1.next()["id"], 1);
    let mut ui2 = Raw::new();
    ui2.send(json!({ "id": 9, "cmd": "hello", "args": { "client": "ui", "pid": 2, "token": "t0k", "page": "mixer" } }));
    assert_eq!(ui2.next(), json!({ "id": 9, "err": "already-open" }));
    assert_eq!(ui1.next(), json!({ "event": "raise", "data": { "token": "t0k", "page": "mixer" } }));

    // Unplugging the headset tells the window, once per burst (the node and its ports go together).
    let fake = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/pw-sandbox/fake-device.sh");
    assert!(Command::new(fake).arg("stop").stdout(Stdio::null()).status().unwrap().success());
    assert_eq!(ui1.next(), json!({ "event": "devices", "data": null }));
    let outputs = ctl.call("list_outputs", json!({})).unwrap();
    assert!(!outputs.to_string().contains("pw:test.headphones"), "{outputs}");

    // A second daemon of the same instance stops at once.
    let second = Command::new(env!("CARGO_BIN_EXE_freeseriesd")).arg("run").stderr(Stdio::null()).status().unwrap();
    assert_eq!(second.code(), Some(1));

    signal(d.0.id(), libc::SIGTERM);
    let (status, took) = wait(&mut d, Duration::from_secs(1)).expect("SIGTERM: still running after 1 s");
    assert_eq!(status.code(), Some(0), "{status:?}");
    eprintln!("SIGTERM to exit: {took:?}");
    assert!(!socket().exists(), "the socket file is removed");
    assert_eq!(ui1.rest(), "", "no quit event at session end, just the end of the stream");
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
    assert_eq!(ui.next(), json!({ "event": "quit", "data": null }), "the window is told to close");
    let (status, _) = wait(&mut d, Duration::from_secs(1)).expect("quit: still running after 1 s");
    assert_eq!(status.code(), Some(0));
}

#[test]
#[ignore]
fn pipewire_gone_exits_75() {
    let mut d = start();
    let pw: u32 = std::env::var("SANDBOX_PW_PID").unwrap().parse().unwrap();
    signal(pw, libc::SIGKILL);
    let (status, took) = wait(&mut d, Duration::from_secs(2)).expect("still running 2 s after PipeWire died");
    assert_eq!(status.code(), Some(75), "{status:?}");
    eprintln!("PipeWire killed to exit: {took:?}");
}
