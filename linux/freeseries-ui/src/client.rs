//! The daemon's UI socket protocol (docs/linux-port.md 11.1, prework ipc-protocol/PROTOCOL.md) with no async
//! runtime and no polling: one blocking reader thread, every reply and event handed to the Slint event loop with
//! `slint::invoke_from_event_loop`. Reference client: app/src-tauri/src/linux_client.rs.
//!
//! Everything a page uses lives on the UI thread, so callbacks are plain `FnOnce`/`Fn` closures (no `Send`):
//!
//! * `client.call("cmd", json!({..}), |res| ..)`: request with an id; `res` is `Ok(ok-value)` or `Err(text)`.
//!   The callback runs on the UI thread, exactly once (a lost connection answers `Err("disconnected")`).
//! * `client.on_event("name", |data| ..)`: the daemon's events (`settings-changed`, `devices`, `apps`, `headset`,
//!   `log`, `quit` ...). Several handlers per name are fine.
//! * `client.settings()` / `settings_get(key)` / `patch(json)` / `on_settings(|changed| ..)`: the daemon's settings
//!   (state_get / settings_patch / settings-changed), kept in a cache that is loaded on every (re)connect.
//! * `client.on_conn(|up| ..)`: connected / reconnecting. Pages re-read what they show when `up` is true.
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const PROTOCOL: u64 = 1;
const BACKOFF_MIN: Duration = Duration::from_millis(200);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

pub type Reply = Result<Value, String>;

/// Argument-less reads several pages ask for at start-up (the shell, Mixer, Devices and the Headset page all want the headset):
/// while one is on its way, the next caller waits for its answer instead of sending the same question again.
const JOIN: [&str; 4] = ["headset_state", "headset_access", "headset_features", "asm_status"];

struct Link {
    w: Mutex<Option<UnixStream>>,
    next: AtomicU64,
    hello: Mutex<Value>,
}
static LINK: OnceLock<Arc<Link>> = OnceLock::new();

#[derive(Default)]
struct Reg {
    pending: HashMap<u64, Box<dyn FnOnce(Reply)>>,
    events: HashMap<String, Vec<Rc<dyn Fn(&Value)>>>,
    conn: Vec<Rc<dyn Fn(bool)>>,
    up: bool,
    settings: Map<String, Value>,
    loaded: bool,
    on_settings: Vec<Rc<dyn Fn(&Value)>>,
    /// Callers that asked for a read-only command (`JOIN`) while the same request was already on its way.
    joined: HashMap<String, Vec<Box<dyn FnOnce(Reply)>>>,
}
thread_local! { static REG: RefCell<Reg> = RefCell::new(Reg::default()); }

/// Cheap handle; clone it freely. UI thread only (its callbacks are not `Send`).
#[derive(Clone)]
pub struct Client(Arc<Link>);

impl Client {
    /// The process-wide client (the link is created by `connect_first`/`start`).
    pub fn get() -> Client {
        Client(LINK.get_or_init(new_link).clone())
    }

