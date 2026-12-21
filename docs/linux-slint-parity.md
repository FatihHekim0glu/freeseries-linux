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
