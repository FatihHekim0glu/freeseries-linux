//! The UI and CLI socket (plan §11.1).
//!
//! `$XDG_RUNTIME_DIR/freeseries[-dev]/daemon.sock`, directory 0700, socket 0600, and every peer's uid
//! checked with `SO_PEERCRED`. Newline-delimited JSON, at most 1 MiB a line:
//! request `{"id":n,"cmd":"<tauri command name>","args":{…}}`, reply `{"id":n,"ok":…}` or
//! `{"id":n,"err":"…"}`, event `{"event":"<tauri event name>","data":…}`.
//!
//! Everything runs on the main loop: the listener and each client are `add_io` sources; reads go until
//! `EAGAIN`; a reply that does not fit the socket buffer waits in the client's queue with OUT interest
//! on (`update_io`). A client that stops reading is dropped at 4 MiB queued. Clients that hung up are
//! removed after the iteration (a source must not be destroyed inside its own callback), and then the
//! `on_disconnect` hooks run. `rpc::dispatch` decides what a line means.

pub mod client;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::loop_::IoSource;
use pw::spa::support::system::IoFlags;
use serde_json::{Value, json};

use crate::daemon::{Daemon, ExitReason, ExitStage, Fd, Main, cx, update_io};
use crate::paths::{Paths, ensure_private_dir};
use crate::{UiBus, Unavailable};

/// The longest line either side may send.
pub const MAX_LINE: usize = 1 << 20;
/// A client with this much unsent output is not reading: it is dropped.
const MAX_QUEUED: usize = 4 << 20;
/// Graph changes are told to the UI at most this often (`devices`, `apps`).
const COALESCE: Duration = Duration::from_millis(100);

pub type ClientId = u64;

/// Who is on the other end, after its `hello`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peer {
    /// Connected, no `hello` yet: commands work, events are not sent.
    Unknown,
    /// The window (`hello {client:"ui"}`): gets every event. At most one at a time.
    Ui,
    /// `freeseriesd ctl` and other tools: only replies, and events sent to it by id.
    Ctl,
}

struct Client {
    /// First: the source leaves the loop before the stream's fd is closed.
    src: Option<IoSource<'static, Fd>>,
    stream: UnixStream,
    pid: u32,
    peer: Peer,
    inbuf: Vec<u8>,
    out: Vec<u8>,
    writing: bool,
    dead: bool,
}

struct Server {
    src: Option<IoSource<'static, Fd>>,
    listener: UnixListener,
    path: PathBuf,
    clients: BTreeMap<ClientId, Client>,
    next: ClientId,
    ui: Option<ClientId>,
    on_disconnect: Vec<Rc<dyn Fn(ClientId, Peer)>>,
}

thread_local! {
    static SERVER: RefCell<Option<Server>> = const { RefCell::new(None) };
}

fn with_server<R>(f: impl FnOnce(&mut Server) -> R) -> Option<R> {
    SERVER.with(|s| s.borrow_mut().as_mut().map(f))
}

/// Creates the runtime directory (0700) and binds the socket (0600). A socket file that still accepts
/// connections means this instance already runs; one that refuses them is left from a crash and replaced.
pub fn bind(paths: &Paths) -> Result<UnixListener, String> {
    ensure_private_dir(&paths.runtime).map_err(|e| format!("cannot create {}: {e}", paths.runtime.display()))?;
    let path = paths.socket();
    if std::fs::symlink_metadata(&path).is_ok() {
        if UnixStream::connect(&path).is_ok() {
            return Err(format!("freeseriesd is already running ({} answers)", path.display()));
        }
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path).map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| format!("{}: {e}", path.display()))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(listener)
}

/// Removes the socket file (start-up failed after `bind`).
pub fn unbind(paths: &Paths) {
    let _ = std::fs::remove_file(paths.socket());
}

