//! The headset transport on Linux (plan §10, WP13): raw hidraw through libc. No hidapi, no libudev
//! and no thread of its own. Every wait is one `poll()` in headset.rs's watcher thread:
//! - while a headset is open: its hidraw fd, the eventfd that orders and `stop` signal, and an
//!   inotify watch on the node itself (another program opening or closing it);
//! - while none is: an inotify watch on `/dev` (`IN_CREATE|IN_ATTRIB|IN_DELETE`) and the eventfd.
//!   `IN_ATTRIB` is udev applying the uaccess ACL (or ASM's `MODE="0666"`), so a node that was not
//!   ours to open when it appeared is tried again then, and there are no wakeups at all meanwhile.
//!
//! A Windows "collection" does not exist here: Linux gives one hidraw node per USB interface, with
//! every report id of that interface on it, so `Model::event_interfaces` is not needed and the
//! model's `interface` (`"mi_04&col01"`) only says which interface (4).
//!
//! When another process already has the node open (Arctis Sound Manager), the link is read-only:
//! the status question still goes out (battery, mute and presence keep working), everything else
//! (dial take-over, display, sidetone, ANC) is dropped. The node watch notices when the other
//! program lets go, and the link becomes the owner without being reopened.

use freeseries::headset::{HidLink, HidTransport, Interrupter, Model, interface_number};
use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

type Ioctl = libc::c_ulong;

/// `_IOC(dir, 'H', nr, size)` as `linux/hidraw.h` builds it.
const fn hid_ioc(dir: Ioctl, nr: Ioctl, size: usize) -> Ioctl {
    (dir << 30) | ((size as Ioctl) << 16) | ((b'H' as Ioctl) << 8) | nr
}
const IOC_WRITE: Ioctl = 1;
const IOC_READ: Ioctl = 2;
/// `struct hidraw_devinfo { __u32 bustype; __s16 vendor; __s16 product; }`
pub const HIDIOCGRAWINFO: Ioctl = hid_ioc(IOC_READ, 0x03, 8);
pub const HIDIOCGRDESCSIZE: Ioctl = hid_ioc(IOC_READ, 0x01, 4);
/// `struct hidraw_report_descriptor { __u32 size; __u8 value[4096]; }`
pub const HIDIOCGRDESC: Ioctl = hid_ioc(IOC_READ, 0x02, 4 + 4096);
/// A feature report of `len` bytes, report id in byte 0. The size field has 14 bits.
pub const fn hidiocsfeature(len: usize) -> Ioctl {
    hid_ioc(IOC_READ | IOC_WRITE, 0x06, len)
}

const BUS_USB: u16 = 0x0003;
/// The headset question comes every 2 s; without inotify `/dev` is looked at that often instead.
const FALLBACK_IDLE_MS: i32 = 2000;
/// A node is opened at most this often. A station that fails every write (a stalled report, the
/// wrong interface) ends each link at once, and headset.rs opens again at once: without this, a
/// tight loop with a /proc scan each time (measured: 277 opens in 3 s).
const REOPEN: Duration = Duration::from_secs(2);

/// Where the system is. Tests point these at a fixture tree.
#[derive(Clone, Debug)]
pub struct Roots {
    pub sys: PathBuf,
    pub dev: PathBuf,
    pub proc: PathBuf,
    /// `$XDG_RUNTIME_DIR/freeseries/headset-owner`: exists while this instance drives the headset,
    /// so `freeseriesd headset-release` (ExecStopPost) knows there is something to give back.
    pub owner_file: Option<PathBuf>,
}

impl Roots {
    pub fn system(owner_file: Option<PathBuf>) -> Roots {
        Roots {
            sys: "/sys".into(),
            dev: "/dev".into(),
            proc: "/proc".into(),
            owner_file,
        }
    }
}

/// How a device node becomes an open fd. `DevNode` is the real thing; tests put a socketpair behind it.
pub trait Node: Clone + Send + Sync + 'static {
    /// Opens `path` read-write and non-blocking, and checks it is still `usb` (vendor, product):
    /// the node number can be reused between the sysfs scan and the open.
    fn open(&self, path: &Path, usb: (u16, u16)) -> io::Result<OwnedFd>;
    /// Sends a feature report, report id in byte 0.
    fn set_feature(&self, fd: BorrowedFd, report: &[u8]) -> io::Result<()>;
}

