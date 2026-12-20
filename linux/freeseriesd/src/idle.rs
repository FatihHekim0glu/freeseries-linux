//! Idle time (plan §11.7): Wayland `ext_idle_notifier_v1.get_input_idle_notification(T, seat)` over
//! `wayland-client`, version 2 (it ignores inhibitors, like Windows' `GetLastInputInfo`).
//!
//! `seconds()` is 0 while the user is active, otherwise T + (now - idled_at). The Wayland connection exists
//! only while somebody needs the number: the headset screen (WP24) arms it with `set_watch`, the Stage 1
//! window arms it by asking (`query`, which lets it lapse again once the questions stop). Without
//! `WAYLAND_DISPLAY` the answer is 0, as the Windows failure path. No thread: the socket is one more
//! `add_io` source of the main loop, and with no watch there is no fd at all.
//!
//! Not `Connection::connect_to_env`: it may call `env::remove_var("WAYLAND_SOCKET")`, which is unsound next
//! to the PipeWire data thread (pre-work dbus-desktop). The socket is opened here and handed over.
//!
//! Closing a connection is two-phase. Dropping the loop source and closing the fd in the same breath can
//! leave the loop's epoll set naming an fd number that the next `connect` reuses, and a late removal then
//! unregisters the new socket (pre-work verifier: "deaf after re-arm"). A retired connection is therefore
//! closed one loop iteration after its source is gone.

