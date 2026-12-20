# FreeSeries on Linux

How the Linux port is laid out, how to build and check it, and the numbers measured for it. The design and the reasons are in [linux-port.md](linux-port.md); the day-to-day log of what landed is [linux-port-status.md](linux-port-status.md); the early sandbox numbers are in [linux-measurements.md](linux-measurements.md).

## What runs

- `freeseriesd` (`linux/freeseriesd`): the daemon. It owns the PipeWire nodes (`freeseries.main`, `.game`, `.media`, `.chat`, `.mic`), the EQ filter, the routing, the headset (hidraw), the tray, the hotkeys and the MCP agent. About 11 MB RSS while playing, 4 threads (main, `data-loop.0`, `engine`, `headset`), no tokio, no GTK.
- `freeseries` (`app/src-tauri`, Linux client): the window. It is started by the daemon on demand, talks to it over a Unix socket, and exits when closed. Nothing of it stays resident.
- Packages: `freeseries` (daemon, user unit, udev rule, desktop file) and `freeseries-ui` (the window). `./scripts/upgrade.sh` builds and installs both from a working tree.

## Build and check

```
. ~/.cargo/env
cargo test --release                          # the engine crate
cargo build --profile dist -p freeseriesd     # what the package ships (fat LTO, stripped)
tools/ci-linux.sh                             # every stage CI runs
tools/pw-sandbox/run.sh cargo test --profile dist -p freeseriesd -- --ignored --test-threads=1   # sandbox tests
```

Everything that needs PipeWire runs inside `tools/pw-sandbox/run.sh`: a private PipeWire and WirePlumber on a temporary runtime directory, with null sinks standing in for the headset (`test.headphones`) and the speakers (`test.speakers`). It never touches your session. The sandbox has no real-time scheduling, so scheduling jitter is higher than on a real desktop.

## Measuring tools (WP30)

All of them run inside the sandbox. They drive `pw-cat`, `pw-record` and `pw-link`, so they need no libpipewire and no daemon build. With `FS_DAEMON=<freeseriesd binary>` they start that daemon (every policy area on, a ten-band plan on three channels, `test.headphones` as the output) and measure it; without it they build a small stand-in graph (`tools/linux/standin.sh`, a filter-chain that plays `fsx.media` into `test.speakers`), which is how the tools themselves are tested.

`run.sh` starts from `env -i`, so set the variables inside it:

```
tools/pw-sandbox/run.sh bash -c 'FS_DAEMON=target/dist/freeseriesd tools/linux/latency.sh eq10 1024'
```

| Tool | What it does |
|---|---|
| `linux/freeseriesd/examples/latency.rs`, `tools/linux/latency.sh [variant] [quantum]` | Plays a click train into `freeseries.media` and records two taps in ONE capture stream, so they are sample-aligned: the media sink's monitor (before the engine) and `test.headphones`' monitor (after it). The lag of the second behind the first, per click, is what the engine adds. `MAX_QUANTA` (default 1.0) turns it into a pass/fail, `EXPECT_MS` into a known-answer check. |
| `examples/soak.rs`, `tools/pw-sandbox/soak.sh --minutes 120` | A continuous 1130 Hz tone through the graph, analysed in 10 ms blocks for dropouts and phase jumps, while every `--interval` seconds `tools/budget.sh` samples RSS, PSS, Private_Dirty, threads and wakeups, plus the PipeWire and WirePlumber Private_Dirty and the engine's xruns. Verdict: drift under `DRIFT_KB` (100), xruns under `XRUNS` (0), no dropouts or jumps. With the daemon it also runs the section 13 S1 limits (`budget-assert.sh state S1`) in a 10 s window shortly before the end (`STATE=S0|S1|S2` overrides). |
| `examples/gap.rs`, `tools/linux/switch-outputs.sh [--switches 100]` | Plays a tone and switches the output between `test.headphones` and `test.speakers` (`ctl set_plan` with the other output) N times, recording both monitors in one stream. Fails on a silent gap over 1 s, or when fewer than N switches were heard. |
| `tools/linux/stall.sh` | Freezes the daemon with SIGSTOP for 60 and 30 ms while the tone plays and reports dropouts and xruns (the Windows `stall.ps1`). Always exits 0: it is a report. |
| `tools/linux/glitch-under-load.sh` | Baseline against CPU load (busy loops, or `--load cargo --manifest PATH` for a real compile), GREEN or RED (the Windows `glitch-under-load.ps1`). |
| `tools/linux/mic-ab.sh` | Records the raw microphone and `freeseries.mic` at the same time to two WAV files, for listening to what RNNoise does. Needs a real mic. |
| `tools/linux/budget-assert.sh`, `ui-budget.sh` | The section 13 limits and the real-window budget (WP26). |

Notes:

- The xruns of a daemon run are the engine's own count (`ctl engine_stats`), which is what "caused by us" means. The sandbox's PipeWire loads no profiler module, so `pw-top` shows nothing there; the stand-in runs count with `pw-top` only when the sandbox configuration has the profiler.
- Reading xruns is a `ctl` call and wakes the daemon's main thread, so `soak.sh` keeps it out of the state window.
- The tools refuse to run against a live session (`XDG_RUNTIME_DIR`, `PIPEWIRE_RUNTIME_DIR` or `PIPEWIRE_REMOTE` under `/run/user/`) unless `FS_ALLOW_LIVE=1`.
- The tone analyser wraps its reference phase after 10^9 samples (5.8 h at 48 kHz), which would show as one false phase jump. Fine for the 2 h soak.

## Measurements

Sandbox (PipeWire 1.6.12, WirePlumber 0.5.21, no real-time scheduling), `freeseriesd` built with `--profile dist`, ten-band EQ on three channels, one tone playing, quantum 1024 unless stated, 6 cores, 2026-12-20.

### Added latency

`tools/linux/latency.sh eq10 <quantum>` with `FS_DAEMON` set, 12 clicks each.

| Quantum | Median added | Min / max | In quanta |
|---|---|---|---|
| 256 | -0.001 ms | -0.001 / -0.001 ms | 0.00 |
| 1024 | -0.001 ms | -0.001 / -0.001 ms | 0.00 |

The acceptance limit is 1 quantum. The engine adds none: the real output drives the graph (decision D4), so the filter reads and writes in the same cycle; the -0.001 ms is the interpolation of the click position, not a time. The tool can see a delay: the stand-in with a 30 ms delay line reads 30.000 ms (1.41 quanta) and fails the limit, as it should. What the output device or Bluetooth adds after the sink is outside this measurement.

### Output switching

`tools/linux/switch-outputs.sh --switches 100` (a `set_plan` every 0.6 s, alternately naming the headphones and the speakers): 100 of 100 switches heard, longest silent gap 40 ms (the limit is 1 s), 65 gaps of any length, none of 50 ms or more.

### Soak

`tools/pw-sandbox/soak.sh --minutes 120 --interval 60` with `FS_DAEMON` set (one sample a minute, 119 samples; a 1130 Hz tone through the ten-band plan, tapped on `test.headphones`):

| Check | Result | Limit |
|---|---|---|
| Tone: 719902 blocks of 10 ms | 0 dropouts, 0 phase jumps | 0 |
| Engine xruns (`ctl engine_stats`), whole run | 0 | 0 |
| Private_Dirty + VmSwap of the daemon (anonymous memory) | 2336 to 2344 kB for the whole run: +8 kB at most | drift under 100 kB |
| Threads, wakeups of `data-loop.0` per 60 s | 4; 2815 to 2834 (47 per second) | |
| PipeWire and WirePlumber Private_Dirty + swap | flat after start-up | |
| In the last 10 s window: RSS / PSS / Private_Dirty | 5.8 / 2.7 / 0.7 MB (after the kernel reclaimed pages, see below); 11.0 / 5.8 / 2.3 MB at the start | 14 / 6 / 4 MB |
| In the last 10 s window: wakeups main / engine / headset / data-loop.0 | 0 / 0 / 0 / 470 | 1 / 1 / 0 / 516 |
| In the last 10 s window: CPU | **0.675 %** | 0.5 % (FAILS) |

Notes:

- **RSS fell from 11.0 to about 5.8 MB after 7 minutes.** The host was short of memory (other jobs), and the kernel swapped 1.6 MB of the daemon's anonymous pages out and dropped clean file pages. RSS then moved between 4.6 and 6.0 MB as pages came back and went. This is not drift (nothing grew: Private_Dirty plus swap is constant), but it makes a plain RSS comparison meaningless, so `soak.sh` now judges RSS + VmSwap and also prints Private_Dirty + VmSwap. An earlier 2 h run saw the same reclaim.
- **The S1 CPU limit fails**, 0.56 to 0.71 % in the 10 s windows of three runs against 0.5 %. It is the item WP26 already reports: all of it is in `data-loop.0` (47 wakeups a second at quantum 1024, no real-time scheduling in the sandbox). `FS_S1_CPU_MILLI=750` re-baselines it for one run; the decision is the integrator's.
- **A first 2 h run** (with the tone producer and recorder sharing the machine with other builds and sandbox tests) had 0 engine xruns but 8 dropped 10 ms blocks of the tone in three clusters of 20 to 30 ms, 96 minutes in, which were not repeated in the second run. The engine counted no xruns at that time, so the stall was in the sandbox's non-real-time tone player or recorder, not in the daemon; this cannot be proven from the logs. A deliberate 64 ms freeze of the daemon (`stall.sh`) does show as 4 dropped blocks and 1 xrun, so the tools do see a stall.

### Not measured

- Real-time priority behaviour under load: the sandbox has no `module-rt` or rtkit, so the xrun counts are a baseline, not a guarantee for a desktop.
- A real Arctis sink, USB and Bluetooth buffering, and a live session. The numbers above are for the PipeWire graph only.
- `tools/linux/glitch-under-load.sh --load cargo` (a real compile as the load) and `mic-ab.sh` with a real microphone.
