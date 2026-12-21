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
  Mixer output strip's correction thumb, the presets footer link). The daemon pushes `status` (engine started/stopped/moved output; S0's ui_s0,
  no timer) and the Devices page uses its payload.

* The sidebar is the daemon's: `ui_shell {}` (channels, short names, status line, battery rule, first page, `hasPlugins`, mic detail,
  `compareChannel`; rpc/ui_shell.rs) is asked again on `devices`/`status`/`headset`/`settings-changed` and on reconnect, one request at a
  time. `ui_state_get {}` replaces `state_get` (which answers `{}` before the first UI patch). `shell::refresh()` asks again.
* Shared widgets are controlled: `FsSwitch`, `FsSlider`, `FsFader`, `Select`, `Segmented` never assign their own `checked`/`value`/
  `current`. They call `toggled(new)` / `changed(v)` / `selected(i)` / `picked(i)` and the page sets the property (a two-way binding is
  fine, but the page's callback must set it). A slider shows the pointer while it is pressed.
* `StatusDot` pulses (state "reconnecting") with eight 150 ms steps of a timer that exists only while a dot pulses.
* `--selftest`: hello as `ctl` + one `list_outputs`, exit 0/1, no window.

## Tools (tools/linux/)
`slint-sandbox.sh build | shot <page> <png> | smoke | budget | run <cmd>`: daemon + window under a private `kwin_wayland --virtual` inside
`tools/pw-sandbox/run.sh` (private runtime dir, D-Bus, PipeWire; nothing reaches the user's screen). `shot` needs the `shot` feature binary
(built by `build`; test rigs only). `slint-budget.sh [secs] [page]` prints RSS, PSS, Private_Dirty, threads, CPU, wakeups, startup and binary size. `mic-drive.sh` drives the Mic page with real KWin fake-input (tools/linux/fsinput) and measures CPU.
`tests/smoke.sh` is the headless smoke test.

## Notes
* Font: the system's (fontconfig), as in the React UI (it ships no font file); Slint has no tabular-figure switch.
* `vendor/blocking` is `blocking` 1.7.0 with the 500 ms idle wakeup removed (zbus pulls it in): 0 wakeups when idle instead of 2 per second.
* Wayland focus on `raise`: `src/activation.rs` applies the launcher's XDG activation token to the existing window (xdg_activation_v1 through
  a foreign-display wayland-client connection); without a token (or on X11) it falls back to `focus_window` and a request for attention.

## Interaction tests (clicks, drags, wheel, typing, keys)
The headless compositor cannot inject input, so with `--features uitest` (never in the dist build) the window drives itself:
`src/uitest.rs` listens on the unix socket named by `FREESERIES_UITEST_SOCK` (off when unset) and runs one command per line on the UI
thread with Slint's own window events and element queries, the path a real pointer or key takes. `tests/common/mod.rs` wraps it
(`Ui`), `tests/ui.rs` holds the tests, `tools/linux/slint-uitest.sh [filter] [-- --nocapture]` builds and runs them inside the private
sandbox (compositor, runtime dir, D-Bus, PipeWire, daemon; fails if a `freeseries-ui` is left). Screenshots and logs: `tmp/uitest-last`.
* Elements are found by accessible label (a `Text` carries its text as its label; widgets in theme.slint set `accessible-label`), with
  an optional role: `u.click("switch:Start on login")`, `"button:Devices"`, `"text:Add#1"` (`#n` = n-th match), `"has:Band 1 of"`
  (label contains), `"textinput:"` (a field), `"id:FsText::input"` (element id). Several elements share one label (a Row's text, its
  switch): use the role. The query skips what a Flickable clips: `u.reveal(sel)` wheels the page until it is there.
* `Ui::start(name, Some("page"))`, `click`, `drag(sel, dx, dy)`, `wheel(sel, dx, dy)`, `type_text`, `key("Enter" | "Ctrl+a" | "2")`,
  `get(sel)` -> `{role,label,value,checked,x,y,w,h}`, `list()`, `page()`, `shot(name)`, `wait(..)`/`wait_for`/`wait_page`/`wait_gone`.
  The window has no timers: tests poll. The daemon side: `ctl(cmd, args)`, `setting(key)`, `wait_setting(key, ms, pred)`
  (`freeseriesd ctl`, a second client). `start_audio(&mut u)` in tests/ui.rs does the first-run flow through the window.
* To add a test for a page: add `#[test] fn name() { let _g = serial(); let mut u = Ui::start("name", Some("page")); ... }` to
  tests/ui.rs. Find labels with `-- --nocapture` and `println!("{:?}", u.labels())`; assert what the user sees (`checked`, `exists`,
  `page`) AND what the daemon got (`setting`, `ctl_try`). One window at a time (the daemon allows one UI): take `serial()`.
* By hand: `tools/linux/slint-uitest.sh shell <script>` runs <script> with daemon + compositor up; the commands (`click`, `list`,
  `get`, `shot`, ... one per line, `ok <json>` / `err <msg>` back) are documented at the top of src/uitest.rs.
* build.rs compiles a patched copy of ui/ for this feature only: the software-renderer embedding drops all `accessible-*`, and the
  compiler then requires `accessible-role` to be constant (theme.slint:582 `clickable ? button : none` is not; the dist build never
  checks). Keep roles constant in new widgets.
* Known gap found by the first tests: FsSwitch does not react to Space/Enter (the React checkbox does).
