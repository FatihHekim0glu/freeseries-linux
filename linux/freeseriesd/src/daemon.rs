//! The daemon's one main thread (plan §4): start-up, the loop, and the exit paths.
//!
//! The loop is PipeWire's main loop, driven by hand the way `pw_main_loop_run` drives it: entered once,
//! then `iterate` until an exit is asked for, then left. Driving it by hand lets the per-iteration hooks
//! (`on_iteration`) run after every wakeup and choose the timeout: libdbus needs exactly that (flush,
//! write interest, call deadlines; pre-work dbus-desktop), and the UI socket uses it to reap clients and
//! coalesce events. With nothing to do the thread sleeps in `epoll_wait` with no timeout: no periodic
//! wakeup anywhere.
//!
//! Everything here is main-thread only (`cx()`). Other threads reach the loop through `Main`.
//!
//! Exit paths (§4): `ExitReason::Quit` (tray or `ctl quit`), `SessionEnd` (SIGTERM, SIGINT, SIGHUP),
//! `PipeWireGone` (the core reported EPIPE; exit 75 so systemd restarts us). Once an exit is asked for,
//! `Main` stops taking jobs from other threads, the exit hooks run in `ExitStage` order, and then (unless
//! PipeWire is gone) one core roundtrip flushes what the hooks wrote: libpipewire sends queued messages
//! only from the loop, so a metadata write followed by a bare exit never reaches the server. Then the
//! process exits without unwinding the PipeWire objects: the server drops a client's nodes and links
//! when its socket closes.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::loop_::{IsSource, Loop, Signal, Timeout};
use pw::spa::support::system::IoFlags;

use crate::paths::{Instance, Paths};
use crate::{DesktopSink, EngineHandle};

/// Exit code for "PipeWire went away": systemd restarts the unit (D15, `RestartForceExitStatus=75`).
pub const EXIT_PIPEWIRE_GONE: i32 = 75;
/// How long start-up waits for the PipeWire server before giving up with 75.
pub const CONNECT_PATIENCE: Duration = Duration::from_secs(10);
/// How long the exit path waits for the server to confirm the exit hooks' writes (one `core.sync`;
/// a live server answers in about a millisecond).
pub const EXIT_FLUSH_PATIENCE: Duration = Duration::from_millis(1500);
/// The signals that end the session (§4): blocked for every thread, then taken by signalfds on the loop,
/// or by `sigtimedwait` while start-up still waits for PipeWire.
pub const STOP_SIGNALS: [libc::c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

/// Why the daemon stops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitReason {
    /// Tray "Quit" or `freeseriesd ctl quit`: the Windows quit sequence, exit 0.
    Quit,
    /// SIGTERM, SIGINT or SIGHUP (logout, `systemctl stop`): exit 0, no default writes.
    SessionEnd,
    /// The PipeWire connection is gone: exit 75. The hooks must not talk to PipeWire.
    PipeWireGone,
    /// Start-up failed (another instance runs, no runtime dir, ...): exit with this code.
    Failed(i32),
}

impl ExitReason {
    pub fn code(self) -> i32 {
        match self {
            ExitReason::Quit | ExitReason::SessionEnd => 0,
            ExitReason::PipeWireGone => EXIT_PIPEWIRE_GONE,
            ExitReason::Failed(code) => code,
        }
    }
}

/// When an exit hook runs. Hooks run by stage, and in registration order within a stage.
///
/// PipeWire writes made by a hook (the `default` metadata in `Apps` and `Defaults`, a node's Props) need
/// no sync of their own: after the last hook the exit path does one `core.sync` and iterates the loop
/// until the server has answered it, or `EXIT_FLUSH_PATIENCE` passes, so everything queued before it has
/// reached the server when the process ends. Not after `PipeWireGone`. While it waits, the loop
/// dispatches its sources (PipeWire events, D-Bus, signals) but runs no `on_iteration` hooks and no
/// `Main` jobs; an observer that reacts to graph changes should check `cx.exiting()`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ExitStage {
    /// Quit only: give every app back to the default (`release_apps`, WP10). Flushed, see above.
    Apps,
    /// Quit only: hand the default output back (`Handback.away`, WP11). Flushed, see above.
    Defaults,
    /// Dial off, OLED released (`Headset::stop`, WP13).
    Headset,
    /// Settings and state written out (WP20, WP07).
    Flush,
    /// Anything that must be last (the socket file).
    Last,
}

