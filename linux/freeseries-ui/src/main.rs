#![allow(clippy::type_complexity, clippy::collapsible_if)]
#![allow(dead_code)] // seams (client, draw, portal, shell helpers) are used by later packages

//! freeseries-ui: the native FreeSeries window (Slint, software renderer, winit; no GPU, no WebKit, no GTK, no
//! async runtime). A pure client of the daemon's UI socket. See README.md for the seams later packages use.
//!
//! Start order matters: connect and say `hello` first, so a second launch exits (the daemon raises the first window)
//! before a window exists; then create the window; then start the reader thread (needs the Slint backend).
//! Closing the window ends the event loop and the process: nothing is kept in a tray (the daemon owns it).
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
    let launch = Launch {
        page: arg("--page"),
        minimized: args.iter().any(|a| a == "--minimized"),
        token: std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty()),
    };
    let first = client::first_contact(&launch);

    // The window's app id is the desktop file's name, as the daemon's transient unit uses it.
    let id = if client::instance_dir() == "freeseries-dev" { "dev.freeseries.dev" } else { "dev.freeseries.app" };
    let _ = slint::set_xdg_app_id(id);
    quiet::install();
    let app = AppWindow::new().expect("window");
    let c = Client::get();
    shell::init(&app, &c, launch.page.as_deref());
    pages::init_all(&app, &c);
    shell::announce();
    #[cfg(feature = "shot")]
    shot::arm(&app, &c);
    #[cfg(feature = "uitest")]
    uitest::start(&app);
    client::start(first, launch.page.clone());
    if !launch.minimized {
        app.show().expect("show");
    }
    slint::run_event_loop().expect("event loop");
    // The window is gone: exit now, whatever the reader thread is blocked on.
    std::process::exit(0);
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