/// `/dev/hidrawN` itself.
#[derive(Clone, Copy, Default, Debug)]
pub struct DevNode;

fn cvt(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

fn open_path(path: &Path, flags: libc::c_int) -> io::Result<OwnedFd> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let fd = cvt(unsafe { libc::open(c.as_ptr(), flags | libc::O_CLOEXEC) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

impl Node for DevNode {
    fn open(&self, path: &Path, usb: (u16, u16)) -> io::Result<OwnedFd> {
        let fd = open_path(path, libc::O_RDWR | libc::O_NONBLOCK)?;
        check_ids(&fd, path, usb)?;
        Ok(fd)
    }
    fn set_feature(&self, fd: BorrowedFd, report: &[u8]) -> io::Result<()> {
        assert!(
            report.len() < 1 << 14,
            "a feature report longer than the ioctl can say"
        );
        // _IOWR in the header, but the kernel only reads the buffer for SFEATURE (hidraw_send_report).
        let sent = cvt(unsafe {
            libc::ioctl(
                fd.as_raw_fd(),
                hidiocsfeature(report.len()) as _,
                report.as_ptr(),
            )
        })?;
        if sent as usize != report.len() {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!("feature report: {sent} of {} bytes", report.len()),
            ));
        }
        Ok(())
    }
}

/// `/dev/hidrawN` opened read-only, for the development instance (`FREESERIES_INSTANCE=dev`: no HID
/// writes). It hears the base station's replies to whoever asks, and never takes part in the
/// ownership question: `holders()` ignores read-only descriptors.
#[derive(Clone, Copy, Default, Debug)]
pub struct DevNodeRo;

impl Node for DevNodeRo {
    fn open(&self, path: &Path, usb: (u16, u16)) -> io::Result<OwnedFd> {
        let fd = open_path(path, libc::O_RDONLY | libc::O_NONBLOCK)?;
        check_ids(&fd, path, usb)?;
        Ok(fd)
    }
    fn set_feature(&self, _: BorrowedFd, _: &[u8]) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    }
}

fn check_ids(fd: &OwnedFd, path: &Path, usb: (u16, u16)) -> io::Result<()> {
    let mut info = [0u8; 8];
    cvt(unsafe { libc::ioctl(fd.as_raw_fd(), HIDIOCGRAWINFO as _, info.as_mut_ptr()) })?;
    let found = (
        u16::from_ne_bytes([info[4], info[5]]),
        u16::from_ne_bytes([info[6], info[7]]),
    );
    if found != usb {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} is {:04x}:{:04x} now", path.display(), found.0, found.1),
        ));
    }
    Ok(())
}

/// One hidraw node as sysfs describes it.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// `hidraw3`: the name under `/dev` too.
    pub name: String,
    pub bus: u16,
    pub vendor: u16,
    pub product: u16,
    /// `bInterfaceNumber` of the USB interface it belongs to. `None`: not USB.
    pub interface: Option<u8>,
}

/// `HID_ID=0003:00001038:000012E0` → (bus, vendor, product).
pub fn parse_hid_id(uevent: &str) -> Option<(u16, u16, u16)> {
    let id = uevent.lines().find_map(|l| l.strip_prefix("HID_ID="))?;
    let mut parts = id.split(':').map(|p| {
        u32::from_str_radix(p.trim(), 16)
            .ok()
            .and_then(|v| u16::try_from(v).ok())
    });
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Every hidraw node: `<sys>/class/hidraw/hidrawN/device/uevent` and the `bInterfaceNumber` of
/// the USB interface above it. A few small reads per node, only when something changed in `/dev`.
pub fn scan(sys: &Path) -> Vec<Found> {
    let class = sys.join("class/hidraw");
    let Ok(entries) = std::fs::read_dir(&class) else {
        return Vec::new();
    };
    let mut found: Vec<Found> = entries
        .filter_map(|e| e.ok())
        .filter_map(|entry| {
            let name = entry
                .file_name()
                .into_string()
                .ok()
                .filter(|n| n.starts_with("hidraw"))?;
            let base = class.join(&name);
            let (bus, vendor, product) =
                parse_hid_id(&std::fs::read_to_string(base.join("device/uevent")).ok()?)?;
            // device -> .../1-2:1.4/0003:1038:12E0.0005; its parent is the USB interface.
            let interface = std::fs::read_to_string(base.join("device/../bInterfaceNumber"))
                .ok()
                .and_then(|s| u8::from_str_radix(s.trim(), 16).ok());
            Some(Found {
                name,
                bus,
                vendor,
                product,
                interface,
            })
        })
        .collect();
    found.sort_by_key(|f| (f.name.len(), f.name.clone()));
    found
}

/// The first of `models` that is plugged in, and the node of the interface it talks on.
pub fn pick<'a>(
    found: &'a [Found],
    models: &'static [&'static Model],
) -> Option<(&'static Model, &'a Found)> {
    models.iter().find_map(|model| {
        let interface = interface_number(model.interface);
        let node = found.iter().find(|f| {
            f.bus == BUS_USB
                && f.vendor == model.vendor
                && model.products.contains(&f.product)
                && (interface.is_none() || f.interface == interface)
        })?;
        Some((*model, node))
    })
}

