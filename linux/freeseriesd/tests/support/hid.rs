//! Test doubles for `hid.rs` with no device and no root:
//! - `Fixture`: a sysfs tree laid out like the real one (symlinks included) and a `dev` directory
//!   whose files carry real permissions, so EACCES, inotify `IN_CREATE`/`IN_ATTRIB`/`IN_DELETE`,
//!   `/proc/PID/fd` holders and the node watch all come from the kernel;
//! - `MockNode`: opens the fixture file (for its permission), then hands out one end of a
//!   SOCK_SEQPACKET socketpair (one datagram = one report, like hidraw), plus a second pair that
//!   carries feature reports, so the test sees which path a report took;
//! - `Sim`: a base station on the other end, answering with the byte sequences documented and
//!   captured in `headsets/arctis_nova_pro_wireless.rs`.
#![allow(dead_code)]

use freeseriesd::hid::{Node, Roots};
use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

pub const NOVA: (u16, u16) = (0x1038, 0x12E0);

pub struct Fixture {
    pub root: PathBuf,
    pub roots: Roots,
}

static FIXTURES: AtomicUsize = AtomicUsize::new(0);

impl Fixture {
    pub fn new(tag: &str) -> Fixture {
        let base = std::env::var_os("FIXTURE_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_TARGET_TMPDIR")));
        let root = base.join(format!(
            "hid-{tag}-{}-{}",
            std::process::id(),
            FIXTURES.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["sys/class/hidraw", "sys/devices", "dev", "run"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let roots = Roots {
            sys: root.join("sys"),
            dev: root.join("dev"),
            proc: "/proc".into(),
            owner_file: Some(root.join("run/freeseries/headset-owner")),
        };
        Fixture { root, roots }
    }

    /// The sysfs side of a hidraw node: what the kernel creates before the /dev node.
    pub fn add(&self, name: &str, bus: u16, (vendor, product): (u16, u16), interface: Option<u8>) {
        let n: u32 = name.trim_start_matches("hidraw").parse().unwrap();
        let parent = match interface {
            Some(i) => format!("devices/pci0000:00/0000:00:14.0/usb1/1-2/1-2:1.{i}"),
            None => format!("devices/platform/i2c-{n}"),
        };
        let hid = format!(
            "{parent}/{bus:04X}:{vendor:04X}:{product:04X}.{:04X}",
            n + 1
        );
        let sys = &self.roots.sys;
        std::fs::create_dir_all(sys.join(&hid).join("hidraw").join(name)).unwrap();
        if let Some(i) = interface {
            std::fs::write(
                sys.join(&parent).join("bInterfaceNumber"),
                format!("{i:02x}\n"),
            )
            .unwrap();
        }
        let uevent = format!(
            "DRIVER=hid-generic\nHID_ID={bus:04X}:{vendor:08X}:{product:08X}\nHID_NAME=Fixture {name}\nHID_PHYS=usb-0000:00:14.0-2/input{}\nHID_UNIQ=\nMODALIAS=hid:b{bus:04X}g0001v{vendor:08X}p{product:08X}\n",
            interface.unwrap_or(0)
        );
        std::fs::write(sys.join(&hid).join("uevent"), uevent).unwrap();
        let hid_dir = hid.rsplit('/').next().unwrap().to_string();
        std::os::unix::fs::symlink(
            format!("../../../{hid_dir}"),
            sys.join(&hid).join("hidraw").join(name).join("device"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            format!("../../{hid}/hidraw/{name}"),
            sys.join("class/hidraw").join(name),
        )
        .unwrap();
    }

    /// The /dev node, created with its mode in one step as devtmpfs does (0600 root:root there).
    pub fn node(&self, name: &str, mode: u32) -> PathBuf {
        let path = self.roots.dev.join(name);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&path)
            .unwrap();
        // Past the umask, only if it took bits: an extra chmod is an extra IN_ATTRIB, which could
        // reach the watcher after it reported NoPermission (a flaky "no wakeups while waiting").
        if std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777 != mode {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        path
    }

    /// What udev's uaccess ACL (or ASM's MODE) does to the node: an IN_ATTRIB.
    pub fn chmod(&self, name: &str, mode: u32) {
        std::fs::set_permissions(
            self.roots.dev.join(name),
            std::fs::Permissions::from_mode(mode),
        )
        .unwrap();
    }

    pub fn unplug(&self, name: &str) {
        let _ = std::fs::remove_file(self.roots.dev.join(name));
        let link = self.roots.sys.join("class/hidraw").join(name);
        let _ = std::fs::remove_file(link);
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn seqpacket() -> (OwnedFd, OwnedFd) {
    let mut fds = [0; 2];
    assert_eq!(
        unsafe {
            libc::socketpair(
                libc::AF_UNIX,
                libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC,
                0,
                fds.as_mut_ptr(),
            )
        },
        0
    );
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn ino(fd: RawFd) -> u64 {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    unsafe { libc::fstat(fd, &mut st) };
    st.st_ino
}

struct Plug {
    usb: (u16, u16),
    data: Option<OwnedFd>,
    feature: OwnedFd,
}

#[derive(Default)]
struct Inner {
    plugs: HashMap<PathBuf, Plug>,
    features: HashMap<u64, OwnedFd>,
}

/// `hid::Node` over socketpairs.
#[derive(Clone, Default)]
pub struct MockNode(Arc<Mutex<Inner>>);

impl MockNode {
    /// A device behind `path`: the test keeps the returned end.
    pub fn plug(&self, path: &Path, usb: (u16, u16)) -> Device {
        let (ours, theirs) = seqpacket();
        let (feature_ours, feature_theirs) = seqpacket();
        unsafe { libc::fcntl(ours.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        self.0.lock().unwrap().plugs.insert(
            path.to_path_buf(),
            Plug {
                usb,
                data: Some(ours),
                feature: feature_ours,
            },
        );
        Device {
            data: theirs,
            feature: feature_theirs,
        }
    }
}

impl Node for MockNode {
    fn open(&self, path: &Path, usb: (u16, u16)) -> io::Result<OwnedFd> {
        // The fixture file's mode decides, as the device node's would.
        drop(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)?,
        );
        let mut inner = self.0.lock().unwrap();
        let plug = inner.plugs.get_mut(path).ok_or(io::ErrorKind::NotFound)?;
        if plug.usb != usb {
            return Err(io::ErrorKind::NotFound.into());
        }
        let data = plug.data.take().ok_or(io::ErrorKind::ResourceBusy)?;
        let feature = plug.feature.try_clone()?;
        inner.features.insert(ino(data.as_raw_fd()), feature);
        Ok(data)
    }
    fn set_feature(&self, fd: BorrowedFd, report: &[u8]) -> io::Result<()> {
        let inner = self.0.lock().unwrap();
        let feature = inner
            .features
            .get(&ino(fd.as_raw_fd()))
            .ok_or(io::ErrorKind::NotFound)?;
        let n = unsafe { libc::send(feature.as_raw_fd(), report.as_ptr().cast(), report.len(), 0) };
        if n == report.len() as isize {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Rx {
    Write(Vec<u8>),
    Feature(Vec<u8>),
}

/// The device's ends.
pub struct Device {
    data: OwnedFd,
    feature: OwnedFd,
}

impl Device {
    pub fn recv(&self, timeout: Duration) -> Option<Rx> {
        let mut fds = [
            libc::pollfd {
                fd: self.data.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.feature.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout.as_millis() as i32) } <= 0 {
            return None;
        }
        let mut buf = vec![0u8; 4096];
        for (i, fd) in [(0, &self.data), (1, &self.feature)] {
            if fds[i].revents & libc::POLLIN != 0 {
                let n =
                    unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
                if n <= 0 {
                    return None;
                }
                buf.truncate(n as usize);
                return Some(if i == 0 {
                    Rx::Write(buf)
                } else {
                    Rx::Feature(buf)
                });
            }
        }
        None
    }
    /// An input report, padded to the station's 64 bytes, report id in byte 0.
    pub fn send(&self, report: &[u8]) {
        let mut message = [0u8; 64];
        message[..report.len()].copy_from_slice(report);
        let n = unsafe { libc::send(self.data.as_raw_fd(), message.as_ptr().cast(), 64, 0) };
        assert_eq!(n, 64);
    }
}

/// The base station's state as its status reply (06 b0) reports it.
#[derive(Clone, Copy, Debug)]
pub struct Station {
    /// 0..8
    pub battery: u8,
    pub mic_muted: bool,
    /// Byte 15: 01 headset off, 02 charging by cable, 08 on.
    pub power: u8,
}

pub enum Ctl {
    Set(Station),
    /// Something the station says by itself.
    Say(Vec<u8>),
}

/// The station on a thread of the test. Everything it receives comes out of `log` with a time.
pub struct Sim {
    pub log: mpsc::Receiver<(Instant, Rx)>,
    pub ctl: mpsc::Sender<Ctl>,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// Captured turning the dial towards chat, back to the middle, then towards game (model tests).
pub const DIAL_EVENTS: [[u8; 6]; 3] = [
    [0x07, 0x45, 0x5B, 0x64, 0, 0],
    [0x07, 0x45, 0x64, 0x64, 0, 0],
    [0x07, 0x45, 0x64, 0x53, 0, 0],
];

impl Sim {
    pub fn start(device: Device, mut station: Station) -> Sim {
        let (log_tx, log) = mpsc::channel();
        let (ctl, ctl_rx) = mpsc::channel::<Ctl>();
        let worker = std::thread::spawn(move || {
            let mut sonar = false;
            loop {
                loop {
                    match ctl_rx.try_recv() {
                        Ok(Ctl::Set(s)) => station = s,
                        Ok(Ctl::Say(bytes)) => device.send(&bytes),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return, // unplugged: the ends close
                    }
                }
                let Some(rx) = device.recv(Duration::from_millis(20)) else {
                    continue;
                };
                let _ = log_tx.send((Instant::now(), rx.clone()));
                let Rx::Write(m) = rx else { continue };
                match (m[0], m[1]) {
                    (0x06, 0xB0) => {
                        // The reply captured from a real station (headset off, full battery in the slot), with our state in it.
                        let mut reply = [
                            0x06, 0xB0, 0, 0, 1, 0, 0x00, 0x08, 4, 0, 0, 0x0A, 5, 0, 0x04, 0x01,
                        ];
                        (reply[6], reply[9], reply[15]) =
                            (station.battery, station.mic_muted as u8, station.power);
                        device.send(&reply);
                    }
                    (0x06, 0x8D) => sonar = m[2] == 1,
                    // Software ChatMix on while "Sonar is here": the dial talks.
                    (0x06, 0x49) if sonar && m[2] == 1 => {
                        for event in DIAL_EVENTS {
                            device.send(&event);
                        }
                    }
                    _ => {}
                }
            }
        });
        Sim {
            log,
            ctl,
            worker: Some(worker),
        }
    }

    /// Everything received so far.
    pub fn received(&self) -> Vec<(Instant, Rx)> {
        self.log.try_iter().collect()
    }

    /// Pulls the plug: the station's ends close.
    pub fn unplug(mut self) {
        let (ctl, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.ctl, ctl));
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// The ids of this process's threads called `name`.
pub fn threads(name: &str) -> Vec<u32> {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter(|t| std::fs::read_to_string(t.path().join("comm")).is_ok_and(|c| c.trim() == name))
        .filter_map(|t| t.file_name().to_str()?.parse().ok())
        .collect()
}

/// (voluntary, involuntary) context switches of thread `tid` of this process.
pub fn switches_of(tid: u32) -> Option<(u64, u64)> {
    let status = std::fs::read_to_string(format!("/proc/self/task/{tid}/status")).ok()?;
    let field = |key: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.trim().parse().ok())
    };
    Some((
        field("voluntary_ctxt_switches:")?,
        field("nonvoluntary_ctxt_switches:")?,
    ))
}

/// The same for the only thread called `name` (the measure example has one watcher).
pub fn switches(name: &str) -> Option<(u64, u64)> {
    switches_of(*threads(name).first()?)
}

/// Runs `start` and returns what it made plus the id of the one new thread called `name`.
/// Tests run in parallel, each with its own watcher: one start at a time tells them apart.
pub fn with_new_thread<T>(name: &str, start: impl FnOnce() -> T) -> (T, u32) {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let before = threads(name);
    let made = start();
    for _ in 0..200 {
        if let Some(&tid) = threads(name).iter().find(|t| !before.contains(t)) {
            return (made, tid);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("no new thread called {name}");
}

/// Waits for a state that passes `ok`.
pub fn wait_for<T: Clone>(
    changes: &mpsc::Receiver<T>,
    what: &str,
    within: Duration,
    ok: impl Fn(&T) -> bool,
) -> T {
    let until = Instant::now() + within;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match changes.recv_timeout(left) {
            Ok(s) if ok(&s) => return s,
            Ok(_) => continue,
            Err(_) => panic!("never saw: {what}"),
        }
    }
}