type Job = Box<dyn FnOnce() + Send>;

/// Wakes the main loop from any thread: one `eventfd` write (the pre-work rtwake pattern;
/// `pw_loop_signal_event` is a C inline, and pipewire-rs' `EventSource` is not `Send`).
pub struct Waker {
    utils: *mut spa_sys::spa_loop_utils,
    source: *mut spa_sys::spa_source,
}

// SAFETY: `signal_event` on a loop-utils event source only writes its eventfd, which is thread-safe.
// The source is created on the main thread and never destroyed (the loop lives as long as the process).
unsafe impl Send for Waker {}
unsafe impl Sync for Waker {}

impl Waker {
    /// Main thread only. `cb` runs on the main loop after one or more `wake()`s. The source and `cb`
    /// live until the process exits.
    pub fn new(lp: &'static Loop, cb: Box<dyn Fn()>) -> Waker {
        unsafe extern "C" fn on_event(data: *mut c_void, _count: u64) {
            // SAFETY: `data` is the leaked `Box<dyn Fn()>` below, valid for the life of the process.
            let cb = unsafe { &*(data as *const Box<dyn Fn()>) };
            cb();
        }
        let cb: &'static mut Box<dyn Fn()> = Box::leak(Box::new(cb));
        // SAFETY: the loop is valid for 'static; add_event is called on the loop's own thread.
        unsafe {
            let utils = (*lp.as_raw_ptr()).utils;
            let source = pw::spa::spa_interface_call_method!(
                utils,
                spa_sys::spa_loop_utils_methods,
                add_event,
                Some(on_event),
                cb as *mut Box<dyn Fn()> as *mut c_void
            );
            assert!(!source.is_null(), "spa_loop_utils.add_event failed");
            Waker { utils, source }
        }
    }

    /// One eventfd write: no allocation, no lock. Safe from any thread, including the data thread.
    #[inline]
    pub fn wake(&self) {
        // SAFETY: see the Send impl.
        unsafe {
            pw::spa::spa_interface_call_method!(
                self.utils,
                spa_sys::spa_loop_utils_methods,
                signal_event,
                self.source
            );
        }
    }
}

struct MainShared {
    queue: Mutex<Vec<Job>>,
    waker: Waker,
    open: AtomicBool,
    thread: ThreadId,
}

/// The main loop, as other threads see it: post work to it, or call it and wait. Cheap to clone.
#[derive(Clone)]
pub struct Main(Arc<MainShared>);

/// The main loop has stopped (or `call` was used on it, where waiting would never end).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gone;

impl Main {
    fn new(lp: &'static Loop) -> Main {
        let cell: Rc<RefCell<Option<std::sync::Weak<MainShared>>>> = Rc::default();
        let drain = {
            let cell = cell.clone();
            move || {
                let Some(shared) = cell.borrow().as_ref().and_then(|w| w.upgrade()) else {
                    return;
                };
                // Take the whole batch, then run it without the lock: a job may post again.
                let jobs =
                    std::mem::take(&mut *shared.queue.lock().unwrap_or_else(|e| e.into_inner()));
                for job in jobs {
                    job();
                }
            }
        };
        let shared = Arc::new(MainShared {
            queue: Mutex::new(Vec::new()),
            waker: Waker::new(lp, Box::new(drain)),
            open: AtomicBool::new(true),
            thread: std::thread::current().id(),
        });
        *cell.borrow_mut() = Some(Arc::downgrade(&shared));
        Main(shared)
    }

