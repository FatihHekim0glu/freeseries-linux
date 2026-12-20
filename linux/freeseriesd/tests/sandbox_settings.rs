//! The daemon owns settings.json (WP20 acceptance), against the PipeWire sandbox. Ignored by default;
//! one test per sandbox:
//!
//! ```sh
//! for t in state_patch_events_and_file throttled_writes_under_a_burst sigterm_flushes_and_restart_reads_back; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_settings -- --ignored --exact $t
//! done
//! ```
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use freeseriesd::ipc::client::Client;
use serde_json::{Value, json};

fn run_dir() -> PathBuf {
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    assert!(
        std::env::var_os("SANDBOX_DIR").is_some() && !run.starts_with("/run/user"),
        "run inside tools/pw-sandbox/run.sh"
    );
    run
}

fn socket() -> PathBuf {
    run_dir().join("freeseries/daemon.sock")
}

fn settings_file() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("freeseries/settings.json")
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn start() -> Daemon {
    let log = std::fs::File::create(
        PathBuf::from(std::env::var_os("SANDBOX_DIR").unwrap()).join("freeseriesd-settings.log"),
    )
    .unwrap();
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

/// A raw client that sees events: the window.
struct Ui(BufReader<UnixStream>, UnixStream, u64);

impl Ui {
    fn new() -> Ui {
        Ui::hello("ui")
    }
    fn hello(kind: &str) -> Ui {
        let s = UnixStream::connect(socket()).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut ui = Ui(BufReader::new(s.try_clone().unwrap()), s, 0);
        ui.call("hello", json!({ "client": kind, "pid": 1 }))
            .unwrap();
        ui
    }
    /// One request whose `args` text is sent as written; the reply line as the daemon wrote it.
    fn call_text(&mut self, cmd: &str, args: &str) -> String {
        self.2 += 1;
        let id = self.2;
        self.1
            .write_all(format!("{{\"id\":{id},\"cmd\":\"{cmd}\",\"args\":{args}}}\n").as_bytes())
            .unwrap();
        loop {
            let mut line = String::new();
            self.1
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            assert!(self.0.read_line(&mut line).unwrap() > 0, "reply");
            if line.starts_with(&format!("{{\"id\":{id},")) {
                return line;
            }
        }
    }
    /// The next `settings-changed` line, as written.
    fn event_text(&mut self, within: Duration) -> Option<String> {
        self.1.set_read_timeout(Some(within)).unwrap();
        loop {
            let mut line = String::new();
            match self.0.read_line(&mut line) {
                Ok(n) if n > 0 => {
                    if line.starts_with("{\"event\":\"settings-changed\"") {
                        return Some(line);
                    }
                }
                _ => return None,
            }
        }
    }
    fn call(&mut self, cmd: &str, args: Value) -> Result<Value, String> {
        self.2 += 1;
        let id = self.2;
        self.1
            .write_all(format!("{}\n", json!({ "id": id, "cmd": cmd, "args": args })).as_bytes())
            .unwrap();
        loop {
            let m = self.read().expect("reply");
            if m["id"] == id {
                return match m.get("err") {
                    Some(e) => Err(e.as_str().unwrap().to_string()),
                    None => Ok(m["ok"].clone()),
                };
            }
        }
    }
    fn read(&mut self) -> Option<Value> {
        let mut line = String::new();
        match self.0.read_line(&mut line) {
            Ok(n) if n > 0 => Some(serde_json::from_str(&line).unwrap()),
            _ => None,
        }
    }
    /// Events that arrive within `d`.
    fn events(&mut self, d: Duration) -> Vec<Value> {
        self.1.set_read_timeout(Some(d)).unwrap();
        let mut got = Vec::new();
        while let Some(m) = self.read() {
            // Only settings events: the daemon also nudges `devices` and `apps` when the graph changes.
            if m.get("event") == Some(&json!("settings-changed")) {
                got.push(m);
            }
        }
        self.1
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        got
    }
}

fn wait_for_file(f: &std::path::Path, within: Duration) {
    let until = Instant::now() + within;
    while !f.exists() {
        assert!(Instant::now() < until, "{} was not written", f.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore]
fn state_patch_events_and_file() {
    let file = settings_file();
    let _ = std::fs::remove_file(&file);
    let _d = start();
    let mut ui = Ui::new();
    let (mut ctl, hello) = Client::connect(&socket()).unwrap();
    assert!(
        hello["owns"]
            .as_array()
            .unwrap()
            .contains(&json!("settings"))
    );

    // First start: nothing stored yet, the UI is told to upload its localStorage.
    assert_eq!(ui.call("state_get", json!({})), Ok(json!({})));
    assert!(!file.exists());

    // A patch from ctl: shallow merge, written within 500 ms (+ slack), event to the window.
    let t0 = Instant::now();
    ctl.call(
        "settings_patch",
        json!({ "patch": { "balance": 0.25, "hotkeys": false, "futureKey": { "k": [1, 2] } } }),
    )
    .unwrap();
    let events = ui.events(Duration::from_millis(300));
    assert_eq!(
        events,
        [
            json!({ "event": "settings-changed", "data": { "balance": 0.25, "hotkeys": false, "futureKey": { "k": [1, 2] } } })
        ]
    );
    wait_for_file(&file, Duration::from_millis(900));
    assert!(
        t0.elapsed() >= Duration::from_millis(450),
        "written before the debounce: {:?}",
        t0.elapsed()
    );
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(
        file.parent()
            .unwrap()
            .metadata()
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["balance"], 0.25);
    assert_eq!(written["hotkeys"], false);
    assert_eq!(
        written["futureKey"],
        json!({ "k": [1, 2] }),
        "unknown fields survive"
    );
    assert_eq!(written["autoSwitch"], true, "the rest is the defaults");

    // A patch from ctl is not the window's one-time import: state_get still says "upload yours".
    assert_eq!(ui.call("state_get", json!({})), Ok(json!({})));
    // The window's first patch ends that; state_get is then what is stored, and the sender gets no echo.
    ui.call("settings_patch", json!({ "patch": { "bypass": true } }))
        .unwrap();
    let state = ui.call("state_get", json!({})).unwrap();
    assert_eq!(state["balance"], 0.25);
    assert!(
        ui.events(Duration::from_millis(300)).is_empty(),
        "the sender gets no event"
    );
    assert_eq!(ctl.call("state_get", json!({})).unwrap()["bypass"], true);
    // A patch that changes nothing is silent.
    ctl.call("settings_patch", json!({ "patch": { "bypass": true } }))
        .unwrap();
    assert!(ui.events(Duration::from_millis(200)).is_empty());

    // Bad arguments are errors, not crashes.
    assert!(
        ui.call("settings_patch", json!({}))
            .unwrap_err()
            .contains("patch")
    );
    assert!(
        ui.call("settings_patch", json!({ "patch": [1] }))
            .unwrap_err()
            .contains("object")
    );
    assert!(ui.call("settings_patch", json!({ "patch": "x" })).is_err());
}

#[test]
#[ignore]
fn throttled_writes_under_a_burst() {
    let file = settings_file();
    let _ = std::fs::remove_file(&file);
    let _d = start();
    let mut ui = Ui::new();
    // 30 patches a second for 4 s while a poller counts how often the file is replaced (inode changes).
    let poll = {
        let file = file.clone();
        std::thread::spawn(move || {
            let mut inodes = Vec::new();
            let end = Instant::now() + Duration::from_millis(4600);
            while Instant::now() < end {
                if let Ok(m) = std::fs::metadata(&file)
                    && inodes.last() != Some(&m.ino())
                {
                    inodes.push(m.ino());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            inodes.len()
        })
    };
    let t0 = Instant::now();
    for i in 0..120u32 {
        ui.call(
            "settings_patch",
            json!({ "patch": { "balance": f64::from(i) / 200.0 } }),
        )
        .unwrap();
        let next = t0 + Duration::from_millis(u64::from(i + 1) * 1000 / 30);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let writes = poll.join().unwrap();
    // 4 s of patches: the first write 500 ms in, then every 500 ms, one more for the tail: 2/s at most.
    assert!(
        (6..=10).contains(&writes),
        "{writes} writes for 120 patches in 4 s"
    );
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        written["balance"],
        119.0 / 200.0,
        "the last patch is on disk"
    );
}

#[test]
#[ignore]
fn sigterm_flushes_and_restart_reads_back() {
    let file = settings_file();
    let _ = std::fs::remove_file(&file);
    let mut d = start();
    let mut ui = Ui::new();
    ui.call("settings_patch", json!({ "patch": { "agentToken": "tok", "assignments": { "Firefox": "chat" }, "later": 7 } }))
        .unwrap();
    assert!(!file.exists(), "still inside the debounce");
    assert_eq!(unsafe { libc::kill(d.0.id() as i32, libc::SIGTERM) }, 0);
    let status = d.0.wait().unwrap();
    assert_eq!(status.code(), Some(0));
    let written: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        written["agentToken"], "tok",
        "the pending write was flushed at exit"
    );
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);

    // A restart reads it back, unknown fields included, and a stale temp file of a killed writer is swept.
    let tmp = file.with_file_name(".settings.json.99999.tmp");
    std::fs::write(&tmp, "{\"agentToken\":\"leak\"}").unwrap();
    let _d2 = start();
    let (mut ctl, _) = Client::connect(&socket()).unwrap();
    let state = ctl.call("state_get", json!({})).unwrap();
    assert_eq!(state["agentToken"], "tok");
    assert_eq!(state["assignments"], json!({ "Firefox": "chat" }));
    assert_eq!(state["later"], 7);
    assert!(!tmp.exists(), "the stale temp file is removed at start");
}

/// Records keep JavaScript's key order through the socket and the file (the library and follow-output
/// depend on it): a patch with unsorted keys comes back unsorted from `state_get`, from the file and
/// in the event, and a type-reset value is reported as the value the daemon holds.
#[test]
#[ignore]
fn key_order_survives_rpc_and_file() {
    let file = settings_file();
    let _ = std::fs::remove_file(&file);
    let _d = start();
    let mut ui = Ui::new();
    let mut ctl = Ui::hello("ctl");
    let patch = r#"{"assignments":{"zoom":"main","Firefox":"chat","10":"media","9":"main"},"channels":{"main":{"presetName":"B"},"media":{"presetName":"C"},"chat":{"presetName":"A"}}}"#;
    let reply = ui.call_text("settings_patch", &format!("{{\"patch\":{patch}}}"));
    assert!(reply.contains("\"ok\":null"), "{reply}");
    let state = ui.call_text("state_get", "{}");
    let a = state.find("\"assignments\":").unwrap();
    // JavaScript order: integer-like keys ascending, then insertion order (not sorted: zoom < Firefox).
    assert!(
        state[a..].starts_with(
            r#""assignments":{"9":"main","10":"media","zoom":"main","Firefox":"chat"}"#
        ),
        "{state}"
    );
    let c = state.find("\"channels\":").unwrap();
    let order: Vec<usize> = ["\"main\":{", "\"media\":{", "\"chat\":{"]
        .iter()
        .map(|k| c + state[c..].find(k).unwrap())
        .collect();
    assert!(order[0] < order[1] && order[1] < order[2], "{state}");
    std::thread::sleep(Duration::from_millis(900));
    let text = std::fs::read_to_string(&file).unwrap();
    let c = text.find("\"channels\":").unwrap();
    let order: Vec<usize> = ["\"main\":{", "\"media\":{", "\"chat\":{"]
        .iter()
        .map(|k| c + text[c..].find(k).unwrap())
        .collect();
    assert!(order[0] < order[1] && order[1] < order[2], "{text}");

    // The event to the window keeps the sender's order, and carries what the daemon holds.
    let reply = ctl.call_text(
        "settings_patch",
        r#"{"patch":{"assignments":{"z":"main","b":"chat"},"loud":"x"}}"#,
    );
    assert!(reply.contains("\"ok\":null"), "{reply}");
    let ev = ui.event_text(Duration::from_secs(2)).expect("event");
    assert_eq!(
        ev.trim_end(),
        r#"{"event":"settings-changed","data":{"assignments":{"z":"main","b":"chat"},"loud":false}}"#
    );
}
