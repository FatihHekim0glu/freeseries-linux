//! owned by WP16: The MCP door of freeseriesd, polled from the daemon's one main loop: no thread, no tokio.
//!
//! Same wire behaviour as `app/src-tauri/src/agent.rs` (Streamable HTTP, plain JSON responses,
//! `127.0.0.1` only, Bearer token compared in constant time, `Host`/`Origin` checks against DNS
//! rebinding and web pages, `MCP-Protocol-Version` check, 5 s socket timeouts, 16 KiB of headers,
//! 1 MiB of body, one request per connection, `Connection: close`), checked byte for byte against
//! it by `tests/sandbox_mcp.rs`. Deviation from plan §11.8 (pre-work `mcp-agent`, correction 1): the
//! blocking `shared::agent` listener thread is not used; what differs is only how it waits:
//!
//! - The endpoint owns an epoll set holding the listener, every connection and one timerfd. The
//!   daemon registers that single epoll fd with its loop (`add_io`) and calls [`Endpoint::dispatch`]
//!   when it is readable. Nothing is registered or unregistered with the loop per connection.
//! - A request whose answer is not ready (Stage 1: the UI answers over the socket; Stage 2: `listen`
//!   averages for seconds, AutoEq downloads) parks its connection in `Waiting` and the loop moves on.
//!   [`Endpoint::complete`] (the UI's `agent_reply`) or the handler's own wake time ([`Step::Wait`])
//!   finishes it; after 30 s it gets the same 503 as the Windows bridge.
//! - Disabled is `None`: no socket, no epoll, no timer, no heap, no fd.
//! - Idle is zero wakeups: the timerfd is disarmed whenever nothing has a deadline.
//!
//! The second half of the file ([`enable`], [`disable`], [`complete`], [`poke`], [`set_handler`])
//! is the daemon side: the one `Endpoint` lives in a thread-local, its fd on the main loop. Stage 1's
//! handler is `rpc::agent::Bridge` (forwards to the UI); WP25 swaps in the policy's agent with
//! [`set_handler`], once, at start-up: it is kept across `set_agent` and works while agent access is off.
//! [`complete`], [`poke`] and [`set_handler`] belong to the main thread (from another, `Main::post` them).

use std::cell::{Cell, RefCell};
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::rc::Rc;
use std::sync::OnceLock;

use pipewire::loop_::IoSource;
use pipewire::spa::support::system::IoFlags;

use crate::daemon::{Daemon, ExitReason, ExitStage, Fd};

pub const PATH: &str = "/mcp";
/// The versions `src/agent.ts` negotiates. A request that names another one is refused, as the spec asks.
pub const PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const MAX_HEADER: usize = 16 * 1024;
const MAX_BODY: usize = 1024 * 1024;
/// agent.rs's read and write timeouts (`SO_RCVTIMEO`/`SO_SNDTIMEO`): time without progress.
const IO_TIMEOUT_MS: u64 = 5_000;
/// The Windows `AGENT_PATIENCE`: long enough for a tool that listens for a while.
pub const PATIENCE_MS: u64 = 30_000;
/// agent.rs spawns a thread per connection without a limit; here a full house leaves the next
/// ones in the kernel's backlog until a slot frees.
pub const MAX_CONNECTIONS: usize = 8;

const LISTENER: u64 = u64::MAX;
const TIMER: u64 = u64::MAX - 1;

/// Identifies one request while it waits. Never reused within an endpoint's life.
pub type Ticket = u64;

pub enum Reply {
    /// The JSON-RPC response to a request.
    Json(String),
    /// A notification: taken, nothing to say.
    Accepted,
    /// Nobody answered in time.
    Unavailable,
}

pub enum Step {
    Done(Reply),
    /// Not yet. `Some(t)`: call `resume` at monotonic ms `t`; `None`: when `complete` or `poke` says.
    Wait(Option<u64>),
}

