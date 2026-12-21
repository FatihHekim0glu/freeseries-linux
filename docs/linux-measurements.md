# Linux port measurements (WP00, 2026-12-19)

## Toolchain status (this machine, no root)

| Item | Status | Detail |
|---|---|---|
| Node >= 22.18 | PASS | Official Node 22 LTS tarball (v22.24.0, sha256 verified against nodejs.org SHASUMS256.txt) unpacked to `~/.local/opt/node`. Add `export PATH=$HOME/.local/opt/node/bin:$PATH`. |
| cargo >= 1.85, clippy, rustfmt, `x86_64-pc-windows-gnu` target | BLOCKED | `~/.cargo/env` does not exist. The user-space `rustup` install (`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh -s -- -y --profile minimal -c clippy -c rustfmt`, then `rustup target add x86_64-pc-windows-gnu`) was refused by the agent permission layer (auto mode: piping a download into a shell), so nothing was installed. The user can run those two commands, or `sudo pacman -S --needed rustup && rustup default stable && rustup target add x86_64-pc-windows-gnu`. |
| libpipewire-0.3 (pkg-config) | PASS | `pkg-config --exists libpipewire-0.3` exits 0; PipeWire 1.6.12, WirePlumber 0.5.21. |
| webkit2gtk-4.1 (pkg-config) | PASS | `pkg-config --exists webkit2gtk-4.1` exits 0 (2.54.5). |
| namcap | PASS | `/usr/bin/namcap` present (3.6.0). |

Remaining command (user): `sudo pacman -S --needed rustup && rustup default stable && rustup target add x86_64-pc-windows-gnu`.

## Sandbox isolation

`tools/pw-sandbox/check-isolation.sh`: sandbox node list is exactly `Dummy-Driver test.headphones test.mic test.speakers`
with every test node having ports (Dummy-Driver excepted), 0 Device objects, and `default.audio.sink` = test.headphones set by WirePlumber;
live snapshot (nodes, Device objects with Profile/Route, metadata: 14 nodes, 5 metadata objects) identical before and after.
Also verified: `fake-device.sh stop` removes `test.headphones`, `start` re-adds it.

## `tools/budget.sh` on pw-mon (sandbox pipewire, 10 s window)

Rss 5908 kB, Pss 1001 kB, Private_Dirty 816 kB, RssShmem 0 kB, 1 thread, 0 voluntary context switches
(plan section 13 reference on the live server: 6.6 MB / 1.7 MB / 1.5 MB; the sandbox server has far fewer objects).

## Server delta for 4 null nodes (3 sinks + 1 Audio/Source/Virtual, `support.null-audio-sink`, sandbox)

`SANDBOX_PULSE=1 tools/pw-sandbox/run.sh tools/pw-sandbox/delta.sh` (two runs; delta.sh now fails unless all 4 nodes have ports, which they did: 3 stereo sinks + 1 MONO virtual source):

| Process | Delta Rss | Delta Pss | Budget (soft) |
|---|---|---|---|
| pipewire | +1088 / +1032 kB | +1137 / +1024 kB | <= +3 MB |
| wireplumber | +220 / +216 kB | +463 / +210 kB | <= +1.5 MB |
| pipewire-pulse | 0 / 0 kB | +9 / -7 kB | <= +1 MB |

(An earlier measurement, +0.6 MB / +0.07 MB, was taken while WirePlumber was stalled and the nodes had no ports; it was invalid.)

Caveats: nodes are not linked or running (no graph traffic); no pulse clients are attached.

## Sandbox findings for later work packages

- WirePlumber 0.5.21 stalls on a plain null `Audio/Source` (it stays at 0 ports and no later node is configured).
  The sandbox `test.mic` is `Audio/Source/Virtual`; WirePlumber then sets `default.audio.sink` and
  `default.audio.source` itself, so tests need no manual `pw-metadata` default. FreeSeries virtual nodes are
  `Audio/Sink` and `Audio/Source/Virtual`, which are not affected.
- `pw-dump` prints harmless `enum params ... Latency/Tag failed` errors on stderr for null sinks.

## Server delta with the real `freeseries.*` nodes (WP07, sandbox)

`SANDBOX_PULSE=1 tools/pw-sandbox/run.sh <script>`: the dist `freeseriesd`, then `ctl install_device` (main + mic) and two `ctl add_channel_device` (media, chat): 4 adapter nodes with ports, the daemon's one client, no links yet (links arrive with WP08/WP09, so this is the node floor). Two runs:

