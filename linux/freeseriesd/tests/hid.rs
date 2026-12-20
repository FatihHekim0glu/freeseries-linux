//! WP13 acceptance tests that need no hardware and no root (plan §17.2, §18 WP13).
#![cfg(target_os = "linux")]
#[path = "support/hid.rs"]
mod support;

use freeseries::headset::{Headset, HidLink, HidTransport, State};
use freeseries::headsets::ALL;
use freeseriesd::hid::{self, Access, Hidraw, Release};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use support::*;

const ON: Station = Station {
    battery: 6,
    mic_muted: true,
    power: 0x08,
};

fn started(
    fixture: &Fixture,
    node: &MockNode,
) -> (Headset, mpsc::Receiver<State>, mpsc::Receiver<Access>) {
    started_tid(fixture, node).0
}

/// Also the id of its watcher thread.
fn started_tid(
    fixture: &Fixture,
    node: &MockNode,
) -> (
    (Headset, mpsc::Receiver<State>, mpsc::Receiver<Access>),
    u32,
) {
    let (changed, changes) = mpsc::channel();
    let (access_tx, access) = mpsc::channel();
    let transport = Hidraw::with_node(
        node.clone(),
        fixture.roots.clone(),
        Some(Box::new(move |a: Access| {
            let _ = access_tx.send(a);
        })),
    )
    .unwrap();
    with_new_thread("headset", move || {
        (
            Headset::start(transport, &ALL, move |s| drop(changed.send(s.clone()))),
            changes,
            access,
        )
    })
}

