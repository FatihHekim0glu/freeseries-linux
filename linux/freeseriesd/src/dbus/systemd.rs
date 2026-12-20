//! owned by WP14: systemd over D-Bus: start at login (`starts_with_windows`), transient units for the UI.
//!
//! The user manager's `Manager` interface (signatures from
//! `/usr/share/dbus-1/interfaces/org.freedesktop.systemd1.Manager.xml`), used for "Start on login" (§11.6),
//! the ASM takeover and give-back (§12, `asm.rs`) and launching the UI as a transient app unit (§11.4,
//! `ui_launch.rs`). Message builders, reply parsers, and the few multi-step flows that more than one caller
//! needs. Every flow is non-blocking: it chains replies on the main loop.

use ::dbus::Message;
use ::dbus::arg::{IterAppend, Variant};
use ::dbus::strings::Signature;

#[cfg(test)]
use super::conn::signature_of;
use super::conn::{Reply, conn, err_text, mcall};

pub const DEST: &str = "org.freedesktop.systemd1";
pub const PATH: &str = "/org/freedesktop/systemd1";
pub const MGR: &str = "org.freedesktop.systemd1.Manager";

/// ASM's user units, in the order they are stopped (plan §12).
pub const ASM_UNITS: [&str; 3] = [
    "arctis-manager.service",
    "arctis-video-router.service",
    "arctis-stream-guard.service",
];
/// HeSuVi's filter-chain: only with "also stop its virtual surround".
pub const SURROUND_UNIT: &str = "filter-chain.service";
pub const OUR_UNIT: &str = "freeseriesd.service";

fn m(member: &str) -> Message {
    mcall(DEST, PATH, MGR, member)
}

pub fn start_unit(name: &str) -> Message {
    m("StartUnit").append2(name, "replace")
}

pub fn stop_unit(name: &str) -> Message {
    m("StopUnit").append2(name, "replace")
}

/// `EnableUnitFiles(files, runtime=false, force=false)`. Follow with `reload()`, as systemctl does.
pub fn enable(files: &[&str]) -> Message {
    m("EnableUnitFiles").append3(files, false, false)
}

/// `DisableUnitFiles(files, runtime=false)`. Follow with `reload()`.
pub fn disable(files: &[&str]) -> Message {
    m("DisableUnitFiles").append2(files, false)
}

pub fn reload() -> Message {
    m("Reload")
}

pub fn unit_file_state(name: &str) -> Message {
    m("GetUnitFileState").append1(name)
}

pub fn list_units_by_names(names: &[&str]) -> Message {
    m("ListUnitsByNames").append1(names)
}

/// `ListUnitsByPatterns(states, patterns)`: loaded units whose state and name match.
pub fn list_units_by_patterns(states: &[&str], patterns: &[&str]) -> Message {
    m("ListUnitsByPatterns").append2(states, patterns)
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct UnitInfo {
    pub name: String,
    /// `loaded`, `not-found`, ...
    pub load: String,
    /// `active`, `inactive`, `failed`, ...
    pub active: String,
    /// `enabled`, `disabled`, `static`, ... or `""` when the unit has no file.
    pub file: String,
}

type UnitRow<'a> = (
    String,
    String,
    String,
    String,
    String,
    String,
    ::dbus::Path<'a>,
    u32,
    String,
    ::dbus::Path<'a>,
);

/// `a(ssssssouso)` to name, load and active state.
pub fn parse_units(msg: &Message) -> Result<Vec<UnitInfo>, ::dbus::Error> {
    let rows: Vec<UnitRow<'_>> = msg.read1().map_err(|e| {
        ::dbus::Error::new_custom("org.freedesktop.DBus.Error.InvalidArgs", &e.to_string())
    })?;
    Ok(rows
        .into_iter()
        .map(|r| UnitInfo {
            name: r.0,
            load: r.2,
            active: r.3,
            file: String::new(),
        })
        .collect())
}

/// `StartTransientUnit(name, "fail", props, [])` for the UI (§11.4): its own cgroup and app id
/// (`app-dev.freeseries.app@<n>.service`), so it survives a daemon restart and is not killed with
/// freeseriesd.service.
pub fn start_transient(unit: &str, exe: &str, argv: &[&str], env: &[String]) -> Message {
    let mut msg = m("StartTransientUnit");
    let mut ia = IterAppend::new(&mut msg);
    ia.append(unit);
    ia.append("fail");
    ia.append_array(&Signature::from("(sv)"), |a| {
        a.append_struct(|s| {
            s.append("Description");
            s.append(Variant("FreeSeries"));
        });
        a.append_struct(|s| {
            s.append("ExecStart");
            s.append(Variant(vec![(exe, argv.to_vec(), false)]));
        });
        if !env.is_empty() {
            a.append_struct(|s| {
                s.append("Environment");
                s.append(Variant(env.to_vec()));
            });
        }
        a.append_struct(|s| {
            s.append("Type");
            s.append(Variant("exec"));
        });
        a.append_struct(|s| {
            s.append("Slice");
            s.append(Variant("app.slice"));
        });
        a.append_struct(|s| {
            s.append("CollectMode");
            s.append(Variant("inactive-or-failed"));
        });
    });
    ia.append_array(&Signature::from("(sa(sv))"), |_| {});
    msg
}