/// Answers JSON-RPC messages without blocking. Stage 1: `rpc::agent::Bridge` (forwards to the UI);
/// Stage 2: the policy's agent (answers in the daemon, WP25).
pub trait Handler {
    fn handle(&mut self, ticket: Ticket, message: String, now: u64) -> Step;
    /// A waiting request's wake time came, or `Endpoint::poke` was called.
    fn resume(&mut self, _ticket: Ticket, _now: u64) -> Step {
        Step::Wait(None)
    }
    /// The request was answered with 503 or its connection died: drop what was kept for it.
    fn cancel(&mut self, _ticket: Ticket) {}
    /// The window left the UI socket. True: the requests that wait for it cannot be answered, so
    /// they get 503 now instead of after 30 s (Stage 1's bridge).
    fn ui_left(&mut self) -> bool {
        false
    }
    /// Where the edge reports trouble with a connection or the listener (the daemon: its log).
    fn warn(&mut self, message: &str) {
        log::warn!("{message}");
    }
}

/// Monotonic milliseconds, the clock every deadline here uses (CLOCK_MONOTONIC, like the timerfd).
pub fn now_ms() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid pointer to a timespec; CLOCK_MONOTONIC always exists on Linux.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000
}

struct Reader {
    buf: Vec<u8>,
    /// Once the headers are in: where they end and the body length.
    head: Option<(usize, usize)>,
}

enum Phase {
    Reading(Reader),
    Waiting { wake: Option<u64> },
    Writing { out: Vec<u8>, at: usize },
    Closed,
}

struct Conn {
    stream: TcpStream,
    ticket: Ticket,
    phase: Phase,
    /// Reading/Writing: give up without progress by then. Waiting: answer 503 by then.
    deadline: u64,
}

pub struct Endpoint {
    listener: TcpListener,
    epoll: OwnedFd,
    timer: OwnedFd,
    port: u16,
    token: String,
    conns: Vec<Conn>,
    next_ticket: Ticket,
    accepting: bool,
    armed: u64,
    patience: u64,
}

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn ctl(epoll: RawFd, op: libc::c_int, fd: RawFd, events: u32, key: u64) -> io::Result<()> {
    let mut ev = libc::epoll_event { events, u64: key };
    // SAFETY: both fds are open; `ev` lives across the call.
    cvt(unsafe { libc::epoll_ctl(epoll, op, fd, &mut ev) }).map(|_| ())
}

impl Endpoint {
    /// Binds `127.0.0.1:port` (0 picks a free one). Nothing else is listened on, ever.
    pub fn start(port: u16, token: String) -> io::Result<Endpoint> {
        let listener = TcpListener::bind(("127.0.0.1", port))?; // std sets SO_REUSEADDR
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        // SAFETY: plain syscalls; the results are checked and owned right away.
        let epoll = unsafe { OwnedFd::from_raw_fd(cvt(libc::epoll_create1(libc::EPOLL_CLOEXEC))?) };
        let timer = unsafe {
            OwnedFd::from_raw_fd(cvt(libc::timerfd_create(
                libc::CLOCK_MONOTONIC,
                libc::TFD_NONBLOCK | libc::TFD_CLOEXEC,
            ))?)
        };
        ctl(
            epoll.as_raw_fd(),
            libc::EPOLL_CTL_ADD,
            listener.as_raw_fd(),
            libc::EPOLLIN as u32,
            LISTENER,
        )?;
        ctl(
            epoll.as_raw_fd(),
            libc::EPOLL_CTL_ADD,
            timer.as_raw_fd(),
            libc::EPOLLIN as u32,
            TIMER,
        )?;
        Ok(Endpoint {
            listener,
            epoll,
            timer,
            port,
            token,
            conns: Vec::new(),
            next_ticket: 1,
            accepting: true,
            armed: 0,
            patience: PATIENCE_MS,
        })
    }

    /// How long a request may wait for its answer before it gets 503 (default 30 s, as Windows).
    pub fn set_patience(&mut self, ms: u64) {
        self.patience = ms;
    }