/// Other processes that have `node` open. Same user only: other users' fd tables can't be read.
/// `readlink`, not `stat`: a stat through /proc/PID/fd can block on a stuck FUSE file.
pub fn holders(proc: &Path, node: &Path) -> Vec<u32> {
    let me = std::process::id();
    let Ok(pids) = std::fs::read_dir(proc) else {
        return Vec::new();
    };
    // The fd links read as absolute paths without symlinks: a relative or non-canonical `node`
    // would match nothing, and the link would take the headset from ASM.
    let node = std::fs::canonicalize(node).unwrap_or_else(|_| node.to_path_buf());
    let want = node.as_os_str().as_bytes();
    pids.filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()))
        .filter(|&pid| pid != me)
        .filter(|pid| {
            let Ok(fds) = std::fs::read_dir(proc.join(pid.to_string()).join("fd")) else {
                return false;
            };
            fds.filter_map(|e| e.ok()).any(|fd| {
                std::fs::read_link(fd.path())
                    .is_ok_and(|target| target.as_os_str().as_bytes() == want)
                    && can_write(&proc.join(pid.to_string()), &fd.file_name())
            })
        })
        .collect()
}

/// False when `fdinfo` says the descriptor is `O_RDONLY`: a listener (another FreeSeries instance in
/// monitor mode, a probe) cannot fight over the dial. Unreadable or unparseable counts as a writer.
fn can_write(pid_dir: &Path, fd: &std::ffi::OsStr) -> bool {
    let Ok(info) = std::fs::read_to_string(pid_dir.join("fdinfo").join(fd)) else {
        return true;
    };
    let flags = info
        .lines()
        .find_map(|l| l.strip_prefix("flags:"))
        .and_then(|v| i32::from_str_radix(v.trim(), 8).ok());
    flags.is_none_or(|f| f & libc::O_ACCMODE != libc::O_RDONLY)
}

/// What we may do with the headset right now. Shared with the daemon (`headset_host`), which tells
/// the UI ("Arctis Sound Manager controls the headset", "the udev rule is missing").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Access {
    /// No known headset plugged in.
    Absent = 0,
    /// Plugged in, but the node isn't ours to open (yet): waiting for udev's ACL.
    NoPermission = 1,
    /// Ours: dial, display and settings are written.
    Owner = 2,
    /// Another program has it open: only the status question is written.
    ReadOnly = 3,
    /// The development instance: it listens and never writes, whoever else has the node open.
    Monitor = 4,
}

pub struct Status {
    access: AtomicU8,
    on_change: Option<Box<dyn Fn(Access) + Send + Sync>>,
}

impl Status {
    pub fn get(&self) -> Access {
        match self.access.load(Ordering::Relaxed) {
            1 => Access::NoPermission,
            2 => Access::Owner,
            3 => Access::ReadOnly,
            4 => Access::Monitor,
            _ => Access::Absent,
        }
    }
    fn set(&self, access: Access) {
        let changed = self.access.swap(access as u8, Ordering::Relaxed) != access as u8;
        match &self.on_change {
            Some(tell) if changed => tell(access),
            _ => {}
        }
    }
}

/// The interrupter: a counter the kernel can poll.
struct EventFd(OwnedFd);

