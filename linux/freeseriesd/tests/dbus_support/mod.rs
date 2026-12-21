//! Fake desktop services and a harness for the D-Bus tests (WP14). Test tooling, not daemon code: threads
//! are fine here.
//!
//! One connection to the private session bus owns `org.kde.StatusNotifierWatcher`,
//! `org.freedesktop.Notifications` and `org.freedesktop.systemd1`, like kded6, plasmashell and the user
//! manager do on a real desktop. Every call is logged as one line (`watcher Register ...`,
//! `notify Notify ...`, `systemd StopUnit ...`) so tests assert the exact calls. The fake systemd keeps a
//! unit table, and `StartTransientUnit` runs the unit's `ExecStart` with its `Environment` (like the real
//! one, minus the cgroup), so the recorder script that stands in for the UI really runs.
//!
//! Needs a private bus: run under `tools/pw-sandbox/run.sh` (its `dbus-run-session`), never on the user's.
#![allow(dead_code, clippy::type_complexity)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dbus::Message;
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::channel::{BusType, Channel};
use dbus_crossroads::{Crossroads, IfaceBuilder};
use serde_json::{Value, json};

pub const WATCHER: &str = "org.kde.StatusNotifierWatcher";
pub const NOTIFY: &str = "org.freedesktop.Notifications";
pub const SYSTEMD: &str = "org.freedesktop.systemd1";

/// The sandbox's directory, and a refusal to run against the live session.
pub fn sandbox() -> PathBuf {
    let dir = std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh");
    let run = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap());
    assert!(
        !run.starts_with("/run/user"),
        "refusing to run against the live session"
    );
    let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").expect("a private session bus");
    assert!(
        !bus.contains("/run/user/"),
        "refusing to run on the live session bus: {bus}"
    );
    PathBuf::from(dir)
}

pub fn socket() -> PathBuf {
    PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("freeseries/daemon.sock")
}