    /// The one fd for the daemon's loop: readable when anything here needs `dispatch`.
    pub fn fd(&self) -> RawFd {
        self.epoll.as_raw_fd()
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// The ticket the next request will get. Tickets only grow, so a late reply for a request of an
    /// endpoint that was closed can never match a newer one: carry this over to the next endpoint.
    pub fn next_ticket(&self) -> Ticket {
        self.next_ticket
    }

    pub fn set_next_ticket(&mut self, ticket: Ticket) {
        self.next_ticket = self.next_ticket.max(ticket);
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}{PATH}", self.port)
    }

    /// Connections open right now (accepted and not yet closed).
    pub fn connections(&self) -> usize {
        self.conns.len()
    }

    /// Does all pending work and returns. Never blocks.
    pub fn dispatch(&mut self, handler: &mut dyn Handler, now: u64) {
        let mut events = [libc::epoll_event { events: 0, u64: 0 }; 16];
        loop {
            // SAFETY: the buffer holds 16 events; timeout 0 never blocks.
            let n = unsafe {
                libc::epoll_wait(
                    self.epoll.as_raw_fd(),
                    events.as_mut_ptr(),
                    events.len() as i32,
                    0,
                )
            };
            if n < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                handler.warn(&format!("agent endpoint: epoll: {e}"));
                break;
            }
            for ev in &events[..n as usize] {
                let (key, flags) = (ev.u64, ev.events);
                match key {
                    LISTENER => self.accept(handler, now),
                    TIMER => {
                        let mut expirations = [0u8; 8];
                        // SAFETY: an 8-byte read from our own non-blocking timerfd.
                        unsafe {
                            libc::read(self.timer.as_raw_fd(), expirations.as_mut_ptr().cast(), 8)
                        };
                        // The one-shot timer has gone off and is disarmed now. Forget what it was
                        // set to, so `arm` sets it again even if `now` is a little stale and the
                        // same deadline is still the next one (otherwise it would never fire).
                        self.armed = 0;
                    }
                    ticket => self.io(ticket, flags, handler, now),
                }
            }
            if (n as usize) < events.len() {
                break;
            }
        }
        self.expire(handler, now);
        self.sweep(handler);
        self.arm();
    }

    /// The answer to a waiting request: Stage 1's `agent_reply`, or a handler that finished
    /// outside `resume`. A ticket that already timed out is ignored. Call `dispatch` or let the
    /// loop do it: the write is attempted right here and parked only if the socket is full.
    pub fn complete(&mut self, ticket: Ticket, reply: Reply, handler: &mut dyn Handler, now: u64) {
        if let Some(i) = self
            .conns
            .iter()
            .position(|c| c.ticket == ticket && matches!(c.phase, Phase::Waiting { .. }))
        {
            self.answer(i, reply, now);
            self.sweep(handler);
            self.arm();
        }
    }

    /// Answers every waiting request with 503 now: Stage 1's window went away and cannot answer them.
    pub fn fail_waiting(&mut self, handler: &mut dyn Handler, now: u64) {
        for i in 0..self.conns.len() {
            if matches!(self.conns[i].phase, Phase::Waiting { .. }) {
                handler.cancel(self.conns[i].ticket);
                self.answer(i, Reply::Unavailable, now);
            }
        }
        self.sweep(handler);
        self.arm();
    }

    /// Something a waiting request depends on changed (an AutoEq download finished): resume them all.
    pub fn poke(&mut self, handler: &mut dyn Handler, now: u64) {
        for i in 0..self.conns.len() {
            if matches!(self.conns[i].phase, Phase::Waiting { .. }) {
                let step = handler.resume(self.conns[i].ticket, now);
                self.step(i, step, now);
            }
        }
        self.sweep(handler);
        self.arm();
    }

    fn accept(&mut self, handler: &mut dyn Handler, now: u64) {
        while self.conns.len() < MAX_CONNECTIONS {
            // SAFETY: accept4 on our listener; the new fd is owned by the TcpStream below.
            let fd = unsafe {
                libc::accept4(
                    self.listener.as_raw_fd(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                )
            };
            if fd < 0 {
                let e = io::Error::last_os_error();
                match e.raw_os_error() {
                    Some(libc::EAGAIN) => break,
                    Some(libc::EINTR | libc::ECONNABORTED) => continue,
                    _ => {
                        handler.warn(&format!("agent endpoint: accept: {e}"));
                        break;
                    }
                }
            }
            let stream = unsafe { TcpStream::from_raw_fd(fd) };
            let ticket = self.next_ticket;
            self.next_ticket += 1;
            if let Err(e) = ctl(
                self.epoll.as_raw_fd(),
                libc::EPOLL_CTL_ADD,
                fd,
                libc::EPOLLIN as u32,
                ticket,
            ) {
                handler.warn(&format!("agent endpoint: epoll add: {e}"));
                continue; // dropping the stream closes it
            }
            self.conns.push(Conn {
                stream,
                ticket,
                phase: Phase::Reading(Reader {
                    buf: Vec::new(),
                    head: None,
                }),
                deadline: now + IO_TIMEOUT_MS,
            });
        }
        if self.conns.len() >= MAX_CONNECTIONS && self.accepting {
            // Level-triggered: a waiting backlog would wake us forever. Stop listening for it.
            let _ = ctl(
                self.epoll.as_raw_fd(),
                libc::EPOLL_CTL_MOD,
                self.listener.as_raw_fd(),
                0,
                LISTENER,
            );
            self.accepting = false;
        }
    }

    fn io(&mut self, ticket: Ticket, flags: u32, handler: &mut dyn Handler, now: u64) {
        let Some(i) = self.conns.iter().position(|c| c.ticket == ticket) else {
            return;
        };
        match self.conns[i].phase {
            Phase::Reading(_) => self.read(i, handler, now),
            Phase::Writing { .. } => self.write(i, handler, now),
            Phase::Waiting { .. } => {
                if flags & (libc::EPOLLERR | libc::EPOLLHUP) as u32 != 0 {
                    handler.cancel(ticket);
                    self.conns[i].phase = Phase::Closed;
                }
            }
            Phase::Closed => {}
        }
    }

    fn read(&mut self, i: usize, handler: &mut dyn Handler, now: u64) {
        let mut chunk = [0u8; 4096];
        loop {
            let conn = &mut self.conns[i];
            let Phase::Reading(reader) = &mut conn.phase else {
                return;
            };
            let eof = match conn.stream.read(&mut chunk) {
                Ok(0) => true,
                Ok(n) => {
                    reader.buf.extend_from_slice(&chunk[..n]);
                    conn.deadline = now + IO_TIMEOUT_MS;
                    false
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    handler.warn(&format!("agent connection: {e}"));
                    conn.phase = Phase::Closed;
                    return;
                }
            };
            match parse(reader, eof) {
                Parsed::More => continue,
                Parsed::Bad(why) => {
                    return self.send(i, "400 Bad Request", "", why.to_string(), now);
                }
                Parsed::Ready(request) => {
                    let ticket = self.conns[i].ticket;
                    match respond(request, self.port, &self.token, ticket, handler, now) {
                        Responded::Now(status, extra, body) => {
                            self.send(i, status, extra, body, now)
                        }
                        Responded::Later(step) => self.step(i, step, now),
                    }
                    return;
                }
            }
        }
    }

    fn step(&mut self, i: usize, step: Step, now: u64) {
        match step {
            Step::Done(reply) => self.answer(i, reply, now),
            Step::Wait(wake) => {
                let conn = &mut self.conns[i];
                if !matches!(conn.phase, Phase::Waiting { .. }) {
                    conn.deadline = now + self.patience;
                    // Interested in nothing while the answer is worked out (agent.rs doesn't read
                    // either); EPOLLERR/EPOLLHUP still arrive.
                    let _ = ctl(
                        self.epoll.as_raw_fd(),
                        libc::EPOLL_CTL_MOD,
                        conn.stream.as_raw_fd(),
                        0,
                        conn.ticket,
                    );
                }
                conn.phase = Phase::Waiting { wake };
            }
        }
    }

    fn answer(&mut self, i: usize, reply: Reply, now: u64) {
        let (status, body) = match reply {
            Reply::Json(json) => ("200 OK", json),
            Reply::Accepted => ("202 Accepted", String::new()),
            Reply::Unavailable => (
                "503 Service Unavailable",
                "freeseries did not answer in time".to_string(),
            ),
        };
        self.send(i, status, "", body, now);
    }

    /// agent.rs `serve`'s response, byte for byte.
    fn send(&mut self, i: usize, status: &str, extra: &str, body: String, now: u64) {
        let kind = if body.starts_with('{') || body.starts_with('[') {
            "application/json"
        } else {
            "text/plain; charset=utf-8"
        };
        let mut out = Vec::with_capacity(160 + body.len());
        let _ = write!(
            out,
            "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
            body.len()
        );
        out.extend_from_slice(body.as_bytes());
        let conn = &mut self.conns[i];
        conn.phase = Phase::Writing { out, at: 0 };
        conn.deadline = now + IO_TIMEOUT_MS;
        self.flush(i, now);
        if matches!(self.conns[i].phase, Phase::Writing { .. }) {
            let conn = &self.conns[i];
            let _ = ctl(
                self.epoll.as_raw_fd(),
                libc::EPOLL_CTL_MOD,
                conn.stream.as_raw_fd(),
                libc::EPOLLOUT as u32,
                conn.ticket,
            );
        }
    }

    fn write(&mut self, i: usize, handler: &mut dyn Handler, now: u64) {
        if let Err(e) = self.try_flush(i, now) {
            handler.warn(&format!("agent connection: {e}"));
            self.conns[i].phase = Phase::Closed;
        }
    }

    fn flush(&mut self, i: usize, now: u64) {
        // A failed write has nobody to tell but the log, and `send` has no handler: agent.rs
        // returns the error to its warn(); here the next dispatch's sweep closes it quietly.
        if self.try_flush(i, now).is_err() {
            self.conns[i].phase = Phase::Closed;
        }
    }

    fn try_flush(&mut self, i: usize, now: u64) -> io::Result<()> {
        let conn = &mut self.conns[i];
        let Phase::Writing { out, at } = &mut conn.phase else {
            return Ok(());
        };
        while *at < out.len() {
            match conn.stream.write(&out[*at..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    *at += n;
                    conn.deadline = now + IO_TIMEOUT_MS;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        conn.phase = Phase::Closed; // all written: closing is agent.rs's `Connection: close`
        Ok(())
    }

    fn expire(&mut self, handler: &mut dyn Handler, now: u64) {
        for i in 0..self.conns.len() {
            if let Phase::Waiting { wake: Some(wake) } = self.conns[i].phase
                && wake <= now
            {
                let step = handler.resume(self.conns[i].ticket, now);
                self.step(i, step, now);
            }
            let conn = &mut self.conns[i];
            if conn.deadline > now {
                continue;
            }
            match conn.phase {
                Phase::Reading(_) | Phase::Writing { .. } => {
                    handler.warn("agent connection: timed out");
                    conn.phase = Phase::Closed;
                }
                Phase::Waiting { .. } => {
                    handler.cancel(conn.ticket);
                    self.answer(i, Reply::Unavailable, now);
                }
                Phase::Closed => {}
            }
        }
    }

    fn sweep(&mut self, _handler: &mut dyn Handler) {
        let epoll = self.epoll.as_raw_fd();
        self.conns.retain(|c| {
            let open = !matches!(c.phase, Phase::Closed);
            if !open {
                let _ = ctl(epoll, libc::EPOLL_CTL_DEL, c.stream.as_raw_fd(), 0, 0);
            }
            open // dropping the stream closes it
        });
        if !self.accepting && self.conns.len() < MAX_CONNECTIONS {
            let _ = ctl(
                epoll,
                libc::EPOLL_CTL_MOD,
                self.listener.as_raw_fd(),
                libc::EPOLLIN as u32,
                LISTENER,
            );
            self.accepting = true;
        }
        if self.conns.is_empty() && self.conns.capacity() > MAX_CONNECTIONS {
            self.conns.shrink_to_fit();
        }
    }

    /// The timerfd goes off at the next deadline, or never.
    fn arm(&mut self) {
        let next = self
            .conns
            .iter()
            .flat_map(|c| {
                [
                    Some(c.deadline),
                    if let Phase::Waiting { wake } = c.phase {
                        wake
                    } else {
                        None
                    },
                ]
            })
            .flatten()
            .min()
            .unwrap_or(0);
        if next == self.armed {
            return;
        }
        self.armed = next;
        let at = libc::timespec {
            tv_sec: (next / 1000) as libc::time_t,
            tv_nsec: ((next % 1000) * 1_000_000) as libc::c_long,
        };
        let spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: at,
        };
        // SAFETY: our timerfd; an all-zero it_value disarms it.
        unsafe {
            libc::timerfd_settime(
                self.timer.as_raw_fd(),
                libc::TFD_TIMER_ABSTIME,
                &spec,
                std::ptr::null_mut(),
            )
        };
    }
}

pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

enum Parsed {
    More,
    Bad(&'static str),
    Ready(Request),
}

/// agent.rs `read_request`, fed as bytes arrive: the same checks in the same order.
fn parse(reader: &mut Reader, eof: bool) -> Parsed {
    let buffer = &reader.buf;
    let (head_end, length) = match reader.head {
        Some(head) => head,
        None => {
            let Some(head_end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
                return if buffer.len() > MAX_HEADER {
                    Parsed::Bad("headers too long")
                } else if eof {
                    Parsed::Bad("closed before the headers ended")
                } else {
                    Parsed::More
                };
            };
            let request = head(&buffer[..head_end]);
            if request.header("transfer-encoding").is_some() {
                return Parsed::Bad("chunked bodies are not supported");
            }
            let length: usize = match request.header("content-length").map_or(Ok(0), str::parse) {
                Ok(length) => length,
                Err(_) => return Parsed::Bad("bad content-length"),
            };
            if length > MAX_BODY {
                return Parsed::Bad("body too long");
            }
            reader.head = Some((head_end, length));
            (head_end, length)
        }
    };
    if reader.buf.len() - (head_end + 4) < length {
        return if eof {
            Parsed::Bad("closed before the body ended")
        } else {
            Parsed::More
        };
    }
    let mut request = head(&reader.buf[..head_end]);
    let body = reader.buf[head_end + 4..head_end + 4 + length].to_vec();
    reader.buf = Vec::new(); // the request owns its body now; free the rest
    match String::from_utf8(body) {
        Ok(body) => {
            request.body = body;
            Parsed::Ready(request)
        }
        Err(_) => Parsed::Bad("body is not UTF-8"),
    }
}

fn head(bytes: &[u8]) -> Request {
    let head = String::from_utf8_lossy(bytes);
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (
        first.next().unwrap_or_default().to_string(),
        first.next().unwrap_or_default().to_string(),
    );
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(n, v)| (n.trim().to_lowercase(), v.trim().to_string()))
        .collect();
    Request {
        method,
        path,
        headers,
        body: String::new(),
    }
}

/// Loopback under either of its names, on our port.
fn is_us(authority: &str, port: u16) -> bool {
    authority
        .strip_suffix(port_suffix(port).as_str())
        .is_some_and(|host| host == "127.0.0.1" || host == "localhost")
}

fn port_suffix(port: u16) -> String {
    format!(":{port}")
}

/// Equal without stopping at the first difference, so timing says nothing about the token.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |diff, (x, y)| diff | (x ^ y))
            == 0
}

enum Responded {
    Now(&'static str, &'static str, String),
    Later(Step),
}

/// agent.rs `respond`: who may talk, then the handler.
fn respond(
    request: Request,
    port: u16,
    token: &str,
    ticket: Ticket,
    handler: &mut dyn Handler,
    now: u64,
) -> Responded {
    let refuse = |status, why: &str| Responded::Now(status, "", why.to_string());
    if !request.header("host").is_some_and(|host| is_us(host, port)) {
        return refuse("403 Forbidden", "this endpoint only answers to 127.0.0.1");
    }
    if let Some(origin) = request.header("origin")
        && !origin
            .strip_prefix("http://")
            .is_some_and(|authority| is_us(authority, port))
    {
        return refuse("403 Forbidden", "web pages may not talk to freeseries");
    }
    if request.path != PATH {
        return refuse("404 Not Found", "the MCP endpoint is /mcp");
    }
    if request.method != "POST" {
        return Responded::Now(
            "405 Method Not Allowed",
            "Allow: POST\r\n",
            "freeseries answers POST only: it has no event stream".into(),
        );
    }
    if !request
        .header("authorization")
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|given| same(given, token))
    {
        return Responded::Now(
            "401 Unauthorized",
            "WWW-Authenticate: Bearer\r\n",
            "copy the connection command from freeseries Settings: it carries the token".into(),
        );
    }
    if request
        .header("mcp-protocol-version")
        .is_some_and(|v| !PROTOCOL_VERSIONS.contains(&v))
    {
        return refuse("400 Bad Request", "unsupported MCP-Protocol-Version");
    }
    Responded::Later(handler.handle(ticket, request.body, now))
}

