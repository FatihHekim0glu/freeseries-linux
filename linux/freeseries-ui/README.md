# freeseries-ui: the native FreeSeries window

Slint 1.19 (software renderer, winit on Wayland and X11), no GPU, no WebKit, no GTK, no async runtime. A pure client of the
daemon's UI socket (docs/linux-port.md 11.1). Own workspace and lock file; `cargo build --profile dist` in this directory.
Closing the window ends the process. Look: `ui/theme.slint` (tokens of app/src/styles.css and DESIGN.md, plus every shared widget).

## Seams (a package edits only its own pair of files)
| Package | Slint | Rust | Slint global filled by Rust |
|---|---|---|---|
| eq | `ui/pages/eq.slint` (`EqPage`, `EqHeader` in the toolbar) | `src/pages/eq.rs` | `EqState` |
| presets | `ui/pages/presets.slint` (`PresetPicker`, toolbar) | `src/pages/presets.rs` | `PresetsState` |
| mixer, devices (+`SetupPage`), mic (+`MicHeader`), headset (view "plugins"), compare, eartest, settings (+`LogPage`) | `ui/pages/<name>.slint` | `src/pages/<name>.rs` | `<Name>State` |

`app.slint` places every page; `main.rs` calls `pages::init_all`. Each `src/pages/<name>.rs` has `pub fn init(app: &AppWindow, client: &Client)`:
set properties and callbacks of its global (`app.global::<EqState>()`), never touch another package's files. `if` in `app.slint` creates a page
only while it is shown, so a hidden page costs nothing.

## Rust API (UI thread only; closures need not be `Send`)
* `client.call("cmd", json!({..}), |res: Result<Value, String>| ..)`: request with id; the callback runs once on the UI thread
  (`Err("disconnected")` if the link drops). `client.fire` ignores the answer.
* `client.on_event("devices" | "apps" | "headset" | "log" | .., |data| ..)`; `client.on_conn(|up| ..)` (re-read what you show when `up`).
* Settings: `client.settings()`, `settings_get(key)`, `patch(json!({..}))` (cache + `settings_patch`), `on_settings(|changed| ..)` (all keys on first
  load and after reconnects, then each `settings-changed`; runs at once if loaded). Edit settings only through `patch`; it also runs the `on_settings` listeners (shell and pages) with the patch, once the current handler returned, because the daemon does not echo a patch to its sender (a listener must not patch unconditionally). The sidebar status arrives as the daemon's `status` event.
* `shell::on_page(|view, channel| ..)`: the visible view changed (start `set_analysing` / a meter timer when yours appears, stop it when it goes;
  there are no timers at all while idle). When the window is minimized the handlers hear `("", "")`: stop streams; they hear the view again when it is back. `shell::navigate(view, channel)`, `shell::toast("..")`, `shell::refresh_devices()/refresh_status()`.
  Views: mixer channel devices ear mic plugins settings log setup. `Shell.comparing = true` swaps the channel page for `ComparePage`.
* `portal::open(title, |Option<PathBuf>| ..)` / `portal::save(title, name, ..)`: xdg-desktop-portal FileChooser through libdbus on a short-lived thread.
* `draw::Canvas`: RGBA canvas for a `SharedPixelBuffer` (AA lines, fills) -> `canvas.image()` for an `in property <image>`; `draw::write_png`.
* Never block the UI thread, never add a polling timer that runs while the page is idle; use daemon events.

* Devices page entry points: `pages::devices::open_correction(output_id)` opens Devices with the AutoEq picker for that output (the
  Mixer output strip's correction thumb, the presets footer link). The daemon emits `status` (engine started/stopped/moved output,
  one emit, no timer); the Devices page and the shell re-read `snapshot` on it.

## Tools (tools/linux/)
`slint-sandbox.sh build | shot <page> <png> | smoke | budget | run <cmd>`: daemon + window under a private `kwin_wayland --virtual` inside
`tools/pw-sandbox/run.sh` (private runtime dir, D-Bus, PipeWire; nothing reaches the user's screen). `shot` needs the `shot` feature binary
(built by `build`; test rigs only). `slint-budget.sh [secs] [page]` prints RSS, PSS, Private_Dirty, threads, CPU, wakeups, startup and binary size.
`tests/smoke.sh` is the headless smoke test.

## Notes
* Font: the system's (fontconfig), as in the React UI (it ships no font file); Slint has no tabular-figure switch.
* `vendor/blocking` is `blocking` 1.7.0 with the 500 ms idle wakeup removed (zbus pulls it in): 0 wakeups when idle instead of 2 per second.
* Wayland focus on `raise` is best effort: winit 0.30 cannot apply an XDG activation token to a window that exists already.