    /// Sends `cmd`; `cb` gets the reply on the UI thread. Never blocks longer than the 5 s write timeout.
    pub fn call(&self, cmd: &str, args: Value, cb: impl FnOnce(Reply) + 'static) {
        let mut cb: Box<dyn FnOnce(Reply)> = Box::new(cb);
        if args.is_null() && JOIN.contains(&cmd) {
            let waiting = REG.with(|r| {
                let mut r = r.borrow_mut();
                match r.joined.get_mut(cmd) {
                    Some(list) => {
                        list.push(std::mem::replace(&mut cb, Box::new(|_| {})));
                        true
                    }
                    None => {
                        r.joined.insert(cmd.to_string(), Vec::new());
                        false
                    }
                }
            });
            if waiting {
                return;
            }
            let (first, key) = (cb, cmd.to_string());
            cb = Box::new(move |res: Reply| {
                let rest = REG.with(|r| r.borrow_mut().joined.remove(&key)).unwrap_or_default();
                for f in rest {
                    f(res.clone());
                }
                first(res);
            });
        }
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        REG.with(|r| r.borrow_mut().pending.insert(id, cb));
        let mut line = serde_json::to_vec(&json!({ "id": id, "cmd": cmd, "args": args })).unwrap();
        line.push(b'\n');
        let ok = self.0.w.lock().unwrap().as_mut().is_some_and(|s| {
            let ok = s.write_all(&line).is_ok();
            if !ok {
                // Half a line may be on the stream: drop the connection so the reader sees EOF and reconnects.
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            ok
        });
        if !ok {
            if let Some(cb) = REG.with(|r| r.borrow_mut().pending.remove(&id)) {
                cb(Err("reconnecting".into()));
            }
        }
    }

    /// `call` without caring about the answer (errors are dropped; use `call` + toast when the user must know).
    pub fn fire(&self, cmd: &str, args: Value) {
        self.call(cmd, args, |_| {});
    }

    pub fn on_event(&self, name: &str, h: impl Fn(&Value) + 'static) {
        REG.with(|r| r.borrow_mut().events.entry(name.to_string()).or_default().push(Rc::new(h)));
    }

    /// Called with `true` after every successful connect + hello, `false` when the connection is lost.
    /// Runs once at once with the current state.
    pub fn on_conn(&self, h: impl Fn(bool) + 'static) {
        let h: Rc<dyn Fn(bool)> = Rc::new(h);
        let up = REG.with(|r| {
            r.borrow_mut().conn.push(h.clone());
            r.borrow().up
        });
        if up {
            h(true);
        }
    }

    pub fn connected(&self) -> bool {
        REG.with(|r| r.borrow().up)
    }

    /// The daemon's `hello` reply (platform, instance, version, owns, virtualMic).
    pub fn hello(&self) -> Value {
        self.0.hello.lock().unwrap().clone()
    }

    // ---- settings cache ----

    /// The whole settings object as the daemon holds it (empty until the first state_get answered).
    pub fn settings(&self) -> Value {
        REG.with(|r| Value::Object(r.borrow().settings.clone()))
    }
    pub fn settings_get(&self, key: &str) -> Option<Value> {
        REG.with(|r| r.borrow().settings.get(key).cloned())
    }
    pub fn settings_loaded(&self) -> bool {
        REG.with(|r| r.borrow().loaded)
    }
    /// Shallow merge into the cache and `settings_patch` to the daemon (the daemon merges, debounces, writes).
    /// A refusal is returned to `on_err` (typically a toast).
    pub fn patch(&self, patch: Value) {
        self.patch_then(patch, |_| {});
    }
    pub fn patch_then(&self, patch: Value, done: impl FnOnce(Reply) + 'static) {
        REG.with(|r| {
            if let Value::Object(m) = &patch {
                for (k, v) in m {
                    r.borrow_mut().settings.insert(k.clone(), v.clone());
                }
            }
        });
        // The daemon does not echo a patch to the client that sent it: tell our own listeners (shell, pages), after
        // the current handler has returned so a listener never runs inside another one.
        let changed = patch.clone();
        slint::invoke_from_event_loop(move || notify_settings(&changed)).ok();
        self.call("settings_patch", json!({ "patch": patch }), move |res| {
            if let Err(e) = &res {
                crate::shell::toast(&format!("Could not save settings: {e}"));
            }
            done(res);
        });
    }
    /// Called with an object of changed top-level keys: on the first load (all keys), after each reconnect
    /// (all keys) and for every `settings-changed` event. If settings are loaded already it runs once at once.
    pub fn on_settings(&self, h: impl Fn(&Value) + 'static) {
        let h: Rc<dyn Fn(&Value)> = Rc::new(h);
        let now = REG.with(|r| {
            r.borrow_mut().on_settings.push(h.clone());
            r.borrow().loaded.then(|| Value::Object(r.borrow().settings.clone()))
        });
        if let Some(all) = now {
            h(&all);
        }
    }
}

fn new_link() -> Arc<Link> {
    Arc::new(Link { w: Mutex::new(None), next: AtomicU64::new(1), hello: Mutex::new(Value::Null) })
}

// ---- delivery on the UI thread ----

fn deliver(v: Value) {
    if let Some(ev) = v.get("event").and_then(Value::as_str) {
        let data = v.get("data").cloned().unwrap_or(Value::Null);
        if ev == "settings-changed" {
            REG.with(|r| {
                if let Value::Object(m) = &data {
                    for (k, val) in m {
                        r.borrow_mut().settings.insert(k.clone(), val.clone());
                    }
                }
            });
            notify_settings(&data);
        }
        let hs: Vec<_> = REG.with(|r| r.borrow().events.get(ev).cloned().unwrap_or_default());
        for h in hs {
            h(&data);
        }
        return;
    }
    if let Some(id) = v.get("id").and_then(Value::as_u64) {
        if let Some(cb) = REG.with(|r| r.borrow_mut().pending.remove(&id)) {
            cb(match v.get("err") {
                Some(e) => Err(e.as_str().unwrap_or("error").to_string()),
                None => Ok(v.get("ok").cloned().unwrap_or(Value::Null)),
            });
        }
    }
}

fn notify_settings(changed: &Value) {
    let hs: Vec<_> = REG.with(|r| r.borrow().on_settings.clone());
    for h in hs {
        h(changed);
    }
}

fn deliver_conn(up: bool) {
    REG.with(|r| r.borrow_mut().up = up);
    if up {
        // A fresh connection: what we hold may be stale. Re-read the settings, then tell the pages.
        // `ui_state_get`, not `state_get`: that one answers `{}` until the first UI patch (the Windows UI's import cue).
        Client::get().call("ui_state_get", Value::Null, |res| {
            if let Ok(Value::Object(m)) = res {
                REG.with(|r| {
                    let mut r = r.borrow_mut();
                    r.settings = m;
                    r.loaded = true;
                });
                notify_settings(&Client::get().settings());
            }
        });
    } else {
        let pend: Vec<_> = REG.with(|r| r.borrow_mut().pending.drain().collect());
        for (_, cb) in pend {
            cb(Err("disconnected".into()));
        }
    }
    let hs: Vec<_> = REG.with(|r| r.borrow().conn.clone());
    for h in hs {
        h(up);
    }
}

// ---- connection ----

pub fn instance_dir() -> &'static str {
    if std::env::var("FREESERIES_INSTANCE").as_deref() == Ok("dev") { "freeseries-dev" } else { "freeseries" }
}
pub fn sock_path() -> String {
    std::env::var("FREESERIES_SOCK").unwrap_or_else(|_| format!("{}/{}/daemon.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_default(), instance_dir()))
}
/// False when there is no way to know where the daemon's socket is (no XDG_RUNTIME_DIR and no FREESERIES_SOCK).
pub fn sock_known() -> bool {
    std::env::var("FREESERIES_SOCK").is_ok_and(|v| !v.is_empty()) || std::env::var("XDG_RUNTIME_DIR").is_ok_and(|v| !v.is_empty())
}

/// `systemctl --user --no-block start freeseriesd`; `FREESERIES_START_CMD` replaces it (tests). The dev instance
/// never starts the installed unit.
fn start_daemon() -> Option<std::process::Child> {
    let cmd = match std::env::var("FREESERIES_START_CMD") {
        Ok(c) => c,
        Err(_) if instance_dir() != "freeseries" => return None,
        Err(_) => "systemctl --user --no-block start freeseriesd".into(),
    };
    let mut it = cmd.split_whitespace();
    let p = it.next()?;
    std::process::Command::new(p).args(it).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).spawn().ok()
}

/// First launch only: connect, starting the daemon once and retrying for 5 s. Later reconnects make one attempt
/// per backoff step, so a gone daemon costs no polling.
fn connect_first() -> Option<UnixStream> {
    let p = sock_path();
    if let Ok(s) = UnixStream::connect(&p) {
        return Some(s);
    }
    let mut child = start_daemon();
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(Some(_)))) {
            child = None;
        }
        if let Ok(s) = UnixStream::connect(&p) {
            return Some(s);
        }
    }
    None
}