/// Sends `msg` on the session bus; without a bus the callback gets the error at once.
pub fn call(msg: Message, cb: impl FnOnce(Reply) + 'static) {
    match conn() {
        Some(c) => c.call(msg, cb),
        None => cb(Err(::dbus::Error::new_custom(
            "org.freedesktop.DBus.Error.Disconnected",
            "no session bus",
        ))),
    }
}

/// `GetUnitFileState` for our own unit: is "Start on login" on? A unit with no file (not installed) is off.
pub fn autostart(cb: impl FnOnce(Result<bool, String>) + 'static) {
    call(unit_file_state(OUR_UNIT), move |r| {
        cb(match r {
            Ok(m) => Ok(m.read1::<&str>().is_ok_and(|s| s == "enabled")),
            Err(e)
                if e.name() == Some("org.freedesktop.systemd1.NoSuchUnit")
                    || e.name() == Some("org.freedesktop.DBus.Error.FileNotFound") =>
            {
                Ok(false)
            }
            Err(e) => Err(err_text(&e)),
        })
    });
}

/// `EnableUnitFiles` or `DisableUnitFiles` for our own unit, then `Reload`.
pub fn set_autostart(on: bool, cb: impl FnOnce(Result<(), String>) + 'static) {
    let msg = if on {
        enable(&[OUR_UNIT])
    } else {
        disable(&[OUR_UNIT])
    };
    call(msg, move |r| match r {
        Err(e) => cb(Err(err_text(&e))),
        Ok(_) => call(reload(), move |r| {
            cb(r.map(|_| ()).map_err(|e| err_text(&e)))
        }),
    });
}

/// `ListUnitsByNames`, then `GetUnitFileState` for each (`file` stays empty for a unit with no file).
pub fn units_with_files(
    names: Vec<String>,
    cb: impl FnOnce(Result<Vec<UnitInfo>, String>) + 'static,
) {
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    call(list_units_by_names(&refs), move |r| {
        match r.and_then(|m| parse_units(&m)) {
            Err(e) => cb(Err(err_text(&e))),
            Ok(infos) => file_states(infos, 0, Box::new(cb)),
        }
    });
}

fn file_states(infos: Vec<UnitInfo>, i: usize, cb: Box<dyn FnOnce(Result<Vec<UnitInfo>, String>)>) {
    if i == infos.len() {
        return cb(Ok(infos));
    }
    let name = infos[i].name.clone();
    call(unit_file_state(&name), move |r| {
        let mut infos = infos;
        infos[i].file = r
            .ok()
            .and_then(|m| m.read1::<String>().ok())
            .unwrap_or_default();
        file_states(infos, i + 1, cb);
    });
}

/// `StopUnit` for each name in turn; stops at the first error.
pub fn stop_each(names: Vec<String>, cb: impl FnOnce(Result<(), String>) + 'static) {
    each(names, 0, stop_unit, Box::new(cb));
}

/// `StartUnit` for each name in turn; stops at the first error.
pub fn start_each(names: Vec<String>, cb: impl FnOnce(Result<(), String>) + 'static) {
    each(names, 0, start_unit, Box::new(cb));
}

fn each(
    names: Vec<String>,
    i: usize,
    build: fn(&str) -> Message,
    cb: Box<dyn FnOnce(Result<(), String>)>,
) {
    if i == names.len() {
        return cb(Ok(()));
    }
    let msg = build(&names[i]);
    call(msg, move |r| match r {
        Err(e) => cb(Err(format!("{}: {}", names[i], err_text(&e)))),
        Ok(_) => each(names, i + 1, build, cb),
    });
}

/// `DisableUnitFiles` or `EnableUnitFiles` for `files`, then `Reload` (nothing to do for no files).
pub fn set_enabled(files: Vec<String>, on: bool, cb: impl FnOnce(Result<(), String>) + 'static) {
    if files.is_empty() {
        return cb(Ok(()));
    }
    let refs: Vec<&str> = files.iter().map(String::as_str).collect();
    let msg = if on { enable(&refs) } else { disable(&refs) };
    call(msg, move |r| match r {
        Err(e) => cb(Err(err_text(&e))),
        Ok(_) => call(reload(), move |r| {
            cb(r.map(|_| ()).map_err(|e| err_text(&e)))
        }),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures() {
        assert_eq!(signature_of(&start_unit("a.service")), "ss");
        assert_eq!(signature_of(&enable(&["a.service"])), "asbb");
        assert_eq!(signature_of(&disable(&["a.service"])), "asb");
        assert_eq!(
            signature_of(&list_units_by_patterns(&["active"], &["x@*.service"])),
            "asas"
        );
        let m = start_transient(
            "app-dev.freeseries.app@1x1.service",
            "/usr/bin/freeseries",
            &["/usr/bin/freeseries", "--minimized"],
            &["A=b".into()],
        );
        assert_eq!(signature_of(&m), "ssa(sv)a(sa(sv))");
    }
}
