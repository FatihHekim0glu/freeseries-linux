//! owned by WP11: default_output, make_default, open_sound_settings.
//!
//! - `default_output`: the effective default sink as `pw:<node.name>`, or `null` (the Setup page polls it
//!   to see when FreeSeries has taken over).
//! - `make_default`: the Setup page's "make it your default" button. Writes `default.configured.audio.sink`
//!   = this instance's `main` sink, and replies `null`. The change shows in `default_output` once
//!   WirePlumber has applied it.
//! - `open_sound_settings`: `systemsettings kcm_pulseaudio`, else `kcmshell6 kcm_pulseaudio`, else `pavucontrol`;
//!   the first that is installed. The window is the user's: the daemon does not wait for it.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use freeseries::default_output::{DefaultOutput, Role};
use serde_json::Value;

use super::{Call, Handled};
use crate::daemon::cx;
use crate::dbus::conn::{conn, err_text};
use crate::dbus::systemd;
use crate::pw::defaults::PwDefaults;
use crate::pw::registry::{ID_PREFIX, lock};

/// The sound settings, in the order they are tried (plan §8).
pub const SOUND_SETTINGS: [&[&str]; 3] = [
    &["systemsettings", "kcm_pulseaudio"],
    &["kcmshell6", "kcm_pulseaudio"],
    &["pavucontrol"],
];

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "default_output" => Handled::Now(Ok(PwDefaults::new()
            .get(Role::Multimedia)
            .map_or(Value::Null, Value::from))),
        "make_default" => make_default().into(),
        "open_sound_settings" => open_sound_settings().into(),
        _ => Handled::NotMine,
    }
}

fn make_default() -> Result<Value, String> {
    let cx = cx();
    let main = cx.instance.node_name("main");
    if lock(&cx.pw.graph).node_by_name(&main).is_none() {
        return Err("The FreeSeries output does not exist yet: run the install step first.".into());
    }
    PwDefaults::new().set(Role::Console, &format!("{ID_PREFIX}{main}"))?;
    Ok(Value::Null)
}

fn open_sound_settings() -> Result<Value, String> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let argv = first_installed(&SOUND_SETTINGS, &path)
        .ok_or("No sound settings found (tried systemsettings, kcmshell6 and pavucontrol).")?;
    // A transient unit of its own (like the UI, §11.4): the window outlives a daemon restart or upgrade
    // instead of dying with freeseriesd.service. Without the user manager's bus: the shell launch.
    if let Some(conn) = conn() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let unit = format!(
            "app-freeseries-settings@{}x{}.service",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        let env: Vec<String> = ["WAYLAND_DISPLAY", "DISPLAY", "XDG_CURRENT_DESKTOP"]
            .iter()
            .filter_map(|k| Some(format!("{k}={}", std::env::var(k).ok()?)))
            .collect();
        let args: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
        let msg = systemd::start_transient(&unit, &argv[0], &args, &env);
        conn.call(msg, move |r| match r {
            Ok(_) => log::info!("sound settings: started {unit}"),
            Err(e) => {
                log::warn!(
                    "sound settings: StartTransientUnit failed ({}); starting it directly",
                    err_text(&e)
                );
                if let Err(e) = launch(&argv) {
                    log::warn!("sound settings: {e}");
                }
            }
        });
        return Ok(Value::Null);
    }
    launch(&argv)?;
    Ok(Value::Null)
}

/// The first of `candidates` whose program is an executable file in one of the `path` directories,
/// with the program's full path.
pub fn first_installed(candidates: &[&[&str]], path: &OsStr) -> Option<Vec<String>> {
    candidates.iter().find_map(|argv| {
        let program = which(argv[0], path)?;
        let mut out = vec![program.to_string_lossy().into_owned()];
        out.extend(argv[1..].iter().map(|a| a.to_string()));
        Some(out)
    })
}

fn which(program: &str, path: &OsStr) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::env::split_paths(path)
        .map(|dir| dir.join(program))
        .find(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// Starts `argv` detached, without leaving a zombie and without a thread: a shell backgrounds it and
/// exits at once, and that shell is the only child we wait for. `std::process::Command` starts it with
/// an empty signal mask, which the daemon's own blocked signals must not leak into.
pub fn launch(argv: &[String]) -> Result<(), String> {
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c")
        .arg("exec 0</dev/null >/dev/null 2>&1; \"$@\" &")
        .arg("sh")
        .args(argv)
        .current_dir(Path::new("/"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = sh.spawn().map_err(|e| format!("{}: {e}", argv[0]))?;
    child.wait().map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fsd-sound-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn script(dir: &Path, name: &str, body: &str) {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn the_first_installed_settings_program_wins() {
        let d = dir("order");
        let path = d.clone().into_os_string();
        assert_eq!(first_installed(&SOUND_SETTINGS, &path), None);
        script(&d, "pavucontrol", "");
        assert_eq!(
            first_installed(&SOUND_SETTINGS, &path),
            Some(vec![d.join("pavucontrol").to_string_lossy().into_owned()])
        );
        script(&d, "kcmshell6", "");
        let argv = first_installed(&SOUND_SETTINGS, &path).unwrap();
        assert_eq!(argv[1..], ["kcm_pulseaudio"]);
        assert!(argv[0].ends_with("/kcmshell6"));
        script(&d, "systemsettings", "");
        let argv = first_installed(&SOUND_SETTINGS, &path).unwrap();
        assert!(argv[0].ends_with("/systemsettings"));
        // A file that is not executable does not count.
        std::fs::set_permissions(
            d.join("systemsettings"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        assert!(first_installed(&SOUND_SETTINGS, &path).unwrap()[0].ends_with("/kcmshell6"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn launch_runs_the_program_with_its_arguments_and_leaves_no_child() {
        let d = dir("launch");
        script(&d, "prog", &format!("echo \"$@\" > {}/out", d.display()));
        launch(&[
            d.join("prog").to_string_lossy().into_owned(),
            "a".into(),
            "b c".into(),
        ])
        .unwrap();
        let out = d.join("out");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !out.exists() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "a b c");
        let _ = std::fs::remove_dir_all(&d);
    }
}
