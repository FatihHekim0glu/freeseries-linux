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
//!
//! - At most `MAX_CLIENTS` connections; a further one is accepted and closed at once.
//! - When `accept` fails for another reason than "nothing to accept" (EMFILE, ENFILE, ...), the
//!   listener stops waiting for connections until a client leaves or `ACCEPT_RETRY` passes, and the
//!   failure is logged once: the listener stays readable, and a level-triggered loop would otherwise spin.
//! - A peer that shuts down its writing side (`socat`, `nc -N`) is half-closed: reading stops, and the
//!   client stays until everything queued for it is written and every `Responder` it is owed has answered.
//! - A line over `MAX_LINE` gets an error reply, then the connection is closed the same way.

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
/// Connections kept at once: the window, a few `ctl`s and tests. One more is closed at once.
pub const MAX_CLIENTS: usize = 32;
/// After `accept` failed (out of fds), the listener waits this long, or until a client leaves.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);
/// Bytes read per `read` call (on the stack).
const READ_CHUNK: usize = 16 * 1024;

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
    /// The events the source waits for now.
    mask: IoFlags,
    /// Nothing more is read: the peer shut down its side, or sent a line that was too long. The client
    /// stays until `out` is written and `owed` is 0 (or a write fails).
    read_done: bool,
    /// `Responder`s for this client that have not answered yet.
    owed: u32,
    /// A write failed (the peer closed): output is dropped, but what it sent before is still read and run.
    write_closed: bool,
    dead: bool,
}

impl Client {
    /// What the source should wait for: IN while reading, OUT while something is queued.
    fn want(&self) -> IoFlags {
        let mut m = IoFlags::empty();
        if !self.read_done {
            m |= IoFlags::IN;
        }
        if !self.out.is_empty() {
            m |= IoFlags::OUT;
        }
        m
    }

    /// Updates the source's interest, and ends a half-closed client that has nothing left to send.
    fn settle(&mut self) {
        if self.dead {
            return;
        }
        if self.read_done && (self.write_closed || (self.out.is_empty() && self.owed == 0)) {
            self.dead = true;
            return;
        }
        let want = self.want();
        if want != self.mask {
            self.mask = want;
            if let Some(src) = &self.src {
                update_io(cx().lp, src, want);
            }
        }
    }
}

struct Server {
    src: Option<IoSource<'static, Fd>>,
    listener: UnixListener,
    path: PathBuf,
    clients: BTreeMap<ClientId, Client>,
    next: ClientId,
    ui: Option<ClientId>,
    on_disconnect: Vec<Rc<dyn Fn(ClientId, Peer)>>,
    /// `accept` failed: the listener waits (no IN interest) until a client leaves or this time.
    accept_paused: Option<Instant>,
    /// An accept failure or the client cap has been logged; reset by the next accepted client.
    accept_said: bool,
}

impl Server {
    /// Stops waiting for connections for `ACCEPT_RETRY` (or until a client leaves).
    fn pause_accept(&mut self) {
        self.accept_paused = Some(Instant::now() + ACCEPT_RETRY);
        if let Some(src) = &self.src {
            update_io(cx().lp, src, IoFlags::empty());
        }
    }