pub enum HelloError {
    AlreadyOpen,
    Failed(String),
}

fn handshake(s: UnixStream, token: Option<&str>, page: Option<&str>, minimized: bool) -> Result<(BufReader<UnixStream>, Value), HelloError> {
    let fail = |e: &dyn std::fmt::Display| HelloError::Failed(e.to_string());
    let mut w = s.try_clone().map_err(|e| fail(&e))?;
    s.set_read_timeout(Some(Duration::from_secs(3))).map_err(|e| fail(&e))?;
    let mut args = json!({ "client": "ui", "pid": std::process::id() });
    if let Some(t) = token {
        args["token"] = json!(t);
    }
    if let Some(p) = page {
        args["page"] = json!(p);
    }
    if minimized {
        args["minimized"] = json!(true);
    }
    let mut line = serde_json::to_vec(&json!({ "id": 0, "cmd": "hello", "args": args })).unwrap();
    line.push(b'\n');
    w.write_all(&line).map_err(|e| fail(&e))?;
    let mut r = BufReader::new(s);
    let mut buf = String::new();
    loop {
        buf.clear();
        match r.read_line(&mut buf) {
            Ok(0) => return Err(HelloError::Failed("daemon closed the connection".into())),
            Err(e) => return Err(fail(&e)),
            Ok(_) => {}
        }
        let v: Value = serde_json::from_str(&buf).unwrap_or(Value::Null);
        if v.get("id") != Some(&json!(0)) {
            continue;
        }
        if let Some(e) = v.get("err").and_then(Value::as_str) {
            return Err(if e == "already-open" { HelloError::AlreadyOpen } else { HelloError::Failed(e.to_string()) });
        }
        let ok = v.get("ok").cloned().unwrap_or(Value::Null);
        if ok.get("protocol").and_then(Value::as_u64) != Some(PROTOCOL) {
            return Err(HelloError::Failed(format!("unknown daemon protocol in {ok}")));
        }
        // Blocking reads from now on: a quiet daemon costs this thread nothing (no wakeups).
        r.get_ref().set_read_timeout(None).map_err(|e| fail(&e))?;
        return Ok((r, ok));
    }
}

