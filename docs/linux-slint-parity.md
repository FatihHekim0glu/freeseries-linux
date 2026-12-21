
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
