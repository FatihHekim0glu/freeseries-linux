//! owned by WP14: Arctis Sound Manager coexistence: who drives the headset (`asm_status`, `asm_takeover`, `asm_giveback`).
//!
//! Plan §12. arctis-sound-manager (ASM) is a separate program that drives the same headset, moves streams
//! and changes defaults. FreeSeries never touches its files, packages or configs; it only knows whether it
//! is there, and, when the user asks, stops its user units and later starts exactly those again.
//!
//! * **Detection** (`asm_status`): processes whose name or command line is one of ASM's programs (read from
//!   `/proc`), plus ASM's user units and their state from the systemd user manager. The headset side reads
//!   hidraw holders itself (WP13) and goes read-only on its own; this is what the window shows.
//! * **Take over** (`asm_takeover`, an explicit user action, recorded): `StopUnit` for whichever of
//!   `arctis-manager`, `arctis-video-router` and `arctis-stream-guard` run, `DisableUnitFiles` for the
//!   enabled ones, `Reload`. `filter-chain` (the HeSuVi virtual surround) keeps running unless
//!   `surround: true`. The exact lists are written to `<state dir>/asm-takeover.json` before anything
//!   changes, so a crash half-way still knows what to give back.
//! * **Give back** (`asm_giveback`): the headset is released first (dial off, OLED released: the hooks
//!   registered with `on_giveback`), then `EnableUnitFiles`, `Reload` and `StartUnit` for exactly the
//!   recorded units. The record is removed once all of that worked.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::daemon::{Daemon, cx};
use crate::dbus::systemd::{self, ASM_UNITS, SURROUND_UNIT, UnitInfo};
use crate::rpc::{Call, Handled};

/// The programs ASM runs, as they appear in `/proc/<pid>/comm` and on command lines.
pub const PROCESS_NAMES: [&str; 5] = [
    "asm-daemon",
    "asm-router",
    "asm-stream-guard",
    "asm-ducking",
    "arctis-sound-manager",
];

/// What a takeover changed: the units it stopped and the unit files it disabled, exactly.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub stopped: Vec<String>,
    pub disabled: Vec<String>,
}

impl Record {
    pub fn is_empty(&self) -> bool {
        self.stopped.is_empty() && self.disabled.is_empty()
    }

    /// Adds what `other` changed too (a second takeover after the user started ASM again).
    pub fn merge(&mut self, other: &Record) {
        for (mine, theirs) in [
            (&mut self.stopped, &other.stopped),
            (&mut self.disabled, &other.disabled),
        ] {
            for u in theirs {
                if !mine.contains(u) {
                    mine.push(u.clone());
                }
            }
        }
    }
}

thread_local! {
    static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static ON_GIVEBACK: RefCell<Vec<Box<dyn FnMut()>>> = const { RefCell::new(Vec::new()) };
}

/// Held while a takeover or give-back chain of D-Bus replies is in flight: a second one is refused, or a
/// give-back finishing late would delete the record a takeover has just written.
struct Busy;

impl Busy {
    fn take() -> Result<Busy, String> {
        if BUSY.with(|b| b.replace(true)) {
            return Err("another asm_takeover or asm_giveback is still running".into());
        }
        Ok(Busy)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.with(|b| b.set(false));
    }
}

/// Registers what must happen before ASM gets the headset back: the headset owner releases it (dial off,
/// OLED released). Main loop; runs in registration order.
pub fn on_giveback(f: impl FnMut() + 'static) {
    ON_GIVEBACK.with(|h| h.borrow_mut().push(Box::new(f)));
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let record = read_record(&record_path(&cx.paths.state));
    if !record.is_empty() {
        log::info!(
            "asm: a takeover is recorded (stopped {:?}, disabled {:?}); `asm_giveback` restores it",
            record.stopped,
            record.disabled
        );
    }
    let found = find_processes(Path::new("/proc"));
    if !found.is_empty() {
        log::info!(
            "asm: Arctis Sound Manager is running ({}): coexist mode, the headset stays read-only while it holds it",
            found.join(", ")
        );
    }
    Ok(())
}

pub fn record_path(state_dir: &Path) -> PathBuf {
    state_dir.join("asm-takeover.json")
}