use std::cell::RefCell;
use std::os::fd::{AsFd, AsRawFd, RawFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire::loop_::IoSource;
use pipewire::spa::support::system::IoFlags;
use wayland_client::protocol::{wl_callback, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1, ext_idle_notifier_v1,
};

use crate::daemon::{Daemon, Fd};

/// T in Stage 1: the UI's threshold is in minutes and it compares `idle_seconds` itself.
pub const STAGE1_THRESHOLD: Duration = Duration::from_secs(60);
/// A watch armed only by `query` lapses this long after the last question.
pub const LAPSE: Duration = Duration::from_secs(300);
/// After a failed connect, `query` does not try again for this long; each further failure doubles it, up to
/// `RETRY_MAX` (a session without Wayland, or a compositor without the protocol, stays that way).
const RETRY: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(600);
/// The setup roundtrip with the compositor gives up after this long (a hung compositor must not stall the
/// main loop).
const SETUP_TIMEOUT: Duration = Duration::from_millis(500);

/// The state machine, apart from Wayland so a fake clock can test it.
#[derive(Debug, Clone, Copy)]
pub struct IdleClock {
    pub threshold: Duration,
    pub idled_at: Option<Instant>,
}

impl IdleClock {
    pub fn new(threshold: Duration) -> Self {
        IdleClock {
            threshold,
            idled_at: None,
        }
    }

    /// The compositor says the user has been idle for `threshold`. A repeat keeps the first instant.
    pub fn idled(&mut self, now: Instant) {
        self.idled_at.get_or_insert(now);
    }

    pub fn resumed(&mut self) {
        self.idled_at = None;
    }

    pub fn seconds(&self, now: Instant) -> u64 {
        match self.idled_at {
            None => 0,
            Some(t) => (self.threshold + now.saturating_duration_since(t)).as_secs(),
        }
    }
}

struct State {
    clock: IdleClock,
    /// (name, interface, version) of the registry's globals, filled during setup.
    globals: Vec<(u32, String, u32)>,
    /// The setup `wl_display.sync` came back.
    synced: bool,
}

/// One Wayland connection with one input-idle notification. Dropping it closes the socket.
struct Watch {
    conn: Connection,
    queue: EventQueue<State>,
    state: State,
    notification: ext_idle_notification_v1::ExtIdleNotificationV1,
    notifier: ext_idle_notifier_v1::ExtIdleNotifierV1,
}

impl Watch {
    /// Connects to `WAYLAND_DISPLAY`. One roundtrip (a few ms, at most `SETUP_TIMEOUT`) to get the globals.
    fn open(threshold: Duration) -> Result<Watch, String> {
        let display = std::env::var_os("WAYLAND_DISPLAY").ok_or("no WAYLAND_DISPLAY")?;
        let path = std::path::Path::new(&display);
        let path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::path::PathBuf::from(
                std::env::var_os("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?,
            )
            .join(path)
        };
        let stream = std::os::unix::net::UnixStream::connect(&path)
            .map_err(|e| format!("wayland {}: {e}", path.display()))?;
        let conn = Connection::from_socket(stream).map_err(|e| format!("wayland: {e}"))?;
        let mut state = State {
            clock: IdleClock::new(threshold),
            globals: Vec::new(),
            synced: false,
        };
        let mut queue = conn.new_event_queue::<State>();
        let qh = queue.handle();
        let display = conn.display();
        let registry = display.get_registry(&qh, ());
        let _sync = display.sync(&qh, ());
        conn.flush().map_err(|e| format!("wayland flush: {e}"))?;
        // A roundtrip bounded by SETUP_TIMEOUT: poll, read, dispatch until the sync callback arrives.
        let deadline = Instant::now() + SETUP_TIMEOUT;
        while !state.synced {
            queue
                .dispatch_pending(&mut state)
                .map_err(|e| format!("wayland dispatch: {e}"))?;
            if state.synced {
                break;
            }
            let Some(guard) = conn.prepare_read() else {
                continue; // events were queued meanwhile
            };
            let left = deadline.saturating_duration_since(Instant::now());
            let mut p = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = i32::try_from(left.as_millis()).unwrap_or(i32::MAX);
            // SAFETY: one valid pollfd.
            let n = unsafe { libc::poll(&mut p, 1, ms) };
            if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return Err("wayland poll failed".into());
            }
            if n <= 0 {
                if Instant::now() >= deadline {
                    return Err("the compositor did not answer".into());
                }
                continue; // dropping the guard cancels the read
            }
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(format!("wayland read: {e}")),
            }
        }
        let find = |iface: &str, min: u32| {
            state
                .globals
                .iter()
                .find(|g| g.1 == iface && g.2 >= min)
                .map(|g| g.0)
        };
        let seat_name = find("wl_seat", 1).ok_or("wl_seat: no such global")?;
        let notifier_name = find("ext_idle_notifier_v1", 2)
            .ok_or("ext_idle_notifier_v1 v2: the compositor does not offer it")?;
        let seat: wl_seat::WlSeat = registry.bind(seat_name, 1, &qh, ());
        let notifier: ext_idle_notifier_v1::ExtIdleNotifierV1 =
            registry.bind(notifier_name, 2, &qh, ());
        let ms = u32::try_from(threshold.as_millis()).unwrap_or(u32::MAX);
        let notification = notifier.get_input_idle_notification(ms, &seat, &qh, ());
        conn.flush().map_err(|e| format!("wayland flush: {e}"))?;
        Ok(Watch {
            conn,
            queue,
            state,
            notification,
            notifier,
        })
    }

    fn fd(&self) -> RawFd {
        self.conn.as_fd().as_raw_fd()
    }

    /// The socket is readable (or the connection just opened): read, dispatch, flush.
    fn on_readable(&mut self) -> Result<(), String> {
        if let Some(guard) = self.conn.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(format!("wayland read: {e}")),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(|e| format!("wayland dispatch: {e}"))?;
        self.conn
            .flush()
            .map_err(|e| format!("wayland flush: {e}"))?;
        Ok(())
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.notification.destroy();
        self.notifier.destroy();
        let _ = self.conn.flush();
    }
}

