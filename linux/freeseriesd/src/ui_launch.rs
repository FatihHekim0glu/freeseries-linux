//! owned by WP14 (the start-up switch, `launch_hidden_at_start`, by WP26): Starting the UI: `systemd-run --user` as app-dev.freeseries.app@<pid>x<n>.service, the setsid fallback, the activation token. Stage 1 launches it hidden at start-up; Stage 2 never does.
//!
//! Plan §11.4. The UI is a separate program, `/usr/bin/freeseries [--page ear|compare] [--minimized]` (the native Slint
//! window, linux/freeseries-ui; the WebKit client is the optional `/usr/bin/freeseries-webkit`),
//! started on demand: by a tray click, the "Open" entry, the `open_ui` command, an agent tool that needs a
//! page, and (Stage 1 only) at start-up, hidden, because the policy still lives in it.
//!
//! * **Through systemd.** `StartTransientUnit` creates `app-dev.freeseries.app@<daemon-pid>x<n>.service` in
//!   `app.slice`, with `XDG_ACTIVATION_TOKEN` (and `FREESERIES_INSTANCE` for the dev instance) in its
//!   environment. The UI gets its own cgroup and app id and survives a daemon restart. The counter carries
//!   the daemon's pid because a restarted daemon starts counting at 1 again and a UI unit from before may
//!   still be running (pre-work correction 4).
//! * **Fallback.** When the user manager is not reachable, `posix_spawn` plus `POSIX_SPAWN_SETSID`, never
//!   `fork`: a fork would make the real-time data thread take page faults on its stack and heap afterwards
//!   (pre-work `spawn_cow`). That UI stays in the daemon's cgroup and dies with `systemctl stop`.
//! * **Already open.** The window is a single instance: when one is connected the launch becomes a `raise`
//!   event with the activation token (the window calls `set_startup_id` and presents).
//! * `FREESERIES_UI=<path>` overrides the binary, for tests and dev builds.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire::loop_::{Signal, SignalSource};
use serde_json::{Value, json};

use crate::daemon::{Daemon, ExitReason, ExitStage, cx, try_cx};
use crate::dbus::conn::{conn, err_text};
use crate::dbus::systemd;
use crate::paths::Instance;

/// Stage 1: the UI runs the policy, so it starts with the daemon, hidden. Once the daemon owns every area
/// (`hello.owns` has all nine, plan §15: Stage 2) the UI starts on demand only, and its close button exits.
/// This gates ONLY the hidden launch: with no session bus or no StatusNotifierWatcher the window still opens
/// at start (plan §11.3, the app is never invisible), whatever it says. It follows `rpc::owns_all`, so
/// flipping the last `OWNED` flag is the whole switch.
pub fn launch_hidden_at_start() -> bool {
    !crate::rpc::owns_all()
}

/// How long start-up waits for the tray's answer (is there a StatusNotifierWatcher?) before it launches
/// the UI hidden anyway.
const VERDICT_PATIENCE: Duration = Duration::from_secs(3);

/// The UI binary: `FREESERIES_UI`, or the installed one. `/usr/bin/freeseries` is the native Slint window (package
/// `freeseries-ui`); a machine that has only the optional WebKit client (package `freeseries-ui-webkit`, installed as
/// `/usr/bin/freeseries-webkit`) gets that one. Both speak the same UI socket protocol.
pub fn ui_exe() -> String {
    std::env::var("FREESERIES_UI").unwrap_or_else(|_| default_ui(Path::new("/usr/bin")))
}

/// `freeseries` in `dir`, else `freeseries-webkit` there when only that one is installed, else `freeseries`.
fn default_ui(dir: &Path) -> String {
    let native = dir.join("freeseries");
    let webkit = dir.join("freeseries-webkit");
    let pick = if !native.exists() && webkit.exists() {
        webkit
    } else {
        native
    };
    pick.to_string_lossy().into_owned()
}