| Process | Delta Rss | Delta Pss | Budget (soft) |
|---|---|---|---|
| pipewire | +800 / +820 kB | +800 / +821 kB | <= +3 MB |
| wireplumber | +220 / +220 kB | +220 / +221 kB | <= +1.5 MB |
| pipewire-pulse | 0 / 0 kB | 0 / +1 kB | <= +1 MB |

Restarts on the same server cost more than the first start (re-measured in review, 4 nodes, `SANDBOX_PULSE=1`): the first start was pipewire +956 kB RSS / +956 kB Private_Dirty; restarts 2 to 4 were +1.43 to +1.48 MB RSS and Private_Dirty. wireplumber grew +196, +268, +304, +380 kB across the 4 starts (about 60 kB more per restart); pipewire-pulse stayed at 0. Use pipewire about +1.45 MB and wireplumber +0.2 to +0.4 MB as the steady-state baseline, not the cold figures above.

Within budget. The delta includes the daemon's own client object. Links, the engine filter and the voice filter are measured by WP09/WP12/WP30 (pre-work pw-filter C6: later starts cost more than the first).

## WP27 Level 2 spatial: the filter-chain helper (sandbox, 14-channel 1024-tap HeSuVi-layout WAV, 48 kHz, quantum 1024)

`tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_spatial -- --ignored --exact --nocapture an_idle_chain_costs_nothing_and_playing_starts_cleanly`. One helper (`pipewire -c spatial-main.conf`) per channel that has the switch on; 8 convolver pairs (16 convolvers).

| State | Rss | Pss | Private_Dirty | Voluntary context switches / 10 s | CPU ticks / 10 s |
|---|---|---|---|---|---|
| idle (switch on, nothing plays into the 7.1 sink) | 8.9 MB | 4.1 MB | 2.3 MB | 0 | 0 |
| playing (an 8-channel stream into the 7.1 sink) | 15.7 MB | 9.3 MB | 5.5 MB | 469 | 12 (about 1.2 % of a core) |
| idle again after the stream ended | | | | 1 | 0 |

