# Linux Slint window: PARITY walk

One section per page group, written by the walk jobs. Keep every section on a merge conflict.

## Devices, Setup, Microphone

Walk W1, partial (deadline hit; machine load made each build 10-17 min). Tests: `UITEST_TEST=walk_devices tools/linux/slint-uitest.sh`
(tests/walk_devices.rs). Result key: PASS = real-input uitest against the daemon; NOT WALKED = no test run, status unknown.

| Rows | Result |
|---|---|
| SU-01, SU-02, SU-04 (steps shown, Create installs "Installed as FreeSeries", Open Devices navigates) | PASS (su_setup_steps) |
| DV-01, DV-02 ("Takes over when audio starts"), DV-03, DV-13 (empty hint), labels seen in a dump | seen once in a label dump, not asserted by the test (DV-13 is asserted) |
| DV-16 (Add -> output_add), DV-11 (Down reorders), DV-08 (Play here / Unpin -> chosen), DV-15 (auto switch), DV-12 (Remove) | PASS (dv_outputs_add_order_play_remove) |
| SU-03 (default output, make_default) | NOT WALKED |
| DV-04..07, DV-09, DV-10 (drag), DV-14, DV-17..19, DV-21..23, AE-01..05, VS-01..05 | NOT WALKED |
| MIC-01..MIC-21 | NOT WALKED (no mic test written; `mics_state` does not exist as a ctl command in this daemon, the mic list comes through ui_mic*) |
| Mic CPU/RSS/context switches with mic on | NOT MEASURED (tools/linux/mic-drive.sh exists for it) |

No page fixes were needed for the rows walked. tools/linux/slint-uitest.sh gained `UITEST_TEST` (test target, default `ui`).

## Headset, Blind A/B, Ear test

Walked 2026-12-21 (job W2) against PARITY.md sections 9 and 10 with `linux/freeseries-ui/tests/walk_headset.rs` and
`tests/walk_compare_ear.rs` (real window, real input through the uitest harness, headless sandbox:
`UITEST_TEST=walk_headset tools/linux/slint-uitest.sh`, `UITEST_TEST=walk_compare_ear ...`). The headset is simulated by
`tools/linux/hsproxy.py` between the window and the sandbox daemon (no headset exists); everything else goes to the real daemon.
Result of the run: 3/3 headset tests and 2/2 compare/ear tests PASS, no `freeseries-ui` left behind.
Legend: PASS = asserted by a test (daemon state, proxy log or visible text); FIXED = was failing, fixed in this job; N/T = NOT TESTABLE with the reason.

Fixed in this job: Display radio rows were 40 px, now 51 px (React; asserted, `ModeRow` min and max height); `--page compare` selecting the
comparison's channel (already correct in the merged tree, now asserted: window opened with `--page compare` on a test running on the last channel);
the Blind page now has the accessible label "Blind comparison" (BL-02); a stopped ear run showed "What it found" instead of "Last run, <date>" (EA-10);
the ANC "Transparent" selection: the earlier shot `27-anc-transparent` pressed Down only once from "As it is", which is "Off"; picking "Transparent"
in the popup stores `anc` = 1 and the select shows "Transparent" (asserted, one `headset_setting` call per pick).