/// argv for a page: `freeseries [--page ear|compare] [--minimized]`.
pub fn ui_args(exe: &str, page: Option<&str>, minimized: bool) -> Vec<String> {
    let mut v = vec![exe.to_string()];
    if let Some(p) = page {
        v.push("--page".into());
        v.push(p.into());
    }
    if minimized {
        v.push("--minimized".into());
    }
    v
}

/// The unit name prefix: the app id the compositor and systemd see, per instance.
pub fn unit_prefix(instance: Instance) -> &'static str {
    if instance.is_dev() {
        "app-dev.freeseries.dev"
    } else {
        "app-dev.freeseries.app"
    }
}

/// Unique per launch and per daemon run (a restarted daemon must not collide with a UI unit that is
/// still running): pid and a monotonic counter.
pub fn unit_name(instance: Instance, pid: u32, n: u32) -> String {
    format!("{}@{pid}x{n}.service", unit_prefix(instance))
}

/// `Environment=` for the UI unit: what the user manager would not have by itself.
pub fn unit_env(instance: Instance, token: Option<&str>) -> Vec<String> {
    let mut env = Vec::new();
    if instance.is_dev() {
        env.push("FREESERIES_INSTANCE=dev".to_string());
    }
    if let Some(t) = token {
        env.push(format!("XDG_ACTIVATION_TOKEN={t}"));
    }
    env
}

/// The fallback (plan §11.4: posix_spawn plus setsid). glibc's posix_spawn clones with
/// CLONE_VM|CLONE_VFORK, so the daemon's private pages are NOT made copy-on-write: a fork() here
/// (which `Command::pre_exec` forces) would make the RT data thread take page faults on its stack and
/// heap afterwards (pre-work `spawn_cow` measures it). POSIX_SPAWN_SETSID (glibc 2.26 and later) gives
/// the UI its own session; stdin and stdout are /dev/null, the signal mask is cleared (the daemon blocks
/// TERM/INT/HUP/CHLD for its signalfds) and SIGPIPE is back to default. Every fd the daemon opens is
/// CLOEXEC. Returns the pid; `reap` collects it on SIGCHLD.
pub fn spawn_detached(argv: &[String], token: Option<&str>) -> std::io::Result<libc::pid_t> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::ptr::null_mut;
    let cstr = |b: &[u8]| {
        CString::new(b).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let args: Vec<CString> = argv
        .iter()
        .map(|a| cstr(a.as_bytes()))
        .collect::<Result<_, _>>()?;
    let mut env: Vec<CString> = std::env::vars_os()
        .filter(|(k, _)| k.as_bytes() != b"XDG_ACTIVATION_TOKEN")
        .map(|(k, v)| cstr(&[k.as_bytes(), b"=", v.as_bytes()].concat()))
        .collect::<Result<_, _>>()?;
    if let Some(t) = token {
        env.push(cstr(format!("XDG_ACTIVATION_TOKEN={t}").as_bytes())?);
    }
    let mut argp: Vec<*mut libc::c_char> = args.iter().map(|c| c.as_ptr().cast_mut()).collect();
    argp.push(null_mut());
    let mut envp: Vec<*mut libc::c_char> = env.iter().map(|c| c.as_ptr().cast_mut()).collect();
    envp.push(null_mut());
    // SAFETY: every pointer stays valid for the call (args and env live until the end of the function);
    // the attr and file-action objects are initialised before use and destroyed after.
    unsafe {
        let mut fa: libc::posix_spawn_file_actions_t = std::mem::zeroed();
        let mut at: libc::posix_spawnattr_t = std::mem::zeroed();
        libc::posix_spawn_file_actions_init(&mut fa);
        libc::posix_spawnattr_init(&mut at);
        libc::posix_spawn_file_actions_addopen(
            &mut fa,
            0,
            c"/dev/null".as_ptr(),
            libc::O_RDONLY,
            0,
        );
        libc::posix_spawn_file_actions_addopen(
            &mut fa,
            1,
            c"/dev/null".as_ptr(),
            libc::O_WRONLY,
            0,
        );
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        let mut dfl: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut dfl);
        libc::sigaddset(&mut dfl, libc::SIGPIPE);
        libc::posix_spawnattr_setsigmask(&mut at, &none);
        libc::posix_spawnattr_setsigdefault(&mut at, &dfl);
        let flags = libc::POSIX_SPAWN_SETSID as libc::c_int
            | libc::POSIX_SPAWN_SETSIGMASK
            | libc::POSIX_SPAWN_SETSIGDEF;
        libc::posix_spawnattr_setflags(&mut at, flags as libc::c_short);
        let mut pid: libc::pid_t = 0;
        let r = libc::posix_spawn(
            &mut pid,
            args[0].as_ptr(),
            &fa,
            &at,
            argp.as_ptr(),
            envp.as_ptr(),
        );
        libc::posix_spawn_file_actions_destroy(&mut fa);
        libc::posix_spawnattr_destroy(&mut at);
        if r != 0 {
            return Err(std::io::Error::from_raw_os_error(r));
        }
        Ok(pid)
    }
}