    /// Whether the calling thread is the main loop's.
    pub fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.0.thread
    }

    /// Runs `job` on the main loop soon. False (and `job` dropped) once the daemon is exiting.
    /// One eventfd write for the first job of a batch, none for the rest. It allocates and locks: never
    /// from the data thread (use a `Waker` there).
    pub fn post(&self, job: impl FnOnce() + Send + 'static) -> bool {
        if !self.0.open.load(Ordering::Acquire) {
            return false;
        }
        let first = {
            let mut q = self.0.queue.lock().unwrap_or_else(|e| e.into_inner());
            q.push(Box::new(job));
            q.len() == 1
        };
        if first {
            self.0.waker.wake();
        }
        true
    }

    /// Runs `f` on the main loop and waits up to `timeout` for its result. Never on the main thread.
    pub fn call<R: Send + 'static>(
        &self,
        timeout: Duration,
        f: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, Gone> {
        if self.is_main_thread() {
            return Err(Gone);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        if !self.post(move || drop(tx.send(f()))) {
            return Err(Gone);
        }
        rx.recv_timeout(timeout).map_err(|_| Gone)
    }

    /// No more jobs: `post` returns false from now on, and the queued ones are dropped (outside the lock:
    /// a job's captures may post again when dropped, e.g. a `Responder` off the main thread).
    fn close(&self) {
        self.0.open.store(false, Ordering::Release);
        let dropped = std::mem::take(&mut *self.0.queue.lock().unwrap_or_else(|e| e.into_inner()));
        drop(dropped);
    }
}

/// `pw_loop_update_io`, a C inline over `spa_loop_utils_methods.update_io` that pipewire-rs 0.10.1 does
/// not wrap (pre-work dbus-desktop): change the events an `add_io` source waits for, e.g. add OUT while
/// a socket has unsent bytes.
pub fn update_io(lp: &Loop, src: &impl IsSource, mask: IoFlags) {
    // SAFETY: `src` is a live source of this loop; called on the loop's thread.
    unsafe {
        let utils = (*lp.as_raw_ptr()).utils;
        pw::spa::spa_interface_call_method!(
            utils,
            spa_sys::spa_loop_utils_methods,
            update_io,
            src.as_ptr(),
            mask.bits()
        );
    }
}

/// A borrowed fd for `Loop::add_io`, which never closes it. Drop the source before closing the fd.
#[derive(Clone, Copy, Debug)]
pub struct Fd(pub std::os::fd::RawFd);

impl std::os::fd::AsRawFd for Fd {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.0
    }
}

/// A per-iteration hook. Returns when it wants to run again at the latest (`None`: only after events).
type Hook = Rc<RefCell<dyn FnMut() -> Option<Instant>>>;
type ExitHook = (ExitStage, Box<dyn FnOnce(ExitReason)>);

/// The daemon, as the main thread's modules see it (`cx()`).
pub struct Daemon {
    pub instance: Instance,
    pub paths: Paths,
    /// The main loop, alive for the whole process.
    pub lp: &'static Loop,
    pub main: Main,
    pub pw: crate::pw::Pw,
    /// Events to the UI and questions to it (the socket's `UiBus`).
    pub ui: Arc<crate::ipc::Bus>,
    engine: RefCell<Option<Arc<dyn EngineHandle>>>,
    desktop: RefCell<Option<Rc<dyn DesktopSink>>>,
    hooks: RefCell<Vec<(u64, Hook)>>,
    next_hook: Cell<u64>,
    exit_hooks: RefCell<Vec<ExitHook>>,
    exit: Cell<Option<ExitReason>>,
    _signals: RefCell<Vec<pw::loop_::SignalSource<'static>>>,
}

thread_local! {
    static CX: RefCell<Option<Rc<Daemon>>> = const { RefCell::new(None) };
}

/// The daemon context. Main thread only, after start-up has begun; panics elsewhere.
pub fn cx() -> Rc<Daemon> {
    try_cx().expect("daemon::cx() outside the main loop thread")
}

/// The daemon context, if this is the main thread of a running daemon.
pub fn try_cx() -> Option<Rc<Daemon>> {
    CX.with(|c| c.borrow().clone())
}

impl Daemon {
    /// Asks the loop to stop after this iteration. The first reason wins.
    pub fn exit(&self, reason: ExitReason) {
        if self.exit.get().is_none() {
            log::info!("exiting: {reason:?}");
            self.exit.set(Some(reason));
        }
    }

    pub fn exiting(&self) -> Option<ExitReason> {
        self.exit.get()
    }