/// What `start` needs from the command line.
pub struct Launch {
    pub page: Option<String>,
    pub minimized: bool,
    pub token: Option<String>,
}

/// Connects and says `hello` BEFORE any window exists, so a second launch exits here without mapping anything
/// (the daemon raises the first window). Returns the stream for `start`, or None when there is no daemon yet.
pub fn first_contact(l: &Launch) -> Option<BufReader<UnixStream>> {
    let s = connect_first()?;
    match handshake(s, l.token.as_deref(), l.page.as_deref(), l.minimized) {
        Ok((r, hello)) => {
            let link = Client::get().0;
            *link.hello.lock().unwrap() = hello;
            // Requests made from a page's init() (before `start`) can go out on this stream already.
            *link.w.lock().unwrap() = r.get_ref().try_clone().ok().inspect(|w| {
                let _ = w.set_write_timeout(Some(Duration::from_secs(5)));
            });
            Some(r)
        }
        Err(HelloError::AlreadyOpen) => std::process::exit(0),
        Err(HelloError::Failed(e)) => {
            eprintln!("freeseries-ui: hello failed: {e}");
            None
        }
    }
}

/// Starts the reader thread (after the window exists: `invoke_from_event_loop` needs the backend).
pub fn start(first: Option<BufReader<UnixStream>>, page: Option<String>) {
    std::thread::Builder::new().name("fs-reader".into()).spawn(move || reader(first, page)).expect("reader thread");
}

fn post(v: Value) {
    let _ = slint::invoke_from_event_loop(move || deliver(v));
}
fn post_conn(up: bool) {
    let _ = slint::invoke_from_event_loop(move || deliver_conn(up));
}