pub fn read_record(path: &Path) -> Record {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn write_record(path: &Path, record: &Record) -> std::io::Result<()> {
    if record.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    crate::paths::write_atomic(path, &serde_json::to_vec_pretty(record).unwrap_or_default())
}

/// ASM's programs that run now, found by `comm` (cut at 15 characters by the kernel), by argv[0]'s file
/// name, or by the script an interpreter runs (argv[1] of python, sh, bash) (the Python entry points show up as `python /usr/bin/asm-daemon`).
pub fn find_processes(proc_root: &Path) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let Ok(dir) = std::fs::read_dir(proc_root) else {
        return found;
    };
    for entry in dir.flatten() {
        if !entry
            .file_name()
            .to_string_lossy()
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        let comm = comm.trim();
        let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        // argv[0], and argv[1] only when argv[0] is an interpreter (`python3 /usr/bin/asm-daemon`): an
        // argument of `less`, `vim` or `pacman -Qi` is not a program.
        let mut argv = cmdline
            .split(|&b| b == 0)
            .filter(|a| !a.is_empty())
            .map(|a| base_name(&String::from_utf8_lossy(a)));
        let first = argv.next().unwrap_or_default();
        let mut args = vec![first.clone()];
        if is_interpreter(&first) {
            args.extend(argv.next());
        }
        for name in PROCESS_NAMES {
            let by_comm = comm == name || (comm.len() == 15 && name.starts_with(comm));
            let by_args = args
                .iter()
                .any(|a| a == name || a.strip_suffix(".py") == Some(name));
            if (by_comm || by_args) && !found.iter().any(|f| f == name) {
                found.push(name.to_string());
            }
        }
    }
    found.sort();
    found
}