    /// Runs `f` at exit, in `stage` order. Hooks for `Apps` and `Defaults` should act only on `Quit`.
    pub fn on_exit(&self, stage: ExitStage, f: impl FnOnce(ExitReason) + 'static) {
        self.exit_hooks.borrow_mut().push((stage, Box::new(f)));
    }

    /// Runs `f` after every loop iteration (and once before the first). It returns the latest time it
    /// wants to run again, or `None`; the loop sleeps until the earliest such time or an event.
    pub fn on_iteration(&self, f: impl FnMut() -> Option<Instant> + 'static) -> u64 {
        let id = self.next_hook.get();
        self.next_hook.set(id + 1);
        self.hooks.borrow_mut().push((id, Rc::new(RefCell::new(f))));
        id
    }

    pub fn remove_iteration_hook(&self, id: u64) {
        self.hooks.borrow_mut().retain(|(i, _)| *i != id);
    }

    /// The engine, once WP09's `engine_host` has started it.
    pub fn engine(&self) -> Option<Arc<dyn EngineHandle>> {
        self.engine.borrow().clone()
    }

    pub fn set_engine(&self, engine: Option<Arc<dyn EngineHandle>>) {
        *self.engine.borrow_mut() = engine;
    }

    /// The tray and notifications, once WP14's D-Bus side is up.
    pub fn desktop(&self) -> Option<Rc<dyn DesktopSink>> {
        self.desktop.borrow().clone()
    }

    pub fn set_desktop(&self, desktop: Option<Rc<dyn DesktopSink>>) {
        *self.desktop.borrow_mut() = desktop;
    }

    /// Runs the hooks; returns the loop timeout.
    fn run_hooks(&self) -> Timeout {
        let hooks: Vec<Hook> = self.hooks.borrow().iter().map(|(_, h)| h.clone()).collect();
        let mut next: Option<Instant> = None;
        for h in hooks {
            // A hook that is already running (re-entered through a nested call) is skipped this round.
            let Ok(mut f) = h.try_borrow_mut() else {
                continue;
            };
            if let Some(t) = f() {
                next = Some(next.map_or(t, |n| n.min(t)));
            }
        }
        match next {
            // +1 ms: iterate takes whole milliseconds and must not wake just before the deadline.
            Some(t) => Timeout::Finite(
                t.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
            ),
            None => Timeout::Infinite,
        }
    }

    /// Iterates until `done()` or an exit; false if `limit` passed first.
    fn run_until(&self, limit: Option<Instant>, done: impl Fn(&Daemon) -> bool) -> bool {
        loop {
            let mut timeout = self.run_hooks();
            if done(self) || self.exit.get().is_some() {
                return true;
            }
            if let Some(limit) = limit {
                let left = limit.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return false;
                }
                if !matches!(timeout, Timeout::Finite(d) if d < left) {
                    timeout = Timeout::Finite(left + Duration::from_millis(1));
                }
            }
            // SAFETY: the loop was entered once in `run` and is left only after the last iteration.
            unsafe { self.lp.iterate_unguarded(timeout) };
        }
    }

    /// The exit path's last PipeWire step: one `core.sync`, then iterate (sources only, no hooks) until
    /// the server answers it, PipeWire goes away, or `patience` passes. Everything sent before the sync,
    /// such as the exit hooks' metadata writes, has then reached the server. True if it answered.
    fn flush_pipewire(&self, patience: Duration) -> bool {
        let done = Rc::new(Cell::new(false));
        let sent = self.pw.sync({
            let done = done.clone();
            move || done.set(true)
        });
        if !sent {
            return false;
        }
        let limit = Instant::now() + patience;
        while !done.get() && !self.pw.is_gone() {
            let left = limit.saturating_duration_since(Instant::now());
            if left.is_zero() {
                log::warn!("PipeWire did not confirm the last writes within {patience:?}");
                return false;
            }
            // SAFETY: as in `run_until`: between `enter` and `leave`, on the loop's thread.
            unsafe {
                self.lp
                    .iterate_unguarded(Timeout::Finite(left + Duration::from_millis(1)))
            };
        }
        done.get()
    }
}