impl EventFd {
    fn new() -> io::Result<EventFd> {
        let fd = cvt(unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) })?;
        Ok(EventFd(unsafe { OwnedFd::from_raw_fd(fd) }))
    }
    fn signal(&self) {
        let one: u64 = 1;
        unsafe { libc::write(self.0.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }
    fn drain(&self) {
        let mut count: u64 = 0;
        unsafe { libc::read(self.0.as_raw_fd(), (&mut count as *mut u64).cast(), 8) };
    }
}

fn inotify(path: &Path, mask: u32) -> io::Result<OwnedFd> {
    let fd = unsafe {
        OwnedFd::from_raw_fd(cvt(libc::inotify_init1(
            libc::IN_NONBLOCK | libc::IN_CLOEXEC,
        ))?)
    };
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    cvt(unsafe { libc::inotify_add_watch(fd.as_raw_fd(), c.as_ptr(), mask) })?;
    Ok(fd)
}

/// Reads every queued inotify event. True when one names a `hidraw*` entry, or the queue overflowed.
fn drain_inotify(fd: RawFd) -> bool {
    let mut buf = [0u64; 512]; // aligned for inotify_event
    let mut hidraw = false;
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf)) };
        if n <= 0 {
            return hidraw;
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
        let mut at = 0;
        while at + std::mem::size_of::<libc::inotify_event>() <= bytes.len() {
            let event = unsafe {
                std::ptr::read_unaligned(bytes[at..].as_ptr().cast::<libc::inotify_event>())
            };
            let name =
                &bytes[at + std::mem::size_of::<libc::inotify_event>()..][..event.len as usize];
            hidraw |= name.starts_with(b"hidraw") || event.mask & libc::IN_Q_OVERFLOW != 0;
            at += std::mem::size_of::<libc::inotify_event>() + event.len as usize;
        }
    }
}