fn base_name(arg: &str) -> String {
    Path::new(arg)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn is_interpreter(name: &str) -> bool {
    name.starts_with("python") || matches!(name, "sh" | "bash" | "dash" | "env")
}

/// What a takeover would change: the running units to stop and the enabled unit files to disable, in the
/// order of `names`.
pub fn plan_takeover(units: &[UnitInfo]) -> Record {
    let running =
        |u: &&UnitInfo| u.active == "active" || u.active == "activating" || u.active == "reloading";
    Record {
        stopped: units
            .iter()
            .filter(running)
            .map(|u| u.name.clone())
            .collect(),
        disabled: units
            .iter()
            .filter(|u| u.file == "enabled")
            .map(|u| u.name.clone())
            .collect(),
    }
}

/// The `asm_status` answer.
pub fn status_json(processes: &[String], units: &[UnitInfo], record: &Record) -> Value {
    let unit_present = units
        .iter()
        .any(|u| u.load == "loaded" && (u.active == "active" || u.file == "enabled"));
    json!({
        "present": !processes.is_empty() || unit_present,
        // Something of ASM runs now: it may hold the headset, so the headset side is read-only.
        "running": !processes.is_empty() || units.iter().any(|u| u.active == "active"),
        "processes": processes,
        "units": units,
        "takenOver": !record.is_empty(),
        "record": if record.is_empty() { Value::Null } else { json!(record) },
    })
}

fn unit_names(surround: bool) -> Vec<String> {
    let mut names: Vec<String> = ASM_UNITS.iter().map(|s| s.to_string()).collect();
    if surround {
        names.push(SURROUND_UNIT.to_string());
    }
    names
}

fn state_dir() -> PathBuf {
    cx().paths.state.clone()
}

/// `asm_status`: processes, units and what is recorded.
pub fn status(call: &Call) -> Handled {
    let reply = call.later();
    // `filter-chain` is listed too, so the window can offer "also stop its virtual surround".
    systemd::units_with_files(unit_names(true), move |r| {
        let processes = find_processes(Path::new("/proc"));
        let record = read_record(&record_path(&state_dir()));
        match r {
            Ok(units) => reply.ok(status_json(&processes, &units, &record)),
            // No user manager (or no session bus): the processes and the record still say something.
            Err(e) => {
                log::debug!("asm_status: units unavailable: {e}");
                let mut v = status_json(&processes, &[], &record);
                v["unitsError"] = json!(e);
                reply.ok(v)
            }
        }
    });
    Handled::Later
}

/// `asm_takeover {surround?}`: stops and disables ASM's units, recording exactly what changed.
pub fn takeover(call: &Call) -> Handled {
    let surround: bool = match call.get::<Option<bool>>("surround") {
        Ok(v) => v.unwrap_or(false),
        Err(e) => return Handled::Now(Err(e)),
    };
    let busy = match Busy::take() {
        Ok(b) => b,
        Err(e) => return Handled::Now(Err(e)),
    };
    let reply = call.later();
    systemd::units_with_files(unit_names(surround), move |r| {
        let busy = busy;
        let units = match r {
            Ok(u) => u,
            Err(e) => return reply.err(e),
        };
        let plan = plan_takeover(&units);
        let path = record_path(&state_dir());
        let mut record = read_record(&path);
        record.merge(&plan);
        // Written first: a crash between the stop and the disable must still know what to give back.
        if let Err(e) = write_record(&path, &record) {
            return reply.err(format!(
                "cannot record the takeover in {}: {e}",
                path.display()
            ));
        }
        log::info!(
            "asm: taking over: stopping {:?}, disabling {:?}",
            plan.stopped,
            plan.disabled
        );
        let (stop, disable) = (plan.stopped.clone(), plan.disabled.clone());
        systemd::stop_each(stop, move |r| match r {
            Err(e) => reply.err(e),
            Ok(()) => systemd::set_enabled(disable, false, move |r| match r {
                Err(e) => reply.err(e),
                Ok(()) => {
                    drop(busy);
                    reply.ok(json!({ "stopped": plan.stopped, "disabled": plan.disabled, "record": record }))
                }
            }),
        });
    });
    Handled::Later
}

/// `asm_giveback`: releases the headset, then enables and starts exactly the recorded units.
pub fn giveback(call: &Call) -> Handled {
    let busy = match Busy::take() {
        Ok(b) => b,
        Err(e) => return Handled::Now(Err(e)),
    };
    let path = record_path(&state_dir());
    let record = read_record(&path);
    if record.is_empty() {
        return Handled::Now(Err(
            "FreeSeries has not taken over Arctis Sound Manager".into()
        ));
    }
    // The headset first (dial off, OLED released): ASM should find it as the hardware left it.
    ON_GIVEBACK.with(|hooks| hooks.borrow_mut().iter_mut().for_each(|h| h()));
    let reply = call.later();
    log::info!(
        "asm: giving back: enabling {:?}, starting {:?}",
        record.disabled,
        record.stopped
    );
    let stopped = record.stopped.clone();
    systemd::set_enabled(record.disabled.clone(), true, move |r| match r {
        Err(e) => reply.err(e),
        Ok(()) => systemd::start_each(stopped, move |r| match r {
            Err(e) => reply.err(e),
            Ok(()) => {
                let _busy = busy;
                if let Err(e) = write_record(&path, &Record::default()) {
                    log::warn!(
                        "asm: cannot remove the takeover record {}: {e}",
                        path.display()
                    );
                }
                reply.ok(json!({ "started": record.stopped, "enabled": record.disabled }))
            }
        }),
    });
    Handled::Later
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(name: &str, load: &str, active: &str, file: &str) -> UnitInfo {
        UnitInfo {
            name: name.into(),
            load: load.into(),
            active: active.into(),
            file: file.into(),
        }
    }

    fn fake_proc(root: &Path, pid: u32, comm: &str, cmdline: &[&str]) {
        let d = root.join(pid.to_string());
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("comm"), format!("{comm}\n")).unwrap();
        std::fs::write(
            d.join("cmdline"),
            cmdline
                .iter()
                .flat_map(|a| a.bytes().chain([0]))
                .collect::<Vec<u8>>(),
        )
        .unwrap();
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fsd-asm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn asm_is_found_in_a_fixture_proc() {
        let root = tmp("proc");
        fake_proc(
            &root,
            100,
            "asm-daemon",
            &["/usr/bin/python3", "/usr/bin/asm-daemon"],
        );
        fake_proc(
            &root,
            101,
            "python3",
            &["/usr/bin/python3", "/usr/bin/asm-router"],
        );
        fake_proc(&root, 102, "asm-stream-guar", &["/opt/x/guard"]); // comm is cut at 15 characters
        fake_proc(&root, 103, "pipewire", &["/usr/bin/pipewire"]);
        fake_proc(&root, 104, "bash", &["bash", "-c", "echo asm-ducking"]); // an argument is not a program
        fake_proc(&root, 105, "less", &["less", "/usr/bin/asm-ducking"]);
        fake_proc(
            &root,
            106,
            "pacman",
            &["pacman", "-Qi", "arctis-sound-manager"],
        );
        fake_proc(&root, 107, "vim", &["vim", "asm-router.py"]);
        std::fs::create_dir_all(root.join("self")).unwrap();
        assert_eq!(
            find_processes(&root),
            ["asm-daemon", "asm-router", "asm-stream-guard"]
        );
        assert!(find_processes(&root.join("missing")).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn takeover_stops_what_runs_and_disables_what_is_enabled() {
        let units = [
            unit("arctis-manager.service", "loaded", "active", "enabled"),
            unit(
                "arctis-video-router.service",
                "loaded",
                "inactive",
                "enabled",
            ),
            unit(
                "arctis-stream-guard.service",
                "loaded",
                "active",
                "disabled",
            ),
            unit("filter-chain.service", "loaded", "active", "enabled"),
        ];
        let plan = plan_takeover(&units[..3]);
        assert_eq!(
            plan.stopped,
            ["arctis-manager.service", "arctis-stream-guard.service"]
        );
        assert_eq!(
            plan.disabled,
            ["arctis-manager.service", "arctis-video-router.service"]
        );
        let all = plan_takeover(&units);
        assert!(
            all.stopped.contains(&"filter-chain.service".to_string()),
            "with surround ticked"
        );
        assert!(
            plan_takeover(&[unit("arctis-manager.service", "not-found", "inactive", "")])
                .is_empty()
        );
    }

    #[test]
    fn a_second_takeover_adds_to_the_record() {
        let mut r = Record {
            stopped: vec!["a".into()],
            disabled: vec!["a".into(), "b".into()],
        };
        r.merge(&Record {
            stopped: vec!["a".into(), "c".into()],
            disabled: vec![],
        });
        assert_eq!(
            r,
            Record {
                stopped: vec!["a".into(), "c".into()],
                disabled: vec!["a".into(), "b".into()]
            }
        );
    }

    #[test]
    fn the_record_survives_a_restart_and_goes_when_empty() {
        let dir = tmp("record");
        let path = record_path(&dir);
        assert!(read_record(&path).is_empty());
        let r = Record {
            stopped: vec!["arctis-manager.service".into()],
            disabled: vec!["arctis-manager.service".into()],
        };
        write_record(&path, &r).unwrap();
        assert_eq!(read_record(&path), r);
        write_record(&path, &Record::default()).unwrap();
        assert!(!path.exists());
        write_record(&path, &Record::default()).unwrap(); // already gone: fine
        std::fs::write(&path, b"{oops").unwrap();
        assert!(
            read_record(&path).is_empty(),
            "a damaged record is no record"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_says_present_running_and_taken_over() {
        let off = [
            unit("arctis-manager.service", "loaded", "inactive", "enabled"),
            unit("arctis-video-router.service", "not-found", "inactive", ""),
        ];
        let v = status_json(&[], &off, &Record::default());
        assert_eq!(
            (
                v["present"].as_bool(),
                v["running"].as_bool(),
                v["takenOver"].as_bool()
            ),
            (Some(true), Some(false), Some(false))
        );
        let none = status_json(
            &[],
            &[unit("arctis-manager.service", "not-found", "inactive", "")],
            &Record::default(),
        );
        assert_eq!(none["present"], json!(false));
        let on = status_json(
            &["asm-daemon".into()],
            &[],
            &Record {
                stopped: vec!["x".into()],
                disabled: vec![],
            },
        );
        assert_eq!(
            (
                on["present"].as_bool(),
                on["running"].as_bool(),
                on["takenOver"].as_bool()
            ),
            (Some(true), Some(true), Some(true))
        );
        assert_eq!(on["record"]["stopped"], json!(["x"]));
    }
}