/// The values the process must read before any thread exists (main.rs takes them at the very top).
pub struct Early {
    /// `NOTIFY_SOCKET`, removed from the environment so children do not see it.
    pub notify_socket: Option<std::ffi::OsString>,
}

/// Blocks the signals the loop handles, in the calling thread and every thread created after it.
/// Must run before any thread exists: PipeWire's signal sources are signalfds that block the signal only
/// in the calling thread, so a thread created earlier (data-loop.0) would take SIGTERM with the default
/// action, exit status 143 (pre-work C1). SIGCHLD is the D-Bus side's (posix_spawn of the UI).
/// A child inherits the mask: spawn with an empty one (`std::process::Command` and
/// `posix_spawnattr_setsigmask` both do).
pub fn block_signals() {
    // SAFETY: plain libc calls on a local sigset.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in STOP_SIGNALS
            .into_iter()
            .chain([libc::SIGUSR1, libc::SIGUSR2, libc::SIGCHLD])
        {
            libc::sigaddset(&mut set, s);
        }
        libc::pthread_sigmask(libc::SIG_BLOCK, &set, std::ptr::null_mut());
    }
}

/// glibc: one malloc arena for all threads. The daemon's threads allocate little and rarely; each extra
/// arena costs RSS (pre-work mic).
///
/// Blocks of 64 KiB and more come from `mmap`, not the heap (the default threshold is 128 KiB and moves
/// up as such blocks are freed). libpipewire `calloc`s about 1.2 MB of per-port mixer state for the engine
/// filter (6 blocks of 70 and 6 of 84 KiB, mostly never written): from the heap `calloc` zeroes whatever
/// reuses freed, dirty memory; a fresh mapping is zero already and stays non-resident until used. Large
/// transient buffers (icon files, JSON) also go straight back to the system when freed.
pub fn limit_arenas() {
    // SAFETY: mallopt only changes allocator tuning.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 1);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 64 * 1024);
    }
}

/// Reads and removes the variables only the daemon itself may see. Single-threaded only.
pub fn take_early_env() -> Early {
    let notify_socket = std::env::var_os("NOTIFY_SOCKET");
    // SAFETY: called at the top of main, before any thread exists.
    unsafe { std::env::remove_var("NOTIFY_SOCKET") };
    Early { notify_socket }
}

/// `sd_notify(0, msg)` without libsystemd: one datagram to `$NOTIFY_SOCKET` (a path, or `@abstract`).
pub fn sd_notify(socket: Option<&std::ffi::OsStr>, msg: &str) {
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::{SocketAddr, UnixDatagram};
    let Some(socket) = socket.filter(|s| !s.is_empty()) else {
        return;
    };
    let bytes = socket.as_bytes();
    let addr = match bytes.strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name),
        None => SocketAddr::from_pathname(std::path::Path::new(socket)),
    };
    let sent =
        UnixDatagram::unbound().and_then(|s| addr.and_then(|a| s.send_to_addr(msg.as_bytes(), &a)));
    if let Err(e) = sent {
        log::warn!("sd_notify({msg}) failed: {e}");
    }
}

/// The whole daemon: start-up (§4), the loop, the exit path. Returns the exit code.
pub fn run(early: Early) -> i32 {
    run_with(early, |_| {})
}