impl Dispatch<ext_idle_notification_v1::ExtIdleNotificationV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ext_idle_notification_v1::ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => state.clock.idled(Instant::now()),
            ext_idle_notification_v1::Event::Resumed => state.clock.resumed(),
            _ => {}
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            state.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.synced = true;
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ext_idle_notifier_v1::ExtIdleNotifierV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &ext_idle_notifier_v1::ExtIdleNotifierV1,
        _: ext_idle_notifier_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// The armed watch and its loop source. `src` is declared first: it is dropped before the connection.
struct Active {
    src: Option<IoSource<'static, Fd>>,
    watch: Watch,
    /// Armed by `query` rather than `set_watch`: lapses without questions.
    lazy: bool,
    last_asked: Instant,
}

#[derive(Default)]
struct Idle {
    active: Option<Active>,
    /// Connections whose source is gone, closed on the next iteration: (the hook round it was retired in).
    retired: Vec<(u64, Watch)>,
    round: u64,
    /// The source's callback saw an error; the hook drops the watch (never inside its own callback).
    broken: Option<String>,
    failed_at: Option<Instant>,
    /// Consecutive failed lazy arms (the back-off and the log level).
    failures: u32,
}

thread_local! {
    static IDLE: RefCell<Idle> = RefCell::new(Idle::default());
}

fn with<R>(f: impl FnOnce(&mut Idle) -> R) -> R {
    IDLE.with(|i| f(&mut i.borrow_mut()))
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips. Only the
/// bookkeeping hook: no connection is made until somebody needs the number.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    cx.on_iteration(tick);
    Ok(())
}

/// Whether a Wayland connection is open (tests and `stats`).
pub fn watching() -> bool {
    with(|i| i.active.is_some())
}

/// Retires the current watch; its socket closes one iteration later.
fn retire(i: &mut Idle) {
    if let Some(a) = i.active.take() {
        let Active { src, watch, .. } = a;
        drop(src);
        let round = i.round;
        i.retired.push((round, watch));
    }
}

/// Arms (`Some(T)`) or disarms (`None`) the watch. Arming again with the same threshold keeps the open
/// connection; a new threshold replaces it. Main thread only.
pub fn set_watch(threshold: Option<Duration>) -> Result<(), String> {
    arm(threshold, false)
}

fn arm(threshold: Option<Duration>, lazy: bool) -> Result<(), String> {
    with(|i| {
        if let (Some(t), Some(a)) = (threshold, i.active.as_mut())
            && a.watch.state.clock.threshold == t
        {
            a.lazy &= lazy; // an explicit arm outlives the questions
            a.last_asked = Instant::now();
            return Ok(());
        }
        retire(i);
        i.broken = None;
        let Some(t) = threshold else { return Ok(()) };
        let cx = crate::daemon::try_cx().ok_or("the daemon is not running")?;
        let mut watch = Watch::open(t)?;
        let fd = watch.fd();
        // A first pass: the compositor may already have answered (a user who is idle from the start only
        // gets `idled` after T, so this is cheap).
        watch.on_readable()?;
        let src = cx.lp.add_io(Fd(fd), IoFlags::IN, |_| on_io());
        i.active = Some(Active {
            src: Some(src),
            watch,
            lazy,
            last_asked: Instant::now(),
        });
        Ok(())
    })
}

/// The loop saw the socket readable.
fn on_io() {
    with(|i| {
        if let Some(a) = i.active.as_mut()
            && let Err(e) = a.watch.on_readable()
        {
            i.broken = Some(e);
        }
    });
}

/// Seconds since the last input, 0 while active or with no watch. Main thread only.
pub fn seconds() -> u64 {
    with(|i| {
        i.active
            .as_ref()
            .map_or(0, |a| a.watch.state.clock.seconds(Instant::now()))
    })
}