struct State {
    launches: u32,
    /// Pids of fallback-spawned UIs, reaped on SIGCHLD.
    children: Vec<libc::pid_t>,
    /// `start()` has run (a tray verdict that comes earlier is kept in `early_verdict`).
    started: bool,
    early_verdict: Option<bool>,
    /// The start-up launch has been decided (done, or skipped because a window already exists).
    startup_done: bool,
    startup_deadline: Option<Instant>,
    /// A click (activation token, page) that found a surviving UI unit not yet connected: it is delivered
    /// as a `raise` once that window says hello.
    pending_raise: Option<(Option<String>, Option<String>)>,
    _sigchld: Option<SignalSource<'static>>,
}

thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State { launches: 0, children: Vec::new(), started: false, early_verdict: None, startup_done: false, startup_deadline: None, pending_raise: None, _sigchld: None }) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Start-up (plan §4 step 8): `daemon::startup` has finished and READY was sent. Stage 1 launches the UI
/// hidden. It waits for the tray's answer first (a few milliseconds): with no StatusNotifierWatcher nobody
/// could see the app, so the window opens instead.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    // A tray "Quit" or `ctl quit`: tell the window before the exit hooks run, so it closes itself.
    cx.on_exit(ExitStage::Apps, |reason| {
        if reason == ExitReason::Quit {
            crate::ipc::emit("quit", &Value::Null);
        }
    });
    let src = cx.lp.add_signal_local(Signal::CHILD, reap);
    with(|s| s._sigchld = Some(src));
    let early = with(|s| {
        s.started = true;
        s.early_verdict.take()
    });
    if conn().is_none() {
        // No session bus, so no tray either: open the window, or the app would be invisible.
        launch_at_start(false);
        return Ok(());
    }
    if let Some(host) = early {
        launch_at_start(host);
        return Ok(());
    }
    if !launch_hidden_at_start() {
        // Stage 2: nothing starts hidden; only a "no watcher" verdict (tray_verdict) opens the window.
        return Ok(());
    }
    with(|s| s.startup_deadline = Some(Instant::now() + VERDICT_PATIENCE));
    cx.on_iteration(|| {
        let deadline = with(|s| s.startup_deadline)?;
        if Instant::now() >= deadline {
            launch_at_start(true);
            return None;
        }
        Some(deadline)
    });
    Ok(())
}

/// The tray's first answer: with a host the UI starts hidden (Stage 1), without one it opens. An answer
/// that arrives before `start()` is kept for it.
pub fn tray_verdict(host: bool) {
    let early = with(|s| {
        if !s.started {
            s.early_verdict = Some(host);
        }
        !s.started
    });
    if !early {
        launch_at_start(host);
    }
}