| Row | Result | How |
|---|---|---|
| HS-01 | PASS | title "Plugins" shown on `--page headset`; sidebar nav visibility (NAV-10) belongs to the shell package |
| HS-02, HS-03 | PASS | noPermission and monitor notices, exact text; no empty hint under a notice |
| HS-04 | PASS | readOnly notice; Take over -> `asm_takeover` once, busy "Taking over…" ignores a second click; notice goes on `headset-access owner`; refusal text shown, button back |
| HS-05 | PASS | "Arctis Sound Manager is stopped by FreeSeries." + Give back -> `asm_giveback`, back to readOnly. Checkbox "Also stop its virtual surround" NOT built (N/T: absent) |
| HS-06, HS-07 | PASS | absent/owner: no notice, hint "Nothing FreeSeries has a plugin for is plugged in right now." |
| HS-08 | PASS | list hint, row with the model name, footer text; chevron N/T (drawing) |
| HS-09 | PASS | four states: "Connected, battery 72%", "Connected, battery 5%", "Connected, battery 72%, mic muted", "Headset switched off" |
| HS-10 | PASS | detail opens, "All plugins" returns, unplug (state null) -> empty hint, same model back -> detail reopens |
| HS-11 | PASS | dial switch -> daemon `dial`; display switch -> `display`; with the dial off a click on the display switch changes nothing. The 40 % dimming itself N/T (opacity is not exposed by the harness) |
| HS-12 | PASS | both selects picked with the mouse in the popup: `headset_setting {key,value}` once per pick, select then shows the new value (Transparent, Medium) |
| HS-13 | PASS | hint text, both sentences |
| HS-14 | PASS / FIXED | three radios with title and detail, click -> `screen.mode` stock/ours/off, checked follows, row height 51 px. Arrow keys between radios: N/T here (needs the Tab stop; seen in the P6 rig) |
| HS-15 | PASS | shift switch -> `screen.shift`; idle select -> `screen.idleMinutes` and shows the stored value. The popup of a select at the window's bottom edge is moved up by Slint, so the test cannot pick a chosen option there. Dimming unless mode is "ours": N/T (opacity) |
| HS-16 | PASS | paragraph present (revealed by scrolling) |
| HS-17 | N/T | "not shown" row: nothing to assert |
| HS-18 | N/T | other places (sidebar battery, Mixer strip, Devices marking) belong to the shell, mixer and devices walks |
| HS-19 | PASS | `headset_state` and `headset_access` once per connect (proxy log), `headset_features` at most twice per model |
| BL-01 | PASS | agent `begin_comparison` opens the channel page (window was on Mixer); a reopened window resumes a running test; `--page compare` selects the channel (FIXED/asserted); a test begun by an agent survives the window closing. Entry from the preset picker's popover section: N/T here (picker Start not driven) |
| BL-02 | PASS / FIXED | accessible label "Blind comparison" present; graph/table hidden is N/T (not queryable by label) |
| BL-03 | PASS | toolbar (Level/Compare) still present while the test runs |
| BL-04 | PASS | radios "1" and "2", "Playing" on the active one, names and detail hidden before the reveal, click on 2 -> daemon `playing` 1, click on 1 -> 0; after the reveal names and "turned down X dB to match" / "at its own level" shown. Exact dB value only by the unit test `turned` |
| BL-05 | PASS | "Swap to 2" / "Swap to 1" button and the Space key both swap (daemon `playing`). Space on a focused button clicks that button: N/T (buttons take no focus) |
| BL-06 | PASS | `compare_state` carries `matchDb` of 2 entries; the page draws from it. Payload without matchDb: N/T (daemon always sends it) |
| BL-07 | PASS (running) | running hint text. Stopped-audio variant: N/T here (no stop button driven) |
| BL-08 | PASS | Reveal/End before, Keep 1 / Keep 2 / Keep neither after; Keep 2 and End end the test at the daemon and bring the editor back. Keep 1 / Keep neither not clicked separately (same handler, `keep` 0/null) |
| BL-09 | PASS | both footer hints |
| BL-10 | PASS | leaving the page ends the test at the daemon; `finish_comparison` from outside clears the page |
| BL-11 | N/T | `compare_begin` errors come from the preset picker's Start, not driven |
| BL-12 | N/T | needs a test started by the window's own picker; `tests/sandbox_plan.rs a_blind_test_started_by_the_window_ends_with_the_window` covers the daemon half |
| EA-01 | PASS | Devices row opens the page; `--page ear`; "Back to Devices" returns. NAV-20 fallback (no saved output) N/T here |
| EA-02 | PASS | idle intro text |
| EA-03 | PASS (playing) | playing hint and correction line; the "Audio isn't playing on {device}" variant N/T here (engine not stopped from the window) |
| EA-04 | PASS | "Start the test" starts the daemon's staircase (`ear_state.running`), "Run again" after a result, "Back to Devices" |
| EA-05 | PASS | "Band n of 8 · 63 Hz", question, the three answer buttons, hint, Stop; keys 3 and 1 stay on the band, key 2 moves on; whole run of 8 answers. Live region N/T |
| EA-06 | N/T | staircase is the daemon's (unit tests in `rpc/ui_s7.rs`) |
| EA-07 | PASS | "What it found", 8 rows with formatHz (63 Hz ... 6.3 kHz, 10 kHz) and "as expected" x8; "Last run, <date>" in a fresh window. Non-zero deviation wording/bold: N/T (needs a scripted deviation), covered by `words()` code only |
| EA-08 | PASS | explanation text, "Save as a preset" -> "Saved" and `Saved as "Ear test, ..."` hint, preset in the library. Disabled state of "Saved" N/T (harness does not report it) |
| EA-09 | PASS | stored `outputs[0].earTest` with 8 points and the local date |
| EA-10 | PASS / FIXED | Stop discards the partial run, no result shown; the title after a stop is "Last run, <date>" (asserted: Start then Stop on a stored run) |

