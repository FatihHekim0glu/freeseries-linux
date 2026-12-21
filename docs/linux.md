# FreeSeries on Linux

How the Linux port is laid out, how to build and check it, and the numbers measured for it. The design and the reasons are in [linux-port.md](linux-port.md); the day-to-day log of what landed is [linux-port-status.md](linux-port-status.md); the early sandbox numbers are in [linux-measurements.md](linux-measurements.md).

## What runs

- `freeseriesd` (`linux/freeseriesd`): the daemon. It owns the PipeWire nodes (`freeseries.main` ("FreeSeries", the default sink), `freeseries.media`, `freeseries.chat`, `freeseries.mic`), the EQ filter, the routing, the headset (hidraw), the tray, the hotkeys and the MCP agent. About 10 MB RSS (5 MB PSS) while playing, 4 threads (main, `data-loop.0`, `engine`, `headset`), no tokio, no GTK.
- `freeseries` (`linux/freeseries-ui`, package `freeseries-ui`): the window, a native Slint program (software renderer, no GPU, no WebKit, no GTK, no async runtime, one process, about 22 MB RSS open on an idle page, 30 to 35 MB on the EQ page of a running engine), talking to the daemon over the UI socket. The older WebKitGTK client (`app/src-tauri`) is optional: package `freeseries-ui-webkit`, `/usr/bin/freeseries-webkit`, built with `FREESERIES_WEBKIT=1`, used by setting `FREESERIES_UI=/usr/bin/freeseries-webkit` for the daemon (`systemctl --user edit freeseriesd`). The daemon starts `/usr/bin/freeseries`, or `freeseries-webkit` when only that is installed. **Stage 2 (delivered, G1 to G6):** the daemon owns every policy area (`hello.owns` lists all nine), starts nothing at login (unless there is no tray host, no StatusNotifierWatcher, or no session bus: then the window opens visibly at start, plan 11.3), and starts the window on demand (tray click, `freeseriesd ctl open_ui '{"page":"ear"}'` (or `compare`; `--page ear` is the window's own flag)). Closing the window exits the process: with the window closed no UI process runs (`tools/linux/slint-sandbox.sh launch` checks it; `ui-budget.sh` does the same for the WebKit client). Open, the Slint window costs about 22 to 35 MB RSS in one process (the WebKit client: 195 MB USS in three), see `docs/linux-measurements.md`, "Slint window". The tray, hotkeys, pinning, the OLED, AutoEq and the agent all work with the window closed.
- Packages: `freeseries` (daemon, user unit, udev rule, desktop file), `freeseries-ui` (the Slint window, `/usr/bin/freeseries`) and, only with `FREESERIES_WEBKIT=1`, `freeseries-ui-webkit`. `./scripts/upgrade.sh` builds and installs both from a working tree (`./scripts/upgrade.sh --nodeps` when Rust and Node come from rustup or your home directory instead of pacman).

## Build and check

```
. ~/.cargo/env
cargo test --release                          # the engine crate
cargo build --profile dist -p freeseriesd     # what the package ships (fat LTO, stripped)
tools/ci-linux.sh                             # every stage CI runs
tools/ci-linux.sh sandbox                     # sandbox tests, ONE TEST PER SANDBOX (they share a daemon socket and state)
```

Everything that needs PipeWire runs inside `tools/pw-sandbox/run.sh`: a private PipeWire and WirePlumber on a temporary runtime directory, with null sinks standing in for the headset (`test.headphones`) and the speakers (`test.speakers`). It never touches your session. To run one sandbox test by hand: `tools/pw-sandbox/run.sh cargo test --profile dist -p freeseriesd --test sandbox_x -- --ignored --exact name`. Two cases need more and are not part of `ci-linux.sh sandbox`: the real-time allocation guard (`--features rt-alloc-guard`, plan section 17) and the PulseAudio test (`SANDBOX_PULSE=1`, see `tools/pw-sandbox/README.md`). The sandbox has no real-time scheduling, so scheduling jitter is higher than on a real desktop.

## Measuring tools (WP30)

All of them run inside the sandbox. They drive `pw-cat`, `pw-record` and `pw-link`, so they need no libpipewire and no daemon build. With `FS_DAEMON=<freeseriesd binary>` they start that daemon (every policy area on, a ten-band plan on three channels, `test.headphones` as the output) and measure it; without it they build a small stand-in graph (`tools/linux/standin.sh`, a filter-chain that plays `fsx.media` into `test.speakers`), which is how the tools themselves are tested.

`run.sh` starts from `env -i`, so set the variables inside it:

```
tools/pw-sandbox/run.sh bash -c 'FS_DAEMON=target/dist/freeseriesd tools/linux/latency.sh eq10 1024'
```

| Tool | What it does |
|---|---|
| `linux/freeseriesd/examples/latency.rs`, `tools/linux/latency.sh [variant] [quantum]` | Plays a click train into `freeseries.media` and records two taps in ONE capture stream, so they are sample-aligned: the media sink's monitor (before the engine) and `test.headphones`' monitor (after it). The lag of the second behind the first, per click, is what the engine adds. `MAX_QUANTA` (default 1.0) turns it into a pass/fail, `EXPECT_MS` into a known-answer check. |
| `examples/soak.rs`, `tools/pw-sandbox/soak.sh --minutes 120` | A continuous 1130 Hz tone through the graph, analysed in 10 ms blocks for dropouts and phase jumps. With `--tap-pre NODE` (the daemon default is `freeseries.media`) a second tap BEFORE the engine is recorded in the same stream, and the log says how many glitches were already there (`SOAK_CLASS before_engine=` player or server) and how many only after the engine (`engine_only=`). Every `--interval` seconds `tools/budget.sh` samples RSS, PSS, Private_Dirty, threads and wakeups, plus Private_Dirty and VmSwap of the sandbox's PipeWire and WirePlumber, and the engine's xruns. Verdict: Private_Dirty + VmSwap drift under `DRIFT_KB` (100) for the daemon and `SERVER_DRIFT_KB` (1024) for PipeWire and WirePlumber, xruns under `XRUNS` (0), no dropouts or jumps. RSS + VmSwap drift is printed as advisory only (host reclaim moves it by MBs). With the daemon it also runs the section 13 S1 limits (`budget-assert.sh state S1`) in a 10 s window shortly before the end (`STATE=S0|S1|S2` overrides). |
| `examples/gap.rs`, `tools/linux/switch-outputs.sh [--switches 100] [--warm 30]` | Plays a tone and switches the output between `test.headphones` and `test.speakers` (`ctl set_plan` with the other output) N times, recording both monitors in one stream. Fails on a silent gap over 1 s, or when fewer than N switches were heard. It also reads Private_Dirty + VmSwap of the daemon, PipeWire and WirePlumber before the switches, after `--warm` of them and at the end, and fails when one grows more than `MEM_DRIFT_KB` (1024) after the warm-up. |
| `tools/linux/stall.sh` | Freezes the daemon with SIGSTOP for 60 and 30 ms while the tone plays and reports dropouts and xruns (the Windows `stall.ps1`). Always exits 0: it is a report. |
| `tools/linux/glitch-under-load.sh` | Baseline against CPU load (busy loops, or `--load cargo --manifest PATH` for a real compile), GREEN or RED (the Windows `glitch-under-load.ps1`). |
| `tools/linux/mic-ab.sh` | Records the raw microphone and `freeseries.mic` at the same time to two WAV files, for listening to what RNNoise does. Needs a real mic. |
| `tools/linux/budget-assert.sh`, `ui-budget.sh` | The section 13 limits and the real-window budget (WP26). |

Notes:

- The xruns of a daemon run are the engine's own count (`ctl engine_stats`), which is what "caused by us" means; `stall.sh` and `glitch-under-load.sh` report the growth during the run, not the count since the session opened. The sandbox's PipeWire loads no profiler module, so `pw-top` shows nothing there: without the daemon (the stand-in, or `--pid`) the tools print `xruns=unknown` and say "not measured" instead of passing on a made-up 0.
- Reading xruns is a `ctl` call and wakes the daemon's main thread, so `soak.sh` keeps it out of the state window.
- The tools refuse to run against a live session (`XDG_RUNTIME_DIR`, `PIPEWIRE_RUNTIME_DIR` or `PIPEWIRE_REMOTE` under `/run/user/`) unless `FS_ALLOW_LIVE=1`.
- The tone analyser wraps its reference phase after 10^9 samples (5.8 h at 48 kHz), which would show as one false phase jump. Fine for the 2 h soak.

## Measurements

Sandbox (PipeWire 1.6.12, WirePlumber 0.5.21, no real-time scheduling), `freeseriesd` built with `--profile dist` from branch commit `39cb85d` plus the WP30 tool changes, rebased on the memory-trim merge (`31cdb6c`: mmap threshold, no mlock of the port buffers, RELR). Ten-band EQ on three channels, one tone playing, quantum 1024 unless stated, 6 cores, 2026-12-20. The host was shared with other builds and sandbox tests, so scheduling noise is real.

### Daemon memory (trimmed build)

In the first 30 s of the soak, before the host reclaimed anything: RSS 9.8 MB, PSS 4.7 MB, Private_Dirty 1.58 MB, 4 threads. (README quotes "about 10 MB RSS, 5.1 MB PSS"; the "11 MB / 6 MB" of earlier text was the build before the trim. Dist, sandbox, after the fix round: S1 RSS 9.9-10.0 MB, PSS 5.1 MB, Private_Dirty 1.7 MB.) The S1 trim gate is 1.9 MB of Private_Dirty.

### Added latency

`tools/linux/latency.sh eq10 <quantum>` with `FS_DAEMON` set, 12 clicks each.

| Quantum | Median added | Min / max | In quanta |
|---|---|---|---|
| 256 | -0.001 ms | -0.001 / -0.001 ms | 0.00 |
| 1024 | -0.001 ms | -0.001 / -0.001 ms | 0.00 |

The acceptance limit is 1 quantum. The engine adds none: the real output drives the graph (decision D4), so the filter reads and writes in the same cycle; the -0.001 ms is the interpolation of the click position, not a time. The tool can see a delay: the stand-in with a 30 ms delay line reads 30.000 ms (1.41 quanta) and fails the limit, as it should. What the output device or Bluetooth adds after the sink is outside this measurement.

### Output switching and memory under churn

`tools/linux/switch-outputs.sh --switches 240 --warm 120 --pause 0.4` (a `set_plan` every 0.4 s, alternately naming the headphones and the speakers; each one closes a session and opens the next, which is the failover path): 240 of 240 switches heard, longest silent gap 40 ms (the limit is 1 s). An earlier 100-switch run: 100 of 100 heard, longest gap 40 ms.

Private_Dirty + VmSwap, kB, at the start / after 120 switches / after 240:

| Process | Start | After 120 | After 240 | Growth after warm-up |
|---|---|---|---|---|
| freeseriesd | 1608 | 2516 | 2372 | -144 |
| pipewire (sandbox) | 5288 | 16080 | 16080 | 0 |
| wireplumber (sandbox) | 2888 | 2976 | 2984 | +8 |

Nothing grows without bound, but there are two high-water marks that the 2 h soak (no switching) cannot show, handed to the owner of the engine trim (WP09/TRIM, plan correction C6: relink only what changed):

- **The PipeWire server grows by about 11 MB** within the first 20 or so switches and then holds. That is server-side memory (graph objects and pools), not the daemon's; it is the cost of a failover on the server, and the daemon cannot give it back.
- **The daemon grows by about 0.9 MB** (1.6 to 2.4 to 2.5 MB), which puts its Private_Dirty above the 1.9 MB S1 trim gate of `budget-assert.sh` after about 100 switches. The gate is measured on a fresh daemon, so it does not fail, but a daemon that has failed over a hundred times is over it.

### Soak

`tools/pw-sandbox/soak.sh --minutes 30 --interval 30` with `FS_DAEMON` set (59 samples; a 1130 Hz tone through the ten-band plan, tapped on `test.headphones`, second tap on `freeseries.media`), on the rebased dist build:

| Check | Result | Limit |
|---|---|---|
| Tone: 179900 blocks of 10 ms, after the engine | 0 dropouts, 0 phase jumps | 0 |
| Tone before the engine (`--tap-pre freeseries.media`) | 0 dropouts, 0 phase jumps | |
| Engine xruns (`ctl engine_stats`), whole run | 0 | 0 |
| Private_Dirty + VmSwap of the daemon | 0 kB drift | under 100 kB |
| Private_Dirty + VmSwap of PipeWire, WirePlumber | -20 kB, -4 kB | under 1024 kB |
| Threads, wakeups of the process per 30 s | 4; 1408 to 1409 | |
| In the last 10 s window: wakeups main / engine / headset / data-loop.0 | 0 / 0 / 0 / 470 | 1 / 1 / 0 / 516 |
| In the last 10 s window: CPU | **0.667 %** | 0.5 % (FAILS) |

Notes:

- **This is 30 minutes, not the 2 hours of the acceptance line.** The previous 2 h run was on the build before the memory trim and is not repeated here; a 2 h run on the current build is still to be done (`tools/pw-sandbox/soak.sh --minutes 120 --interval 60`, about two hours of an otherwise idle machine). The leak criteria (flat Private_Dirty + VmSwap) are the same.
- **RSS falls during every soak** (9.8 MB to 4.9 MB here) because the host is short of memory: the kernel drops clean file pages and swaps idle anonymous pages out (828 kB of the daemon was in swap at the end). This is why RSS drift cannot be a verdict: it read -4.1 MB while the leak signal, Private_Dirty + VmSwap, read 0. `soak.sh` therefore asserts Private_Dirty + VmSwap and warns when RSS fell. The numbers in the last 10 s window (RSS 4.9 MB, Private_Dirty 0.75 MB) are low for the same reason and `budget-assert.sh` says so.
- **The S1 CPU limit** read 0.56 to 0.71 % in the 10 s windows of this run against 0.5 %: all of it is in `data-loop.0` (47 wakeups a second at quantum 1024, no real-time scheduling in the sandbox). The FINAL work cut the EQ's share in half (0.33-0.34 % at the boost clock, up to 0.60 % at the laptop's low clocks) and set the gate to 0.7 %; see docs/linux-measurements.md, "S1 CPU profile (FINAL)".
- **Tone dropouts under host reclaim.** Earlier runs on this and the previous build saw bursts of dropped 10 ms blocks (an 8-block cluster at 96 min of a 2 h run; 65 dropouts and 66 jumps from 207 s on in a 20 min run, with `engine_stats` xruns at 0) that did not repeat in the next run. Those runs had one tap, after the engine, so they could not say where the glitch came from: the argument "the engine counted no xruns" is not a measurement. The `--tap-pre` tap exists for that: a glitch that is on both taps is the tone player, the recorder or PipeWire (`before_engine`), one only on the second is ours (`engine_only`). The 30 min run above had none on either tap. A deliberate 63 ms freeze of the daemon (`stall.sh`) shows as 4 dropped blocks, 4 jumps and 1 xrun, so the tools do see a stall.

### Not measured

- Real-time priority behaviour under load: the sandbox has no `module-rt` or rtkit, so the xrun counts are a baseline, not a guarantee for a desktop.
- A real Arctis sink, USB and Bluetooth buffering, and a live session. The numbers above are for the PipeWire graph only.
- `tools/linux/glitch-under-load.sh --load cargo` (a real compile as the load) and `mic-ab.sh` with a real microphone.
- A 2 h soak on the trimmed build (see above).

### Known litter

Every daemon run in the sandbox forces the hotkeys area, which activates `xdg-document-portal` on the sandbox's private bus; it mounts a FUSE directory at `$XDG_RUNTIME_DIR/doc`, so `tools/pw-sandbox/run.sh` (WP00's file) can leave an empty `/tmp/fsw.*/run/doc` behind. The fix belongs in `run.sh` (`fusermount -u` before the `rm -rf`).
