//! The Linux thin client (plan 11.2): one Tauri command, `rpc`, a reader thread that demultiplexes replies
//! and re-emits the daemon's events under the names the Windows shell uses, and nothing else. Adopted from
//! the verified pre-work `tauri-client` (client/src/main.rs), plus: its own `hello` with an exit on
//! `already-open`, `hello` again after every reconnect, reconnect backoff, a reply timeout, `raise` with the
//! activation token, `quit`, and Stage 1 close = hide.
use serde_json::{json, Value};
use std::collections::HashMap;
use std::future::Future;
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::unix::net::UnixStream;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager};

/// The protocol the daemon's `hello` must report.
const PROTOCOL: u64 = 1;
/// The areas of the policy (plan 15). When the daemon owns all of them, closing the window exits.
const AREAS: usize = 9;
/// A reply that takes longer than this fails, so a stuck daemon cannot hang the page.
const REPLY_TIMEOUT: Duration = Duration::from_secs(40);
/// The reader wakes this often when the daemon is silent, to expire replies.
const SWEEP: Duration = Duration::from_secs(5);
/// Reconnect backoff: starts here, doubles per failed attempt, stops growing at `BACKOFF_MAX`.
const BACKOFF_MIN: Duration = Duration::from_millis(200);
const BACKOFF_MAX: Duration = Duration::from_secs(30);

