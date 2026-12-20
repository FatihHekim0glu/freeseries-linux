//! The session-bus connection on the main loop (plan D11, §11.3 to §11.8): one libdbus connection for the
//! tray, the notifications, systemd and (WP15) the portal. No thread, no zbus, no tokio.
//!
//! How it sits on the loop (pre-work dbus-desktop, verified on the PipeWire loop):
//! - the connection's fd is an `add_io` source, IN always and OUT only while libdbus has unsent bytes
//!   (switched with `update_io` from the per-iteration hook);
//! - every call is sent with `dbus_connection_send` and its reply comes back through the fd, matched by
//!   serial, so a slow peer (a portal dialog, a systemd job) never stalls the loop;
//! - the earliest call deadline is the loop's timeout (the hook returns it): no timer source, no periodic
//!   wakeup. A call that gets no answer in 25 s fails with `NoReply`;
//! - libdbus is only ever touched from the main thread. `DesktopSink` and every handler here are main-loop
//!   only.
//!
//! This module shadows the `dbus` crate inside the daemon: crate paths are written `::dbus::...`.
//! The message helpers (`mcall`, `signal`, `add_match`, ...) live here because `dbus/mod.rs` is WP06's.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use ::dbus::channel::{BusType, Channel};
use ::dbus::{Message, MessageType};
use dbus_crossroads::Crossroads;
use pipewire::loop_::IoSource;
use pipewire::spa::support::system::IoFlags;

use crate::DesktopSink;
use crate::daemon::{Daemon, Fd, update_io};

pub type Reply = Result<Message, ::dbus::Error>;
type Cb = Box<dyn FnOnce(Reply)>;
type SignalHandler = Rc<RefCell<dyn FnMut(&Message)>>;

/// libdbus's own default for method calls.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(25);

pub const BUS: &str = "org.freedesktop.DBus";
pub const BUS_PATH: &str = "/org/freedesktop/DBus";

/// A method call. Panics only on malformed constant names (a programming error).
pub fn mcall(dest: &str, path: &str, iface: &str, member: &str) -> Message {
    Message::new_method_call(dest, path, iface, member).expect("valid D-Bus names")
}

/// A signal. Panics only on malformed constant names.
pub fn signal(path: &str, iface: &str, member: &str) -> Message {
    Message::new_signal(path, iface, member).expect("valid D-Bus names")
}

/// `AddMatch(rule)`.
pub fn add_match(rule: &str) -> Message {
    mcall(BUS, BUS_PATH, BUS, "AddMatch").append1(rule)
}

/// `RemoveMatch(rule)`.
pub fn remove_match(rule: &str) -> Message {
    mcall(BUS, BUS_PATH, BUS, "RemoveMatch").append1(rule)
}

/// Match rule for `NameOwnerChanged` of one well-known name.
pub fn owner_rule(name: &str) -> String {
    format!(
        "type='signal',sender='{BUS}',interface='{BUS}',member='NameOwnerChanged',arg0='{name}'"
    )
}

/// `RequestName(name, DBUS_NAME_FLAG_DO_NOT_QUEUE)`.
pub fn request_name(name: &str) -> Message {
    mcall(BUS, BUS_PATH, BUS, "RequestName").append2(name, 4u32)
}

/// `err.name: err.message`, for logs and RPC errors.
pub fn err_text(e: &::dbus::Error) -> String {
    format!(
        "{}: {}",
        e.name().unwrap_or("error"),
        e.message().unwrap_or("")
    )
}

/// True for the errors that mean "nobody provides this" (no tray host, no notification daemon, no
/// portal backend), as opposed to a real failure.
pub fn is_absent(e: &::dbus::Error) -> bool {
    matches!(
        e.name(),
        Some("org.freedesktop.DBus.Error.ServiceUnknown")
            | Some("org.freedesktop.DBus.Error.NameHasNoOwner")
            | Some("org.freedesktop.DBus.Error.UnknownObject")
            | Some("org.freedesktop.DBus.Error.UnknownInterface")
            | Some("org.freedesktop.DBus.Error.UnknownMethod")
    )
}

struct Pending {
    serial: u32,
    deadline: Instant,
    cb: Cb,
}

/// The connection. Reached with `conn()` on the main thread.
pub struct Conn {
    ch: Channel,
    /// Our exported objects (the tray item and its menu).
    cr: RefCell<Crossroads>,
    pending: RefCell<Vec<Pending>>,
    handlers: RefCell<Vec<SignalHandler>>,
    src: RefCell<Option<IoSource<'static, Fd>>>,
    out: Cell<bool>,
    lost: Cell<bool>,
    lp: &'static pipewire::loop_::Loop,
}