fn pollfd(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Finds and opens a known headset's hidraw node; `idle` sleeps until `/dev` changes.
pub struct Hidraw<N: Node = DevNode> {
    node: N,
    roots: Roots,
    /// The watch on `/dev`: held only while no link is open (a link's lifetime would let the kernel
    /// queue every `/dev` event unread, up to 16384 of them). `open` creates it, before its scan so
    /// nothing slips between, and drops it once a link is open.
    dev_watch: Option<OwnedFd>,
    /// False when inotify is unavailable: `idle` then looks every 2 s.
    dev_watch_usable: bool,
    wake: Arc<EventFd>,
    status: Arc<Status>,
    /// When the last link was opened: the next open waits until `REOPEN` after it.
    opened: Option<Instant>,
    /// Listen only: no write of any kind, not even the status question (the dev instance).
    monitor: bool,
}

impl Hidraw<DevNode> {
    pub fn new(
        roots: Roots,
        on_access: Option<Box<dyn Fn(Access) + Send + Sync>>,
    ) -> io::Result<Self> {
        Self::with_node(DevNode, roots, on_access)
    }
}

impl<N: Node> Hidraw<N> {
    pub fn with_node(
        node: N,
        roots: Roots,
        on_access: Option<Box<dyn Fn(Access) + Send + Sync>>,
    ) -> io::Result<Self> {
        let dev_watch = inotify(
            &roots.dev,
            libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_DELETE,
        )
        .inspect_err(|e| {
            log::warn!(
                "headset: can't watch {} ({e}); looking every 2 s",
                roots.dev.display()
            )
        })
        .ok();
        let status = Arc::new(Status {
            access: AtomicU8::new(Access::Absent as u8),
            on_change: on_access,
        });
        let dev_watch_usable = dev_watch.is_some();
        Ok(Hidraw {
            node,
            roots,
            dev_watch,
            dev_watch_usable,
            wake: Arc::new(EventFd::new()?),
            status,
            opened: None,
            monitor: false,
        })
    }

    /// A link that never writes and never counts as the owner (use with `DevNodeRo`).
    pub fn monitor_only(mut self) -> Self {
        self.monitor = true;
        self
    }

    /// Until when the next open must wait (the last link ended within `REOPEN` of being opened).
    fn reopen_at(&self) -> Option<Instant> {
        self.opened
            .map(|at| at + REOPEN)
            .filter(|&at| at > Instant::now())
    }

    pub fn status(&self) -> Arc<Status> {
        self.status.clone()
    }
}

impl<N: Node> HidTransport for Hidraw<N> {
    type Link = HidrawLink<N>;

    fn open(
        &mut self,
        models: &'static [&'static Model],
    ) -> Option<(&'static Model, HidrawLink<N>)> {
        if self.dev_watch.is_none() && self.dev_watch_usable {
            self.dev_watch = inotify(
                &self.roots.dev,
                libc::IN_CREATE | libc::IN_ATTRIB | libc::IN_DELETE,
            )
            .ok();
        }
        if self.reopen_at().is_some() {
            return None; // `idle` waits out the rest
        }
        if let Some(watch) = &self.dev_watch {
            drain_inotify(watch.as_raw_fd()); // whatever it was, we are looking now
        }
        let found = scan(&self.roots.sys);
        let Some((model, at)) = pick(&found, models) else {
            self.status.set(Access::Absent);
            return None;
        };
        let path = self.roots.dev.join(&at.name);
        let fd = match self.node.open(&path, (at.vendor, at.product)) {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if self.status.get() != Access::NoPermission {
                    log::info!(
                        "headset: {} is plugged in but {} isn't ours to open yet ({e}); waiting for udev",
                        model.name,
                        path.display()
                    );
                }
                self.status.set(Access::NoPermission);
                return None;
            }
            Err(e) => {
                log::debug!("headset: {} ({e})", path.display()); // not created yet, or gone again
                self.status.set(Access::Absent);
                return None;
            }
        };
        // After our own open, so that one isn't reported; before the scan, so nothing slips between.
        let watch = inotify(
            &path,
            libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE,
        )
        .ok();
        let mut link = HidrawLink {
            fd,
            node: self.node.clone(),
            wake: self.wake.clone(),
            watch,
            path,
            proc: self.roots.proc.clone(),
            owner_file: self.roots.owner_file.clone(),
            status: self.status.clone(),
            status_request: model.status_request,
            pace: model.pace,
            read_only: false,
            monitor: self.monitor,
            held: Vec::new(),
            dropped: 0,
        };
        self.opened = Some(Instant::now());
        self.dev_watch = None; // nothing to wait for while a link is open (see the field)
        link.recheck().ok()?;
        Some((model, link))
    }

    fn interrupter(&self) -> Option<Interrupter> {
        let wake = self.wake.clone();
        Some(Arc::new(move || wake.signal()))
    }

    fn idle(&mut self, stop: &AtomicBool) {
        let wake = self.wake.0.as_raw_fd();
        let Some(watch) = &self.dev_watch else {
            // Without inotify, or with the watch not made yet (a link just ended and `open` did not run).
            let mut fds = [pollfd(wake)];
            unsafe { libc::poll(fds.as_mut_ptr(), 1, FALLBACK_IDLE_MS) };
            self.wake.drain();
            return;
        };
        // No timeout (no wakeups) unless an open is held back; orders don't cut that short, stop does.
        let until = self.reopen_at();
        while !stop.load(Ordering::Relaxed) {
            let ms = until.map_or(-1, |at| {
                at.saturating_duration_since(Instant::now())
                    .as_micros()
                    .div_ceil(1000) as i32
            });
            let mut fds = [pollfd(watch.as_raw_fd()), pollfd(wake)];
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) };
            if ready == 0 {
                return;
            }
            if ready < 0 {
                if io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return;
            }
            if fds[1].revents != 0 && until.is_some() {
                self.wake.drain(); // an order or stop: the loop condition decides
                continue;
            }
            if fds[1].revents != 0 {
                self.wake.drain();
                return;
            }
            if fds[0].revents != 0 && drain_inotify(watch.as_raw_fd()) {
                return;
            }
        }
    }
}

/// One open hidraw node.
pub struct HidrawLink<N: Node = DevNode> {
    fd: OwnedFd,
    node: N,
    wake: Arc<EventFd>,
    /// inotify on the node: somebody else opened or closed it.
    watch: Option<OwnedFd>,
    path: PathBuf,
    proc: PathBuf,
    owner_file: Option<PathBuf>,
    status: Arc<Status>,
    /// The one message a read-only link still sends.
    status_request: &'static [u8],
    pace: Duration,
    read_only: bool,
    /// Never writes (the dev instance): always read-only, no owner file, nothing held.
    monitor: bool,
    /// The latest command of each kind a read-only link did not send, oldest first, at most
    /// `HELD`: sent when the link becomes the owner, so the dial take-over (and a setting changed
    /// meanwhile) happens then, not at the next REASSERT up to 30 s later. Display frames (feature
    /// reports) are not held: the next one comes anyway.
    held: Vec<Vec<u8>>,
    /// Messages a read-only link did not send, for the log.
    dropped: u32,
}

const HELD: usize = 8;