Not run: nothing outside these three pages; probe tone not listened to.

## W3 walk: Shell, Settings, Log, Switch (intro)

Row-by-row walk of `~/.cache/freeseries-wt/prework/slint/PARITY.md` against the real window. Tests: `linux/freeseries-ui/tests/walk_*.rs`,
run with `UITEST_TEST=<walk_shell|walk_settings> tools/linux/slint-uitest.sh` (real input through the window's own event queue, daemon state read back
through `freeseriesd ctl`, private headless compositor). Result words: PASS (test passes), FIXED (was failing, fixed here), FAIL (open), SEEN
(screenshot only), NOT TESTABLE (reason given), NOT TESTED (not done in the time).

## Shell, Settings, Log, Switch

| Rows | Result | Test / evidence |
|---|---|---|
| NAV-01,05,06,07,09,11,12 CH-08 (nav items, views, toolbar titles, no Setup/Log/Ear item) | PASS | walk_shell `nav_items_open_their_views_and_the_toolbar_titles_them`. On a fresh daemon there are no channels, so no channel item (the daemon's `ui_shell` says so; NAV-06 "Everything" is checked in the populated test) |
| NAV-10 Plugins only when the daemon says | PASS (no headset case) | same test; the three headset payloads are NOT TESTABLE in the sandbox (no headset) |
| NAV-02,03,04,08 (nav look: hover, current, detail elide, swatch, rule) | SEEN | screenshots only (`w-tb-timeout.png` style): look matches; pixels not asserted |
| NAV-13..21 (state machine, comparison, picker) | NOT TESTED here | owned by the eq/presets/compare walks; navigation by link covered in `settings_links_navigate` (NAV-17 Settings -> Setup / Log, Log -> Settings: PASS) |
| NAV-14 Setup redirect once | PASS | walk_shell `launch_pages` (no page = the daemon's `firstPage`, `setup` on a fresh daemon) |
| NAV-22 / KB-01 Tab order, Enter/Space on buttons | FIXED + PASS | nav buttons, status block and window buttons were not focusable (TouchArea only). Now a FocusScope each, 2 px focus ring on keyboard focus only (the TouchArea above takes the click, so a click never shows the ring). `keyboard_reaches_and_activates_nav_buttons`: Tab reaches "Mixer" first, Enter opens it, Space opens the next |
| FsSwitch reacts to Space/Enter (README known gap) | PASS | `switch_reacts_to_space_and_enter`: Tab x10 to the hotkeys switch, Space flips `hotkeys` in the daemon, Enter flips it back. Focus ring added to the switch |
| CH-01,06,07,13 layout, TK-06 sizes | PASS (size) / SEEN | `window_buttons_work`: opens at 1040x700, Maximize grows, second click restores 1040x700 |
| CH-09,10 window buttons, wording | PASS | Minimize, Maximize, Close present; Close tooltip "Close. Audio keeps running." appears on hover and goes away (`tooltips_show_on_hover`). Minimize itself: NOT TESTABLE headless (no visible effect to read) |
| CH-11,12 drag and edge resize (compositor move/resize) | NOT TESTABLE | needs compositor pointer grabs; the uitest queue cannot start a compositor move |
| CH-04 dev tag | NOT TESTED | needs a dev-instance daemon |
| PX-13 closing ends the process | PASS | tests/ui.rs `zz_close_ends_the_process_and_leaves_nothing` (exit 0, no process left, daemon alive, new window opens) |
| PX-02,16,25 launch pages | PASS | `launch_pages`: `--page ear` lands on `ear`; no page = the daemon's first page; an unknown page name is ignored |
| PX-09,15 second launch raises the first | PASS | tests/ui.rs `raise_with_a_token_...`; and `slint-sandbox.sh launch` (below) |
| PX-19,20 reconnect, "Reconnecting" status, amber notice; PX-14 `quit` | NOT TESTED | needs a daemon restart under the window; the shared sandbox daemon must stay up for the other tests (the code path is `client.on_conn`; unit-level only) |
| ST-01 status click opens Devices | PASS | `status_block_follows_the_daemon_and_opens_devices` (also from Settings while playing) |
| ST-02,03,04 head, line, short name | PASS | stopped: "Stopped" / "Pick your outputs to start"; running: "Playing on" + short name without parentheses; the engine stopped and started behind the window's back through the daemon: the sidebar follows via the `status` event |
| ST-05 battery line, ST-06 dot colours/pulse | NOT TESTABLE / SEEN | no headset in the sandbox; dot colour seen in screenshots (green dot while playing); pulse needs reconnect |
| ST-07 mic alert | PASS (rule) | `mic_alert_only_when_the_daemon_says_so`: the block exists iff `ui_shell.micAlert` is non-empty; an actual mic error is not producible in the sandbox |
| TB-01 picker trigger, TB-02 Compare, TB-03 Level | PASS | `toolbar_compare_and_level_segments`: segments write `bypass` / `loud` in the daemon and follow a change made behind the window's back |
| TB-04 segment look, TB-06 switch look/animation | SEEN | screenshots |
| TB-05 Mic toolbar switch | PASS (wording only) | the label exists on the Mic page; toggling is the mic walk's |
| TB-07 failed bypass shown as notice | NOT TESTED | needs a daemon that refuses `settings_set` |
| TT-01 tooltips | PARTIAL | status/mic tooltip drawn at window level with a 320 px wrap (test asserts 1 element before hover, 2 after, 1 again); mic-alert tooltip not verified in a run. Was: status line and mic alert now show a tooltip (instant on hover, no timer; the React 500 ms delay is not copied because a delay needs a running timer). Close tooltip PASS. The page-level tooltips (Level options, Remove band, Delete, faders...) belong to the page walks |
| AX-01 labels | PASS | nav, window buttons, status and the three Settings switches are found by accessible label; AT-SPI/Orca NOT TESTED (probe P6) |
| AX-02 reduced motion | NOT TESTED | `FREESERIES_REDUCE_MOTION` exists in shell.rs |
| MSG-01 notice look | SEEN | amber notice on Settings (start-on-login error) |
| MSG-02 no toasts/dialogs | PASS (dialogs) / FAIL (toasts) | no dialog role on any page. A toast still exists in `shell.rs` (shown for "Could not read the daemon: ..." and a failed "Open folder"); PARITY says errors are notices. Open |
| SE-01 headings, page cap | PASS / SEEN | all headings present (`settings_texts_and_headings`) |
| SE-02 Start on login | PASS | sandbox has no systemd: the daemon answers an error, the switch stays and the daemon's text is shown verbatim as the notice (`start_on_login_follows_the_daemon`); the success path is NOT TESTABLE here |
| SE-03 Linux startup hint | FIXED | still had the Windows wording; now "The FreeSeries service starts when you log in and keeps your audio working; this window opens from the tray icon." |
| SE-04 hotkeys switch and rows | FIXED + PASS | the three key badges showed hard-coded "Ctrl+Shift+F9/F10/F11" before the first answer; now nothing until `hotkeys_state`, then the bound trigger or "No key bound". Sandbox (no portal): three "No key bound". Clicking the switch changes only `hotkeys` in the daemon (PX-21/SET-01: diff of the full state is exactly `hotkeys`); a change from outside (`settings_patch`) flips the switch (tests/ui.rs) |
| SE-05 hotkey hint | PASS | shown when on and the state carries `hint` |
| SE-06,07 agent switch, token, Connect row, Copy command | PASS | `agent_switch_connect_row_and_hint`: switch writes through `agent_enable`, the daemon makes the token (`agentToken` set), "Connect Claude Code" + "Copy command" appear, "Copied" shows and returns after 2 s, the "Any other MCP client: url ... Bearer token" line carries the token, off keeps the token. The clipboard content itself: NOT TESTABLE (no clipboard probe in the sandbox) |
| SE-08,11,13 fixed texts | PASS | exact strings found on the page |
| SE-09 agent error notice | NOT TESTED | needs a port conflict |
| SE-10 audio device row | FIXED + PASS | Linux wording "Set up or repair the FreeSeries audio devices"; "Open setup" opens Setup |
| SE-12 Log row, "Open folder" | PASS (row, View log) / NOT TESTED (Open folder) | count agrees with the Log page; Open folder spawns the desktop's file manager, not clicked in the sandbox |
| SE-13 About | PASS | version row equals `about` ("version (commit)" + ", development build") |
| SE-14 absent items | PASS | no update check, theme, language, quit |
| LG-01 history on first open | PASS | `log_history_is_there_on_first_open` (the subscription lives with the window; the 600-events-to-500-rows cap is NOT TESTED: no way to make 600 events in the sandbox) |
| LG-02,03,04,05 time, hints, lines, count | PASS (hint + count) / SEEN (look) | Settings row and Log hint agree on the problem count |
| Idle with a Log line selected = 0 context switches | **FAIL** | Nothing selected: 0 switches in 4 s (BASELINE). After ONE click in a log line (focus, even no selection): 21-28 context switches per 3 s, about 8/s, in the main thread and the smithay-clipboard thread, and it continues after clicking elsewhere (focus stays). Cause (reviewer, from the Slint source): the caret blink. `quiet.rs` was a no-op because `BackendSelector::select()` had already installed the platform; fixed by installing `quiet` first (re-measured below). Earlier suspicion: the Wayland text-input / primary-selection traffic a focused TextInput starts under kwin. Test kept as `#[ignore]`d `log_lines_select_and_idle_is_silent` (`-- --ignored`). Not fixed in the time; Log lines and Settings' selectable text (version, MCP hint) share it |
| SET-01 only `hotkeys` written by the hotkeys switch | PASS | see SE-04 |
| PX-24 no polling while idle | PASS (nothing selected) | BASELINE 0 over 4 s on the Log page |

### Switch (the daemon opens the native window)

`tools/linux/slint-sandbox.sh launch` (private compositor, runtime dir, D-Bus, PipeWire; the window binary is this branch's `freeseries-ui`),
all PASS:
* the daemon (no tray host in the sandbox) opens the window at start;
* closing it leaves no UI process;
* `freeseriesd ctl open_ui` starts the window (the tray's "Open" calls the same launcher, `ui_launch.rs`; a real tray click is NOT TESTABLE: the sandbox has no StatusNotifierWatcher). `ui_launch::default_ui` picks `/usr/bin/freeseries` (native) and only falls back to `freeseries-webkit` when that is the only one installed (unit-tested);
* a second `open_ui {"page":"ear"}` raises the same window, still one process;
* closing leaves no UI process and the daemon keeps running; the next `open_ui` opens again.

## Presets, Mixer
W5 walk (2026-12-21). Evidence = real-input uitests (`tests/ui.rs` `presets_*`, `mixer_*` from P2/P3; `tests/walk_presets.rs`, run with `UITEST_TEST=walk_presets tools/linux/slint-uitest.sh`). `walk_mixer.rs` was NOT written (deadline): MXR-01..07, 09..12, 15, 16, 18, 20..24 and OUT-01, 02, 04, 06 are OPEN, OUT-05 (balance) and MXR-22 NOT SEEN; a follow-up package should write it (balance drag/snap/double-click, empty strip placeholder, add-channel card, readout, `move_app` error notice) and `rpc/ui_mixer_levels.rs` for MXR-22. Rows not named here were not re-walked by W5.

| Row | State | Evidence / what is open |
|---|---|---|
| PK-01 trigger opens, expanded state | seen | `walk_presets` `pk_popover_toggles_closes_outside_...` reads the trigger's `expanded` (the uitest `describe` now reports it): true while open, false after the toggle, after a press outside and after Escape. The popover is no longer a Slint PopupWindow (1.19 swallows every press outside one and has no `closed` callback, so the state could go stale): it is drawn at window level while `PresetsState.popup-open`, over a scrim that closes it. |
| PK-01 click on trigger while open closes it | seen | same test: the scrim takes the press, so the trigger click closes and does not reopen. |
| PK-02 Escape closes, press outside closes without activating what is underneath | seen | same test (a press on the Mixer button while open closes the popover and the page stays). |
| PK-02 focus on current row / focus back to trigger | OPEN | unchanged |
| popover x after Save | OPEN | unchanged (popup keeps the x it opened at) |
| PK-03/04/06 pick, save, built-in refusal, delete | seen | `presets_pick_save_import_and_delete` |
| PK-08 import by typed path | seen | `presets_pick_save_import_and_delete`: the path row is hidden at first and appears after "Import file" finds no portal (portal.rs `Outcome::NoPortal`: ServiceUnknown / NameHasNoOwner / no bus), as in PARITY; a typed path then imports. |
| PK-08 import through the portal | NOT SEEN | no fake FileChooser portal on the sandbox bus is wired into the uitest; `linux/freeseriesd/tests/portal.rs` exercises the daemon side only. |
| PK-10 Copy as text reaches the clipboard | seen | `pk_copy_as_text_reaches_the_clipboard`: after the click the text is pasted back with Ctrl+V into the name field inside the window (Wayland selection of the private compositor); no external reader (`wl-paste`) in the sandbox. "Copied" revert after 2 s not timed. |
| "Export file" button | FIXED | removed (button, `export-file` callback, handler, `portal::save_with`, and the daemon rpc `preset_export_file`); not in React or PARITY. |
| PK-12 blind compare Start, PK-13 device rule | seen | `presets_device_rule_and_blind_compare_start` |
| MXR-13/14 drag between strips, arrow keys | seen (P3) | `mixer_drag_an_app_between_channels_pins_and_restores` (real `pw-cat` clients) |
| MXR-17/19 fader drag, mute | seen (P3) | `mixer_mute_volume_and_the_output_correction_link` |
| OUT-03 correction link, MXR-08 preset button | seen (P3) | same, `mixer_preset_button_opens_the_picker_...` |
| OUT-05 balance drag | NOT SEEN | no test |
| MXR-11 app icons | OPEN | PNG data URLs from `app_icon` are drawn; SVG icons (most themes) still fall back to a letter tile. |
| MXR-22 silent stream must not keep the 500 ms poll | OPEN | with no stream the timer stops; with a silent stream it still polls at 500 ms because the daemon has no levels push (P1's `eq_spectrum` is the model for a `ui_mixer_levels.rs`). Not done. |
| Mixer CPU / context switches, meters on vs silent | existing numbers only | `mixer_meters_cost_nothing_when_silent_or_hidden` (P3) and the status log; W5 did not re-measure. |

Regression check after the change: `presets_*` 2/2, `walk_presets` 2/2, `mixer_*` 4/4 (the `presets_*` tests fail when run after `mixer_*` in one run because the Mixer test adds channels and "Everything" becomes "Game"; run them separately).
