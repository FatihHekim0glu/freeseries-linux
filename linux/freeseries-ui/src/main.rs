#![allow(clippy::type_complexity, clippy::collapsible_if)]
#![allow(dead_code)] // seams (client, draw, portal, shell helpers) are used by later packages

//! freeseries-ui: the native FreeSeries window (Slint, software renderer, winit; no GPU, no WebKit, no GTK, no
//! async runtime). A pure client of the daemon's UI socket. See README.md for the seams later packages use.
//!
//! Start order matters: connect and say `hello` first, so a second launch exits (the daemon raises the first window)
//! before a window exists; then create the window; then start the reader thread (needs the Slint backend).
//! Closing the window ends the event loop and the process: nothing is kept in a tray (the daemon owns it).
mod activation;
mod client;
mod draw;
mod model;
mod pages;
mod portal;
mod quiet;
mod shell;
#[cfg(feature = "uitest")]
mod uitest;

slint::include_modules!();

use client::{Client, Launch};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    if args.iter().any(|a| a == "--version") {
        println!("freeseries-ui {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if !client::sock_known() {
        eprintln!("freeseries-ui: XDG_RUNTIME_DIR is not set (and no FREESERIES_SOCK): cannot find the daemon's socket");
        std::process::exit(1);
    }
    // Known flags only: an unknown one must not open a window by accident.
    let mut it = args.iter().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--selftest" | "--minimized" | "--version" => {}
            "--page" => {
                it.next();
            }
            _ => {
                eprintln!("freeseries-ui: unknown argument {a}\nusage: freeseries-ui [--page <name>] [--selftest] [--version]");
                std::process::exit(2);
            }
        }
    }
    if args.iter().any(|a| a == "--selftest") {
        // Connect as a `ctl` peer (it does not take the window's single seat), ask one `list_outputs`, no window, no GUI library.
        std::process::exit(selftest());
    }
    let launch = Launch {
        page: arg("--page"),
        minimized: false, // --minimized is accepted and ignored (the daemon never sends it)
        token: std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty()),
    };
    let first = client::first_contact(&launch);

    // The window's app id is the desktop file's name, as the daemon's transient unit uses it. Slint only keeps the id
    // once a backend exists, so select winit first (the id is Wayland's app_id and X11's WM_CLASS).
    let id = if client::instance_dir() == "freeseries-dev" { "dev.freeseries.dev" } else { "dev.freeseries.app" };
    if let Err(e) = slint::BackendSelector::new().backend_name("winit".into()).select() {
        eprintln!("freeseries-ui: no window system: {e}");
        std::process::exit(1);
    }
    if let Err(e) = slint::set_xdg_app_id(id) {
        eprintln!("freeseries-ui: could not set the app id: {e}");
    }
    quiet::install();
    let app = AppWindow::new().unwrap_or_else(|e| {
        eprintln!("freeseries-ui: cannot create the window: {e}");
        std::process::exit(1)
    });
    let c = Client::get();
    shell::init(&app, &c, launch.page.as_deref());
    pages::init_all(&app, &c);
    shell::announce();
    #[cfg(feature = "shot")]
    shot::arm(&app, &c);
    #[cfg(feature = "uitest")]
    uitest::start(&app);
    client::start(first, launch.page.clone());
    if let Err(e) = app.show() {
        eprintln!("freeseries-ui: cannot show the window: {e}");
        std::process::exit(1);
    }
    if let Err(e) = slint::run_event_loop() {
        eprintln!("freeseries-ui: event loop: {e}");
        std::process::exit(1);
    }
    // The window is gone: exit now, whatever the reader thread is blocked on.
    std::process::exit(0);
}

/// `--selftest`: 0 when the daemon answers `hello` and `list_outputs`, else 1 (within 6 s, nothing is started).
fn selftest() -> i32 {
    use std::io::{BufRead, BufReader, Write};
    use std::time::Duration;
    let fail = |m: &str| {
        eprintln!("freeseries-ui: selftest: {m}");
        1
    };
    let Ok(s) = std::os::unix::net::UnixStream::connect(client::sock_path()) else { return fail("no daemon socket") };
    let _ = s.set_read_timeout(Some(Duration::from_secs(6)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(6)));
    let Ok(mut w) = s.try_clone() else { return fail("socket") };
    let mut r = BufReader::new(s);
    for (id, cmd, args) in [(1, "hello", r#"{"client":"ctl"}"#), (2, "list_outputs", "{}")] {
        if writeln!(w, r#"{{"id":{id},"cmd":"{cmd}","args":{args}}}"#).is_err() {
            return fail("write");
        }
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 || !line.contains(r#""ok""#) {
            return fail(&format!("{cmd}: {}", line.trim()));
        }
    }
    println!("freeseries-ui selftest: ok");
    0
}

/// `--features shot` (test rigs only): FREESERIES_UI_SHOT=<out.png> writes a screenshot of the window once the
/// daemon's data is in (and FREESERIES_UI_SHOT_MS after the first frame), then quits.
#[cfg(feature = "shot")]
mod shot {
    use super::*;
    use slint::ComponentHandle;
    pub fn arm(app: &AppWindow, _c: &Client) {
        let Ok(path) = std::env::var("FREESERIES_UI_SHOT") else { return };
        let ms = std::env::var("FREESERIES_UI_SHOT_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2500u64);
        let w = app.as_weak();
        let t = Box::leak(Box::new(slint::Timer::default()));
        t.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(ms), move || {
            if let Some(a) = w.upgrade() {
                match a.window().take_snapshot() {
                    Ok(buf) => {
                        let _ = draw::write_png(&path, buf.width(), buf.height(), buf.as_slice());
                        eprintln!("shot: wrote {path} {}x{}", buf.width(), buf.height());
                    }
                    Err(e) => eprintln!("shot: failed: {e}"),
                }
            }
            let _ = slint::quit_event_loop();
        });
    }
}