impl<N: Node> HidrawLink<N> {
    pub fn access(&self) -> Access {
        if self.monitor {
            Access::Monitor
        } else if self.read_only {
            Access::ReadOnly
        } else {
            Access::Owner
        }
    }

    /// Who else has the node open decides what we may write. Becoming the owner sends what was held back.
    fn recheck(&mut self) -> Result<(), String> {
        let others = if self.monitor {
            Vec::new()
        } else {
            holders(&self.proc, &self.path)
        };
        let access = if self.monitor {
            Access::Monitor
        } else if others.is_empty() {
            Access::Owner
        } else {
            Access::ReadOnly
        };
        if access != self.status.get() {
            match access {
                Access::Monitor => log::info!(
                    "headset: {} is only listened to (monitor mode: nothing is written)",
                    self.path.display()
                ),
                Access::ReadOnly => log::info!(
                    "headset: {} is also open in pid {others:?}: read-only (battery, mute and presence only)",
                    self.path.display()
                ),
                _ => log::info!("headset: {} is ours", self.path.display()),
            }
        }
        let was_read_only = self.read_only;
        self.read_only = access != Access::Owner;
        if self.read_only && !was_read_only {
            self.held.clear();
        }
        if let Some(file) = &self.owner_file {
            if self.read_only {
                let _ = std::fs::remove_file(file);
            } else {
                let _ = file.parent().map(std::fs::create_dir_all);
                let _ = std::fs::write(file, self.path.as_os_str().as_bytes());
            }
        }
        self.status.set(access);
        if was_read_only && !self.read_only {
            for message in std::mem::take(&mut self.held) {
                self.send(&message)?;
                std::thread::sleep(self.pace);
            }
        }
        Ok(())
    }

    /// Keeps the latest command of its kind (report id and command byte), in the order last asked for.
    fn hold(&mut self, message: &[u8]) {
        let kind = &message[..message.len().min(2)];
        self.held.retain(|m| m[..m.len().min(2)] != *kind);
        if self.held.len() == HELD {
            self.held.remove(0);
        }
        self.held.push(message.to_vec());
    }

    fn send(&self, message: &[u8]) -> Result<(), String> {
        loop {
            let n =
                unsafe { libc::write(self.fd.as_raw_fd(), message.as_ptr().cast(), message.len()) };
            if n == message.len() as isize {
                return Ok(());
            }
            let e = io::Error::last_os_error();
            if n < 0 && e.raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return Err(if n < 0 {
                self.lost("write", e)
            } else {
                format!(
                    "{}: wrote {n} of {} bytes",
                    self.path.display(),
                    message.len()
                )
            });
        }
    }

    fn lost(&self, what: &str, e: io::Error) -> String {
        format!("{}: {what}: {e}", self.path.display())
    }
}

impl<N: Node> Drop for HidrawLink<N> {
    fn drop(&mut self) {
        if !self.read_only
            && let Some(file) = &self.owner_file
        {
            let _ = std::fs::remove_file(file);
        }
        if self.dropped > 0 {
            log::info!("headset: read-only, {} messages not sent", self.dropped);
        }
        self.status.set(Access::Absent);
    }
}

impl<N: Node> HidLink for HidrawLink<N> {
    /// Report id in byte 0, as on Windows.
    fn write(&mut self, message: &[u8]) -> Result<(), String> {
        if self.monitor {
            return Ok(());
        }
        if self.read_only && !message.starts_with(self.status_request) {
            self.dropped = self.dropped.wrapping_add(1);
            self.hold(message);
            return Ok(());
        }
        self.send(message)
    }

    fn feature(&mut self, report: &[u8]) -> Result<(), String> {
        if self.read_only {
            self.dropped = self.dropped.wrapping_add(1);
            return Ok(());
        }
        self.node
            .set_feature(self.fd.as_fd(), report)
            .map_err(|e| self.lost("feature report", e))
    }