// ---- The daemon side: one endpoint on the main loop, while agent access is on. ----

struct Live {
    // Dropped before the endpoint closes its fd.
    _src: IoSource<'static, Fd>,
    ep: Endpoint,
    handler: Box<dyn Handler>,
    /// Installed by `set_handler`: it outlives `disable`/`enable`.
    custom: bool,
}

thread_local! {
    static LIVE: RefCell<Option<Live>> = const { RefCell::new(None) };
    /// The next ticket across `disable`/`enable`: one counter for the whole process, as Windows' `UiBridge`.
    static NEXT_TICKET: Cell<Ticket> = const { Cell::new(1) };
    /// A handler installed with `set_handler` that outlives the endpoint (used by `enable` over its default).
    static CUSTOM: RefCell<Option<Box<dyn Handler>>> = const { RefCell::new(None) };
}

/// The thread of `start`: the main loop's. `complete`, `poke` and `set_handler` belong there.
static MAIN: OnceLock<std::thread::ThreadId> = OnceLock::new();

fn assert_main() {
    debug_assert!(
        MAIN.get().is_none_or(|m| *m == std::thread::current().id()),
        "mcp: call this from the main loop's thread only"
    );
}

/// Start-up (plan §4): agent access starts off; the UI's `set_agent` turns it on. This only hooks the
/// exit, so the port is free again before the process ends.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let _ = MAIN.set(std::thread::current().id());
    cx.on_exit(ExitStage::Last, |_: ExitReason| disable());
    crate::rpc::info::start();
    crate::ipc::on_disconnect(|_, peer| {
        if peer == crate::ipc::Peer::Ui {
            with(|ep, h| {
                if h.ui_left() {
                    ep.fail_waiting(h, now_ms());
                }
            });
        }
    });
    Ok(())
}