// ---- tiny oneshot (no tokio sync dependency, no blocking pool thread) ----
struct Slot {
    v: Option<Result<Value, String>>,
    w: Option<Waker>,
}
#[derive(Clone)]
struct Reply(Arc<Mutex<Slot>>);
impl Reply {
    fn new() -> Self {
        Reply(Arc::new(Mutex::new(Slot { v: None, w: None })))
    }
    fn put(&self, v: Result<Value, String>) {
        let mut s = self.0.lock().unwrap();
        s.v = Some(v);
        if let Some(w) = s.w.take() {
            w.wake()
        }
    }
}
impl Future for Reply {
    type Output = Result<Value, String>;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut s = self.0.lock().unwrap();
        match s.v.take() {
            Some(v) => Poll::Ready(v),
            None => {
                s.w = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

struct Link {
    w: Mutex<Option<UnixStream>>,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, (Instant, Reply)>>,
}
static LINK: OnceLock<Link> = OnceLock::new();
fn link() -> &'static Link {
    LINK.get_or_init(|| Link { w: Mutex::new(None), next: AtomicU64::new(1), pending: Mutex::new(HashMap::new()) })
}
/// True once the daemon's `hello` says it owns every area: close = exit instead of hide (plan 11.2).
static STAGE2: AtomicBool = AtomicBool::new(false);
/// The page of the command line (`--page ear|compare`), until the window has taken it (`launch_page`).
static LAUNCH_PAGE: Mutex<Option<String>> = Mutex::new(None);

/// The page a `raise` event asks for (the second launch's `--page`), if any.
fn raise_page(data: &Value) -> Option<String> {
    data.get("page").and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_string)
}

fn instance_dir() -> &'static str {
    if std::env::var("FREESERIES_INSTANCE").as_deref() == Ok("dev") {
        "freeseries-dev"
    } else {
        "freeseries"
    }
}
fn sock_path() -> String {
    std::env::var("FREESERIES_SOCK")
        .unwrap_or_else(|_| format!("{}/{}/daemon.sock", std::env::var("XDG_RUNTIME_DIR").unwrap_or_default(), instance_dir()))
}
/// `systemctl --user --no-block start freeseriesd` (plan 11.2); `FREESERIES_START_CMD` replaces it in tests.
/// `--no-block` returns at once, so the child is reaped by `try_wait` and never lingers as a zombie.
/// The dev instance never starts the installed unit (plan 3: a dev build runs next to the installed one without
/// touching it); only an explicit `FREESERIES_START_CMD` starts a dev daemon.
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
/// Connects, starting the daemon once (`started`) and retrying for 5 s. First launch only: the reader's
/// reconnects use one `UnixStream::connect` per backoff step so a gone daemon costs no polling.
fn connect(started: &mut bool) -> Option<UnixStream> {
    let p = sock_path();
    if let Ok(s) = UnixStream::connect(&p) {
        return Some(s);
    }
    let mut child = if *started {
        None
    } else {
        *started = true;
        start_daemon()
    };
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

enum HelloError {
    AlreadyOpen,
    Failed(String),
}

/// `hello` on a fresh connection, read blocking (3 s). Returns the buffered reader, positioned after the reply.
fn handshake(s: UnixStream, client: &str, token: Option<&str>, page: Option<&str>, minimized: bool) -> Result<(BufReader<UnixStream>, Value), HelloError> {
    let fail = |e: &dyn std::fmt::Display| HelloError::Failed(e.to_string());
    let mut w = s.try_clone().map_err(|e| fail(&e))?;
    s.set_read_timeout(Some(Duration::from_secs(3))).map_err(|e| fail(&e))?;
    let mut args = json!({ "client": client, "pid": std::process::id() });
    if let Some(t) = token {
        args["token"] = json!(t);
    }
    if let Some(p) = page {
        args["page"] = json!(p);
    }
    if minimized {
        // A boot launch: the daemon must not raise the window that is already open for this hello.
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
        r.get_ref().set_read_timeout(Some(SWEEP)).map_err(|e| fail(&e))?;
        return Ok((r, ok));
    }
}

fn note_owns(hello: &Value) {
    let n = hello.get("owns").and_then(Value::as_array).map_or(0, Vec::len);
    STAGE2.store(n >= AREAS, Ordering::Relaxed);
}

fn send(l: &Link, cmd: &str, args: Value) -> Result<Reply, String> {
    let id = l.next.fetch_add(1, Ordering::Relaxed);
    let r = Reply::new();
    l.pending.lock().unwrap().insert(id, (Instant::now() + REPLY_TIMEOUT, r.clone()));
    let mut line = serde_json::to_vec(&json!({"id": id, "cmd": cmd, "args": args})).unwrap();
    line.push(b'\n');
    let ok = l.w.lock().unwrap().as_mut().is_some_and(|s| {
        let ok = s.write_all(&line).is_ok();
        if !ok {
            // A failed or partial write leaves half a line on the stream: drop the connection so the reader
            // sees EOF, fails the pending requests and reconnects.
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
        ok
    });
    if ok {
        Ok(r)
    } else {
        l.pending.lock().unwrap().remove(&id);
        Err("reconnecting".into())
    }
}

/// The activation token the launcher left for the next focus request, or none.
fn raise(app: &tauri::AppHandle, token: Option<String>) {
    let a = app.clone();
    let _ = app.run_on_main_thread(move || {
        let Some(window) = a.get_webview_window("main") else { return };
        // The startup id must be set before anything maps the window (GTK docs, plan 11.2).
        if let (Some(t), Ok(gw)) = (token.filter(|t| !t.is_empty()), window.gtk_window()) {
            use gtk::prelude::GtkWindowExt;
            gw.set_startup_id(&t);
        }
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    });
}

/// Reader thread: the only thread besides main (+ one tokio worker). Demultiplexes replies, re-emits events,
/// reconnects with backoff, and says `hello` again on every new connection.
fn reader(app: tauri::AppHandle, mut first: Option<BufReader<UnixStream>>, mut started: bool, page: Option<String>) {
    let l = link();
    let mut backoff = BACKOFF_MIN;
    // `conn reconnecting` goes to the page once per outage, not once per attempt.
    let mut announced = false;
    let mut next_sweep = Instant::now() + SWEEP;
    loop {
        let mut r = match first.take() {
            Some(r) => r,
            None => {
                // One attempt per backoff step. Only the very first launch (daemon never seen) starts the
                // daemon and polls for 5 s.
                let s = if started { UnixStream::connect(sock_path()).ok() } else { connect(&mut started) };
                started = true;
                let Some(s) = s else {
                    if !announced {
                        announced = true;
                        let _ = app.emit("conn", "reconnecting");
                    }
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(BACKOFF_MAX);
                    continue;
                };
                match handshake(s, "ui", None, page.as_deref(), false) {
                    Ok((r, hello)) => {
                        note_owns(&hello);
                        r
                    }
                    // Another window took over while the daemon was down: this one is a stray.
                    Err(HelloError::AlreadyOpen) => std::process::exit(0),
                    Err(HelloError::Failed(_)) => {
                        if !announced {
                            announced = true;
                            let _ = app.emit("conn", "reconnecting");
                        }
                        std::thread::sleep(backoff);
                        backoff = (backoff * 2).min(BACKOFF_MAX);
                        continue;
                    }
                }
            }
        };
        backoff = BACKOFF_MIN;
        *l.w.lock().unwrap() = r.get_ref().try_clone().ok().inspect(|w| {
            let _ = w.set_write_timeout(Some(Duration::from_secs(5)));
        });
        let _ = app.emit("conn", "connected");
        let mut line = String::new();
        loop {
            // Expire replies that waited too long, on every pass: a chatty daemon never lets the read time out.
            let now = Instant::now();
            if now >= next_sweep {
                next_sweep = now + SWEEP;
                l.pending.lock().unwrap().retain(|_, (deadline, p)| {
                    let keep = *deadline > now;
                    if !keep {
                        p.put(Err("timeout".into()));
                    }
                    keep
                });
            }
            match r.read_line(&mut line) {
                Ok(0) => break,
                // Quiet daemon. A partial line stays in `line`.
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
                Err(_) => break,
                Ok(_) => {}
            }
            let v = serde_json::from_str::<Value>(&line);
            line.clear();
            let Ok(v) = v else { continue };
            if let Some(ev) = v.get("event").and_then(|e| e.as_str()) {
                let data = v.get("data").cloned().unwrap_or(Value::Null);
                match ev {
                    "raise" => {
                        raise(&app, data.get("token").and_then(Value::as_str).map(str::to_string));
                        // The page of the launch that found this window open: the page goes there (event `page`).
                        if let Some(page) = raise_page(&data) {
                            let _ = app.emit("page", page);
                        }
                    }
                    "quit" => {
                        let _ = app.emit(ev, data);
                        app.exit(0);
                        continue;
                    }
                    _ => {}
                }
                let _ = app.emit(ev, data);
                continue;
            }
            if let Some(id) = v.get("id").and_then(|i| i.as_u64()) {
                if let Some((_, p)) = l.pending.lock().unwrap().remove(&id) {
                    p.put(match v.get("err") {
                        Some(e) => Err(e.as_str().unwrap_or("error").to_string()),
                        None => Ok(v.get("ok").cloned().unwrap_or(Value::Null)),
                    });
                }
            }
        }
        *l.w.lock().unwrap() = None;
        for (_, (_, p)) in l.pending.lock().unwrap().drain() {
            p.put(Err("disconnected".into()));
        }
        announced = true;
        let _ = app.emit("conn", "reconnecting");
        started = true; // exit-75 restart path: systemd restarts the daemon, do not start it again
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

/// The page of the command line, once: the window asks when it starts, and a reload does not go there again.
#[tauri::command]
fn launch_page() -> Option<String> {
    LAUNCH_PAGE.lock().unwrap().take()
}

#[tauri::command]
async fn rpc(cmd: String, args: Option<Value>) -> Result<Value, String> {
    send(link(), &cmd, args.unwrap_or(Value::Null))?.await
}

/// `--selftest`: connect (starting the daemon if needed), `hello` and one `list_outputs` round trip, no window.
/// Exit 0 only when both are answered `ok`; an `err`, EOF or timeout is exit 1.
fn selftest() -> i32 {
    let Some(s) = connect(&mut false) else {
        eprintln!("selftest: cannot connect to {}", sock_path());
        return 1;
    };
    let (mut r, hello) = match handshake(s, "ctl", None, None, false) {
        Ok(x) => x,
        Err(HelloError::AlreadyOpen) => return 1,
        Err(HelloError::Failed(e)) => {
            eprintln!("selftest: hello: {e}");
            return 1;
        }
    };
    println!("selftest hello ok {hello}");
    r.get_ref().set_read_timeout(Some(Duration::from_secs(3))).ok();
    let mut w = r.get_ref().try_clone().unwrap();
    let _ = writeln!(w, "{}", json!({"id": 1, "cmd": "list_outputs", "args": {}}));
    let mut line = String::new();
    loop {
        line.clear();
        if r.read_line(&mut line).unwrap_or(0) == 0 {
            eprintln!("selftest: EOF or timeout on list_outputs");
            return 1;
        }
        let v: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
        if v.get("event").is_some() {
            continue;
        }
        if v.get("id") == Some(&json!(1)) && v.get("ok").is_some() {
            println!("selftest list_outputs replied {}", line.trim());
            return 0;
        }
        eprintln!("selftest: bad reply {line}");
        return 1;
    }
}

pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--selftest") {
        std::process::exit(selftest());
    }
    let minimized = args.iter().any(|a| a == "--minimized");
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty());
    let page = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1)).cloned();
    *LAUNCH_PAGE.lock().unwrap() = page.clone();
    // One worker and one blocking thread are plenty: `rpc` is a hand-made future and never blocks.
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).max_blocking_threads(1).enable_all().build().expect("runtime");
    tauri::async_runtime::set(rt.handle().clone());
    std::mem::forget(rt);
    // Connect, and say hello, before any window or WebKit process exists. A second UI exits here, and the
    // daemon raises the first one. The page also never races a daemon that is still starting.
    let mut started = false;
    let mut first = None;
    if let Some(s) = connect(&mut started) {
        match handshake(s, "ui", token.as_deref(), page.as_deref(), minimized) {
            Ok((r, hello)) => {
                note_owns(&hello);
                *link().w.lock().unwrap() = r.get_ref().try_clone().ok().inspect(|w| {
                    let _ = w.set_write_timeout(Some(Duration::from_secs(5)));
                });
                first = Some(r);
            }
            Err(HelloError::AlreadyOpen) => std::process::exit(0),
            Err(HelloError::Failed(e)) => eprintln!("freeseries: hello failed: {e}"),
        }
    }
    let app = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![rpc, launch_page])
        .setup(move |app| {
            // The first window is activated with the launcher's token (plan 11.4); neither variable may reach
            // the WebKit children.
            std::env::remove_var("XDG_ACTIVATION_TOKEN");
            std::env::remove_var("DESKTOP_STARTUP_ID");
            let h = app.handle().clone();
            std::thread::Builder::new().name("fs-reader".into()).spawn(move || reader(h, first, started, page))?;
            let w = app.get_webview_window("main").expect("main window");
            // Measured in the pre-work: only the hardware-acceleration policy saves memory (about 14 MB RSS in
            // the web process). The other two are free and kept.
            w.with_webview(|wv| {
                use webkit2gtk::{CacheModel, HardwareAccelerationPolicy, SettingsExt, WebContextExt, WebViewExt};
                let v = wv.inner();
                if let Some(c) = v.context() {
                    c.set_cache_model(CacheModel::DocumentViewer);
                }
                if let Some(s) = v.settings() {
                    s.set_enable_webgl(false);
                    s.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
                }
            })?;
            if !minimized {
                if let (Some(t), Ok(gw)) = (token.as_deref(), w.gtk_window()) {
                    use gtk::prelude::GtkWindowExt;
                    gw.set_startup_id(t);
                }
                let _ = w.show();
                let _ = w.set_focus();
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Stage 1: the UI still runs the policy, so close hides the window and the process stays. Stage 2 (the
            // daemon owns every area): Tauri's default, close exits and the WebKit children go with it.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                if !STAGE2.load(Ordering::Relaxed) {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("build");
    app.run(|_app, _ev| {});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_raise_names_its_page_only_when_it_has_one() {
        assert_eq!(raise_page(&json!({ "token": null, "page": "ear" })).as_deref(), Some("ear"));
        assert_eq!(raise_page(&json!({ "token": "t", "page": null })), None);
        assert_eq!(raise_page(&json!({ "token": "t", "page": "" })), None);
        assert_eq!(raise_page(&Value::Null), None);
    }

    #[test]
    fn json_keeps_the_order_of_the_page() {
        // The settings records are ordered data; every Value between the page and the daemon must keep it.
        let line = r#"{"b":{"volume":1,"muted":false,"presetName":"Flat"},"a":2}"#;
        let v: Value = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_string(&v).unwrap(), line);
    }

    #[test]
    fn the_launch_page_is_taken_once() {
        *LAUNCH_PAGE.lock().unwrap() = Some("compare".into());
        assert_eq!(launch_page().as_deref(), Some("compare"));
        assert_eq!(launch_page(), None);
    }
}