/// Starts accepting clients; registers the reaper, the coalesced graph events and the exit hook.
pub fn start(cx: &Rc<Daemon>, listener: UnixListener) {
    let src = cx.lp.add_io(Fd(listener.as_raw_fd()), IoFlags::IN, |_| accept_all());
    SERVER.with(|s| {
        *s.borrow_mut() = Some(Server {
            src: Some(src),
            listener,
            path: cx.paths.socket(),
            clients: BTreeMap::new(),
            next: 1,
            ui: None,
            on_disconnect: Vec::new(),
        })
    });

    let graph = cx.pw.graph.clone();
    let (mut devices, mut apps, mut due) = (false, false, None::<Instant>);
    cx.on_iteration(move || {
        reap();
        let (d, a) = crate::pw::registry::lock(&graph).take_dirty();
        devices |= d;
        apps |= a;
        let now = Instant::now();
        if (devices || apps) && due.is_none() {
            due = Some(now + COALESCE);
        }
        if due.is_some_and(|t| now >= t) {
            due = None;
            if ui_client().is_some() {
                if std::mem::take(&mut devices) {
                    emit("devices", &Value::Null);
                }
                if std::mem::take(&mut apps) {
                    emit("apps", &Value::Null);
                }
            }
            (devices, apps) = (false, false);
        }
        due
    });

    cx.on_exit(ExitStage::Last, |reason| {
        if reason == ExitReason::Quit {
            // Tell the window to close instead of reconnecting (and restarting us).
            emit("quit", &Value::Null);
        }
        with_server(|s| {
            s.src = None;
            for c in s.clients.values_mut() {
                c.src = None;
                if !c.out.is_empty() {
                    let _ = c.stream.set_nonblocking(false);
                    let _ = c.stream.set_write_timeout(Some(Duration::from_millis(200)));
                    let _ = c.stream.write_all(&c.out);
                }
            }
            let _ = std::fs::remove_file(&s.path);
        });
    });
}

fn accept_all() {
    loop {
        let accepted = with_server(|s| s.listener.accept());
        let stream = match accepted {
            Some(Ok((stream, _))) => stream,
            Some(Err(e)) if e.kind() == io::ErrorKind::WouldBlock => return,
            Some(Err(e)) => {
                log::warn!("ui socket: accept failed: {e}");
                return;
            }
            None => return,
        };
        let cred = match peer_cred(&stream) {
            Ok(c) => c,
            Err(e) => {
                log::warn!("ui socket: no peer credentials: {e}");
                continue;
            }
        };
        // SAFETY: getuid has no preconditions.
        if cred.uid != unsafe { libc::getuid() } {
            log::warn!("ui socket: refused uid {} (pid {})", cred.uid, cred.pid);
            continue;
        }
        if stream.set_nonblocking(true).is_err() {
            continue;
        }
        let Some(id) = with_server(|s| {
            let id = s.next;
            s.next += 1;
            id
        }) else {
            return;
        };
        let src = cx().lp.add_io(Fd(stream.as_raw_fd()), IoFlags::IN, move |_| on_ready(id));
        with_server(|s| {
            s.clients.insert(
                id,
                Client { src: Some(src), stream, pid: cred.pid as u32, peer: Peer::Unknown, inbuf: Vec::new(), out: Vec::new(), writing: false, dead: false },
            )
        });
        log::debug!("ui socket: client {id} (pid {}) connected", cred.pid);
    }
}

/// `SO_PEERCRED` of a connected Unix socket.
pub fn peer_cred(stream: &UnixStream) -> io::Result<libc::ucred> {
    let mut cred: libc::ucred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len are valid for getsockopt to write.
    let r = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, &mut cred as *mut _ as *mut libc::c_void, &mut len) };
    if r == 0 { Ok(cred) } else { Err(io::Error::last_os_error()) }
}

/// The client's socket is readable, writable or hung up.
fn on_ready(id: ClientId) {
    let (lines, hup) = with_server(|s| {
        let c = s.clients.get_mut(&id).filter(|c| !c.dead)?;
        flush(c);
        let mut buf = [0u8; 16 * 1024];
        let mut hup = false;
        loop {
            match c.stream.read(&mut buf) {
                Ok(0) => {
                    hup = true;
                    break;
                }
                Ok(n) => c.inbuf.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    c.dead = true;
                    return None;
                }
            }
        }
        let (lines, rest) = split_lines(std::mem::take(&mut c.inbuf));
        c.inbuf = rest;
        if c.inbuf.len() > MAX_LINE {
            log::warn!("ui socket: client {id} sent a line over {MAX_LINE} bytes; dropped");
            c.dead = true;
            return None;
        }
        Some((lines, hup))
    })
    .flatten()
    .unwrap_or_default();
    // Without the server borrowed: a command may emit events or reply at once.
    for line in lines {
        if let Some((rid, result)) = crate::rpc::dispatch_line(id, &line) {
            reply(id, &rid, result);
        }
    }
    // A peer that shut down its writing side still gets the replies to what it sent before.
    if hup {
        with_server(|s| s.clients.get_mut(&id).map(|c| c.dead = true));
    }
}