/// The start-up launch, once. `hidden` (a tray exists) only happens in Stage 1; a visible launch always does.
fn launch_at_start(hidden: bool) {
    if with(|s| std::mem::replace(&mut s.startup_done, true)) {
        return;
    }
    if hidden && !launch_hidden_at_start() {
        return;
    }
    with(|s| s.startup_deadline = None);
    let Some(cx) = try_cx() else { return };
    if cx.ui.present() {
        return; // the daemon restarted under a window that is still open
    }
    // A UI unit that outlived the previous daemon is reconnecting (backoff): a second window would only
    // be told "already open". Ask systemd for one (the fallback UI dies with the daemon, so it never counts).
    let pattern = format!("{}@*.service", unit_prefix(cx.instance));
    systemd::call(
        systemd::list_units_by_patterns(&["active", "activating"], &[&pattern]),
        move |r| match r.and_then(|m| systemd::parse_units(&m)) {
            Ok(units) if !units.is_empty() => log::info!(
                "ui: {} is still running; not starting another",
                units[0].name
            ),
            _ => {
                if let Some(cx) = try_cx()
                    && !cx.ui.present()
                {
                    launch(None, None, hidden);
                }
            }
        },
    );
}

/// Opens the window, or raises it when it is already open. `token` is the XDG activation token of the
/// click that asked (KDE gives it to the tray just before `Activate`).
///
/// No window connected is not "no window": a UI unit that outlived the previous daemon (or one this daemon
/// started a moment ago) is still reconnecting with backoff, and a second window would only be told
/// "already open". So the click asks systemd for such a unit first, at click time (the start-up check in
/// `launch_at_start` is long past): found, the click is kept and becomes a `raise` as soon as that window
/// says hello (`window_connected`); none, the window starts. Without systemd there is no unit to find (a
/// fallback UI dies with the daemon), so it starts at once.
pub fn open(page: Option<&str>, token: Option<String>) {
    if cx().ui.present() {
        crate::ipc::emit("raise", &json!({ "token": token, "page": page }));
        return;
    }
    if conn().is_none() {
        return launch(page, token, false);
    }
    let page = page.map(str::to_string);
    let pattern = format!("{}@*.service", unit_prefix(cx().instance));
    systemd::call(
        systemd::list_units_by_patterns(&["active", "activating"], &[&pattern]),
        move |r| {
            let Some(cx) = try_cx() else { return };
            if cx.ui.present() {
                // It connected while we asked.
                crate::ipc::emit("raise", &json!({ "token": token, "page": page }));
            } else if let Ok(units) = r.and_then(|m| systemd::parse_units(&m))
                && !units.is_empty()
            {
                log::info!(
                    "ui: {} is still reconnecting; raising it when it is up instead of starting another",
                    units[0].name
                );
                with(|s| s.pending_raise = Some((token, page)));
            } else {
                launch(page.as_deref(), token, false);
            }
        },
    );
}

/// A window has said hello: a click that waited for it (`open`) raises it now, one iteration later so the
/// reply to its `hello` is on the wire first.
pub fn window_connected() {
    if with(|s| s.pending_raise.is_none()) {
        return;
    }
    let Some(cx) = try_cx() else { return };
    cx.main.post(|| {
        if let Some((token, page)) = with(|s| s.pending_raise.take()) {
            crate::ipc::emit("raise", &json!({ "token": token, "page": page }));
        }
    });
}

/// Starts the UI process: a transient unit, or `posix_spawn` when systemd is not reachable.
pub fn launch(page: Option<&str>, token: Option<String>, minimized: bool) {
    // A click kept for a unit that has since gone must not move the new window off the page asked for now.
    with(|s| s.pending_raise = None);
    let Some(cx) = try_cx() else { return };
    let exe = ui_exe();
    if !Path::new(&exe).is_file() {
        log::error!(
            "ui: {exe} does not exist (FREESERIES_UI overrides the path); the window cannot open"
        );
        return;
    }
    let argv = ui_args(&exe, page, minimized);
    let n = with(|s| {
        s.launches += 1;
        s.launches
    });
    let unit = unit_name(cx.instance, std::process::id(), n);
    let env = unit_env(cx.instance, token.as_deref());
    let Some(conn) = conn() else {
        return spawn(&argv, token.as_deref());
    };
    let argv_ref: Vec<&str> = argv.iter().map(String::as_str).collect();
    let msg = systemd::start_transient(&unit, &exe, &argv_ref, &env);
    conn.call(msg, move |r| match r {
        Ok(_) => log::info!("ui: started {unit}"),
        Err(e) => {
            log::warn!(
                "ui: StartTransientUnit failed ({}); starting it directly",
                err_text(&e)
            );
            spawn(&argv, token.as_deref());
        }
    });
}