thread_local! {
    static CONN: RefCell<Option<Rc<Conn>>> = const { RefCell::new(None) };
}

/// The session-bus connection, once `start` has opened it. Main thread only.
pub fn conn() -> Option<Rc<Conn>> {
    CONN.with(|c| c.borrow().clone())
}

/// The desktop as the rest of the daemon sees it: the tray tooltip and notifications.
pub struct Desktop;

impl DesktopSink for Desktop {
    fn tooltip(&self, lines: &[String]) {
        super::sni::set_tooltip(lines);
    }

    fn notify(&self, summary: &str, body: &str) {
        super::notify::notify(summary, body);
    }
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips. Opens the
/// session bus, exports the tray, and sets `cx.desktop()`. Without a session bus the daemon runs without a
/// tray (audio does not need one) and `ui_launch` opens the window at start instead.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let conn = Conn::open(cx)?;
    CONN.with(|c| *c.borrow_mut() = Some(conn.clone()));
    cx.set_desktop(Some(Rc::new(Desktop)));
    super::sni::start(&conn, cx.instance);
    Ok(())
}

impl Conn {
    fn open(cx: &Rc<Daemon>) -> Result<Rc<Conn>, String> {
        // Never `get_private` without the variable: libdbus would try to autolaunch a bus (`dbus-launch`).
        let mut ch = if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
            Channel::get_private(BusType::Session)
        } else {
            let socket = cx
                .paths
                .runtime
                .parent()
                .map(|run| run.join("bus"))
                .filter(|p| p.exists());
            let socket = socket.ok_or(
                "no session bus (DBUS_SESSION_BUS_ADDRESS is not set): no tray, no notifications",
            )?;
            Channel::open_private(&format!("unix:path={}", socket.display()))
                .and_then(|mut ch| ch.register().map(|_| ch))
        }
        .map_err(|e| format!("cannot connect to the session bus: {}", err_text(&e)))?;
        ch.set_watch_enabled(true);
        let mut cr = Crossroads::new();
        // Introspectable and Properties on our paths, nothing else (no ObjectManager).
        cr.set_add_standard_ifaces(true);
        let fd = ch.watch().fd;
        let conn = Rc::new(Conn {
            ch,
            cr: RefCell::new(cr),
            pending: RefCell::new(Vec::new()),
            handlers: RefCell::new(Vec::new()),
            src: RefCell::new(None),
            out: Cell::new(false),
            lost: Cell::new(false),
            lp: cx.lp,
        });
        let src = cx.lp.add_io(Fd(fd), IoFlags::IN, |_| {
            if let Some(c) = conn_now() {
                c.process();
            }
        });
        *conn.src.borrow_mut() = Some(src);
        let weak = Rc::downgrade(&conn);
        cx.on_iteration(move || weak.upgrade().and_then(|c| c.tick()));
        log::info!("session bus: connected as {}", conn.unique_name());
        Ok(conn)
    }

    pub fn unique_name(&self) -> String {
        self.ch
            .unique_name()
            .map(|n| n.to_string())
            .unwrap_or_default()
    }

    /// False once the bus went away (logout, or the broker died).
    pub fn connected(&self) -> bool {
        !self.lost.get()
    }

    /// Runs `f` with the exported objects.
    pub fn with_crossroads<R>(&self, f: impl FnOnce(&mut Crossroads) -> R) -> R {
        f(&mut self.cr.borrow_mut())
    }

    /// Fire and forget (signals, calls whose answer does not matter).
    pub fn send(&self, msg: Message) {
        if !self.lost.get() {
            let _ = self.ch.send(msg);
        }
    }

    /// Sends a call; `cb` runs on the main loop with the reply, or with `NoReply` after `CALL_TIMEOUT`.
    pub fn call(&self, msg: Message, cb: impl FnOnce(Reply) + 'static) {
        self.call_within(msg, CALL_TIMEOUT, cb)
    }

    pub fn call_within(&self, msg: Message, timeout: Duration, cb: impl FnOnce(Reply) + 'static) {
        let now = Instant::now();
        // A lost connection or an out-of-memory send reports through the timeout path at once.
        let (serial, deadline) = match (!self.lost.get()).then(|| self.ch.send(msg)) {
            Some(Ok(serial)) => (serial, now + timeout),
            _ => (0, now),
        };
        self.pending.borrow_mut().push(Pending {
            serial,
            deadline,
            cb: Box::new(cb),
        });
    }

    /// Every signal that arrives goes to `handler`, which filters by itself. Adds the match rule `rule`
    /// to the bus first (replies are not awaited: the bus handles our messages in order).
    pub fn subscribe(&self, rule: &str, handler: impl FnMut(&Message) + 'static) {
        self.send(add_match(rule));
        self.handlers
            .borrow_mut()
            .push(Rc::new(RefCell::new(handler)));
    }

    /// `f(old_owner, new_owner)` whenever the owner of `name` changes (a service starts, stops or restarts).
    pub fn watch_owner(&self, name: &str, mut f: impl FnMut(&str, &str) + 'static) {
        let name = name.to_string();
        self.subscribe(&owner_rule(&name), move |m| {
            if m.interface().as_deref() == Some(BUS)
                && m.member().as_deref() == Some("NameOwnerChanged")
                && let Ok((n, old, new)) = m.read3::<String, String, String>()
                && n == name
            {
                f(&old, &new);
            }
        });
    }

    /// Calls still waiting for an answer.
    pub fn pending_calls(&self) -> usize {
        self.pending.borrow().len()
    }

    /// The fd woke us: one non-blocking read and write pass, then every queued message.
    fn process(self: &Rc<Self>) {
        if self.lost.get() {
            return;
        }
        if self.ch.read_write(Some(Duration::ZERO)).is_err() {
            return self.lose();
        }
        self.drain();
    }

    /// libdbus may hold messages it has already read that will never make the fd readable again, so
    /// always drain completely.
    fn drain(self: &Rc<Self>) {
        while let Some(msg) = self.ch.pop_message() {
            match msg.msg_type() {
                MessageType::MethodCall => {
                    let _ = self.cr.borrow_mut().handle_message(msg, &self.ch);
                    // What our objects were asked to do (a click, an activation) runs outside crossroads.
                    super::sni::after_dispatch();
                }
                MessageType::MethodReturn | MessageType::Error => {
                    let serial = msg.get_reply_serial();
                    let found = {
                        let mut pending = self.pending.borrow_mut();
                        pending
                            .iter()
                            .position(|p| Some(p.serial) == serial)
                            .map(|i| pending.swap_remove(i))
                    };
                    // None: a late reply after a timeout.
                    if let Some(p) = found {
                        (p.cb)(into_result(msg));
                    }
                }
                MessageType::Signal => {
                    if msg.interface().as_deref() == Some("org.freedesktop.DBus.Local") {
                        return self.lose();
                    }
                    let handlers: Vec<SignalHandler> = self.handlers.borrow().clone();
                    for h in handlers {
                        if let Ok(mut f) = h.try_borrow_mut() {
                            f(&msg);
                        }
                    }
                }
            }
        }
    }

    /// The bus went away. Audio does not depend on it: log, fail what waits, stop watching the fd (the
    /// source is dropped in `tick`, not inside its own callback).
    fn lose(&self) {
        if !self.lost.replace(true) {
            log::warn!(
                "the session bus went away: no more tray, notifications or hotkeys until the daemon restarts"
            );
        }
    }

    /// After every loop iteration: expire calls, keep OUT interest in step with libdbus's queue, and tell
    /// the loop when the next deadline is.
    fn tick(self: &Rc<Self>) -> Option<Instant> {
        let now = Instant::now();
        loop {
            let due = {
                let mut pending = self.pending.borrow_mut();
                let lost = self.lost.get();
                pending
                    .iter()
                    .position(|p| lost || p.deadline <= now)
                    .map(|i| pending.swap_remove(i))
            };
            let Some(p) = due else { break };
            let name = if self.lost.get() {
                "org.freedesktop.DBus.Error.Disconnected"
            } else {
                "org.freedesktop.DBus.Error.NoReply"
            };
            (p.cb)(Err(::dbus::Error::new_custom(name, "no reply")));
        }
        if self.lost.get() {
            self.src.borrow_mut().take();
            return None;
        }
        let want = self.ch.has_messages_to_send();
        if want != self.out.get() {
            self.out.set(want);
            if let Some(src) = self.src.borrow().as_ref() {
                update_io(
                    self.lp,
                    src,
                    if want {
                        IoFlags::IN | IoFlags::OUT
                    } else {
                        IoFlags::IN
                    },
                );
            }
        }
        self.pending.borrow().iter().map(|p| p.deadline).min()
    }
}

/// `conn()` for the io callback (the same thing, named for what it is there).
fn conn_now() -> Option<Rc<Conn>> {
    conn()
}

/// The body's signature (`susssasa{sv}i`), for tests and logs.
pub fn signature_of(msg: &Message) -> String {
    let mut it = msg.iter_init();
    let mut sig = String::new();
    while it.arg_type() != ::dbus::arg::ArgType::Invalid {
        sig.push_str(&it.signature());
        it.next();
    }
    sig
}

fn into_result(mut msg: Message) -> Reply {
    msg.as_result()?;
    Ok(msg)
}