/// True while the endpoint is open on exactly this port with this token (`set_agent` then has nothing to do).
pub fn is_open_with(port: u16, token: &str) -> bool {
    LIVE.with(|l| {
        l.borrow()
            .as_ref()
            .is_some_and(|l| l.ep.port() == port && l.ep.token == token)
    })
}

/// Opens `127.0.0.1:port` and puts its fd on the main loop. `handler` answers unless `set_handler`
/// installed one (that one is kept across `disable`). An open endpoint is closed first (the port is
/// free again before it is taken). Returns the URL.
pub fn enable(
    cx: &Rc<Daemon>,
    port: u16,
    token: String,
    handler: Box<dyn Handler>,
) -> io::Result<String> {
    disable();
    let mut ep = Endpoint::start(port, token)?;
    ep.set_next_ticket(NEXT_TICKET.with(Cell::get));
    let url = ep.url();
    let src = cx.lp.add_io(Fd(ep.fd()), IoFlags::IN, |_| {
        with(|ep, h| ep.dispatch(h, now_ms()))
    });
    let kept = CUSTOM.with(|c| c.borrow_mut().take());
    let custom = kept.is_some();
    LIVE.with(|l| {
        *l.borrow_mut() = Some(Live {
            _src: src,
            ep,
            handler: kept.unwrap_or(handler),
            custom,
        })
    });
    Ok(url)
}