fn spawn(argv: &[String], token: Option<&str>) {
    match spawn_detached(argv, token) {
        Ok(pid) => {
            log::info!("ui: started {} (pid {pid})", argv[0]);
            with(|s| s.children.push(pid));
        }
        Err(e) => log::error!("ui: cannot start {}: {e}", argv[0]),
    }
}

/// SIGCHLD: collects our fallback-spawned UIs so none stays a zombie. Only our own pids: other children
/// of the daemon (a `xdg-open`, say) are their spawner's.
fn reap() {
    with(|s| {
        // waitpid: 0 = still running (keep), the pid = reaped, -1 = not ours any more.
        s.children
            .retain(|&pid| unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) } == 0);
    });
}

/// `open_ui {page?}`, the command: opens or raises, with no activation token.
pub fn open_command(page: Option<&str>) -> Result<Value, String> {
    open(page, crate::dbus::sni::take_token());
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_drops_a_kept_click() {
        with(|s| s.pending_raise = Some((None, Some("ear".into()))));
        launch(Some("compare"), None, false);
        assert!(with(|s| s.pending_raise.is_none()));
    }

    #[test]
    fn the_default_window_is_the_native_one_and_webkit_is_the_fallback() {
        let d = std::env::temp_dir().join(format!("fs-ui-default-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let want = |n: &str| d.join(n).to_string_lossy().into_owned();
        assert_eq!(
            default_ui(&d),
            want("freeseries"),
            "nothing installed: the native path (the error names it)"
        );
        std::fs::write(d.join("freeseries-webkit"), "").unwrap();
        assert_eq!(
            default_ui(&d),
            want("freeseries-webkit"),
            "only the optional WebKit client installed"
        );
        std::fs::write(d.join("freeseries"), "").unwrap();
        assert_eq!(
            default_ui(&d),
            want("freeseries"),
            "both installed: the native window wins"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn arguments() {
        assert_eq!(ui_args("/u/freeseries", None, false), ["/u/freeseries"]);
        assert_eq!(
            ui_args("/u/freeseries", None, true),
            ["/u/freeseries", "--minimized"]
        );
        assert_eq!(
            ui_args("/u/freeseries", Some("ear"), false),
            ["/u/freeseries", "--page", "ear"]
        );
    }

    #[test]
    fn unit_names_cannot_collide_across_daemon_runs() {
        assert_eq!(
            unit_name(Instance::Release, 4242, 1),
            "app-dev.freeseries.app@4242x1.service"
        );
        assert_ne!(
            unit_name(Instance::Release, 4242, 1),
            unit_name(Instance::Release, 4243, 1)
        );
        assert_eq!(
            unit_name(Instance::Dev, 7, 2),
            "app-dev.freeseries.dev@7x2.service"
        );
    }

    #[test]
    fn environment_of_the_unit() {
        assert!(unit_env(Instance::Release, None).is_empty());
        assert_eq!(
            unit_env(Instance::Dev, Some("tok")),
            ["FREESERIES_INSTANCE=dev", "XDG_ACTIVATION_TOKEN=tok"]
        );
    }

    #[test]
    fn the_fallback_starts_a_detached_child_that_can_be_reaped() {
        let argv = vec!["/bin/true".to_string()];
        let pid = spawn_detached(&argv, Some("t")).unwrap();
        let mut status = 0;
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
        assert!(spawn_detached(&["/nonexistent/freeseries".to_string()], None).is_err());
    }
}
