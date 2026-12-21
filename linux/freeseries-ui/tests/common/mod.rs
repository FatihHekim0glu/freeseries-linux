//! Interaction test harness for the native window (see README.md, "Interaction tests"). Runs only inside
//! tools/linux/slint-uitest.sh: a private compositor, runtime dir, D-Bus, PipeWire and daemon. One window at a time
//! (the daemon allows one UI), so tests take `serial()`.
#![allow(dead_code)]
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

static SERIAL: Mutex<()> = Mutex::new(());
pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Scratch dir of the sandbox (logs, screenshots, sockets).
pub fn work_dir() -> PathBuf {
    PathBuf::from(std::env::var("W").expect("W: run through tools/linux/slint-uitest.sh"))
}
fn guard() {
    let rt = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    assert!(!rt.starts_with("/run/user/") && std::env::var("WAYLAND_DISPLAY").as_deref() == Ok("fsw-ui"), "not inside the sandbox: run tools/linux/slint-uitest.sh");
}

/// Quotes one word for the window's command line.
pub fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `freeseriesd ctl <cmd> [args]` against the sandbox daemon (a second client: the daemon's own view of things).
pub fn ctl(cmd: &str, args: Value) -> Value {
    ctl_try(cmd, args).unwrap_or_else(|e| panic!("ctl {cmd}: {e}"))
}
/// `freeseriesd ctl`, the daemon's own answer: `Err(message)` when it refuses the command.
pub fn ctl_try(cmd: &str, args: Value) -> Result<Value, String> {
    let d = std::env::var("D").expect("D (daemon binary)");
    let out = Command::new(d).args(["ctl", cmd, &args.to_string()]).output().expect("freeseriesd ctl");
    if out.status.success() { Ok(serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}
/// One key of the daemon's settings (`state_get` is the flat settings object; a key never written is Null).
pub fn setting(key: &str) -> Value {
    ctl("state_get", json!({})).get(key).cloned().unwrap_or(Value::Null)
}
/// Polls the daemon (the tests, not the window, wait) until `f(setting(key))` holds; panics with the last value.
pub fn wait_setting(key: &str, ms: u64, f: impl Fn(&Value) -> bool) -> Value {
    let t = Instant::now();
    loop {
        let v = setting(key);
        if f(&v) {
            return v;
        }
        assert!(t.elapsed() < Duration::from_millis(ms), "daemon setting '{key}' is {v} after {ms} ms");
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub struct Ui {
    child: Option<Child>,
    r: BufReader<UnixStream>,
    w: UnixStream,
    pub log: PathBuf,
    name: String,
}

impl Ui {
    /// Starts the window (`--page <page>` when given) and waits until it answers.
    pub fn start(name: &str, page: Option<&str>) -> Ui {
        guard();
        let w = work_dir();
        let sock = w.join(format!("ui-{name}.sock"));
        let log = w.join(format!("ui-{name}.log"));
        let _ = std::fs::remove_file(&sock);
        let mut c = Command::new(env!("CARGO_BIN_EXE_freeseries-ui"));
        if let Some(p) = page {
            c.args(["--page", p]);
        }
        let f = std::fs::File::create(&log).unwrap();
        let child = c.env("FREESERIES_UITEST_SOCK", &sock).stdin(Stdio::null()).stdout(f.try_clone().unwrap()).stderr(f).spawn().expect("spawn freeseries-ui");
        let t = Instant::now();
        let s = loop {
            if let Ok(s) = UnixStream::connect(&sock) {
                break s;
            }
            assert!(t.elapsed() < Duration::from_secs(15), "window did not open its test socket:\n{}", std::fs::read_to_string(&log).unwrap_or_default());
            std::thread::sleep(Duration::from_millis(50));
        };
        s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut ui = Ui { child: Some(child), r: BufReader::new(s.try_clone().unwrap()), w: s, log, name: name.into() };
        assert_eq!(ui.cmd("ping").unwrap(), "\"pong\"");
        ui
    }

    /// Raw command; `Ok(json text)` or `Err(message)`.
    pub fn cmd(&mut self, line: &str) -> Result<String, String> {
        writeln!(self.w, "{line}").map_err(|e| e.to_string())?;
        let mut a = String::new();
        let n = self.r.read_line(&mut a).map_err(|e| format!("{line}: {e}"))?;
        if n == 0 {
            return Err("window closed".into());
        }
        let a = a.trim_end();
        match a.split_once(' ') {
            Some(("ok", v)) => Ok(v.into()),
            Some(("err", e)) => Err(e.into()),
            _ => Err(format!("bad answer '{a}'")),
        }
    }
    pub fn json(&mut self, line: &str) -> Value {
        let a = self.cmd(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        serde_json::from_str(&a).unwrap_or(Value::Null)
    }
    fn ok(&mut self, line: String) {
        if let Err(e) = self.cmd(&line) {
            panic!("{line}: {e}\n(window log: {})", self.log.display());
        }
    }

    /// Click the centre of the element (selector: label, `has:part`, `id:Comp::name`, optional `#n`).
    pub fn click(&mut self, sel: &str) {
        self.ok(format!("click {}", q(sel)));
    }
    /// Moves the pointer onto the element's centre (hover states, tooltips).
    pub fn hover(&mut self, sel: &str) {
        self.ok(format!("hover {}", q(sel)));
    }
    /// A control that takes keyboard focus describes itself "focused" (accessible-description) while it has it.
    pub fn focused(&mut self, sel: &str) -> bool {
        self.get(sel).is_some_and(|e| e["description"] == "focused")
    }
    /// Presses Tab until the control is focused (at most `max` presses); the number of presses.
    pub fn tab_to(&mut self, sel: &str, max: usize) -> usize {
        for i in 0..=max {
            if self.focused(sel) {
                return i;
            }
            self.key("Tab");
        }
        panic!("Tab never reached {sel} in {max} presses");
    }
    pub fn click_xy(&mut self, x: f32, y: f32) {
        self.ok(format!("clickxy {x} {y}"));
    }
    pub fn dblclick_xy(&mut self, x: f32, y: f32) {
        self.ok(format!("dblclickxy {x} {y}"));
    }
    /// Wheel at a window position.
    pub fn wheel_xy(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.ok(format!("wheelxy {x} {y} {dx} {dy}"));
    }
    /// Drag from the centre of the element by (dx, dy) logical pixels.
    pub fn drag(&mut self, sel: &str, dx: f32, dy: f32) {
        self.ok(format!("drag {} {dx} {dy}", q(sel)));
    }
    pub fn drag_xy(&mut self, a: (f32, f32), b: (f32, f32)) {
        self.ok(format!("dragxy {} {} {} {}", a.0, a.1, b.0, b.1));
    }
    /// Wheel over the element's centre (positive dy scrolls the content up, as a wheel does in Slint).
    pub fn wheel(&mut self, sel: &str, dx: f32, dy: f32) {
        self.ok(format!("wheel {} {dx} {dy}", q(sel)));
    }
    pub fn type_text(&mut self, text: &str) {
        self.ok(format!("type {}", q(text)));
    }
    /// `Enter`, `Escape`, `Tab`, `Up`, `Ctrl+a`, `x`, ...
    pub fn key(&mut self, k: &str) {
        self.ok(format!("key {}", q(k)));
    }
    /// Sets the text of a text field by its accessible label.
    pub fn set_text(&mut self, sel: &str, text: &str) {
        self.ok(format!("set {} {}", q(sel), q(text)));
    }
    /// The element's state: `{role,label,value,checked,enabled,id,x,y,w,h}`; None when not on screen.
    pub fn get(&mut self, sel: &str) -> Option<Value> {
        self.cmd(&format!("get {}", q(sel))).ok().and_then(|a| serde_json::from_str(&a).ok())
    }
    pub fn exists(&mut self, sel: &str) -> bool {
        self.get(sel).is_some()
    }
    pub fn checked(&mut self, sel: &str) -> bool {
        self.get(sel).unwrap_or_else(|| panic!("no element '{sel}'"))["checked"].as_bool().unwrap_or(false)
    }
    /// Every element with an accessible role.
    pub fn list(&mut self) -> Vec<Value> {
        self.json("list").as_array().cloned().unwrap_or_default()
    }
    pub fn labels(&mut self) -> Vec<String> {
        self.list().iter().filter_map(|e| e["label"].as_str().map(str::to_string)).collect()
    }
    /// The visible page: `{page, channel, comparing}`.
    pub fn page(&mut self) -> Value {
        self.json("page")
    }
    pub fn shot(&mut self, name: &str) -> PathBuf {
        let p = work_dir().join(format!("{}-{name}.png", self.name));
        self.ok(format!("shot {}", q(p.to_str().unwrap())));
        p
    }
    /// Polls (no timers in the window: the test waits) until `f` holds or `ms` pass.
    pub fn wait(&mut self, what: &str, ms: u64, mut f: impl FnMut(&mut Ui) -> bool) {
        let t = Instant::now();
        while !f(self) {
            if t.elapsed() > Duration::from_millis(ms) {
                self.shot("timeout");
                panic!("timed out ({ms} ms) waiting for {what}; screenshot {}-timeout.png in {}", self.name, work_dir().display());
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    /// Scrolls the page under the pointer (wheel at the middle of the content area) until the element is reachable:
    /// the element query skips what a Flickable clips.
    pub fn reveal(&mut self, sel: &str) {
        for _ in 0..40 {
            if self.exists(sel) {
                return;
            }
            self.ok("wheelxy 620 400 0 -120".into());
            std::thread::sleep(Duration::from_millis(30));
        }
        panic!("'{sel}' is not on the page");
    }
    pub fn wait_for(&mut self, sel: &str) {
        self.wait(&format!("element '{sel}'"), 5000, |u| u.exists(sel));
    }
    pub fn wait_page(&mut self, page: &str) {
        self.wait(&format!("page '{page}'"), 5000, |u| u.page()["page"] == page);
    }
    pub fn wait_gone(&mut self, sel: &str) {
        self.wait(&format!("'{sel}' to disappear"), 5000, |u| !u.exists(sel));
    }

    /// A `freeseries-ui` of this sandbox (same XDG_RUNTIME_DIR) is still running: pids.
    pub fn windows_left() -> Vec<u32> {
        let rt = format!("XDG_RUNTIME_DIR={}", std::env::var("XDG_RUNTIME_DIR").unwrap_or_default());
        let mut v = Vec::new();
        for e in std::fs::read_dir("/proc").unwrap().flatten() {
            let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
            let env = std::fs::read(format!("/proc/{pid}/environ")).unwrap_or_default();
            if comm.trim() == "freeseries-ui" && env.split(|b| *b == 0).any(|l| l == rt.as_bytes()) {
                v.push(pid);
            }
        }
        v
    }
    pub fn pid(&self) -> u32 {
        self.child.as_ref().map(|c| c.id()).unwrap_or(0)
    }
    /// Waits for the process to end by itself (after `close`); its exit code.
    pub fn wait_exit(&mut self, ms: u64) -> Option<i32> {
        let t = Instant::now();
        let c = self.child.as_mut()?;
        loop {
            if let Ok(Some(s)) = c.try_wait() {
                self.child = None;
                return s.code();
            }
            if t.elapsed() > Duration::from_millis(ms) {
                return None;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

impl Drop for Ui {
    /// A window still running (a failed test) is ours: stop it so nothing is left behind.
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