#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, line: String) {
        self.0.lock().unwrap().push(line);
    }
    pub fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
    /// The lines that start with `prefix`.
    pub fn with(&self, prefix: &str) -> Vec<String> {
        self.lines()
            .into_iter()
            .filter(|l| l.starts_with(prefix))
            .collect()
    }
    pub fn count(&self, prefix: &str) -> usize {
        self.with(prefix).len()
    }
    /// Waits until at least `n` lines start with `prefix`; returns them.
    pub fn wait(&self, prefix: &str, n: usize, limit: Duration) -> Vec<String> {
        let until = Instant::now() + limit;
        loop {
            let got = self.with(prefix);
            if got.len() >= n {
                return got;
            }
            if Instant::now() > until {
                panic!(
                    "waited {limit:?} for {n} x {prefix:?}; log so far:\n{}",
                    self.lines().join("\n")
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[derive(Clone, Debug)]
struct Unit {
    name: String,
    load: String,
    active: String,
    file: String,
}

struct Watcher {
    items: Vec<String>,
    log: Log,
}

struct Sd {
    units: Vec<Unit>,
    log: Log,
    /// `StartTransientUnit` runs the command line (as the real manager would).
    run: bool,
    fail_transient: bool,
    /// Transient units started, as `ListUnitsByPatterns` sees them while "running".
    transient: Vec<String>,
    env: Vec<(String, String)>,
    children: Vec<Child>,
}

type UnitRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    dbus::Path<'static>,
    u32,
    String,
    dbus::Path<'static>,
);

impl Sd {
    fn row(u: &Unit) -> UnitRow {
        (
            u.name.clone(),
            String::new(),
            u.load.clone(),
            u.active.clone(),
            "running".into(),
            String::new(),
            "/".into(),
            0,
            String::new(),
            "/".into(),
        )
    }
}

/// The fake services, running on their own thread until dropped.
pub struct Mocks {
    pub log: Log,
    tx: mpsc::Sender<String>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn connect(names: &[&str]) -> Channel {
    let ch = Channel::get_private(BusType::Session).expect("session bus");
    for name in names {
        let m = Message::new_method_call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "RequestName",
        )
        .unwrap()
        .append2(*name, 4u32);
        let r = ch
            .send_with_reply_and_block(m, Duration::from_secs(5))
            .expect("RequestName");
        assert_eq!(r.read1::<u32>().unwrap(), 1, "could not own {name}");
    }
    ch
}

fn flatten(a: &dyn RefArg, out: &mut Vec<String>) {
    if let Some(s) = a.as_str() {
        out.push(s.to_string());
    } else if let Some(it) = a.as_iter() {
        for x in it {
            flatten(x, out);
        }
    }
}

impl Mocks {
    /// `units`: the user manager's unit table, `(name, load, active, file state)`. `run`: whether
    /// `StartTransientUnit` really runs the command; `env` is what such a process gets besides the unit's own.
    pub fn start(units: &[(&str, &str, &str, &str)], run: bool, env: &[(&str, &str)]) -> Mocks {
        let log = Log::default();
        let (tx, rx) = mpsc::channel::<String>();
        let units: Vec<Unit> = units
            .iter()
            .map(|(n, l, a, f)| Unit {
                name: n.to_string(),
                load: l.to_string(),
                active: a.to_string(),
                file: f.to_string(),
            })
            .collect();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let (ready_tx, ready_rx) = mpsc::channel();
        let l = log.clone();
        let thread = std::thread::spawn(move || {
            let ch = connect(&[WATCHER, NOTIFY, SYSTEMD]);
            let mut cr = Crossroads::new();

            let watcher = cr.register(WATCHER, |b: &mut IfaceBuilder<Watcher>| {
                b.method(
                    "RegisterStatusNotifierItem",
                    ("service",),
                    (),
                    |ctx, w: &mut Watcher, (service,): (String,)| {
                        w.log.push(format!("watcher Register {service}"));
                        w.items.push(service.clone());
                        ctx.push_msg(ctx.make_signal("StatusNotifierItemRegistered", (service,)));
                        Ok(())
                    },
                );
                b.property("RegisteredStatusNotifierItems")
                    .get(|_, w: &mut Watcher| Ok(w.items.clone()));
                // KDE's watcher says true even with no host (pre-work).
                b.property("IsStatusNotifierHostRegistered")
                    .get(|_, _| Ok(true));
                b.property("ProtocolVersion").get(|_, _| Ok(0i32));
            });
            cr.insert(
                "/StatusNotifierWatcher",
                &[watcher],
                Watcher {
                    items: vec![],
                    log: l.clone(),
                },
            );

            let notify = cr.register(NOTIFY, |b: &mut IfaceBuilder<(u32, Log)>| {
                b.method(
                    "Notify",
                    ("app_name", "replaces_id", "app_icon", "summary", "body", "actions", "hints", "expire_timeout"),
                    ("id",),
                    |_, st: &mut (u32, Log), a: (String, u32, String, String, String, Vec<String>, PropMap, i32)| {
                        st.0 += 1;
                        let mut hints: Vec<String> = a.6.iter().map(|(k, v)| format!("{k}:{}", v.0.as_str().map(str::to_string).or_else(|| v.0.as_u64().map(|n| n.to_string())).unwrap_or_default())).collect();
                        hints.sort();
                        st.1.push(format!("notify Notify app={} icon={} summary={} body={} actions={} hints={} timeout={}", a.0, a.2, a.3, a.4, a.5.len(), hints.join(","), a.7));
                        Ok((st.0,))
                    },
                );
                b.method("GetCapabilities", (), ("caps",), |_, _: &mut (u32, Log), ()| Ok((vec!["body".to_string()],)));
            });
            cr.insert(
                "/org/freedesktop/Notifications",
                &[notify],
                (0u32, l.clone()),
            );

            let mgr = cr.register("org.freedesktop.systemd1.Manager", |b: &mut IfaceBuilder<Sd>| {
                b.method("ListUnitsByNames", ("names",), ("units",), |_, sd: &mut Sd, (names,): (Vec<String>,)| {
                    sd.log.push(format!("systemd ListUnitsByNames {}", names.join(",")));
                    let rows: Vec<UnitRow> = names
                        .iter()
                        .map(|n| sd.units.iter().find(|u| &u.name == n).map(Sd::row).unwrap_or_else(|| Sd::row(&Unit { name: n.clone(), load: "not-found".into(), active: "inactive".into(), file: String::new() })))
                        .collect();
                    Ok((rows,))
                });
                b.method("ListUnitsByPatterns", ("states", "patterns"), ("units",), |_, sd: &mut Sd, (states, patterns): (Vec<String>, Vec<String>)| {
                    sd.log.push(format!("systemd ListUnitsByPatterns {} {}", states.join(","), patterns.join(",")));
                    let rows: Vec<UnitRow> = sd
                        .transient
                        .iter()
                        .filter(|n| patterns.iter().any(|p| n.starts_with(p.trim_end_matches("@*.service"))))
                        .map(|n| Sd::row(&Unit { name: n.clone(), load: "loaded".into(), active: "active".into(), file: String::new() }))
                        .collect();
                    Ok((rows,))
                });
                b.method("GetUnitFileState", ("name",), ("state",), |_, sd: &mut Sd, (name,): (String,)| {
                    sd.log.push(format!("systemd GetUnitFileState {name}"));
                    match sd.units.iter().find(|u| u.name == name && !u.file.is_empty()) {
                        Some(u) => Ok((u.file.clone(),)),
                        None => Err(dbus_crossroads::MethodErr::from(("org.freedesktop.DBus.Error.FileNotFound", "No such file or directory"))),
                    }
                });
                b.method("StopUnit", ("name", "mode"), ("job",), |_, sd: &mut Sd, (name, mode): (String, String)| {
                    sd.log.push(format!("systemd StopUnit {name} {mode}"));
                    if let Some(u) = sd.units.iter_mut().find(|u| u.name == name) {
                        u.active = "inactive".into();
                    }
                    Ok((dbus::Path::from("/org/freedesktop/systemd1/job/1"),))
                });
                b.method("StartUnit", ("name", "mode"), ("job",), |_, sd: &mut Sd, (name, mode): (String, String)| {
                    sd.log.push(format!("systemd StartUnit {name} {mode}"));
                    if let Some(u) = sd.units.iter_mut().find(|u| u.name == name) {
                        u.active = "active".into();
                    }
                    Ok((dbus::Path::from("/org/freedesktop/systemd1/job/2"),))
                });
                b.method("EnableUnitFiles", ("files", "runtime", "force"), ("carries", "changes"), |_, sd: &mut Sd, (files, rt, force): (Vec<String>, bool, bool)| {
                    sd.log.push(format!("systemd EnableUnitFiles {} runtime={rt} force={force}", files.join(",")));
                    for f in &files {
                        match sd.units.iter_mut().find(|u| &u.name == f) {
                            Some(u) => u.file = "enabled".into(),
                            None => sd.units.push(Unit { name: f.clone(), load: "loaded".into(), active: "inactive".into(), file: "enabled".into() }),
                        }
                    }
                    Ok((true, Vec::<(String, String, String)>::new()))
                });
                b.method("DisableUnitFiles", ("files", "runtime"), ("changes",), |_, sd: &mut Sd, (files, rt): (Vec<String>, bool)| {
                    sd.log.push(format!("systemd DisableUnitFiles {} runtime={rt}", files.join(",")));
                    for f in &files {
                        if let Some(u) = sd.units.iter_mut().find(|u| &u.name == f) {
                            u.file = "disabled".into();
                        }
                    }
                    Ok((Vec::<(String, String, String)>::new(),))
                });
                b.method("Reload", (), (), |_, sd: &mut Sd, ()| {
                    sd.log.push("systemd Reload".into());
                    Ok(())
                });
                b.method(
                    "StartTransientUnit",
                    ("name", "mode", "properties", "aux"),
                    ("job",),
                    |_, sd: &mut Sd, (name, mode, props, _aux): (String, String, Vec<(String, Variant<Box<dyn RefArg>>)>, Vec<(String, Vec<(String, Variant<Box<dyn RefArg>>)>)>)| {
                        let (mut exec, mut env) = (Vec::new(), Vec::new());
                        for (k, v) in &props {
                            match k.as_str() {
                                "ExecStart" => flatten(&v.0, &mut exec),
                                "Environment" => flatten(&v.0, &mut env),
                                _ => {}
                            }
                        }
                        let slice = props.iter().find(|(k, _)| k == "Slice").and_then(|(_, v)| v.0.as_str().map(str::to_string)).unwrap_or_default();
                        sd.log.push(format!("systemd StartTransientUnit {name} mode={mode} slice={slice} exec={} env={}", exec.join(" "), env.join(",")));
                        if sd.fail_transient {
                            return Err(dbus_crossroads::MethodErr::from(("org.freedesktop.systemd1.Failed", "refused by the test")));
                        }
                        sd.transient.push(name.clone());
                        if sd.run {
                            let mut cmd = Command::new(&exec[0]);
                            cmd.arg0(&exec[1]).args(&exec[2..]).env_clear().stdin(Stdio::null());
                            for (k, v) in &sd.env {
                                cmd.env(k, v);
                            }
                            for kv in &env {
                                if let Some((k, v)) = kv.split_once('=') {
                                    cmd.env(k, v);
                                }
                            }
                            if let Ok(child) = cmd.spawn() {
                                sd.children.push(child);
                            }
                        }
                        Ok((dbus::Path::from("/org/freedesktop/systemd1/job/3"),))
                    },
                );
            });
            cr.insert(
                "/org/freedesktop/systemd1",
                &[mgr],
                Sd {
                    units,
                    log: l.clone(),
                    run,
                    fail_transient: false,
                    transient: Vec::new(),
                    env,
                    children: Vec::new(),
                },
            );

            ready_tx.send(()).unwrap();
            loop {
                if ch.read_write(Some(Duration::from_millis(10))).is_err() {
                    return;
                }
                while let Some(msg) = ch.pop_message() {
                    if msg.msg_type() == dbus::MessageType::MethodCall {
                        let _ = cr.handle_message(msg, &ch);
                    }
                }
                while let Ok(cmd) = rx.try_recv() {
                    let words: Vec<&str> = cmd.split(' ').collect();
                    match words.as_slice() {
                        ["exit"] => {
                            for c in cr
                                .data_mut::<Sd>(&"/org/freedesktop/systemd1".into())
                                .unwrap()
                                .children
                                .iter_mut()
                            {
                                let _ = c.kill();
                                let _ = c.wait();
                            }
                            return;
                        }
                        ["watcher", "stop"] => {
                            cr.data_mut::<Watcher>(&"/StatusNotifierWatcher".into())
                                .unwrap()
                                .items
                                .clear();
                            let m = Message::new_method_call(
                                "org.freedesktop.DBus",
                                "/org/freedesktop/DBus",
                                "org.freedesktop.DBus",
                                "ReleaseName",
                            )
                            .unwrap()
                            .append1(WATCHER);
                            let _ = ch.send_with_reply_and_block(m, Duration::from_secs(5));
                        }
                        ["watcher", "start"] => {
                            let m = Message::new_method_call(
                                "org.freedesktop.DBus",
                                "/org/freedesktop/DBus",
                                "org.freedesktop.DBus",
                                "RequestName",
                            )
                            .unwrap()
                            .append2(WATCHER, 4u32);
                            let _ = ch.send_with_reply_and_block(m, Duration::from_secs(5));
                        }
                        ["transient", "fail"] => {
                            cr.data_mut::<Sd>(&"/org/freedesktop/systemd1".into())
                                .unwrap()
                                .fail_transient = true
                        }
                        ["transient", "add", name] => cr
                            .data_mut::<Sd>(&"/org/freedesktop/systemd1".into())
                            .unwrap()
                            .transient
                            .push(name.to_string()),
                        // Every transient unit has ended (the window was closed).
                        ["transient", "clear"] => cr
                            .data_mut::<Sd>(&"/org/freedesktop/systemd1".into())
                            .unwrap()
                            .transient
                            .clear(),
                        ["transient", "ok"] => {
                            cr.data_mut::<Sd>(&"/org/freedesktop/systemd1".into())
                                .unwrap()
                                .fail_transient = false
                        }
                        ["unit", name, load, active, file] => {
                            let sd = cr
                                .data_mut::<Sd>(&"/org/freedesktop/systemd1".into())
                                .unwrap();
                            let file = if *file == "-" { "" } else { file };
                            match sd.units.iter_mut().find(|u| u.name == *name) {
                                Some(u) => {
                                    (u.load, u.active, u.file) =
                                        (load.to_string(), active.to_string(), file.to_string())
                                }
                                None => sd.units.push(Unit {
                                    name: name.to_string(),
                                    load: load.to_string(),
                                    active: active.to_string(),
                                    file: file.to_string(),
                                }),
                            }
                        }
                        _ => panic!("unknown mock command {cmd:?}"),
                    }
                }
                ch.flush();
            }
        });
        ready_rx.recv().expect("the mock services did not start");
        Mocks {
            log,
            tx,
            thread: Some(thread),
        }
    }

    pub fn cmd(&self, c: &str) {
        self.tx.send(c.to_string()).unwrap();
    }
}

impl Drop for Mocks {
    fn drop(&mut self) {
        let _ = self.tx.send("exit".into());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A recorder that stands in for the UI: appends its arguments and environment to `$REC`.
pub fn recorder(dir: &Path) -> (PathBuf, PathBuf) {
    let script = dir.join("fake-ui.sh");
    let rec = dir.join("fake-ui.rec");
    let _ = std::fs::remove_file(&rec);
    std::fs::write(&script, "#!/bin/sh\n{ echo \"ARGV $*\"; echo \"TOKEN ${XDG_ACTIVATION_TOKEN-}\"; echo \"INSTANCE ${FREESERIES_INSTANCE-}\"; echo \"PID $$\"; echo \"SID $(cut -d' ' -f6 /proc/$$/stat)\"; } >> \"$REC\"\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    (script, rec)
}

/// What the recorder wrote, once it has written `runs` times (each run writes 5 lines).
pub fn recorded(rec: &Path, runs: usize, limit: Duration) -> Vec<String> {
    let until = Instant::now() + limit;
    loop {
        let text = std::fs::read_to_string(rec).unwrap_or_default();
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        if lines.len() >= runs * 5 {
            return lines;
        }
        assert!(
            Instant::now() < until,
            "the fake UI ran {} times in {limit:?}, wanted {runs}: {lines:?}",
            lines.len() / 5
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The daemon under test; killed if a test fails while it runs.
pub struct Daemon(pub Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

impl Daemon {
    pub fn pid(&self) -> u32 {
        self.0.id()
    }
}

/// Starts the daemon binary with the fake UI, its stderr in `$SANDBOX_DIR/<log>`, and waits until it answers.
pub fn start_daemon(log: &str, ui: &Path, rec: &Path, extra_env: &[(&str, &str)]) -> Daemon {
    start_daemon_without(log, ui, rec, extra_env, &[])
}

/// Like `start_daemon`, with the environment variables in `unset` removed (`DBUS_SESSION_BUS_ADDRESS`: no bus).
pub fn start_daemon_without(
    log: &str,
    ui: &Path,
    rec: &Path,
    extra_env: &[(&str, &str)],
    unset: &[&str],
) -> Daemon {
    let logf = std::fs::File::create(sandbox().join(log)).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("FREESERIES_INSTANCE")
        .env_remove("JOURNAL_STREAM")
        .env("FREESERIES_UI", ui)
        .env("REC", rec)
        .env("FREESERIES_ALLOW_AUTOSTART", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(logf);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    for k in unset {
        cmd.env_remove(k);
    }
    let d = Daemon(cmd.spawn().unwrap());
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if freeseriesd::ipc::client::Client::connect(&socket()).is_ok() {
            return d;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!(
        "the daemon did not answer within 10 s; log:\n{}",
        std::fs::read_to_string(sandbox().join(log)).unwrap_or_default()
    );
}

/// One request over the socket, as `freeseriesd ctl` does.
pub fn ctl(cmd: &str, args: Value) -> Result<Value, String> {
    let (mut c, _) =
        freeseriesd::ipc::client::Client::connect(&socket()).map_err(|e| e.text().to_string())?;
    c.call(cmd, args).map_err(|e| e.text().to_string())
}

/// A raw socket client that sees events too (the window's side).
pub struct Window(BufReader<UnixStream>, UnixStream);

impl Window {
    /// Connects and says `hello` as the UI.
    pub fn open() -> Window {
        let s = UnixStream::connect(socket()).unwrap();
        s.set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let mut w = Window(BufReader::new(s.try_clone().unwrap()), s);
        w.1.write_all(
            format!(
                "{}\n",
                json!({ "id": 0, "cmd": "hello", "args": { "client": "ui" } })
            )
            .as_bytes(),
        )
        .unwrap();
        let hello = w.wait(|v| v["id"] == 0, Duration::from_secs(5));
        assert!(hello.get("ok").is_some(), "{hello}");
        w
    }

    pub fn send(&mut self, v: Value) {
        self.1.write_all(format!("{v}\n").as_bytes()).unwrap();
    }

    /// The next message that satisfies `f`, within `limit`.
    pub fn wait(&mut self, f: impl Fn(&Value) -> bool, limit: Duration) -> Value {
        let until = Instant::now() + limit;
        let mut line = String::new();
        while Instant::now() < until {
            line.clear();
            match self.0.read_line(&mut line) {
                Ok(0) => panic!("the daemon closed the connection"),
                Ok(_) => {
                    let v: Value = serde_json::from_str(&line).unwrap();
                    if f(&v) {
                        return v;
                    }
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => panic!("{e}"),
            }
        }
        panic!("no matching message within {limit:?}");
    }

    pub fn event(&mut self, name: &str, limit: Duration) -> Value {
        self.wait(|v| v["event"] == name, limit)["data"].clone()
    }

    /// Every message that arrives within `d`.
    pub fn within(&mut self, d: Duration) -> Vec<Value> {
        let until = Instant::now() + d;
        let mut got = Vec::new();
        let mut line = String::new();
        while Instant::now() < until {
            line.clear();
            if let Ok(n) = self.0.read_line(&mut line)
                && n > 0
            {
                got.push(serde_json::from_str(&line).unwrap());
            }
        }
        got
    }
}

/// A StatusNotifierHost's view: calls on the tray item and the menu, over its own connection.
pub struct Host {
    ch: Channel,
    pub service: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MenuNode {
    pub id: i32,
    pub label: String,
    pub kind: String,
    pub toggle: Option<i32>,
    pub children: Vec<MenuNode>,
}

impl Host {
    pub fn new(service: &str) -> Host {
        let ch = Channel::get_private(BusType::Session).unwrap();
        Host {
            ch,
            service: service.to_string(),
        }
    }

    fn call(&self, path: &str, iface: &str, member: &str) -> Message {
        Message::new_method_call(&*self.service, path, iface, member).unwrap()
    }

    fn block(&self, m: Message) -> Result<Message, dbus::Error> {
        self.ch.send_with_reply_and_block(m, Duration::from_secs(5))
    }

    /// `Properties.Get` of one property of the item as a debug string.
    pub fn item_prop(&self, name: &str) -> String {
        let m = self
            .call(
                "/StatusNotifierItem",
                "org.freedesktop.DBus.Properties",
                "Get",
            )
            .append2("org.kde.StatusNotifierItem", name);
        let r = self.block(m).unwrap_or_else(|e| panic!("Get {name}: {e}"));
        let v: Variant<Box<dyn RefArg>> = r.read1().unwrap();
        let mut leaves = Vec::new();
        collect(&v.0, &mut leaves);
        leaves.join("|")
    }

    pub fn item_call(&self, member: &str, args: impl FnOnce(Message) -> Message) {
        let m = args(self.call("/StatusNotifierItem", "org.kde.StatusNotifierItem", member));
        self.block(m).unwrap_or_else(|e| panic!("{member}: {e}"));
    }

    /// A method call on the menu object, for the cases `menu_layout` and `menu_click` do not cover.
    pub fn menu_msg(&self, member: &str) -> Message {
        self.call("/MenuBar", "com.canonical.dbusmenu", member)
    }

    /// Every property of the item (`GetAll`), by name.
    pub fn item_props(&self) -> Vec<String> {
        let m = self
            .call(
                "/StatusNotifierItem",
                "org.freedesktop.DBus.Properties",
                "GetAll",
            )
            .append1("org.kde.StatusNotifierItem");
        let r = self.block(m).expect("GetAll");
        let dict: HashMap<String, Variant<Box<dyn RefArg>>> = r.read1().unwrap();
        let mut names: Vec<String> = dict.keys().cloned().collect();
        names.sort();
        names
    }

    pub fn menu_layout(&self) -> (u32, MenuNode) {
        let m = self
            .call("/MenuBar", "com.canonical.dbusmenu", "GetLayout")
            .append3(0i32, -1i32, Vec::<String>::new());
        let r = self.block(m).unwrap_or_else(|e| panic!("GetLayout: {e}"));
        let mut it = r.iter_init();
        let rev: u32 = it.read().unwrap();
        let layout = it.get_refarg().unwrap();
        (rev, node(&*layout))
    }

    pub fn menu_click(&self, id: i32) {
        let m = self
            .call("/MenuBar", "com.canonical.dbusmenu", "Event")
            .append3(id, "clicked", Variant(0i32))
            .append1(0u32);
        self.block(m).unwrap_or_else(|e| panic!("Event: {e}"));
    }

    /// Calls any method of any service (for the negative cases).
    pub fn raw(&self, m: Message) -> Result<Message, dbus::Error> {
        self.block(m)
    }

    /// Starts collecting signals of one interface (before the thing that causes them).
    pub fn listen(&self, rule: &str) {
        let m = Message::new_method_call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "AddMatch",
        )
        .unwrap()
        .append1(rule);
        self.block(m).unwrap();
    }

    /// The members of the signals that arrive within `d`.
    pub fn signals(&self, d: Duration) -> Vec<String> {
        let until = Instant::now() + d;
        let mut got = Vec::new();
        while Instant::now() < until {
            let _ = self.ch.read_write(Some(Duration::from_millis(20)));
            while let Some(m) = self.ch.pop_message() {
                if m.msg_type() == dbus::MessageType::Signal
                    && m.interface().as_deref() != Some("org.freedesktop.DBus")
                {
                    got.push(m.member().map(|m| m.to_string()).unwrap_or_default());
                }
            }
        }
        got
    }
}

fn collect(a: &dyn RefArg, out: &mut Vec<String>) {
    if let Some(s) = a.as_str() {
        out.push(s.to_string());
    } else if let Some(i) = a.as_i64() {
        out.push(i.to_string());
    } else if let Some(it) = a.as_iter() {
        for x in it {
            collect(x, out);
        }
    }
}

fn node(a: &dyn RefArg) -> MenuNode {
    // (i a{sv} av): the id, the properties, the children (each a variant of the same shape).
    let mut fields = a.as_iter().expect("a struct");
    let id = fields.next().unwrap().as_i64().unwrap() as i32;
    let props = fields.next().unwrap();
    let kids = fields.next().unwrap();
    let mut map: HashMap<String, String> = HashMap::new();
    let mut it = props.as_iter().unwrap();
    while let (Some(k), Some(v)) = (it.next(), it.next()) {
        let mut leaves = Vec::new();
        collect(v, &mut leaves);
        map.insert(k.as_str().unwrap().to_string(), leaves.join(""));
    }
    MenuNode {
        id,
        label: map.get("label").cloned().unwrap_or_default(),
        kind: map.get("type").cloned().unwrap_or_default(),
        toggle: map.get("toggle-state").and_then(|s| s.parse().ok()),
        children: kids
            .as_iter()
            .unwrap()
            .map(|k| node(k.as_iter().unwrap().next().unwrap()))
            .collect(),
    }
}

impl MenuNode {
    /// `label` or `-` for a separator, one per line, indented by depth.
    pub fn outline(&self) -> Vec<String> {
        let mut out = Vec::new();
        for c in &self.children {
            let mark = match c.toggle {
                Some(1) => " [x]",
                Some(_) => " [ ]",
                None => "",
            };
            out.push(if c.kind == "separator" {
                "-".to_string()
            } else {
                format!("{}{mark}", c.label)
            });
            for l in c.outline() {
                out.push(format!("  {l}"));
            }
        }
        out
    }

    pub fn find(&self, label: &str) -> Option<&MenuNode> {
        self.children.iter().find_map(|c| {
            if c.label == label {
                Some(c)
            } else {
                c.find(label)
            }
        })
    }
}