/// Splits complete lines off `buf` (without their `\n`, empty lines skipped); returns them and the rest.
pub fn split_lines(buf: Vec<u8>) -> (Vec<Vec<u8>>, Vec<u8>) {
    let Some(last) = buf.iter().rposition(|&b| b == b'\n') else { return (Vec::new(), buf) };
    let lines = buf[..last].split(|&b| b == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace)).map(<[u8]>::to_vec).collect();
    (lines, buf[last + 1..].to_vec())
}

/// Writes what is queued; turns OUT interest on while something is left.
fn flush(c: &mut Client) {
    while !c.out.is_empty() {
        match c.stream.write(&c.out) {
            Ok(0) => break,
            Ok(n) => drop(c.out.drain(..n)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => {
                c.dead = true;
                c.out.clear();
                break;
            }
        }
    }
    let want = !c.out.is_empty() && !c.dead;
    if want != c.writing {
        c.writing = want;
        if let Some(src) = &c.src {
            update_io(cx().lp, src, if want { IoFlags::IN | IoFlags::OUT } else { IoFlags::IN });
        }
    }
    if c.out.capacity() > 64 * 1024 && c.out.is_empty() {
        c.out = Vec::new(); // a big burst (a spectrum, an icon) does not keep its buffer
    }
}

fn send(id: ClientId, mut line: Vec<u8>) {
    line.push(b'\n');
    with_server(|s| {
        let Some(c) = s.clients.get_mut(&id).filter(|c| !c.dead) else { return };
        c.out.extend_from_slice(&line);
        if c.out.len() > MAX_QUEUED {
            log::warn!("ui socket: client {id} is not reading; dropped");
            c.dead = true;
            c.out.clear();
            return;
        }
        flush(c);
    });
}

fn to_line(v: &Value) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_else(|_| b"{}".to_vec())
}

/// Sends the reply to request `rid` (main loop).
pub fn reply(client: ClientId, rid: &Value, result: Result<Value, String>) {
    let msg = match result {
        Ok(v) => json!({ "id": rid, "ok": v }),
        Err(e) => json!({ "id": rid, "err": e }),
    };
    send(client, to_line(&msg));
}

/// Sends an event to the UI, if one is connected (main loop; other threads use `Bus::emit`).
pub fn emit(event: &str, data: &Value) {
    if let Some(ui) = ui_client() {
        send_event(ui, event, data);
    }
}

/// Sends an event to one client (e.g. `log` to a `ctl` that subscribed).
pub fn send_event(client: ClientId, event: &str, data: &Value) {
    send(client, to_line(&json!({ "event": event, "data": data })));
}

/// The connected window, if any.
pub fn ui_client() -> Option<ClientId> {
    with_server(|s| s.ui.filter(|id| s.clients.get(id).is_some_and(|c| !c.dead))).flatten()
}

/// What a client said it is, and its pid (from `SO_PEERCRED`).
pub fn peer(client: ClientId) -> Option<(Peer, u32)> {
    with_server(|s| s.clients.get(&client).map(|c| (c.peer, c.pid))).flatten()
}

/// `hello` from `client`: records what it is. For `Peer::Ui`, fails with the current window's id
/// when another window is connected (the caller answers "already-open" and raises that one).
pub fn set_peer(client: ClientId, peer: Peer) -> Result<(), ClientId> {
    let r = with_server(|s| {
        if peer == Peer::Ui
            && let Some(other) = s.ui.filter(|u| *u != client && s.clients.get(u).is_some_and(|c| !c.dead))
        {
            return Err(other);
        }
        if let Some(c) = s.clients.get_mut(&client) {
            c.peer = peer;
        }
        if peer == Peer::Ui {
            s.ui = Some(client);
        } else if s.ui == Some(client) {
            s.ui = None;
        }
        Ok(())
    })
    .unwrap_or(Ok(()));
    if r.is_ok() {
        cx().ui.set_present(ui_client().is_some());
    }
    r
}

/// Calls `f` after a client has gone (main loop), with what it was.
pub fn on_disconnect(f: impl Fn(ClientId, Peer) + 'static) {
    with_server(|s| s.on_disconnect.push(Rc::new(f)));
}