/// The Stage 1 window's question (`idle_seconds`): arms a lazy watch with `STAGE1_THRESHOLD` if none is
/// open, then answers `seconds()`. Failures (no Wayland, no `ext_idle_notifier_v1`) answer 0 and are
/// retried at most every 30 s, backing off to 10 min.
pub fn query() -> u64 {
    let needs_arm = with(|i| match i.active.as_mut() {
        Some(a) => {
            a.last_asked = Instant::now();
            false
        }
        None => i
            .failed_at
            .is_none_or(|t| t.elapsed() >= retry_after(i.failures)),
    });
    if needs_arm {
        match arm(Some(STAGE1_THRESHOLD), true) {
            Ok(()) => with(|i| {
                i.failed_at = None;
                i.failures = 0;
            }),
            Err(e) => {
                let first = with(|i| {
                    i.failed_at = Some(Instant::now());
                    i.failures = i.failures.saturating_add(1);
                    i.failures == 1
                });
                // Only the first failure of a streak is news.
                if first {
                    log::info!("idle: {e}; the idle time stays 0");
                } else {
                    log::debug!("idle: {e}; the idle time stays 0");
                }
            }
        }
    }
    seconds()
}

/// 30 s after the first failure, doubling per further failure up to `RETRY_MAX`.
fn retry_after(failures: u32) -> Duration {
    RETRY
        .saturating_mul(1u32 << failures.saturating_sub(1).min(5))
        .min(RETRY_MAX)
}

/// After every loop iteration: close retired connections, drop a broken or lapsed watch, and say when to
/// come back.
fn tick() -> Option<Instant> {
    with(|i| {
        i.round += 1;
        let round = i.round;
        i.retired.retain(|(r, _)| *r + 1 >= round);
        if let Some(e) = i.broken.take() {
            log::info!("idle: {e}; connection closed");
            retire(i);
        }
        let now = Instant::now();
        let mut next = None;
        if let Some(a) = &i.active
            && a.lazy
        {
            let end = a.last_asked + LAPSE;
            if end <= now {
                log::debug!("idle: nobody asked for {LAPSE:?}; connection closed");
                retire(i);
            } else {
                next = Some(end);
            }
        }
        if !i.retired.is_empty() {
            next = Some(now + Duration::from_millis(20));
        }
        next
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clock_counts_from_the_threshold() {
        let t0 = Instant::now();
        let mut c = IdleClock::new(Duration::from_secs(60));
        assert_eq!(c.seconds(t0), 0, "active");
        c.idled(t0);
        assert_eq!(c.seconds(t0), 60, "T at the moment it idles");
        assert_eq!(c.seconds(t0 + Duration::from_secs(5)), 65);
        c.idled(t0 + Duration::from_secs(3)); // a repeat keeps the first instant
        assert_eq!(c.seconds(t0 + Duration::from_secs(5)), 65);
        c.resumed();
        assert_eq!(c.seconds(t0 + Duration::from_secs(9)), 0, "input ends it");
        c.idled(t0 + Duration::from_secs(20));
        assert_eq!(
            c.seconds(t0 + Duration::from_secs(21)),
            61,
            "and it can idle again"
        );
    }

    #[test]
    fn the_retry_backs_off() {
        assert_eq!(retry_after(1), Duration::from_secs(30));
        assert_eq!(retry_after(2), Duration::from_secs(60));
        assert_eq!(retry_after(99), RETRY_MAX);
    }

    #[test]
    fn the_clock_never_goes_backwards() {
        let t0 = Instant::now();
        let mut c = IdleClock::new(Duration::from_secs(10));
        c.idled(t0 + Duration::from_secs(5));
        assert_eq!(c.seconds(t0), 10, "an earlier `now` saturates");
    }

    #[test]
    fn without_a_daemon_or_a_display_the_answer_is_zero_and_no_socket_opens() {
        // Not on the main loop: nothing can be armed, and the number is 0.
        assert_eq!(seconds(), 0);
        assert!(!watching());
        assert!(set_watch(Some(Duration::from_secs(1))).is_err());
        assert!(!watching());
        assert!(set_watch(None).is_ok());
    }
}