    /// One report per call. `Ok(0)`: the time is up, or the interrupter was called.
    fn read(&mut self, into: &mut [u8], timeout: Duration) -> Result<usize, String> {
        let until = Instant::now() + timeout;
        let watch = self.watch.as_ref().map_or(-1, |w| w.as_raw_fd());
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let ms = left.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32;
            let mut fds = [
                pollfd(self.fd.as_raw_fd()),
                pollfd(self.wake.0.as_raw_fd()),
                pollfd(watch),
            ];
            let ready = unsafe { libc::poll(fds.as_mut_ptr(), 3, ms) };
            if ready < 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(self.lost("poll", e));
            }
            if ready == 0 {
                return Ok(0);
            }
            let woken = fds[1].revents != 0;
            if woken {
                self.wake.drain(); // the watcher looks at its orders after every read anyway
            }
            if fds[0].revents & libc::POLLIN != 0 {
                let n = unsafe {
                    libc::read(self.fd.as_raw_fd(), into.as_mut_ptr().cast(), into.len())
                };
                if n > 0 {
                    return Ok(n as usize);
                }
                let e = io::Error::last_os_error();
                if n == 0 {
                    return Err(format!("{}: closed", self.path.display())); // a socket in tests; hidraw never reads 0
                }
                if !matches!(e.raw_os_error(), Some(libc::EAGAIN) | Some(libc::EINTR)) {
                    return Err(self.lost("read", e)); // EIO/ENODEV: unplugged; ENODEV after HIDIOCREVOKE
                }
            } else if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return Err(format!("{}: unplugged", self.path.display()));
            }
            if fds[2].revents != 0 {
                if let Some(w) = &self.watch {
                    drain_inotify(w.as_raw_fd());
                }
                self.recheck()?;
            }
            if woken {
                return Ok(0);
            }
        }
    }
}

/// What `freeseriesd headset-release` did.
#[derive(Debug, PartialEq)]
pub enum Release {
    /// This instance didn't own the headset (no owner file): nothing to give back.
    NotOwner,
    /// Exit 75: systemd restarts the daemon at once, which takes the headset again.
    Restarting,
    /// The owner file was there but the headset is gone.
    NoHeadset,
    Released(&'static str),
}

/// Run by systemd after the daemon stopped (`ExecStopPost`, `$EXIT_STATUS`): gives the dial and the
/// display back to the hardware if the daemon owned the headset and didn't do it itself (a crash).
pub fn release<N: Node>(
    node: &N,
    roots: &Roots,
    models: &'static [&'static Model],
    exit_status: Option<&str>,
) -> Result<Release, String> {
    if exit_status == Some("75") {
        return Ok(Release::Restarting);
    }
    let Some(file) = roots.owner_file.as_ref().filter(|f| f.exists()) else {
        return Ok(Release::NotOwner);
    };
    let found = scan(&roots.sys);
    let Some((model, at)) = pick(&found, models) else {
        let _ = std::fs::remove_file(file);
        return Ok(Release::NoHeadset);
    };
    let path = roots.dev.join(&at.name);
    let fd = node
        .open(&path, (at.vendor, at.product))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let release = model.oled.as_ref().map(|o| o.release);
    for command in model.dial_off.iter().copied().chain(release) {
        let mut message = vec![0u8; model.report_length];
        message[..command.len()].copy_from_slice(command);
        let n = unsafe { libc::write(fd.as_raw_fd(), message.as_ptr().cast(), message.len()) };
        if n != message.len() as isize {
            return Err(format!(
                "{}: write: {}",
                path.display(),
                io::Error::last_os_error()
            ));
        }
        std::thread::sleep(model.pace);
    }
    let _ = std::fs::remove_file(file);
    Ok(Release::Released(model.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel_header() {
        // Printed by a C program including <linux/hidraw.h> on this machine (experiments/ioctls.out).
        assert_eq!(HIDIOCGRAWINFO, 0x8008_4803);
        assert_eq!(HIDIOCGRDESCSIZE, 0x8004_4801);
        assert_eq!(HIDIOCGRDESC, 0x9004_4802);
        assert_eq!(hidiocsfeature(64), 0xC040_4806);
        assert_eq!(hidiocsfeature(1024), 0xC400_4806);
    }

    #[test]
    fn hid_ids() {
        assert_eq!(
            parse_hid_id("DRIVER=hid-generic\nHID_ID=0003:00001038:000012E0\nHID_NAME=x\n"),
            Some((3, 0x1038, 0x12E0))
        );
        assert_eq!(
            parse_hid_id("HID_ID=0018:00002808:00000204"),
            Some((0x18, 0x2808, 0x0204))
        );
        assert_eq!(
            parse_hid_id("HID_ID=0003:00011038:000012E0"),
            None,
            "not a 16-bit vendor"
        );
        assert_eq!(parse_hid_id("HID_NAME=x"), None);
    }
}