    fn resume_accept(&mut self) {
        if self.accept_paused.take().is_some()
            && let Some(src) = &self.src
        {
            update_io(cx().lp, src, IoFlags::IN);
        }
    }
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
    ensure_private_dir(&paths.runtime)
        .map_err(|e| format!("cannot create {}: {e}", paths.runtime.display()))?;
    let path = paths.socket();
    if std::fs::symlink_metadata(&path).is_ok() {
        if UnixStream::connect(&path).is_ok() {
            return Err(format!(
                "freeseriesd is already running ({} answers)",
                path.display()
            ));
        }
        let _ = std::fs::remove_file(&path);
    }
    let listener = UnixListener::bind(&path)
        .map_err(|e| format!("cannot listen on {}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    Ok(listener)
}

/// Removes the socket file (start-up failed after `bind`).
pub fn unbind(paths: &Paths) {
    let _ = std::fs::remove_file(paths.socket());
}

/// Starts accepting clients; registers the reaper, the coalesced graph events and the exit hook.
pub fn start(cx: &Rc<Daemon>, listener: UnixListener) {
    let src = cx
        .lp
        .add_io(Fd(listener.as_raw_fd()), IoFlags::IN, |_| accept_all());
    SERVER.with(|s| {
        *s.borrow_mut() = Some(Server {
            src: Some(src),
            listener,
            path: cx.paths.socket(),
            clients: BTreeMap::new(),
            next: 1,
            ui: None,
            on_disconnect: Vec::new(),
            accept_paused: None,
            accept_said: false,
        })
    });

    let graph = cx.pw.graph.clone();
    let (mut devices, mut apps, mut due) = (false, false, None::<Instant>);
    cx.on_iteration(move || {
        reap();
        // A paused listener comes back after `ACCEPT_RETRY` (`reap` resumes it as soon as a client leaves).
        let retry = with_server(|s| {
            if s.accept_paused.is_some_and(|t| Instant::now() >= t) {
                s.resume_accept();
            }
            s.accept_paused
        })
        .flatten();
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
        match (due, retry) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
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
            Some(Err(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                ) =>
            {
                continue;
            }
            Some(Err(e)) => {
                // EMFILE, ENFILE, ENOBUFS...: the connection stays in the backlog and the listener stays
                // readable. Wait instead of spinning, and say it once.
                with_server(|s| {
                    if !std::mem::replace(&mut s.accept_said, true) {
                        log::warn!(
                            "ui socket: accept failed: {e}; retrying when a client leaves or in {ACCEPT_RETRY:?}"
                        );
                    }
                    s.pause_accept();
                });
                return;
            }
            None => return,
        };
        let full = with_server(|s| {
            let full = s.clients.len() >= MAX_CLIENTS;
            if full && !std::mem::replace(&mut s.accept_said, true) {
                log::warn!(
                    "ui socket: {MAX_CLIENTS} clients connected; closing new connections until one leaves"
                );
            }
            full
        });
        if full != Some(false) {
            continue; // dropped: the peer reads EOF
        }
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
            s.accept_said = false;
            id
        }) else {
            return;
        };
        let src = cx()
            .lp
            .add_io(Fd(stream.as_raw_fd()), IoFlags::IN, move |_| on_ready(id));
        with_server(|s| {
            s.clients.insert(
                id,
                Client {
                    src: Some(src),
                    stream,
                    pid: cred.pid as u32,
                    peer: Peer::Unknown,
                    inbuf: Vec::new(),
                    out: Vec::new(),
                    mask: IoFlags::IN,
                    read_done: false,
                    owed: 0,
                    write_closed: false,
                    dead: false,
                },
            )
        });
        log::debug!("ui socket: client {id} (pid {}) connected", cred.pid);
    }
}

/// `SO_PEERCRED` of a connected Unix socket.
pub fn peer_cred(stream: &UnixStream) -> io::Result<libc::ucred> {
    let mut cred: libc::ucred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len are valid for getsockopt to write.
    let r = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        )
    };
    if r == 0 {
        Ok(cred)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The client's socket is readable, writable or hung up.
fn on_ready(id: ClientId) {
    // Read under the borrow; the complete lines are dispatched without it, from the client's own buffer.
    let read = with_server(|s| {
        let c = s.clients.get_mut(&id).filter(|c| !c.dead)?;
        let had_out = !c.out.is_empty();
        flush(c);
        if c.read_done {
            // A half-closed client waits for neither IN nor, with nothing queued, OUT: only a hang-up or an
            // error wakes it, and both stay pending for epoll. Nothing can reach that peer any more.
            if !had_out {
                c.dead = true;
            }
            return None;
        }
        let mut buf = [0u8; READ_CHUNK];
        let mut eof = false;
        loop {
            match c.stream.read(&mut buf) {
                Ok(0) => {
                    eof = true;
                    break;
                }
                Ok(n) => {
                    c.inbuf.extend_from_slice(&buf[..n]);
                    // Bounded: what is left is read on the next wakeup (the source is level-triggered).
                    if c.inbuf.len() >= MAX_LINE {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    // ECONNRESET: the peer closed without reading. What it sent before is still run.
                    c.write_closed = true;
                    c.out = Vec::new();
                    eof = true;
                    break;
                }
            }
        }
        Some((std::mem::take(&mut c.inbuf), eof))
    })
    .flatten();
    let Some((mut data, eof)) = read else { return };
    // Without the server borrowed: a command may emit events or reply at once.
    let too_long = std::cell::Cell::new(false);
    let run = |line: &[u8]| {
        if too_long.get() {
            return; // the connection is closing: nothing after an oversized line runs
        }
        if line.len() > MAX_LINE {
            too_long.set(true);
            return;
        }
        if let Some((rid, result)) = crate::rpc::dispatch_line(id, line) {
            reply(id, &rid, result);
        }
    };
    let used = complete_lines(&data, &run);
    data.drain(..used);
    if data.len() > MAX_LINE {
        too_long.set(true);
    }
    if eof && !data.iter().all(u8::is_ascii_whitespace) {
        run(&data); // the last line before EOF may lack its `\n` (`printf '…' | socat`)
    }
    let too_long = too_long.get();
    if too_long {
        log::warn!("ui socket: client {id} sent a line over {MAX_LINE} bytes; closing it");
        reply(
            id,
            &Value::Null,
            Err(format!("protocol: a line is longer than {MAX_LINE} bytes")),
        );
    }
    if eof || too_long {
        data = Vec::new();
    }
    with_server(|s| {
        let Some(c) = s.clients.get_mut(&id).filter(|c| !c.dead) else {
            return;
        };
        if data.capacity() > 4 * READ_CHUNK && data.len() <= READ_CHUNK {
            data.shrink_to(READ_CHUNK); // a burst does not keep its buffer
        }
        c.inbuf = data;
        // A peer that shut down its writing side still gets every reply it is owed, however large.
        if eof || too_long {
            c.read_done = true;
        }
        c.settle();
    });
}

/// Calls `f` for every complete line at the front of `buf` (without its `\n`; blank lines skipped) and
/// returns how many bytes they take; the rest is an unfinished line.
pub fn complete_lines(buf: &[u8], mut f: impl FnMut(&[u8])) -> usize {
    let Some(last) = buf.iter().rposition(|&b| b == b'\n') else {
        return 0;
    };
    for line in buf[..last].split(|&b| b == b'\n') {
        if !line.iter().all(u8::is_ascii_whitespace) {
            f(line);
        }
    }
    last + 1
}

/// Writes what is queued; then `settle` sets the interest (OUT while something is left).
fn flush(c: &mut Client) {
    while !c.out.is_empty() {
        match c.stream.write(&c.out) {
            Ok(0) => break,
            Ok(n) => drop(c.out.drain(..n)),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(_) => {
                // The peer is gone; requests it sent before closing are still read and run.
                c.write_closed = true;
                c.out = Vec::new();
                break;
            }
        }
    }
    if c.out.capacity() > 64 * 1024 && c.out.is_empty() {
        c.out = Vec::new(); // a big burst (a spectrum, an icon) does not keep its buffer
    }
    c.settle();
}

fn send(id: ClientId, mut line: Vec<u8>) {
    line.push(b'\n');
    with_server(|s| {
        let Some(c) = s
            .clients
            .get_mut(&id)
            .filter(|c| !c.dead && !c.write_closed)
        else {
            return;
        };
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

/// `reply` with an answer that is already JSON text, sent as it is (main loop).
pub fn reply_raw(
    client: ClientId,
    rid: &Value,
    result: Result<Box<serde_json::value::RawValue>, String>,
) {
    match result {
        Ok(raw) => {
            let mut line = format!("{{\"id\":{},\"ok\":", rid).into_bytes();
            line.extend_from_slice(raw.get().as_bytes());
            line.push(b'}');
            send(client, line);
        }
        Err(e) => reply(client, rid, Err(e)),
    }
}

/// A `Responder` now owes `client` a reply (main loop): a half-closed client stays until it is sent.
pub fn owe(client: ClientId) {
    with_server(|s| {
        if let Some(c) = s.clients.get_mut(&client) {
            c.owed += 1;
        }
    });
}

/// A `Responder`'s reply (main loop): `reply`, and one less owed.
pub fn reply_owed(client: ClientId, rid: &Value, result: Result<Value, String>) {
    with_server(|s| {
        if let Some(c) = s.clients.get_mut(&client) {
            c.owed = c.owed.saturating_sub(1);
        }
    });
    reply(client, rid, result);
    // The reply may have been the last thing a half-closed client waited for (`send` settles it only
    // when the client still takes output).
    with_server(|s| s.clients.get_mut(&client).map(Client::settle));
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

/// `send_event` with data that is already JSON text (main loop).
pub fn send_event_raw(client: ClientId, event: &str, data: &serde_json::value::RawValue) {
    let mut line = format!("{{\"event\":{},\"data\":", Value::from(event)).into_bytes();
    line.extend_from_slice(data.get().as_bytes());
    line.push(b'}');
    send(client, line);
}

/// The connected window, if any.
pub fn ui_client() -> Option<ClientId> {
    with_server(|s| {
        s.ui.filter(|id| {
            s.clients
                .get(id)
                .is_some_and(|c| !c.dead && !c.write_closed)
        })
    })
    .flatten()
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
            && let Some(other) = s.ui.filter(|u| {
                *u != client && s.clients.get(u).is_some_and(|c| !c.dead && !c.write_closed)
            })
        {
            return Err(other);
        }
        if let Some(c) = s.clients.get_mut(&client) {
            c.peer = peer;
        }
        // A window that left in this same iteration (dead, not reaped yet) may still hold the slot.
        let replaced = s.ui.is_some_and(|u| u != client);
        if peer == Peer::Ui {
            s.ui = Some(client);
        } else if s.ui == Some(client) {
            s.ui = None;
        }
        Ok(replaced && peer == Peer::Ui)
    })
    .unwrap_or(Ok(false));
    let bus = &cx().ui;
    match r {
        Ok(replaced) => {
            if replaced {
                bus.fail_pending(); // asked of the old window, which cannot answer any more
            }
            bus.set_present(ui_client().is_some());
            if peer == Peer::Ui {
                crate::ui_launch::window_connected();
            }
            Ok(())
        }
        Err(other) => Err(other),
    }
}

/// Calls `f` after a client has gone (main loop), with what it was.
pub fn on_disconnect(f: impl Fn(ClientId, Peer) + 'static) {
    with_server(|s| s.on_disconnect.push(Rc::new(f)));
}

/// Removes the clients that hung up or were dropped; runs after every iteration.
fn reap() {
    let gone = with_server(|s| {
        if !s.clients.values().any(|c| c.dead) {
            return None;
        }
        let dead: Vec<ClientId> = s
            .clients
            .iter()
            .filter(|(_, c)| c.dead)
            .map(|(id, _)| *id)
            .collect();
        let mut gone = Vec::with_capacity(dead.len());
        let mut slot_freed = false;
        for id in dead {
            if let Some(mut c) = s.clients.remove(&id) {
                c.src = None; // leave the loop, then close
                if s.ui == Some(id) {
                    s.ui = None;
                    slot_freed = true;
                }
                gone.push((id, c.peer));
            }
        }
        // A free fd and a free place: a paused listener tries again now.
        s.resume_accept();
        s.accept_said = false;
        Some((gone, slot_freed, s.on_disconnect.clone()))
    })
    .flatten();
    let Some((gone, slot_freed, hooks)) = gone else {
        return;
    };
    let cx = cx();
    if slot_freed {
        // Only when the window that left still held the slot: a new window's `hello` handled in the same
        // iteration has already taken it over (`set_peer`), and stays present.
        cx.ui.set_present(ui_client().is_some());
    }
    for (id, peer) in gone {
        log::debug!("ui socket: client {id} ({peer:?}) gone");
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
        Bus {
            main,
            present: AtomicBool::new(false),
            next: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// Whether a window is connected now.
    pub fn present(&self) -> bool {
        self.present.load(Ordering::Acquire)
    }

    fn set_present(&self, present: bool) {
        self.present.store(present, Ordering::Release);
        if !present {
            self.fail_pending();
        }
    }

    /// Every open question fails at once (`Unavailable::NoUi`) instead of waiting out its timeout.
    fn fail_pending(&self) {
        let dropped = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        drop(dropped);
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
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        // Registered before the presence check: a window that leaves after the check fails this request
        // at once (`fail_pending` drops its sender) instead of letting it wait out `timeout`.
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        if !self.present() {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(Unavailable::NoUi);
        }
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
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        r.map_err(|e| match e {
            mpsc::RecvTimeoutError::Timeout => Unavailable::Timeout,
            mpsc::RecvTimeoutError::Disconnected => Unavailable::NoUi,
        })
    }

    fn answer(&self, id: u64, value: Value) {
        if let Some(tx) = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id)
        {
            let _ = tx.try_send(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_split_at_newlines_and_the_rest_waits() {
        let collect = |buf: &[u8]| {
            let mut lines = Vec::new();
            let used = complete_lines(buf, |l| lines.push(l.to_vec()));
            (lines, buf[used..].to_vec())
        };
        let (lines, rest) = collect(b"{\"id\":1}\n\n  \n{\"id\":2}\n{\"id\":");
        assert_eq!(lines, vec![b"{\"id\":1}".to_vec(), b"{\"id\":2}".to_vec()]);
        assert_eq!(rest, b"{\"id\":".to_vec());
        let (lines, rest) = collect(b"no newline yet");
        assert!(lines.is_empty());
        assert_eq!(rest, b"no newline yet".to_vec());
        let (lines, rest) = collect(b"a\n");
        assert_eq!((lines, rest), (vec![b"a".to_vec()], Vec::new()));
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