fn reader(mut first: Option<BufReader<UnixStream>>, page: Option<String>) {
    let link = Client::get().0;
    let mut backoff = BACKOFF_MIN;
    let mut announced_down = first.is_none();
    if announced_down {
        post_conn(false);
    }
    loop {
        let mut r = match first.take() {
            Some(r) => r,
            None => {
                let ok = UnixStream::connect(sock_path()).ok().and_then(|s| match handshake(s, None, page.as_deref(), false) {
                    Ok((r, hello)) => {
                        *link.hello.lock().unwrap() = hello;
                        Some(r)
                    }
                    // Another window took over while the daemon was down: this one is a stray.
                    Err(HelloError::AlreadyOpen) => std::process::exit(0),
                    Err(HelloError::Failed(_)) => None,
                });
                match ok {
                    Some(r) => r,
                    None => {
                        std::thread::sleep(backoff);
                        backoff = (backoff * 2).min(BACKOFF_MAX);
                        continue;
                    }
                }
            }
        };
        backoff = BACKOFF_MIN;
        *link.w.lock().unwrap() = r.get_ref().try_clone().ok().inspect(|w| {
            let _ = w.set_write_timeout(Some(Duration::from_secs(5)));
        });
        announced_down = false;
        post_conn(true);
        let mut line = String::new();
        loop {
            line.clear();
            match r.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
            let quit = v.get("event").and_then(Value::as_str) == Some("quit");
            post(v);
            if quit {
                let _ = slint::invoke_from_event_loop(|| {
                    let _ = slint::quit_event_loop();
                });
                return;
            }
        }
        *link.w.lock().unwrap() = None;
        if !announced_down {
            post_conn(false);
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replies_and_events_are_routed_by_id_and_name() {
        let got = Rc::new(RefCell::new(Vec::<String>::new()));
        let g = got.clone();
        REG.with(|r| r.borrow_mut().pending.insert(7, Box::new(move |res| g.borrow_mut().push(format!("{res:?}")))));
        let g = got.clone();
        Client::get().on_event("devices", move |d| g.borrow_mut().push(format!("ev {d}")));
        deliver(json!({"event": "devices", "data": null}));
        deliver(json!({"id": 7, "ok": 3}));
        deliver(json!({"id": 7, "ok": 4})); // answered once only
        assert_eq!(*got.borrow(), vec!["ev null".to_string(), "Ok(Number(3))".to_string()]);
    }

    #[test]
    fn settings_changed_merges_into_the_cache_and_notifies() {
        let seen = Rc::new(RefCell::new(Vec::<String>::new()));
        let s = seen.clone();
        Client::get().on_settings(move |c| s.borrow_mut().push(c.to_string()));
        deliver(json!({"event": "settings-changed", "data": {"bypass": true}}));
        assert_eq!(Client::get().settings_get("bypass"), Some(json!(true)));
        assert_eq!(seen.borrow().last().unwrap(), r#"{"bypass":true}"#);
    }

    #[test]
    fn a_lost_connection_fails_the_pending_calls() {
        let got = Rc::new(RefCell::new(None));
        let g = got.clone();
        REG.with(|r| r.borrow_mut().pending.insert(99, Box::new(move |res| *g.borrow_mut() = Some(res))));
        deliver_conn(false);
        assert_eq!(*got.borrow(), Some(Err("disconnected".to_string())));
    }

    #[test]
    fn a_second_headset_read_joins_the_first() {
        use std::io::Read;
        let (a, mut b) = UnixStream::pair().unwrap();
        b.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
        let c = Client::get();
        *c.0.w.lock().unwrap() = Some(a);
        let got = Rc::new(RefCell::new(Vec::<String>::new()));
        for n in 0..2 {
            let g = got.clone();
            c.call("headset_state", Value::Null, move |r| g.borrow_mut().push(format!("{n}:{r:?}")));
        }
        let mut buf = [0u8; 512];
        let n = b.read(&mut buf).unwrap();
        let sent = String::from_utf8_lossy(&buf[..n]).to_string();
        assert_eq!(sent.matches('\n').count(), 1, "one request on the wire: {sent}");
        let id = serde_json::from_str::<Value>(sent.trim()).unwrap()["id"].as_u64().unwrap();
        deliver(json!({"id": id, "ok": {"model": "x"}}));
        assert_eq!(got.borrow().len(), 2, "{:?}", got.borrow());
        // Answered: the next read goes out again.
        c.call("headset_state", Value::Null, |_| {});
        assert!(b.read(&mut buf).unwrap() > 0);
        *c.0.w.lock().unwrap() = None;
    }
}