/// `run`, with `extra` called on the main thread after every module has started and before READY
/// (tests and examples use it to add hooks; the daemon passes nothing).
pub fn run_with(early: Early, extra: impl FnOnce(&Rc<Daemon>)) -> i32 {
    let instance = match Instance::from_env() {
        Ok(i) => i,
        Err(e) => {
            eprintln!("freeseriesd: {e}");
            return 2;
        }
    };
    let paths = match Paths::from_env(instance) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("freeseriesd: {e}");
            return 1;
        }
    };
    crate::log::init(Some(&paths.logs()));
    log::info!(
        "freeseriesd {} ({}) starting, instance {}",
        crate::VERSION,
        crate::COMMIT,
        instance.as_str()
    );

    // The socket first: a second daemon of the same instance must stop before touching PipeWire.
    let listener = match crate::ipc::bind(&paths) {
        Ok(l) => l,
        Err(e) => {
            log::error!("{e}");
            return 1;
        }
    };

    pw::init();
    let ml: &'static pw::main_loop::MainLoopRc =
        Box::leak(Box::new(match pw::main_loop::MainLoopRc::new(None) {
            Ok(ml) => ml,
            Err(e) => {
                log::error!("cannot create the PipeWire main loop: {e}");
                return 1;
            }
        }));
    let lp: &'static Loop = ml.loop_();
    let pw = match crate::pw::Pw::connect(ml, instance) {
        Ok(pw) => pw,
        Err(crate::pw::ConnectError::Stopped(sig)) => {
            // The signal sources do not exist yet; `connect` took the signal while it waited (§4: exit 0).
            log::info!(
                "{}: session end (PipeWire had not answered yet)",
                signal_name(sig)
            );
            crate::ipc::unbind(&paths);
            crate::log::flush();
            return ExitReason::SessionEnd.code();
        }
        Err(crate::pw::ConnectError::Unavailable(e)) => {
            log::error!("{e}");
            crate::ipc::unbind(&paths);
            crate::log::flush();
            return EXIT_PIPEWIRE_GONE;
        }
    };
    let main = Main::new(lp);
    let ui = Arc::new(crate::ipc::Bus::new(main.clone()));
    let cx = Rc::new(Daemon {
        instance,
        paths,
        lp,
        main: main.clone(),
        pw,
        ui,
        engine: RefCell::new(None),
        desktop: RefCell::new(None),
        hooks: RefCell::new(Vec::new()),
        next_hook: Cell::new(0),
        exit_hooks: RefCell::new(Vec::new()),
        exit: Cell::new(None),
        _signals: RefCell::new(Vec::new()),
    });
    CX.with(|c| *c.borrow_mut() = Some(cx.clone()));

    for (sig, name) in [
        (Signal::TERM, "SIGTERM"),
        (Signal::INT, "SIGINT"),
        (Signal::HUP, "SIGHUP"),
    ] {
        let src = lp.add_signal_local(sig, move || {
            log::info!("{name}: session end");
            cx_exit(ExitReason::SessionEnd);
        });
        cx._signals.borrow_mut().push(src);
    }
    // USR1/USR2 are blocked for every thread; give them a harmless meaning instead of leaving them pending.
    for sig in [Signal::USR1, Signal::USR2] {
        let src = lp.add_signal_local(sig, || {
            if let Some(cx) = try_cx() {
                log::info!("{}", crate::pw::summary(&cx.pw.graph));
            }
        });
        cx._signals.borrow_mut().push(src);
    }

    // SAFETY: paired with the `leave` below; every iteration happens in between, on this thread.
    unsafe { lp.enter() };
    let code = start_and_run(&cx, listener, early, extra);
    // SAFETY: paired with `enter` above.
    unsafe { lp.leave() };
    main.close();
    crate::log::flush();
    // The process ends now and tears nothing down: the server drops everything of a client whose socket
    // closes, and destroying the core before our proxies would only log "leaked proxy" lines.
    CX.with(|c| std::mem::forget(c.borrow_mut().take()));
    std::mem::forget(cx);
    code
}

fn cx_exit(reason: ExitReason) {
    if let Some(cx) = try_cx() {
        cx.exit(reason);
    }
}

fn signal_name(sig: libc::c_int) -> &'static str {
    match sig {
        libc::SIGTERM => "SIGTERM",
        libc::SIGINT => "SIGINT",
        libc::SIGHUP => "SIGHUP",
        _ => "signal",
    }
}