/// Removes the clients that hung up or were dropped; runs after every iteration.
fn reap() {
    let gone = with_server(|s| {
        let dead: Vec<ClientId> = s.clients.iter().filter(|(_, c)| c.dead).map(|(id, _)| *id).collect();
        let mut gone = Vec::with_capacity(dead.len());
        for id in dead {
            if let Some(mut c) = s.clients.remove(&id) {
                c.src = None; // leave the loop, then close
                if s.ui == Some(id) {
                    s.ui = None;
                }
                gone.push((id, c.peer));
            }
        }
        (gone, s.on_disconnect.clone())
    });
    let Some((gone, hooks)) = gone else { return };
    if gone.is_empty() {
        return;
    }
    let cx = cx();
    for (id, peer) in gone {
        log::debug!("ui socket: client {id} ({peer:?}) gone");
        if peer == Peer::Ui {
            cx.ui.set_present(false);
        }
        for h in &hooks {
            h(id, peer);
        }
    }
}

/// The `UiBus` of the socket: events to the window and questions to it, from any thread.
pub struct Bus {
    main: Main,
    present: AtomicBool,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, mpsc::SyncSender<Value>>>,
}

impl Bus {
    pub fn new(main: Main) -> Bus {
        Bus { main, present: AtomicBool::new(false), next: AtomicU64::new(1), pending: Mutex::new(HashMap::new()) }
    }

    /// Whether a window is connected now.
    pub fn present(&self) -> bool {
        self.present.load(Ordering::Acquire)
    }

    fn set_present(&self, present: bool) {
        self.present.store(present, Ordering::Release);
        if !present {
            // Every open question fails at once instead of waiting out its timeout.
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
}

impl UiBus for Bus {
    fn emit(&self, event: &str, data: Value) {
        if self.main.is_main_thread() {
            emit(event, &data);
        } else {
            let event = event.to_string();
            self.main.post(move || emit(&event, &data));
        }
    }

    fn request(&self, event: &str, data: Value, timeout: Duration) -> Result<Value, Unavailable> {
        if self.main.is_main_thread() {
            return Err(Unavailable::WrongThread);
        }
        if !self.present() {
            return Err(Unavailable::NoUi);
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);
        let data = match data {
            Value::Object(mut m) => {
                m.insert("id".into(), id.into());
                Value::Object(m)
            }
            Value::Null => json!({ "id": id }),
            other => json!({ "id": id, "data": other }),
        };
        self.emit(event, data);
        let r = rx.recv_timeout(timeout);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        r.map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => Unavailable::Timeout,
            mpsc::RecvTimeoutError::Disconnected => Unavailable::NoUi,
        })
    }

    fn answer(&self, id: u64, value: Value) {
        if let Some(tx) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
            let _ = tx.try_send(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_split_at_newlines_and_the_rest_waits() {
        let (lines, rest) = split_lines(b"{\"id\":1}\n\n  \n{\"id\":2}\n{\"id\":".to_vec());
        assert_eq!(lines, vec![b"{\"id\":1}".to_vec(), b"{\"id\":2}".to_vec()]);
        assert_eq!(rest, b"{\"id\":".to_vec());
        let (lines, rest) = split_lines(b"no newline yet".to_vec());
        assert!(lines.is_empty());
        assert_eq!(rest, b"no newline yet".to_vec());
    }

    #[test]
    fn peer_credentials_name_this_process() {
        let (a, _b) = UnixStream::pair().unwrap();
        let cred = peer_cred(&a).unwrap();
        assert_eq!(cred.pid as u32, std::process::id());
        assert_eq!(cred.uid, unsafe { libc::getuid() });
    }

    #[test]
    fn a_second_daemon_finds_the_first_and_a_stale_socket_is_replaced() {
        let base = std::env::temp_dir().join(format!("fsd-ipc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let env = |k: &str| match k {
            "XDG_RUNTIME_DIR" => Some(base.to_string_lossy().into_owned()),
            "HOME" => Some("/nonexistent".into()),
            _ => None,
        };
        let paths = Paths::with(&env, crate::paths::Instance::Dev).unwrap();
        let first = bind(&paths).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&paths.runtime), 0o700);
        assert_eq!(mode(&paths.socket()), 0o600);
        assert!(bind(&paths).unwrap_err().contains("already running"));
        drop(first); // the file stays, nobody answers: a crash
        let again = bind(&paths).unwrap();
        drop(again);
        let _ = std::fs::remove_dir_all(&base);
    }
}