- Idle is free because the chain's stereo output is linked into the channel only while a stream is linked into the 7.1 sink (the daemon follows the registry's links). With the link held permanently, the same idle chain cost 469 wakeups and 8 ticks per 10 s (the channel sink drives the graph every quantum), 8 times the section 13 silence budget of 0.1 %.
- Start-up is clean: a 3 s tone played into the 7.1 sink arrives at the channel monitor as 143 996 of 144 000 frames (the link is made as the stream arrives).
- Daemon memory (`memory_returns_when_the_switch_goes_off`, audio flowing through the chain in the on phase, 4 on/off cycles): Private_Dirty S1 2232 kB, after the cycles 2260, 2276, 2276, 2280 kB (within 100 kB of S1). The helper's memory is its own process and is returned in full when the switch goes off.
- Why a helper process: PipeWire 1.6.12's filter-graph plugins keep memory after a module unload. A `pw-cli` load/unload of the same module in the sandbox kept about 770 kB after the first cycle and then grew about 20 kB per cycle; the `sofa` plugin about 3.3 MB per cycle on the daemon's heap. The earlier "+230 kB per cycle" figure for the builtin convolver was not reproduced; the helper decision stands on the figures above.
- `spatial=true` (Level 1 detection, `get_state`'s `freeseries_device.spatial_sound`) shows for a channel only while a stream plays into its 7.1 sink, because the detection needs the chain's output linked into the channel. `get_state` has a single `freeseries_device` (Main), so Media and Chat surround is not visible there.

## UI budget: the real window (WP26, re-measured at G3 and G4)

`tools/pw-sandbox/run.sh env FS_DAEMON=<freeseriesd> FS_UI=<freeseries-app> CYCLES=20 bash tools/linux/ui-budget.sh`: the dist daemon with every area running, the release `freeseries` window started on demand (`ctl open_ui`) inside a headless KWin on a private socket, closed the way a user closes it (KWin `closeWindow`). The numbers are the plan section 13 rows "UI open" and "UI closed". Nothing here touches the live session.

| Row | WP26 | G3 (window follows the daemon) | G4 (Stage 2 flip) | Limit |
|---|---|---|---|---|
| UI open, three processes, USS | 191-194 MB | 195 MB (`freeseries` 60, WebKitNetworkProcess 26, WebKitWebProcess 109) | not logged; ui-budget rc 0 | 200 MB (the tool's limit is 204800 kB USS; measured RSS across the three processes is 431 MB, so the plan's 250 MB RSS soft target is exceeded, see plan section 13) |
| UI open, RSS | | 431 MB | | 450 MB |
| Window closed: UI and WebKit processes left | none after 256 ms | none after 31 ms (the check included) | none | none within 2 s |
| Daemon Private_Dirty growth over 20 open/close cycles | below 200 kB | +68 kB | +60 kB | below 200 kB |
| Engine xruns during the cycles | 0 | 0 | 0 | unchanged |
| 10 ms blocks more than 6 dB below the median (music into Media) | 0 | 0 of 4288 | 0 of 4288 | 0 |

Notes:

- The USS of the open window is 195092 kB against the 204800 kB limit: about 9.7 MB (5 %) of headroom. It is WebKitGTK's own cost (the WebProcess alone is 109 MB); the daemon cannot trim it. Below the limit is the thing that matters, because with the window closed the cost is 0.
- G4 flipped the policy to the daemon, so the window stopped running the placement, plan and tray loops; G4's USS was not logged, only that `ui-budget` passed (rc 0) and the daemon's Private_Dirty after the 20 cycles stayed at S1 plus 60 kB.
- Before G4 the window process was resident (about 190 MB USS, started hidden at login). That figure is the cost that G4 removed for every moment the window is closed.
- `ui-budget.sh` sets the plan with `settings_patch` (the daemon derives it); the `FREESERIES_*_FORCE` variables are gone (FINAL item 6).

## S1 CPU profile (FINAL, 2026-12-20, dist build, sandbox, quantum 1024)

**Where the time goes.** S1 here is the `s1_s2_and_analyser` state: three channels with ten-band EQs, a 440 Hz tone into Media, output EQ of ten bands. Per-thread CPU over 20 s windows (`cpu_by_thread`, now with user/system split and wakeups; `FS_S1_PROFILE=<n>` repeats the windows): `freeseriesd`, `engine` and `headset` 0.000 % and 0 wakeups; `data-loop.0` all of it, 46.9 wakeups/s (= 48000/1024, one per quantum, no extra wakeups), user 0.30-0.60 %, system 0.00-0.20 %. `perf`, `strace` and `bpftrace` are not installed (and nothing here may use sudo), so the profile is per-thread `schedstat`/`stat` deltas plus an offline benchmark of the DSP on the same chains (dist build, `Dsp` + `ChannelChain` + `OutputChain`, 1024 stereo frames, ten bands; a throw-away example, not committed):

| part | before | after |
|---|---|---|
| one stereo EQ, 10 bands, per cycle | 30.0 us | 15.2 us |
| media chain + output chain per cycle (EQ x 2, limiter, meters, gains) | about 65 us (0.30 %) | 33.7 us (0.158 %) |
| PipeWire graph scheduling, port copies, the process wrapper (rest of `data-loop.0`) | about 0.17 % | unchanged |

The silent channels cost nothing but the zero test (their chains are skipped after 4 s, as before); the analyser, meters and the main-loop timers do not show up (0 wakeups on the main thread, taps are off). The EQ was the biggest single item and it was throughput-bound on scalar f64 (9 flops per biquad step, two FP ports): `eq::Eq::process_stereo` now runs left and right as one pair per value, which the compiler turns into SSE2 `mulpd`/`addpd`. The arithmetic is the same IEEE operation on each side, so the output is bit for bit the old one (`output_is_bit_identical_to_the_frozen_eq_on_the_existing_vectors` passes, and it covers stereo with retunes; one band, mono and the other channel counts keep the old loop). No allocation, lock or syscall is added, and the Windows build gets the same speed-up (the guard compiles).

**Before / after, data-loop.0 in percent of one core** (20 s windows, same machine, alternating builds in one session, 3 rounds x 3 windows; the core's clock moves between 0.4 and 4.5 GHz under the powersave governor, which is why the same binary reads 0.33 to 0.60 %):

| build | windows | min | mean | max |
|---|---|---|---|---|
| before (scalar EQ) | 0.637 0.667 0.646 / 0.636 0.545 0.488 / 0.509 0.467 0.417 | 0.417 | 0.557 | 0.667 |
| after (stereo EQ)  | 0.566 0.587 0.602 / 0.587 0.390 0.325 / 0.341 0.342 0.341 | 0.325 | 0.454 | 0.602 |

Two further sets of five consecutive windows: before 0.435 0.445 0.455 0.476 0.478 (mean 0.458 under a busy host), after 0.326-0.332 and 0.330-0.412. The gate run of the final tree read 0.476 % (30 s) and 0.552 % (agent on); `sandbox_engine::s1_budget_and_silence_cpu` (silence with an active engine <= 0.5 %, sleeping engine <= 0.1 %) passes.

**The S1 limit stays 0.5 %.** A real reduction was made (mean -18 %, EQ share halved), and at the boost clock S1 is now 0.33-0.34 %, under the plan's 0.5 %. But CPU time is cycles over clock, the sandbox has no real-time scheduling, and the host's governor leaves the core mostly idle between wakeups, so low-clock stretches still read up to 0.60 %. The remaining cost is PipeWire's own per-cycle work in `data-loop.0`. The gate (`budget-assert.sh`, `sandbox_engine::s1_budget_and_silence_cpu`) keeps the plan's 0.5 % as its default, because only the user may loosen it (FIX-LIST section 4, plan item 16); `FS_S1_CPU_MILLI=700` is the per-run opt-in for the powersave laptop (worst measured 0.60 %). A decision to move the default is the user's and is not recorded.

## Slint window: the native default (SW, 2026-12-21)

`tools/linux/slint-sandbox.sh budget-assert 20 <page>` (and `budget 30 <page>`): the dist `freeseries-ui` (fat LTO, opt-level s, 15.8 MB binary) and the dist daemon, a private headless `kwin_wayland --virtual`, the private PipeWire of `tools/pw-sandbox/run.sh`; no output is added, so the engine is stopped and the EQ page shows its empty state. Memory is read once the window is mapped and drawn and RSS stopped growing, and again after the idle window (the larger of the two is judged: a host that is short of memory swaps an idle window out, which only lowers a reading; the tool prints a NOTE when VmSwap is above 0). Measured on a loaded laptop (load average 11 to 30, 24 GB RAM, 8 GB of it swapped).

| Row (open, idle, one process) | Slint window | WebKit client (G3, three processes) | Gate |
|---|---|---|---|
| RSS | **21.5 to 25.0 MB** (RssAnon 3.5 MB; the rest is file pages of the 15.8 MB binary and libraries) | 431 MB | 28000 kB |
| PSS | **15.3 to 20.0 MB** | not logged (USS 195 MB) | 21500 kB |
| Private_Dirty | **5.7 to 9.2 MB** (relocations of the binary, Slint's data) | | 11500 kB |
| Threads | 6 (main, `fs-reader`, `async-io`, `blocking-1`, `zbus`, `smithay-clipboard`) | | 6 |
| CPU over 20 to 30 s idle, mixer, settings, devices | **0.000 %** | | 0.030 % |
| CPU over 30 s idle, EQ page (empty state) | 0.033 % | | 0.120 % |
| Wakeups (context switches) per second, mixer and settings | **0** | | 1 |
| Wakeups per second, EQ page, devices page | 12 (the 4 Hz analyser poll and its replies), 1 (the 3 s default_output poll) | | 20 |
| Window closed: UI processes left | none (`tools/linux/slint-sandbox.sh launch`, `smoke`) | none within 2 s | none |
| Startup to the first committed frame | not measured (load average above 10 distorts it; `slint-sandbox.sh budget` prints it) | | |

Notes:

- The first EQ reading was 0.33 % CPU and 74 wakeups a second: with no graph on screen (no output added) the analyser polled at 25 Hz for nothing. Fixed in `pages/eq.rs`: no graph means the slow 4 Hz poll. With a graph and silence the poll is also 4 Hz; only while sound is playing is it 25 Hz, and only while the EQ page is visible.
- The window is 6 threads: main, `fs-reader` (the daemon socket) and four from winit (zbus's portal settings: `async-io`, `blocking-1`, `zbus::Connection`; the Wayland clipboard: `smithay-clipboard`); `vendor/blocking` removes the 500 ms idle wakeup of zbus's pool thread.
- The gate is `tools/ci-linux.sh slint` (smoke test, then `budget-assert` on the mixer and EQ pages); the limits are in `tools/linux/slint-sandbox.sh` and can be overridden per run with `RSS_KB`, `PSS_KB`, `PD_KB`, `THREADS`, `CPU_MILLI`, `CSW_PER_S_X100`.
- Populated sandbox (devices installed, `test.speakers` added, engine running, silence), measured 2026-12-21 after the review: mixer RSS 22.7 MB, PSS 17.2 MB, Private_Dirty 6.4 MB, 0.000 % CPU, 6.8 wakeups/s (500 ms level poll); EQ with the graph RSS 30.8 to 32.1 MB, PSS 24.6 to 27.0 MB, Private_Dirty 14.7 to 15.9 MB, RssAnon 4.3 to 9.0 MB, CPU 0.30 %, 20 to 22 wakeups/s (4 Hz analyser poll in silence). This is over the 30 MB target on the EQ page; the gate (`budget-assert`, default POPULATE=1) uses these numbers plus margin. The idle "about 22 MB and no wakeups" holds for the Mixer or Settings page without a running engine, and for the empty EQ page (25.1 MB, 0 wakeups). The analyser at 25 Hz with real sound was not measured.