/// Closes the endpoint: no socket, no fd, no heap. Waiting requests get 503 first. The ticket counter
/// and a handler from `set_handler` survive for the next `enable`.
pub fn disable() {
    // Taken out first: dropping a handler or an fd must not find the cell borrowed.
    let live = LIVE.with(|l| l.try_borrow_mut().ok().and_then(|mut l| l.take()));
    if let Some(mut live) = live {
        live.ep.fail_waiting(live.handler.as_mut(), now_ms());
        NEXT_TICKET.with(|t| t.set(live.ep.next_ticket()));
        let Live {
            _src,
            ep,
            handler,
            custom,
        } = live;
        if custom {
            CUSTOM.with(|c| *c.borrow_mut() = Some(handler));
        }
        drop(_src);
        drop(ep);
    }
}

pub fn is_enabled() -> bool {
    LIVE.with(|l| l.borrow().is_some())
}

/// The listening port while enabled.
pub fn port() -> Option<u16> {
    LIVE.with(|l| l.borrow().as_ref().map(|l| l.ep.port()))
}

/// Connections open right now (0 while disabled).
pub fn connections() -> usize {
    LIVE.with(|l| l.borrow().as_ref().map_or(0, |l| l.ep.connections()))
}

/// Replaces the handler (Stage 2 swaps the Stage 1 bridge for the policy's agent); waiting requests
/// of the old handler get 503. The new handler is kept across `disable`/`enable` (so `set_agent`
/// does not bring the bridge back), and works while agent access is off too: it is used when it is
/// turned on. Main thread only.
pub fn set_handler(handler: Box<dyn Handler>) {
    assert_main();
    with(|ep, h| {
        ep.fail_waiting(h, now_ms());
    });
    let mut handler = Some(handler);
    LIVE.with(|l| {
        if let Some(live) = l.borrow_mut().as_mut() {
            live.handler = handler.take().unwrap();
            live.custom = true;
        }
    });
    if let Some(h) = handler {
        CUSTOM.with(|c| *c.borrow_mut() = Some(h));
    }
}

/// Finishes a waiting request (`agent_reply`). A ticket that timed out already is ignored. Main thread
/// only: from another thread it would find no endpoint (use `Main::post`).
pub fn complete(ticket: Ticket, reply: Reply) {
    assert_main();
    with(|ep, h| ep.complete(ticket, reply, h, now_ms()));
}

/// Something a waiting request depends on changed (AutoEq's index arrived): resume them all. Main
/// thread only: from another thread it does nothing (use `Main::post`).
pub fn poke() {
    assert_main();
    with(|ep, h| ep.poke(h, now_ms()));
}

/// Runs `f` on the live endpoint and its handler. A call from inside a handler (the cell is borrowed)
/// does nothing: handlers return `Step`s instead.
fn with(f: impl FnOnce(&mut Endpoint, &mut dyn Handler)) {
    LIVE.with(|l| {
        let Ok(mut l) = l.try_borrow_mut() else {
            return;
        };
        if let Some(live) = l.as_mut() {
            let Live { ep, handler, .. } = live;
            f(ep, handler.as_mut());
        }
    });
}