fn start_and_run(
    cx: &Rc<Daemon>,
    listener: std::os::unix::net::UnixListener,
    early: Early,
    extra: impl FnOnce(&Rc<Daemon>),
) -> i32 {
    // 2. The registry and metadata roundtrips.
    cx.pw.start();
    let synced = cx.run_until(Some(Instant::now() + CONNECT_PATIENCE), |cx| {
        crate::pw::registry::lock(&cx.pw.graph).synced
    });
    if !synced {
        log::error!("PipeWire did not answer the registry roundtrip within {CONNECT_PATIENCE:?}");
        cx.exit(ExitReason::PipeWireGone);
    }
    if cx.exiting().is_none() {
        crate::ipc::start(cx, listener);
        startup(cx);
        if cx.exiting().is_none() {
            extra(cx);
        }
        // 7. Ready: systemd's start job ends here.
        sd_notify(early.notify_socket.as_deref(), "READY=1");
        // 8. Stage 1: the UI runs the policy, so it starts with the daemon.
        if let Err(e) = crate::ui_launch::start(cx) {
            log::error!("ui_launch: {e}");
        }
        log::info!("running");
        cx.run_until(None, |_| false);
    }
    let reason = cx.exiting().unwrap_or(ExitReason::SessionEnd);
    sd_notify(early.notify_socket.as_deref(), "STOPPING=1");
    // Other threads' jobs no longer run: the exit is decided, and the flush below must not pick up new work.
    cx.main.close();
    let mut hooks = std::mem::take(&mut *cx.exit_hooks.borrow_mut());
    hooks.sort_by_key(|(stage, _)| *stage); // stable: registration order within a stage
    for (_, hook) in hooks {
        hook(reason);
    }
    // The hooks' PipeWire writes are only queued: one roundtrip sends them (see `ExitStage`).
    if reason != ExitReason::PipeWireGone
        && !cx.pw.is_gone()
        && cx.flush_pipewire(EXIT_FLUSH_PATIENCE)
    {
        log::debug!("PipeWire confirmed the last writes");
    }
    log::info!("exit {}", reason.code());
    reason.code()
}

/// §4 steps 3 to 6, in order. Each module's `start` is its owner's; a failing module logs and the rest
/// still start, so audio keeps working when, say, D-Bus is unavailable.
fn startup(cx: &Rc<Daemon>) {
    type Start = fn(&Rc<Daemon>) -> Result<(), String>;
    let steps: [(&str, Start); 17] = [
        // 3. Settings and state.
        ("policy::settings", crate::policy::settings::start),
        ("state", crate::state::start),
        // 4. The channel sinks, their links, and the mic.
        ("pw::nodes", crate::pw::nodes::start),
        ("pw::links", crate::pw::links::start),
        ("pw::mic", crate::pw::mic::start),
        ("pw::routing", crate::pw::routing::start),
        ("pw::defaults", crate::pw::defaults::start),
        // 5. The headset thread, the D-Bus objects, the agent's endpoint.
        ("headset_host", crate::headset_host::start),
        ("dbus::conn", crate::dbus::conn::start),
        ("dbus::portal", crate::dbus::portal::start),
        ("idle", crate::idle::start),
        ("asm", crate::asm::start),
        ("mcp", crate::mcp::start),
        // 6. The engine with the last plan, then what follows it.
        ("engine_host", crate::engine_host::start),
        ("follow", crate::follow::start),
        ("pw::spatial", crate::pw::spatial::start),
        ("policy", crate::policy::start),
    ];
    for (name, start) in steps {
        if cx.exiting().is_some() {
            return;
        }
        if let Err(e) = start(cx) {
            log::error!("{name}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes() {
        assert_eq!(ExitReason::Quit.code(), 0);
        assert_eq!(ExitReason::SessionEnd.code(), 0);
        assert_eq!(ExitReason::PipeWireGone.code(), 75);
        assert_eq!(ExitReason::Failed(3).code(), 3);
        assert!(
            ExitStage::Apps < ExitStage::Defaults
                && ExitStage::Defaults < ExitStage::Headset
                && ExitStage::Headset < ExitStage::Flush
        );
    }

    #[test]
    fn sd_notify_reaches_a_datagram_socket() {
        let dir = std::env::temp_dir().join(format!("fsd-notify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("notify");
        let rx = std::os::unix::net::UnixDatagram::bind(&path).unwrap();
        sd_notify(Some(path.as_os_str()), "READY=1");
        let mut buf = [0u8; 64];
        let n = rx.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], b"READY=1");
        sd_notify(None, "READY=1"); // not under systemd: nothing, no panic
        let _ = std::fs::remove_dir_all(&dir);
    }
}