fn writes(received: &[(Instant, Rx)]) -> Vec<Vec<u8>> {
    received
        .iter()
        .filter_map(|(_, r)| {
            if let Rx::Write(m) = r {
                Some(m.clone())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn sysfs_fixture_scan_and_pick() {
    let f = Fixture::new("scan");
    f.add("hidraw2", 3, NOVA, Some(3));
    f.add("hidraw3", 3, NOVA, Some(4));
    f.add("hidraw5", 3, (0x046D, 0xC52B), Some(2));
    f.add("hidraw0", 0x18, (0x2808, 0x0204), None);
    f.add("hidraw11", 5, NOVA, None); // Bluetooth: same ids, not the station
    let found = hid::scan(&f.roots.sys);
    let names: Vec<_> = found
        .iter()
        .map(|x| (x.name.as_str(), x.bus, x.vendor, x.product, x.interface))
        .collect();
    assert_eq!(
        names,
        [
            ("hidraw0", 0x18, 0x2808, 0x0204, None),
            ("hidraw2", 3, 0x1038, 0x12E0, Some(3)),
            ("hidraw3", 3, 0x1038, 0x12E0, Some(4)),
            ("hidraw5", 3, 0x046D, 0xC52B, Some(2)),
            ("hidraw11", 5, 0x1038, 0x12E0, None)
        ]
    );
    let (model, node) = hid::pick(&found, &ALL).expect("the station");
    assert_eq!(
        (model.name, node.name.as_str()),
        ("Arctis Nova Pro Wireless", "hidraw3")
    );
    // Interface 4 missing: nothing, not "some other interface of it".
    assert!(
        hid::pick(
            &found
                .iter()
                .filter(|x| x.name != "hidraw3")
                .cloned()
                .collect::<Vec<_>>(),
            &ALL
        )
        .is_none()
    );
}

#[test]
fn the_real_sysfs_is_read_without_harm() {
    let found = hid::scan(std::path::Path::new("/sys"));
    eprintln!("live /sys: {found:?}");
    // Reads only. With a base station attached (WP13's live check) it must be its interface-4 node.
    if let Some((model, node)) = hid::pick(&found, &ALL) {
        eprintln!("live: {} on {}", model.name, node.name);
        assert_eq!((node.bus, node.interface), (3, Some(4)));
    }
}

#[test]
fn socketpair_framing_one_report_per_read() {
    let f = Fixture::new("framing");
    let node = MockNode::default();
    f.add("hidraw3", 3, NOVA, Some(4));
    let device = node.plug(&f.node("hidraw3", 0o600), NOVA);
    let mut transport = Hidraw::with_node(node.clone(), f.roots.clone(), None).unwrap();
    let (model, mut link) = transport.open(&ALL).expect("opens");
    assert_eq!(link.access(), Access::Owner);

    // Output report: report id in byte 0, the model's 64 bytes.
    let mut message = vec![0u8; model.report_length];
    message[..2].copy_from_slice(model.status_request);
    link.write(&message).unwrap();
    assert_eq!(
        device.recv(Duration::from_secs(1)),
        Some(Rx::Write(message))
    );
    // Feature report: 1024 bytes through set_feature, never through write().
    let frames = freeseries::headset::frames(model.oled.as_ref().unwrap(), &[true; 128 * 64]);
    let report = &frames[0];
    assert_eq!(report.len(), 1024);
    link.feature(report).unwrap();
    let Some(Rx::Feature(got)) = device.recv(Duration::from_secs(1)) else {
        panic!("no feature report")
    };
    assert_eq!(
        (got.len(), &got[..6]),
        (1024, &[0x06, 0x93, 0, 0, 64, 64][..])
    );

    // Two reports back to back come out as two reads.
    device.send(&DIAL_EVENTS[0]);
    device.send(&DIAL_EVENTS[2]);
    let mut buf = [0u8; 1024];
    assert_eq!(link.read(&mut buf, Duration::from_secs(1)), Ok(64));
    assert_eq!(buf[..4], DIAL_EVENTS[0][..4]);
    assert_eq!(link.read(&mut buf, Duration::from_secs(1)), Ok(64));
    assert_eq!(buf[..4], DIAL_EVENTS[2][..4]);

    // Nothing: the full timeout. The interrupter: at once.
    let t = Instant::now();
    assert_eq!(link.read(&mut buf, Duration::from_millis(150)), Ok(0));
    let waited = t.elapsed();
    assert!(
        waited >= Duration::from_millis(150) && waited < Duration::from_millis(400),
        "{waited:?}"
    ); // loose: other agents load this machine
    {
        let wake = transport.interrupter().unwrap();
        let t = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            wake();
        });
        assert_eq!(link.read(&mut buf, Duration::from_secs(5)), Ok(0));
        let woke = t.elapsed();
        eprintln!("interrupted read returned after {woke:?} (signal at 50 ms)");
        assert!(
            woke < Duration::from_secs(1),
            "the 5 s wait must end at the signal: {woke:?}"
        ); // latency itself: examples/measure.rs
    }

    // The other end goes away: an error, which ends the conversation.
    drop(device);
    assert!(link.read(&mut buf, Duration::from_secs(1)).is_err());
}

#[test]
fn a_whole_session_battery_mute_volume_dial_settings_display() {
    let f = Fixture::new("session");
    let node = MockNode::default();
    f.add("hidraw3", 3, NOVA, Some(4));
    let sim = Sim::start(node.plug(&f.node("hidraw3", 0o600), NOVA), ON);
    let (headset, changes, access) = started(&f, &node);

    let s = wait_for(&changes, "status", Duration::from_secs(3), |s| {
        s.online.is_some()
    });
    assert_eq!(
        (s.model, s.online, s.battery, s.mic_muted),
        (
            Some("Arctis Nova Pro Wireless"),
            Some(true),
            Some(0.75),
            Some(true)
        )
    );
    assert_eq!(
        access.recv_timeout(Duration::from_secs(1)),
        Ok(Access::Owner)
    );
    assert!(
        f.roots.owner_file.as_ref().unwrap().exists(),
        "owner file while we drive it"
    );

    // The station's own reports (documented by ggoled): volume knob, battery, headset coming back.
    sim.ctl.send(Ctl::Say(vec![0x07, 0x25, 0x1C])).unwrap();
    wait_for(&changes, "volume", Duration::from_secs(1), |s| {
        s.volume == Some(0.5)
    });
    sim.ctl.send(Ctl::Say(vec![0x07, 0xB7, 0x08])).unwrap();
    wait_for(&changes, "battery event", Duration::from_secs(1), |s| {
        s.battery == Some(1.0)
    });
    // Switched off, unmuted: seen at the next status question (every 2 s).
    sim.ctl
        .send(Ctl::Set(Station {
            battery: 8,
            mic_muted: false,
            power: 0x01,
        }))
        .unwrap();
    wait_for(&changes, "offline", Duration::from_secs(3), |s| {
        s.online == Some(false) && s.mic_muted == Some(false)
    });
    sim.ctl
        .send(Ctl::Say(vec![0x07, 0xB5, 0, 0, 0x08]))
        .unwrap();
    wait_for(&changes, "online event", Duration::from_secs(1), |s| {
        s.online == Some(true)
    });

    // Dial: "Sonar is here" then ChatMix, then the captured events.
    headset.set_dial(true);
    wait_for(&changes, "dial", Duration::from_secs(2), |s| {
        s.dial == Some((1.0, 0.83))
    });
    headset.set("sidetone", 2).unwrap();
    headset.set("anc", 9).unwrap(); // clamped to 2
    let mut pixels = vec![false; 128 * 64];
    (pixels[0], pixels[127], pixels[64 * 128 - 1]) = (true, true, true);
    headset.draw(&pixels).unwrap();
    headset.release_display().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let started = Instant::now();
    headset.stop();
    let stop_took = started.elapsed();
    std::thread::sleep(Duration::from_millis(100));

    let got = sim.received();
    let w = writes(&got);
    assert!(
        w.iter().all(|m| m.len() == 64),
        "every output report is the station's 64 bytes"
    );
    let short: Vec<&[u8]> = w
        .iter()
        .map(|m| &m[..3])
        .filter(|m| m[..2] != [0x06, 0xB0])
        .collect();
    assert_eq!(
        short,
        [
            &[0x06, 0x8D, 1][..],
            &[0x06, 0x49, 1],
            &[0x06, 0x39, 2],
            &[0x06, 0xBD, 2],
            &[0x06, 0x95, 0],
            &[0x06, 0x49, 0],
            &[0x06, 0x8D, 0],
            &[0x06, 0x95, 0]
        ]
    );
    let features: Vec<&Vec<u8>> = got
        .iter()
        .filter_map(|(_, r)| {
            if let Rx::Feature(m) = r {
                Some(m)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(features.len(), 2);
    assert_eq!(
        features[0][..7],
        [0x06, 0x93, 0, 0, 64, 64, 0b0000_0001],
        "top left pixel: column 0, bit 0"
    );
    assert_eq!(features[1][..6], [0x06, 0x93, 64, 0, 64, 64]);
    assert_eq!(
        features[1][6 + (63 * 64) / 8],
        0b0000_0001,
        "top right: last column of the second strip, row 0"
    );
    assert_eq!(
        features[1][6 + (63 * 64 + 63) / 8],
        0b1000_0000,
        "bottom right: same column, row 63"
    );
    assert!(
        !f.roots.owner_file.as_ref().unwrap().exists(),
        "released on stop"
    );
    eprintln!("stop (dial off + display release, 3 x 50 ms pace) took {stop_took:?}");
}

#[test]
fn hotplug_waits_for_the_uaccess_permission() {
    let f = Fixture::new("hotplug");
    let node = MockNode::default();
    let ((headset, changes, access), watcher) = started_tid(&f, &node);
    std::thread::sleep(Duration::from_millis(200));
    let before = switches_of(watcher).expect("the watcher thread");
    std::thread::sleep(Duration::from_secs(3));
    let after = switches_of(watcher).unwrap();
    eprintln!(
        "absent, 3 s: {} voluntary / {} involuntary switches",
        after.0 - before.0,
        after.1 - before.1
    );
    assert_eq!(
        after.0 - before.0,
        0,
        "no wakeups while nothing is plugged in"
    );

    // The kernel: sysfs first, then the node, root-only. Seen, not openable: waits.
    f.add("hidraw3", 3, NOVA, Some(4));
    let sim = Sim::start(node.plug(&f.node("hidraw3", 0o000), NOVA), ON);
    assert_eq!(
        access.recv_timeout(Duration::from_secs(3)),
        Ok(Access::NoPermission)
    );
    // The watcher tells us before it goes back into poll(), and going to sleep is the voluntary
    // switch that gets counted: let it get there first (as for the absent count above).
    std::thread::sleep(Duration::from_millis(200));
    let before = switches_of(watcher).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let after = switches_of(watcher).unwrap();
    assert_eq!(
        after.0 - before.0,
        0,
        "no wakeups while waiting for the ACL"
    );
    let _ = after;
    // udev's ACL arrives: IN_ATTRIB.
    let granted = Instant::now();
    f.chmod("hidraw3", 0o600);
    wait_for(&changes, "online", Duration::from_secs(3), |s| {
        s.online == Some(true)
    });
    eprintln!(
        "permission granted -> first status decoded: {:?}",
        granted.elapsed()
    );
    assert_eq!(
        access.recv_timeout(Duration::from_secs(1)),
        Ok(Access::Owner)
    );

    // Unplugged: the node and sysfs go, the fd errors.
    f.unplug("hidraw3");
    let pulled = Instant::now();
    sim.unplug();
    wait_for(&changes, "gone", Duration::from_secs(2), |s| {
        s.model.is_none()
    });
    eprintln!("unplug -> state cleared: {:?}", pulled.elapsed());
    assert_eq!(
        access.recv_timeout(Duration::from_secs(1)),
        Ok(Access::Absent)
    );

    // Back, as another node, already accessible (ASM's MODE=0666 or a fast ACL).
    f.add("hidraw4", 3, NOVA, Some(4));
    let _sim = Sim::start(node.plug(&f.node("hidraw4", 0o600), NOVA), ON);
    wait_for(&changes, "online again", Duration::from_secs(3), |s| {
        s.online == Some(true)
    });
    headset.stop();
}

#[test]
fn read_only_while_another_program_holds_the_node() {
    let f = Fixture::new("coexist");
    let node = MockNode::default();
    f.add("hidraw3", 3, NOVA, Some(4));
    let path = f.node("hidraw3", 0o600);
    let sim = Sim::start(node.plug(&path, NOVA), ON);
    // "Arctis Sound Manager": another process with the node open.
    let mut holder = std::process::Command::new("sleep")
        .arg("60")
        .stdin(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap(),
        )
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let (headset, changes, access) = started(&f, &node);

    let s = wait_for(&changes, "status", Duration::from_secs(3), |s| {
        s.online.is_some()
    });
    assert_eq!(
        (s.online, s.battery, s.mic_muted),
        (Some(true), Some(0.75), Some(true)),
        "battery, mute and presence still work"
    );
    assert_eq!(
        access.recv_timeout(Duration::from_secs(1)),
        Ok(Access::ReadOnly)
    );
    assert!(!f.roots.owner_file.as_ref().unwrap().exists());
    headset.set_dial(true);
    headset.set("sidetone", 1).unwrap();
    headset.draw(&vec![true; 128 * 64]).unwrap();
    headset.release_display().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let got = sim.received();
    assert!(
        got.iter()
            .all(|(_, r)| matches!(r, Rx::Write(m) if m[..2] == [0x06, 0xB0])),
        "only status questions: {:?}",
        writes(&got)
            .iter()
            .map(|m| m[..3].to_vec())
            .collect::<Vec<_>>()
    );

    // The other program lets go (take over, or it quit): ours, without reopening.
    holder.kill().unwrap();
    let freed = Instant::now();
    holder.wait().unwrap();
    assert_eq!(
        access.recv_timeout(Duration::from_secs(2)),
        Ok(Access::Owner)
    );
    eprintln!("holder exit -> owner: {:?}", freed.elapsed());
    assert!(f.roots.owner_file.as_ref().unwrap().exists());
    // What was asked while read-only goes out now, latest of each kind, in the order asked:
    // "Sonar is here", ChatMix, sidetone, display release. Frames (feature reports) are not held.
    wait_for(
        &changes,
        "the dial, taken over at once",
        Duration::from_secs(2),
        |s| s.dial == Some((1.0, 0.83)),
    );
    eprintln!(
        "holder exit -> all dial events decoded: {:?}",
        freed.elapsed()
    );
    let sent: Vec<Vec<u8>> = writes(&sim.received())
        .iter()
        .map(|m| m[..3].to_vec())
        .filter(|m| m[..2] != [0x06, 0xB0])
        .collect();
    assert_eq!(
        sent,
        [
            vec![0x06, 0x8D, 1],
            vec![0x06, 0x49, 1],
            vec![0x06, 0x39, 1],
            vec![0x06, 0x95, 0]
        ]
    );
    headset.set("sidetone", 2).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        writes(&sim.received())
            .iter()
            .any(|m| m[..3] == [0x06, 0x39, 2]),
        "settings go out once owner"
    );
    headset.stop();
}

#[test]
fn a_read_only_listener_does_not_count_as_a_holder() {
    let f = Fixture::new("listener");
    let node = MockNode::default();
    f.add("hidraw3", 3, NOVA, Some(4));
    let path = f.node("hidraw3", 0o600);
    let _sim = Sim::start(node.plug(&path, NOVA), ON);
    // A probe or the dev instance: open O_RDONLY, as `sleep 60 < node` does.
    let mut listener = std::process::Command::new("sleep")
        .arg("60")
        .stdin(std::fs::File::open(&path).unwrap())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        hid::holders(&f.roots.proc, &path).is_empty(),
        "an O_RDONLY descriptor is not a writer"
    );
    let mut writer = std::process::Command::new("sleep")
        .arg("60")
        .stdin(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap(),
        )
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(hid::holders(&f.roots.proc, &path), [writer.id()]);
    listener.kill().unwrap();
    writer.kill().unwrap();
    listener.wait().unwrap();
    writer.wait().unwrap();
}

#[test]
fn monitor_mode_writes_nothing_and_never_owns() {
    let f = Fixture::new("monitor");
    let node = MockNode::default();
    f.add("hidraw3", 3, NOVA, Some(4));
    let sim = Sim::start(node.plug(&f.node("hidraw3", 0o600), NOVA), ON);
    let (changed, changes) = mpsc::channel();
    let (access_tx, access) = mpsc::channel();
    let transport = Hidraw::with_node(
        node.clone(),
        f.roots.clone(),
        Some(Box::new(move |a: Access| {
            let _ = access_tx.send(a);
        })),
    )
    .unwrap()
    .monitor_only();
    let (headset, _) = with_new_thread("headset", move || {
        Headset::start(transport, &ALL, move |s| drop(changed.send(s.clone())))
    });
    assert_eq!(
        access.recv_timeout(Duration::from_secs(3)),
        Ok(Access::Monitor)
    );
    // Nothing asks for the status, so the model is unknown until the station says something by itself.
    sim.ctl.send(Ctl::Say(vec![0x07, 0x25, 0x1C])).unwrap();
    let s = wait_for(&changes, "volume", Duration::from_secs(2), |s| {
        s.volume == Some(0.5)
    });
    assert_eq!(s.dial, None);
    headset.set_dial(true);
    // Whether the commands are accepted depends on the model being known; either way nothing is written.
    let _ = headset.set("sidetone", 1);
    let _ = headset.draw(&vec![true; 128 * 64]);
    std::thread::sleep(Duration::from_millis(600));
    assert!(
        sim.received().is_empty(),
        "the dev instance sends nothing: {:?}",
        writes(&sim.received())
    );
    assert!(!f.roots.owner_file.as_ref().unwrap().exists());
    drop(changes);
    headset.stop();
}

/// The dev instance holds the node `O_RDONLY` (`DevNodeRo`), in another process: an owner next to it
/// stays the owner, and an owner next to a read-write holder (Arctis Sound Manager) is read-only.
#[test]
fn an_owner_next_to_a_read_only_listener_stays_owner() {
    let f = Fixture::new("owner-next-to-listener");
    let node = MockNode::default();
    f.add("hidraw3", 3, NOVA, Some(4));
    let path = f.node("hidraw3", 0o600);
    let mut listener = std::process::Command::new("sleep")
        .arg("60")
        .stdin(std::fs::File::open(&path).unwrap())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let _sim = Sim::start(node.plug(&path, NOVA), ON);
    let mut owner = Hidraw::with_node(node.clone(), f.roots.clone(), None).unwrap();
    let (_, link) = owner.open(&ALL).expect("opens");
    assert_eq!(
        link.access(),
        Access::Owner,
        "holders: {:?}",
        hid::holders(&f.roots.proc, &path)
    );
    drop(link);
    let mut writer = std::process::Command::new("sleep")
        .arg("60")
        .stdin(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .unwrap(),
        )
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let _sim = Sim::start(node.plug(&path, NOVA), ON);
    std::thread::sleep(Duration::from_secs(2)); // REOPEN
    let (_, link) = owner.open(&ALL).expect("opens");
    assert_eq!(link.access(), Access::ReadOnly);
    listener.kill().unwrap();
    writer.kill().unwrap();
    listener.wait().unwrap();
    writer.wait().unwrap();
}

#[test]
fn headset_release_only_when_owner_and_not_restarting() {
    let f = Fixture::new("release");
    let node = MockNode::default();
    f.add("hidraw3", 3, NOVA, Some(4));
    let path = f.node("hidraw3", 0o600);
    let owner = f.roots.owner_file.clone().unwrap();

    assert_eq!(
        hid::release(&node, &f.roots, &ALL, None),
        Ok(Release::NotOwner)
    );
    std::fs::create_dir_all(owner.parent().unwrap()).unwrap();
    std::fs::write(&owner, path.to_str().unwrap()).unwrap();
    assert_eq!(
        hid::release(&node, &f.roots, &ALL, Some("75")),
        Ok(Release::Restarting)
    );
    assert!(owner.exists(), "kept for the restarted daemon");

    let sim = Sim::start(node.plug(&path, NOVA), ON);
    assert_eq!(
        hid::release(&node, &f.roots, &ALL, Some("SEGV")),
        Ok(Release::Released("Arctis Nova Pro Wireless"))
    );
    std::thread::sleep(Duration::from_millis(100));
    let w = writes(&sim.received());
    assert_eq!(
        w.iter().map(|m| m[..3].to_vec()).collect::<Vec<_>>(),
        [
            vec![0x06, 0x49, 0],
            vec![0x06, 0x8D, 0],
            vec![0x06, 0x95, 0]
        ]
    );
    assert!(!owner.exists());
}

/// A node that opens but fails every write at once: a station that stalls output reports, or the
/// wrong interface. Each link ends at its first write. It must not be reopened (and /proc scanned)
/// in a tight loop.
#[derive(Clone, Default)]
struct StallingNode(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl hid::Node for StallingNode {
    fn open(
        &self,
        path: &std::path::Path,
        _usb: (u16, u16),
    ) -> std::io::Result<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        drop(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)?,
        );
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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
        unsafe { libc::close(fds[1]) }; // nobody at the other end: every write fails (EPIPE)
        Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fds[0]) })
    }
    fn set_feature(&self, _: std::os::fd::BorrowedFd, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::ErrorKind::BrokenPipe.into())
    }
}

#[test]
fn a_station_that_fails_every_write_is_not_reopened_in_a_loop() {
    let f = Fixture::new("stall");
    f.add("hidraw3", 3, NOVA, Some(4));
    f.node("hidraw3", 0o600);
    let node = StallingNode::default();
    let transport = Hidraw::with_node(node.clone(), f.roots.clone(), None).unwrap();
    let (headset, watcher) =
        with_new_thread("headset", move || Headset::start(transport, &ALL, |_| {}));
    std::thread::sleep(Duration::from_millis(100));
    let before = switches_of(watcher).unwrap();
    std::thread::sleep(Duration::from_secs(3));
    let after = switches_of(watcher).unwrap();
    let opens = node.0.load(std::sync::atomic::Ordering::Relaxed);
    eprintln!(
        "3.1 s, a station that fails every write: {opens} opens; {} voluntary switches in the last 3 s",
        after.0 - before.0
    );
    assert!(opens <= 3, "{opens} opens in 3.1 s: reopened in a loop");
    let t = Instant::now();
    headset.stop();
    eprintln!("stop during the back-off: {:?}", t.elapsed());
    assert!(
        t.elapsed() < Duration::from_millis(100),
        "stop during the back-off took {:?}",
        t.elapsed()
    );
}
