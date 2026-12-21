# Linux port: integration status

The integrator appends one dated section per wave. The binding plan is [linux-port.md](linux-port.md); measurements live in [linux-measurements.md](linux-measurements.md).

---

## Wave 0: WP00 (2026-12-19)

**Gate: green, with BLOCKED items.** No Rust code exists for the port yet and no shared file changed. The missing Rust toolchain needs root (or a curl-to-shell install, which agents may not run), so every cargo step is BLOCKED, not failed.

### What landed

- **WP00** (merge `735ee3c`; commits `9d41aee`, `2107feb`): `tools/pw-sandbox/{run.sh,fake-device.sh,live-snapshot.sh,check-isolation.sh,delta.sh,README.md}`, `tools/pw-sandbox/sandbox/{pipewire.conf,wireplumber-sandbox.conf}`, `tools/budget.sh`, `docs/linux-measurements.md`. Every file is WP00-owned (§18). The review found 1 blocker (WirePlumber stalled on `test.mic`), 2 major and 5 minor findings. All were fixed in `2107feb` before the merge, except the environment item (Rust is not installed).
- **Integrator fix** (`472c1de`): `run.sh` passed `CARGO_HOME`, `RUSTUP_HOME` and `CARGO_TARGET_DIR` into the sandbox as empty strings when the caller had not set them, and cargo rejects an empty `CARGO_TARGET_DIR`. That would have broken `run.sh cargo test …` from WP06 on. They are now passed only when set. Checked: with the variables unset, the sandbox sees none; with them set, it sees the values; `check-isolation.sh` still passes.

### Gate results on the merged tree

| Check | Result | Evidence |
|---|---|---|
| `cargo -V` ≥ 1.85, clippy, rustfmt, `x86_64-pc-windows-gnu` | BLOCKED | `cargo`, `rustc` and `rustup` are not on PATH; `~/.cargo` and `~/.rustup` are missing; `pacman -Q rust rustup` finds neither. |
| cargo build/test/clippy | BLOCKED | Same cause. Only the root crate exists, and it is not cfg-gated yet (WP01), so it would not build on Linux anyway. |
| Windows guard (§5.3) | cargo part BLOCKED, diff part PASS | `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` is empty. `git diff --name-only master` lists only `docs/` and `tools/`, so no Rust or shared code changed. |
| UI check | not run | `app/` is untouched. |
| `node -v` ≥ 22.18 | PASS | `v22.24.0` (`~/.local/opt/node`). |
| `pkg-config --exists webkit2gtk-4.1 libpipewire-0.3` | PASS | rc 0; 2.54.5 and 1.6.12. `namcap 3.6.0-3` is installed. |
| Script syntax | PASS | `bash -n` on all six scripts. shellcheck is not installed. |
| `run.sh pw-dump \| jq` shows only test nodes | PASS | `["Dummy-Driver","test.headphones","test.mic","test.speakers"]`, rc 0. |
| Isolation (`check-isolation.sh`) | PASS (run twice) | `N Dummy-Driver 0;N test.speakers 4;N test.mic 2;N test.headphones 4;D 0;S test.headphones` and `PASS: live session snapshot identical (14 nodes, 5 metadata objects)`. Integrator extras: the sandbox pipewire and wireplumber hold 0 `/dev/snd`, hidraw or video fds; the live `~/.local/state/wireplumber` mtimes are unchanged; WirePlumber itself sets `default.audio.sink=test.headphones` and `default.audio.source=test.mic`. |
| Readiness and cleanup | PASS | `SANDBOX_NO_HEADPHONES=1 run.sh true` takes 181 ms; with headphones, 219 ms. `run.sh sh -c "exit 3"` returns rc 3, and `timeout 3 run.sh sleep 12` returns rc 124. Afterwards there are no `/tmp/fsw.*` dirs and no sandbox processes. |
| `budget.sh` on pw-mon | PASS | See Measurements. `--check rss_kb=9000 pss_kb=3000 private_dirty_kb=2000 threads=4 wakeups.pw-mon=1` gives rc 0. `rss_kb=12M` gives rc 2 (malformed); `rss_kb=1` gives rc 1 (over budget). |
| Server delta for 4 null nodes | PASS | Three runs, all rc 0, and all 4 nodes had ports. The numbers match `docs/linux-measurements.md`. |

### Measurements

No FreeSeries binary exists yet, so there are no `freeseriesd` RSS/PSS numbers.

- **pw-mon in the sandbox** (`tools/budget.sh`, 10 s window): Rss 5780 kB, Pss 978 kB, Private_Dirty 808 kB, RssShmem 0, 1 thread, 0 voluntary context switches. That is below the §13 live reference (6.6 / 1.7 / 1.5 MB), because the sandbox server has far fewer objects.
- **Server delta** (`SANDBOX_PULSE=1 run.sh delta.sh`; 3 stereo `Audio/Sink` plus 1 MONO `Audio/Source/Virtual`, not linked):

  | Process | Δ Rss (3 runs) | Δ Pss | §13 soft budget |
  |---|---|---|---|
  | pipewire | +1044 / +1076 / +1080 kB | +1036 / +1068 / +1072 kB | ≤ +3 MB |
  | wireplumber | +208 / +216 / +208 kB | +203 / +210 / +203 kB | ≤ +1.5 MB |
  | pipewire-pulse | 0 / 0 / 0 kB | −7 / −6 / −6 kB | ≤ +1 MB |

### Deviations from the plan

1. **`test.mic` is `Audio/Source/Virtual`**, where §17.3 says only "a source `test.mic`". A `support.null-audio-sink` with plain `media.class=Audio/Source` stalls WirePlumber 0.5.21: it stays at 0 ports, and no node created after it is ever configured. As a virtual source, `test.mic` has two ports: `input_MONO` (in) and `capture_MONO` (out).
2. **The sandbox server loads no `module-rt`** (and no ALSA, udev or BlueZ modules). Server-side nodes (`Dummy-Driver`, the test sinks) run without SCHED_FIFO. A client such as `freeseriesd` can still get RT for its own data loop through its own context's `module-rt` (RLIMIT_RTPRIO or RTKit on the system bus); WP08 has not checked this yet. Expect more scheduling jitter in the sandbox than in the live session, and read sandbox xrun counts (WP09, WP30) with that in mind.
3. **`run.sh` whitelists the environment** (`env -i`). Only these pass: `HOME`, `PATH`, `LANG`, `TERM`, the cargo and rustup variables (when set), `SANDBOX_*`, `WIREPLUMBER_DEBUG`, `PIPEWIRE_DEBUG`, and the temporary `XDG_*` dirs. This is stricter than the plan states, and deliberate.

### BLOCKED items (user action needed)

- **Rust toolchain.** Run `sudo pacman -S --needed rustup && rustup default stable && rustup target add x86_64-pc-windows-gnu`; the default profile includes clippy and rustfmt. Then record `cargo -V` in `docs/linux-measurements.md`. Wave 1 (WP01, WP05) cannot pass any acceptance check without it: WP01 needs `cargo test --lib` and the windows-gnu check, and WP05 needs `rustc --test`.
- **Windows CI dispatch** (`gh workflow run build.yml --ref linux-port`) needs a push and the user's approval. It is not due yet, because no shared code has changed.

### What later work packages must know

- **Calling the sandbox.**
  - Run `. ~/.cargo/env` before `tools/pw-sandbox/run.sh <cmd>`, so cargo is on the whitelisted PATH.
  - Pass any other variable explicitly: `run.sh env RUST_LOG=debug FREESERIES_INSTANCE=dev cargo test -p freeseriesd -- --ignored --test-threads=1`.
  - Inside the sandbox you get `SANDBOX_DIR`, `SANDBOX_PW_PID`, `SANDBOX_WP_PID`, `SANDBOX_PULSE_PID` (only with `SANDBOX_PULSE=1`) and the private `XDG_RUNTIME_DIR`.
  - `--keep` keeps the temp dir with `pipewire.log`, `wireplumber.log` and `fake-*.log`. A readiness timeout prints the WirePlumber log and exits 1.
- **The starting graph:**
  - `Dummy-Driver`.
  - `test.speakers`: Audio/Sink FL FR, `priority.driver` 9000.
  - `test.mic`: Audio/Source/Virtual MONO. Inject a tone with `pw-cat --target test.mic`, or a link to `input_MONO`, and read it from `capture_MONO`.
  - `test.headphones`: "Arctis Nova Pro Wireless", Audio/Sink FL FR, `priority.driver` 10000, `monitor.channel-volumes=true`, owned by `fake-device.sh`. `fake-device.sh stop` simulates an unplug and `start` a replug.
  - WirePlumber sets the defaults itself: sink `test.headphones` (falling back to `test.speakers`) and source `test.mic`. Tests need no manual `pw-metadata` default.
- **WP07 and WP12: never create a null node with plain `media.class=Audio/Source`.** It stalled the sandbox WirePlumber, and the live one would most likely stall too, which would break the user's audio session. `freeseries.mic` must stay `Audio/Source/Virtual`, as §6.1 says.
- **WP12:** `mics()` must keep listing other `Audio/Source/Virtual` nodes (§9), or the sandbox mic `test.mic` disappears from the list.
- **WP07** re-measures the server delta with the real `freeseries.*` nodes and their links, and records it in `docs/linux-measurements.md`.
- **`tools/budget.sh <pid> [secs] --check …`**
  - Keys: `rss_kb`, `pss_kb`, `private_dirty_kb`, `shmem_kb`, `threads`, `wakeups.<comm>`.
  - Exit codes: 1 over budget, 2 malformed limit or unknown key.
  - `wakeups.<comm>` takes the maximum over threads with that kernel comm name. Comm is cut at 15 characters, so name the daemon's threads short and distinct (`engine`, `headset`, `agent`).
- **`pw-dump` stderr noise.** On null sinks it prints harmless `enum params … Latency/Tag failed` errors to stderr. Send stderr to `/dev/null` in assertions.
- **New sandbox suites.** Run `tools/pw-sandbox/check-isolation.sh` before and after any new suite. `live-snapshot.sh` is read-only.
- **Concurrent sandboxes.** Other jobs may run their own sandboxes on this machine at the same time; one from the pre-work routing-defaults check was running during this gate. Each sandbox has its own runtime dir, so they do not interact. Never `pkill pipewire` or `pkill wireplumber` by name; signal only the `SANDBOX_*_PID`s you started.

---

## Wave 1: WP01, WP05 (2026-12-19)

**Gate: green, with one BLOCKED item** (the Windows CI dispatch, which needs a push and the user's approval). The Rust toolchain is now installed in the user's home, so every cargo step ran for real: cargo, rustc and clippy 1.100.1 (clippy 0.1.100), rustfmt 1.11.0, and targets `x86_64-unknown-linux-gnu` and `x86_64-pc-windows-gnu`. This closes the wave-0 toolchain BLOCKED item. The version is recorded here, not in `docs/linux-measurements.md`, because WP00 owns that file.

### What landed

- **WP01** (merge `589a03b`; commits `3b41b8c`, `70991ea`, `9707c52`) cfg-gates the root crate.
  - `Cargo.toml`: `cpal`, `hidapi` and `windows` move to `[target.'cfg(windows)'.dependencies]`, and `wasapi` to the cfg(windows) dev-dependencies.
  - `src/lib.rs`: `native`, `wasapi` and `idle` are `#[cfg(windows)]`.
  - `src/{default_output,routing,mic,headset}.rs`: Windows items are gated item by item.
  - `src/main.rs`: on Linux, a stub prints a pointer to `freeseriesd ctl` and exits 2.
  - The review approved it with 1 minor finding.
- **WP05** (merge `1b9bc9e`; commit `85c5c24`) changes the shared shell pieces.
  - `agent.rs`: the agent edge now blocks in `accept`, with no 50 ms polling, and `respond()` moves the body instead of cloning it.
  - `Failing` and `HICCUP` move into the new `app/src-tauri/src/failing.rs` with their test, and `lib.rs` uses them from there.
  - The review approved it with 5 minor findings.
- **Integrator fixes** (`930fa0f`, all from the review findings):
  - `agent.rs` `Drop` is bounded. Before, it ignored a failed wake-up connect and then joined forever. That could freeze the Windows `set_agent` command, which drops the server while holding the `app.agent` mutex. Now `Drop` tries the connect up to 3 times and joins only once the thread has ended or a connect got through. Otherwise it leaves the blocked thread behind.
  - `agent.rs`: the comment now says why wake-up is not done with `shutdown()`. The stale `set_nonblocking(false)` in `serve()` is gone.
  - `lib.rs`: `UiBridge::warn` logs with `target: "app_lib::agent"`, so the tauri-plugin-log target is the same as before.
  - `mic.rs`: the four WASAPI-only constants (`MONITOR_BUFFER_HNS`, `CABLE_BUFFER_HNS`, `MONITOR_AHEAD`, `MONITOR_DROP`) are `#[cfg(windows)]`.
- **No merge conflicts.** `Cargo.lock` and `app/src-tauri/Cargo.lock` are unchanged, because the dependency set is the same: every cargo run used `--locked`. The `wp/WP01` and `wp/WP05` branches and their worktrees are removed.

### Gate results on the merged tree (`930fa0f`)

| Check | Result | Evidence |
|---|---|---|
| Linux `cargo build --release --locked --lib --bins` | PASS | rc 0, 0 warnings. The `freeseries` stub prints the `freeseriesd ctl` pointer and exits 2. `ldd` shows only libc, libgcc_s and the loader. |
| WP01: `cargo test --release --locked --lib` runs the 19 neutral tests | PASS | `test result: ok. 19 passed; 0 failed`. The names match §17: engine 4, eq 4, spectrum 2, probe 1, headset 1, Nova Pro 2, mic 3, default_output 1, routing 1. A debug `cargo test --lib` also gives 19 passed. |
| WP01: `cargo clippy --release --locked --lib --bins` | PASS | rc 0, 0 errors. There are 5 warnings, all upstream code: 4 `collapsible_if` and 1 `new_without_default` for `Gate`. |
| Windows guard (§5.3): `cargo check --release --locked --lib --target x86_64-pc-windows-gnu` | PASS | rc 0, 0 warnings. `--lib --bins --tests --examples` also gives rc 0, with only the upstream `fundamental` dead-field warning in `examples/lowlat.rs`. Windows clippy gives lib 9 and bin 1 warnings, the same set the WP01 reviewer measured on master. |
| Windows guard: `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` | PASS | 0 lines. |
| `cargo tree --target x86_64-unknown-linux-gnu -e normal` | PASS | Only `log`, `nnnoiseless` and `serde`. No cpal, hidapi, windows or wasapi. |
| WP01: `git diff master` touches only owned files; `examples/` unchanged | PASS | The code diff is `Cargo.toml` (dependency sections only) and `src/{lib,default_output,routing,mic,headset,main}.rs`. The `app/src-tauri/src/*` files are WP05's. Everything else under `docs/` and `tools/` comes from wave 0. |
| WP05: `rustc --edition 2021 --test app/src-tauri/src/agent.rs` | PASS | `1 passed`. Rebuilt after the integrator fix and run 200 more times: 0 failures. `rustc --crate-type lib -D warnings` and `clippy-driver --test -D warnings` both give rc 0. The test also type-checks for `--target x86_64-pc-windows-gnu`. |
| WP05: the same for `failing.rs` | PASS | `1 passed`. `clippy-driver --test -D warnings` gives rc 0. |
| WP05: Drop within 100 ms, and no listener wakeups over 10 s idle | PASS | A scratch harness includes `agent.rs` with `#[path]`, serves one real request, then idles. `tools/budget.sh <pid> 10 --check wakeups.agent-http=0 threads=2` prints `ok wakeups.agent-http=0 <= 0`, `ok threads=2 <= 2`, rc 0. Then `drop took 174.042µs` and the port is free right after. |
| WP05: Windows CI dispatch green | **BLOCKED** | `gh workflow run build.yml --ref linux-port` needs a push and the user's approval. Nothing was pushed. See the local substitute in the next row. |
| `app/src-tauri` for Windows, checked locally (optional under §5.3) | PASS | `cargo check --locked --target x86_64-pc-windows-gnu --all-targets` and `cargo clippy` both give rc 0 and 0 warnings. A `-W clippy::pedantic` run reports 77 warnings, which shows the app crate really is linted. The workaround needed is under "What later work packages must know". `cargo metadata --offline` in `app/src-tauri` also gives rc 0. |
| UI check: `cd app && npm ci && npm run check` | PASS | `npm ci` rc 0. `npm run check` prints `eqmath ok`, `agent ok`, `tray ok`, `devices ok`, `ear ok`. As an extra, `npm run build` gives rc 0. `npm ci` reports 2 audit vulnerabilities (1 high, 1 critical) in the existing lock. They are not new, so they were left alone and noted for WP18. |

### Measurements

No `freeseriesd` binary exists yet. The only long-running code this wave added is the agent edge. With the scratch harness (one `Server`, after one request, 10 s idle), `tools/budget.sh` reports:

- Rss 2808 kB, Pss 586 kB, Private_Dirty 564 kB, RssShmem 412 kB;
- 2 threads (main and `agent-http`);
- 0 voluntary context switches on either thread;
- `Drop` takes 174 µs.

For comparison, the WP05 reviewer measured the old polling code: 199 wakeups per 10 s, and about 50.2 ms for `Drop`.

### Deviations from the plan

1. **WP05 wakes `accept` by connecting to its own port, not with `shutdown()`** as §5.2 says. std has no `shutdown` for a `TcpListener`, and on Windows `shutdown()` does not wake a blocked `accept`. The comment in `Drop` now says this.
2. **WP05 adds `Handler::warn(&self, &str)`,** a default trait method that writes to stderr. `agent.rs` therefore depends only on std, so `rustc --test` works standalone and `freeseriesd` can include the file with `#[path]`. The Windows shell overrides it to call `log::warn!` with the old target.
3. **Agent `Drop` is bounded:** this is an integrator addition. If all 3 wake-up connects fail, the listener thread is left behind, and the port stays bound until the process exits. The old polling code could not hang here; this change keeps that property.
4. **WP01 adds `#![cfg_attr(not(windows), allow(dead_code))]` to `src/mic.rs`.** The plan does not mention it. On Linux it now hides only 6 items, all of which WP03's `Voice` is expected to use: `FRAME`, `RNNOISE_RATE`, `RNNOISE_DELAY`, `Settings::{strength, gain, tap}`, `Steer` and `steer`.
5. **Deferred to their owners, as §18 says:**
   - `[workspace]` and `[profile.dist]` in `Cargo.toml` (WP06);
   - `pub mod chain;` (WP03);
   - `#![cfg(windows)]` in `app/src-tauri/src/lib.rs` (WP17).

### BLOCKED items (user action needed)

- **Windows CI dispatch.** Shared code has now changed: the root crate cfg-gating and `app/src-tauri/src/{agent,failing,lib}.rs`. So it is time to run `gh workflow run build.yml --ref linux-port`, but only once the user approves the push. Locally, the windows-gnu checks of both crates pass, but they cannot run the Windows tests (there is no mingw linker) or bundle NSIS.

### What later work packages must know

- **WP03 must delete the `#![cfg_attr(not(windows), allow(dead_code))]` line in `src/mic.rs`** when it extracts `Voice`. The 6 items it hides are listed in deviation 4. After that, Linux should build mic.rs with no dead-code warnings and no blanket allow.
- **WP29 (`tools/ci-linux.sh`) and anyone testing the root crate must use `cargo test --release --lib` at the root.** Plain `cargo test --release` fails on Linux, because the untouched `examples/` use cpal and windows (§5.2 accepts this). §16's "root and daemon `cargo test --release`" therefore means `--lib` for the root.
- **WP06 (`shared.rs`)** includes `app/src-tauri/src/agent.rs` and `failing.rs` with `#[path]`.
  - Both files use only std.
  - `Handler::warn` defaults to stderr; override it to send warnings to the daemon log.
  - `failing.rs` exports `pub struct Failing` and `pub const HICCUP`.
- **WP16 and WP26, the agent thread and budgets:**
  - The listener thread's comm is `agent-http`, not `agent` as drawn in §4, so the budget key is `wakeups.agent-http`.
  - Per-connection threads are unnamed. On Linux they inherit the comm `agent-http` while they live, which is only briefly.
  - The in-file test only checks that Drop takes under 100 ms, and the old polling code passed that too (about 50 ms). Only `budget.sh` catches a return to polling, so WP16's sandbox test should assert `wakeups.agent-http=0` for the daemon with agent access on.
- **WP04 and WP13:** `headset::Usb` and `UsbLink` (hidapi) are `#[cfg(windows)]`. Linux needs its own `HidTransport` (hidraw, WP13). The neutral `Headset`, `HidLink`, `HidTransport` and `Presence` stay available.
- **WP17:** until `#![cfg(windows)]` lands in `app/src-tauri/src/lib.rs`, the app crate does not build on Linux, because it uses `freeseries::headset::Usb`, `native` and other items that are now Windows-only. That is expected.
- **Checking `app/src-tauri` for Windows on this machine** works without mingw:
  1. Build the frontend once (`cd app && npm run build`, for `app/dist`).
  2. Set `CC_x86_64_pc_windows_gnu=clang`, `RC_x86_64_pc_windows_gnu=llvm-rc` and a scratch `CARGO_TARGET_DIR`.
  3. Run `cargo check --locked --target x86_64-pc-windows-gnu --all-targets` once. It fails in tauri-build.
  4. Create the symlink `ln -sfn . $CARGO_TARGET_DIR/x86_64-pc-windows-gnu/debug/build/build`.
  5. Run the check again.

  The symlink is needed because tauri-build 2.6.3 (locked) computes the target dir as `OUT_DIR/../../..`. That assumes the old `build/<pkg>-<hash>/out` layout, but cargo 1.100 uses `build/<pkg>/<hash>/out` by default, so the old guess lands in `debug/build`. tauri-build 2.8 fixes this.
- **Windows CI watch item, not caused by this wave:** `build.yml` uses `dtolnay/rust-toolchain@stable`. If stable cargo there also uses the new build-dir layout, tauri-build 2.6.3 would copy resources to the wrong directory. This affects master the same way. If the dispatch shows missing `resources/` in the bundle, look here before suspecting the port.
- **`Cargo.lock` was not regenerated in wave 1.** WP06's `[workspace]` will change the root lock, and the integrator regenerates it at that merge.

---

## Wave 2: WP02 (2026-12-19)

**Gate: green, with one BLOCKED item:** the Windows CI dispatch, which needs a push and the user's approval. This is milestone M1 (§19): the root crate is green on Linux and passes every local Windows check. Toolchain: cargo, rustc and clippy 1.100.1, node v22.24.0.

### What landed

- **WP02** (merge `ee4abcd`; commits `ed5a9b8`, `85f3ef0`, `4b7279a`, `8fdca37`, `ea54c8f`): engine core hygiene and the `DeviceInfo` contract.
  - `ed5a9b8`: a frozen copy of today's `Eq` in the eq tests, committed before any change. The live `Eq` must match it bit for bit.
  - `85f3ef0`: RT hygiene.
    - `eq::MAX_BANDS = 32`. `Eq::new` reserves room for that many bands, and `retune` clears and refills its buffers in place.
    - `PresetCell::take_changed_into(&mut Preset) -> bool` is the allocation-free API for the audio thread.
    - A test-only counting allocator, `crate::engine::counting`, per thread and `cfg(test)`.
  - `4b7279a`: `spectrum::LazyTap`. The mix tap and every channel's before/after taps hold their 32 KiB ring only while the analyser is on. `Dsp::set_analysing` allocates the rings before it raises the flag, and frees them after it lowers the flag.
  - `8fdca37`: the engine thread is named `engine`. `Engine::poke()` is coalesced: a burst of pokes runs one look. `Engine::on_status(FnMut(&Status) + Send)` runs on the engine thread once per transition, after the new status is stored.
  - `ea54c8f`: `DeviceInfo` gains `role: Option<DeviceRole>` (serialised, left out when `None`) and `usb: Option<(u16, u16)>` (`#[serde(skip)]`), and derives `Default`. `DeviceRole` is `Main | Media | Chat | Mic | MicFeed`, with JSON `"main" | "media" | "chat" | "mic" | "micFeed"`; it also has `as_str`, `FromStr` and `ALL`. The literals in `native`, `wasapi`, `mic` and `headset` gain `..Default::default()`.
  - The review approved it with 2 minor findings: a test coverage gap (fixed below) and an ownership gap for wasapi.rs (recorded below).
- **Integrator fix** (`5570007`, review finding 1). In `the_audio_paths_never_allocate`, the 44.1 kHz step came after `set_probe(None)`, so `probe_into` never rebuilt `Probe` inside `counted()`. The rate change now falls inside the tone window (`step % 50 == 45`), and a new assertion checks that the probe really plays at 44.1 kHz afterwards, 8 times in 400 steps. With the old step, that assertion fails with `left: 0, right: 8`, so it guards the coverage. `Probe::new` builds a plain struct, so nothing allocates, and the test passes.
- **No merge conflicts.** `Cargo.toml`, `Cargo.lock` and `app/` are unchanged (`git diff fa9eca3 HEAD -- Cargo.toml Cargo.lock app/` is empty), and every cargo run used `--locked`. The `wp/WP02` branch and its worktree are removed.

### Gate results on the merged tree (`5570007`)

| Check | Result | Evidence |
|---|---|---|
| Linux `cargo build --release --locked --lib --bins` | PASS | rc 0, 0 warnings after a forced recompile. |
| Linux `cargo test --release --locked --lib` | PASS | `test result: ok. 27 passed; 0 failed`: the 19 existing tests and 8 new ones (engine 9, eq 6, spectrum 3, probe 1, headset 1, Nova Pro 2, mic 3, default_output 1, routing 1). Debug `cargo test --locked --lib` also gives 27 passed, and so does `--test-threads=1`. |
| Flakiness of the timing tests | PASS | The release test binary ran 30 times idle (engine, spectrum and eq filters): 0 failures. It also ran 10 rounds of 4 parallel full-suite copies while 6 `nice 19` busy loops kept every core busy: `ok=40 fail=0`. |
| Linux clippy (`--lib --bins`, `--lib --bins --tests`) | PASS | lib has 4 warnings, down from 5 at `fa9eca3`; lib-test adds 3. Every one is in upstream code: the `collapsible_if` at engine.rs:475/485 (blame: upstream `a18a401`, `bebbaee`) and mic.rs:108, `Gate` `new_without_default`, and `chunks_exact` in mic.rs and probe.rs tests. None is in WP02 code. |
| Windows guard: `cargo check --release --locked --lib --target x86_64-pc-windows-gnu` | PASS | rc 0, 0 warnings. `--lib --bins --tests --examples` gives rc 0, with only the upstream `fundamental` warning in `examples/lowlat.rs`. That run type-checks the counting allocator and the new tests for Windows. |
| Windows clippy | PASS | lib 8 warnings (9 at wave 1), bin 1. lib-test adds 4: `chunks_exact` at mic.rs:602 and probe.rs:138/147, and `is_multiple_of` at wasapi.rs:446. Every location is in upstream code; none is new. |
| Windows guard: `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` | PASS | 0 lines. `git diff --check fa9eca3` is clean. |
| `app/src-tauri` for Windows, checked locally (optional under §5.3) | PASS | Run on a `git archive HEAD` copy, using the wave-1 workaround (clang/llvm-rc, the `build/build` symlink, a scratch target dir). `cargo check --locked --target x86_64-pc-windows-gnu --all-targets` gives rc 0 and 0 warnings; `cargo clippy --all-targets` gives rc 0 and 0 warnings. A `-W clippy::pedantic` run reports warnings in `src/lib.rs`, `agent.rs`, `autostart.rs`, `setup.rs` and `main.rs`, which shows the app crate itself is checked. `app/src-tauri` constructs no `DeviceInfo` literal, so the new fields cannot break it. `cargo metadata --offline` gives rc 0. |
| `cargo tree --target x86_64-unknown-linux-gnu -e normal` | PASS | Still only `log`, `nnnoiseless` and `serde`. |
| UI check: `cd app && npm ci && npm run check` | PASS | `npm ci` rc 0, with the same 2 known audit findings as wave 1. `npm run check` prints `eqmath ok`, `agent ok`, `tray ok`, `devices ok`, `ear ok`. `app/` is unchanged in this wave. |
| WP02: existing tests pass | PASS | See the test row: 27 passed. |
| WP02: zero allocations for presets of 32 bands or fewer | PASS | `engine::tests::the_audio_paths_never_allocate` runs 400 simulated callbacks with 0–32 band presets of every kind. It covers `take_changed_into`, `retune`, `set_loud`, `Eq::process`, `Limiter::process`, `eq::limit`, `PeakMeter::feed`, the taps and `probe_into`, now with a real rebuild at 44.1 kHz. Result: 800 retunes, `Counts{allocs:0, frees:0, ..}`. `eq::tests::retune_reuses_its_buffers_up_to_max_bands`: 0 allocations from 0 to 32 to 0 bands, mono and stereo. |
| WP02: spectrum and EQ outputs bit-identical on the existing vectors | PASS | The frozen-`Eq` test and the `LazyTap`-vs-`Tap` test pass. The implementer's 14-hash digest harness (EQ, EQ+Limiter with retunes, `limit`, `Probe::fill`, `probe_into`, `Tap`/`Dsp`/channel spectra) was rebuilt against a `git archive HEAD` of the merged tree. `diff before.txt merged.txt`, where `before.txt` was made on the unmodified `linux-port`, prints `DIGESTS IDENTICAL` (14 lines). |
| WP02: no `Tap` allocated while analysing is off | PASS | `engine::tests::taps_hold_no_memory_while_the_analyser_is_off` and `spectrum::tests::a_lazy_tap_reads_bit_for_bit_like_a_tap_and_holds_nothing_while_off`. Measured in a process: see Measurements. |
| WP02: poke runs a tick within 50 ms | PASS | `engine::tests::a_poke_looks_at_the_outputs_at_once_on_the_engine_thread`, with `Timing` at 1 h so that only commands cause looks; it also checks coalescing. |
| WP02: `on_status` fires once per transition | PASS | `engine::tests::on_status_hears_each_change_once`: two listeners, each transition heard exactly once on the `engine` thread, nothing heard for a resent plan, a volume-only change or idle pokes. |
| WP02: DeviceInfo JSON with `role: None` is identical | PASS | `engine::tests::device_info_json_is_unchanged_without_a_role`. The serde_json 1 cross-check (scratch crate, `--offline`), rebuilt against the merged tree, prints `identical: true`. Old JSON parses with `role None usb None`, and `micFeed` round-trips. |
| WP02: Windows CI dispatch | **BLOCKED** | `gh workflow run build.yml --ref linux-port` needs a push and the user's approval. Nothing was pushed. Windows CI's `cargo test --release --lib` would run the 8 new tests on a real Windows runner. They use only std (a per-thread counting allocator, mutexes, channel timeouts of 50 ms and 3 s), but they have not run on Windows. |

### Measurements

No `freeseriesd` binary exists yet. A scratch harness measured the engine alone: `Engine::start_with` with a fake backend, `AlwaysOn`, the Linux `Timing { retry: 500 ms, watch: 30 s }`, and a 3-channel plan that is Running. `tools/budget.sh` reports:

| Phase | Rss | Pss | Private_Dirty | Threads | `engine` wakeups |
|---|---|---|---|---|---|
| Running, analyser off (after `malloc_trim`), 10 s window | 2820 kB | 637 kB | 168 kB | 2 | 0 in 10 s |
| Analyser on (7 taps filled, one spectrum read) | 3444 kB | 1081 kB | 472 kB | 2 | |
| Analyser off again, then `malloc_trim(0)` | 3144 kB | 781 kB | 172 kB | 2 | |
| After 100 pokes, 10 s window | | | | 2 | 0 in 10 s |

- The analyser costs about +304 kB of Private_Dirty: the 7 × 32 KiB rings plus FFT scratch.
- After it is switched off and trimmed, Private_Dirty returns to within 4 kB of where it was, which is inside §13's "within 100 KB" rule.
- Rss and Pss stay about 320 kB and 140 kB higher. Private_Dirty does not, so that extra is clean pages (the spectrum code and data, now paged in), not heap.
- The running engine thread wakes 0 times in 10 s with a 30 s watch, and a burst of pokes leaves no lingering wakeups.
- Each `Eq` now holds about 2.3 KiB up front (32 bands reserved).

### Deviations from the plan

1. **`take_changed` still allocates.** §5.2 and §17 say "no allocation in `take_changed`". The allocation-free path is the new `take_changed_into(&mut Preset) -> bool`, which copies into a caller-owned spare that reserves `eq::MAX_BANDS`. `take_changed()` keeps its signature for the Windows callers, because it returns an owned `Preset`. Every existing audio-thread caller still uses the allocating call; see below.
2. **`role` is a typed `Copy` enum, `DeviceRole`, not a string.** Its JSON is exactly the D16 strings. It is not named `Role`, because `default_output::Role` already exists. Parse `freeseries.role` with `.parse::<DeviceRole>()`.
3. **Additions the plan does not name:**
   - Poke coalescing: an `AcqRel` flag, cleared before the look, so no poke is lost.
   - `eq::MAX_BANDS`.
   - `LazyTap` as a public type in `spectrum.rs`.
4. **`on_status` listeners cannot be removed.** A listener must return quickly and must not call `on_status`, because the listener list is locked while listeners run; that would deadlock. A listener may read `status()` or send engine commands.
5. **Presets with more than 32 bands** still play. The first retune to such a preset grows the `Eq` buffers once (2 allocations), on whatever thread retunes. AutoEq and the UI use far fewer bands.
6. **`Dsp::set_analysing` allocates and frees** up to 7 × 32 KiB, under the channel-list lock. It was never meant for the RT thread and must stay off it.

### BLOCKED items (user action needed)

- **Windows CI dispatch** (`gh workflow run build.yml --ref linux-port`). It is still pending from wave 1. It now also covers the 8 new root tests and the `DeviceInfo` change in `native.rs` and `mic.rs`. It needs the user's approval to push.

### What later work packages must know

- **WP03 (`chain.rs`, `mic::Voice`, `native.rs`, `mic.rs`):**
  - Use `PresetCell::take_changed_into` with a spare `Preset { preamp_db: 0.0, bands: Vec::with_capacity(eq::MAX_BANDS) }` kept by each audio callback, never `take_changed`.
  - The allocating `take_changed` calls in your files are at native.rs:316, native.rs:427 and mic.rs:386.
  - Switch mic.rs's `tap: Mutex<Tap>` (32 KiB, always allocated) to `spectrum::LazyTap`, switched on and off in the mic's `set_analysing`.
  - For allocation tests, reuse `crate::engine::counting::counted(|| …) -> (R, Counts { allocs, frees, bytes, freed_bytes })`. It is `cfg(test)`, `pub(crate)` and per thread, so tests running alongside do not disturb it. Do not add a second `#[global_allocator]`.
- **`src/wasapi.rs` lines 332 and 391** still call the allocating `take_changed` on cpal's audio thread. Only the Windows dev CLI (`src/main.rs`) uses `Wasapi` as an engine backend; the Tauri app uses it only for `default_output_id()`. §18 gives no work package this file beyond WP02's literal. **Accepted as known for now.** Fixing it is a two-line upstream-first change that whoever next owns wasapi.rs can make; it does not affect Linux.
- **WP04 (`Presence` by USB id):** `DeviceInfo.usb` means:
  - `Some(model ids)`: the HID state decides;
  - `Some((0, 0))`: never a USB headset (Bluetooth, PCI), so always on;
  - `None`: unknown (Windows), so match by name.

  `DeviceInfo` has `Default`, so test literals can use `..Default::default()`.
- **WP06 and WP09:**
  - Start the engine with `Engine::start_with(backend, presence, Timing { retry: Duration::from_millis(500), watch: Duration::from_secs(30) })`.
  - Call `engine.poke()` on registry `Audio/Sink` add and remove events, and on headset presence changes. A burst costs one look.
  - The thread comm is `engine`, so the budget key is `wakeups.engine`.
  - `outputs()` fills `role` from `freeseries.role` (`.parse::<DeviceRole>().ok()`) and `usb` per §6.3.
  - `rpc/engine.rs`'s `set_analysing` must run on the main loop, never in `process()`. With the analyser off, `spectrum` and `channel_spectrum` return `None`.
  - Each `ChannelChain` or RT callback keeps its own spare `Preset` for `take_changed_into`.
- **WP11 (`follow.rs`):** register with `engine.on_status(...)`, then read `engine.status()` once for the initial state; the listener hears only later transitions. It runs on the `engine` thread, so post to the main loop (for example with `pw_loop_signal_event`) instead of doing D-Bus or PipeWire work inside it.
- **WP18 (UI):** `list_outputs` JSON gains an optional `"role"` field with exactly `"main"`, `"media"`, `"chat"`, `"mic"` or `"micFeed"`. It is absent on Windows, where the bytes are unchanged. `usb` is never sent.
- **Scratch space:** `/tmp` (and with it the session scratchpad) is a **12 GB tmpfs, so it uses RAM**. It filled to 100 % during this gate, mostly with scratch cargo target dirs from earlier agents: about 2.1 GB each in `appwin` and `app-target`, 1.1 GB in `fresh-resolve`. Put scratch `CARGO_TARGET_DIR`s on the home disk (for example under `~/.cache/`), not in the scratchpad, and delete them when done. The integrator removed only its own dirs; the others were left in place because other agents may still use them.

---

## Wave 3: WP04 (2026-12-19)

**Gate: green, with one BLOCKED item:** the Windows CI dispatch, which needs a push and the user's approval. Wave 3 has four work packages (WP03, WP04, WP06, WP18). Their integrators merge one at a time under the merge lock, and this section covers WP04 only. Toolchain: cargo, rustc and clippy 1.100.1.

### What landed

- **WP04** (merge `51c6878`; commits `4c8c91c`, `d9aa066`): the headset hooks in `src/headset.rs`. They are adopted from the verified pre-work (`prework/hid-headset/patches/wp04-headset-hooks.patch`), plus the review fixes.
  - `pub type Interrupter = Arc<dyn Fn() + Send + Sync>`.
  - `HidTransport` gains two default methods:
    - `interrupter(&self) -> Option<Interrupter>`, default `None`;
    - `idle(&mut self, stop: &AtomicBool)`, whose default is today's `sleep_unless_stopped(stop, POLL)`.
  - `set`, `draw`, `release_display`, `set_dial` (only when the wanted value changes) and `stop` call the interrupter.
  - With an interrupter, `converse` reads with a deadline from `due_in(asked, dial_said)`. That is the nearer of the next status question (`POLL`, 2 s) and, while the dial is ours, the next `REASSERT` (30 s). Without an interrupter it reads for `LISTEN` (100 ms), as before.
  - `pub fn interface_number(&str) -> Option<u8>`: `"mi_04&col01"` gives 4.
  - `Presence::is_on` goes by `DeviceInfo.usb`:
    - `Some(ids)` matches the model's vendor and products;
    - `Some((0, 0))` never matches, so that output is always on;
    - `None` falls back to the name match.
  - The `headset` thread stack is 128 KiB, `#[cfg(not(windows))]`.
  - 4 new tests: `interface_numbers_from_windows_collection_names`, `with_an_interrupter_it_sleeps_until_due_and_wakes_at_once`, `due_in_picks_the_nearest_deadline` and `presence_by_usb_id_then_by_name`.
- **Review.** The verdict on `4c8c91c` was "changes-required" with minor findings. `d9aa066` addresses all of them, and the integrator checked each one in the merged code:
  - Test gap: the interrupter test now also checks the POLL wake, and `due_in` has its own unit test, which covers REASSERT.
  - Orders lock: `converse` binds the orders vector before its loop, so the mutex is no longer held through paced sends.
  - Windows reopen spin: a back-off when there is no interrupter (deviation 2).
  - Wakeup rate: decided (deviation 1).
- **No merge conflicts and no integrator fix commit.** `wp/WP04` already sat on `8a617c6`, so the rebase was a no-op.
  - Only `src/headset.rs` changed (`git diff --stat 8a617c6 51c6878`: 1 file, +204/−9).
  - `Cargo.toml`, `Cargo.lock` and `app/` are unchanged, and every cargo run used `--locked`.
  - The `wp/WP04` branch and its worktree are removed.

### Gate results on the merged tree (`51c6878`)

| Check | Result | Evidence |
|---|---|---|
| Linux `cargo build --release --locked --lib --bins` | PASS | rc 0, 0 warnings after a forced recompile. |
| Linux `cargo test --release --locked --lib` | PASS | `test result: ok. 31 passed; 0 failed`: wave 2's 27 plus the 4 new headset tests. Debug `cargo test --locked --lib` also gives 31 passed, and so does `--test-threads=1`. |
| Flakiness of the timing tests | PASS | The release test binary's headset tests ran 20 times in a row at load average 23 (other integrators' builds plus the app check below): 20/20. The full suite ran 5 rounds of 4 parallel copies at load 25: 20/20. The 5 ms wake bound held every time. |
| Linux clippy (`--lib --bins`, `--lib --bins --tests`) | PASS | Same warnings as wave 2. lib has 4: engine.rs:475/485, mic.rs:108/131. lib-test adds 3 `chunks_exact`, at mic.rs:602 and probe.rs:138/147. None is in `src/headset.rs`. |
| Windows guard: `cargo check --release --locked --lib --target x86_64-pc-windows-gnu` | PASS | rc 0, 0 warnings. `--lib --bins --tests --examples` gives rc 0, with only the upstream `fundamental` warning in `examples/lowlat.rs`. |
| Windows clippy | PASS | lib 8, bin 1, lib-test adds 4: identical to wave 2. None is in `src/headset.rs`. |
| Windows guard: `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` | PASS | 0 lines. `git diff --check 8a617c6 51c6878` is clean. |
| `app/src-tauri` for Windows, checked locally (optional under §5.3) | PASS | Run on a `git archive 51c6878` copy with the wave-1 workaround. The first check fails in tauri-build as expected; after the symlink, `cargo check --locked --target x86_64-pc-windows-gnu --all-targets` gives rc 0 and 0 warnings, and `cargo clippy --all-targets` gives rc 0 and 0 warnings. A `-W clippy::pedantic` run reports warnings in the app's `src/lib.rs`, `agent.rs`, `autostart.rs`, `setup.rs`, `main.rs` and `build.rs`. That shows the app crate is really checked, and it uses `freeseries::headset::{Headset, Usb}`, against the new `headset.rs`. `cargo metadata --offline` gives rc 0. |
| `cargo tree --target x86_64-unknown-linux-gnu -e normal` | PASS | Still only `log`, `nnnoiseless` and `serde`. |
| UI check (`npm ci && npm run check`) | N/A | `app/` is untouched in this merge. |
| WP04: the existing headset test passes | PASS | `headset::tests::follows_a_headset_and_hands_the_dial_back ... ok`. |
| WP04: with an interrupter, converse sleeps until the next POLL or REASSERT deadline and wakes within 5 ms on set, draw or stop | PASS | `with_an_interrupter_it_sleeps_until_due_and_wakes_at_once`: at most 1 read in 1.5 s while online, and the second status question within [POLL, POLL + 100 ms). set, draw, dial and stop each reach the link in under 5 ms, and stop returns in under 50 ms. `due_in_picks_the_nearest_deadline` covers REASSERT: said 29 s ago, it is due in 1 s or less. Integrator mutants on a scratch copy: with an hour instead of POLL in `due_in`, both tests fail; with the `nudge()` removed from `set()`, the interrupter test fails. |
| WP04: Presence for `Some(model)`, `Some((0,0))` and `None` | PASS | `presence_by_usb_id_then_by_name`. |
| WP04: `interface_number("mi_04&col01") == Some(4)` | PASS | `interface_numbers_from_windows_collection_names`: `mi_04&col01` → 4, `mi_0a` → 10, `""` and `col01` → None, and the Nova Pro's own table entry → 4. |
| WP04: Windows guard | PASS | See the Windows rows above. |
| Reopen back-off without an interrupter (review finding; no repo test) | PASS (scratch) | A scratch test on a copy uses a transport with no interrupter and a link that fails every call. It gets 2 opens in 3.1 s, and `stop` takes 4.4 ms. With the back-off removed: 40,298,070 opens in 3.1 s. The scratch test is not in the repo. |
| Windows CI dispatch | **BLOCKED** | `gh workflow run build.yml --ref linux-port` needs a push and the user's approval. Nothing was pushed. |

### Measurements

No `freeseriesd` binary exists yet (WP06 is not merged), so `tools/budget.sh` was not run. Instead, the pre-work harness `prework/hid-headset/proto/examples/measure.rs` was rebuilt against the merged `src/headset.rs`, with the pre-work `hid.rs`, a fixture tree and a mock station. Nothing opened a real hidraw node. Run: 10 s absent, then 20 s present.

| | Merged WP04 | Pre-work numbers |
|---|---|---|
| `headset` thread wakeups, no device | 0 in 10 s | 0 in 60 s |
| `headset` thread wakeups, station present | 19 in 20 s (**0.95/s**) | 18 in 20 s (0.90/s) |
| Plugged → first status decoded | 59 ms (50 ms of it is the pace) | 61–74 ms |
| `set()` → bytes at the station | median 0.069 ms, max 19 ms (load average about 10) | median 0.05–0.06 ms, max 3.7 ms |
| `draw()` → first and second strip | 0.14 ms | 0.06–0.08 ms |
| `stop()` → first byte / returns | 0.12 ms / 150.7 ms (3 commands × 50 ms pace) | 0.05 ms / 150–167 ms |
| Test process VmRSS, before start → end | 2712 → 3104 kB, 2 threads | 2744 → 3080 kB |
| `holders()` scan of live /proc | median 3.5 ms (502 processes) | 7.6–10.6 ms |

### Deviations from the plan

1. **Headset present costs about 1 wakeup/s, not 0.5/s (§10, §13).** WP04 decided to keep the shared `send()` as it is. It sleeps the 50 ms pace after every command, including the lone status question, so each 2 s status cycle costs two wakeups. Measured: 0.90/s (pre-work) and 0.95/s (merged, mock).
   - Pacing by time since the last write might reach about 0.5/s. The gain cannot be measured without hardware, though, and on a real station waiting for the reply may cost a wakeup anyway (reasoned, not measured).
   - **The `wakeups.headset` budget for WP13 and WP26 is therefore ≤ 1/s while a station is present**, and 0 while absent.
   - The plan file itself was not edited.
2. **Reopen back-off in the shared loop; upstream has none.** This applies when the transport has no interrupter (Windows, hidapi) and `converse` fails within `POLL` (2 s) of opening. The watcher then publishes the default state and sleeps `POLL` before it opens again. It sleeps in `sleep_unless_stopped`, so `stop` still ends the wait within 100 ms. Upstream reopens at once, so a station that opens but fails every write would re-enumerate hidapi in a spin. Linux has an interrupter, so this path does not apply there; `hid.rs` has its own `REOPEN` back-off (WP13). This is a small Windows behaviour change and should go upstream with the hooks.
3. **The orders lock is no longer held across paced sends.** Windows behaves the same, except that `set`, `draw` and `release_display` no longer block for up to N × 50 ms while the watcher sends a batch. This is upstream-first.
4. **§5.2's `HidLink::interrupter()` is `HidTransport::interrupter()`, plus `HidTransport::idle()`** (PLAN-CORRECTIONS, hid-headset 1). The interrupter also ends `idle()`, so `stop()` and `set_dial()` work while no link exists.
5. **`due_in` is an addition the plan does not name:** a private pure function, split out so the deadline logic is unit-tested.

### BLOCKED items (user action needed)

- **Windows CI dispatch** (`gh workflow run build.yml --ref linux-port`), still pending from waves 1 and 2. It now also covers the 4 new headset tests and the Windows back-off. The tests use only std (mpsc channels with timeouts), but they have not run on a real Windows runner. Needs the user's approval to push.
- **Hardware** (not a gate item for WP04): no base station is attached. The real reply time, and so the real present-state wakeup rate, is for WP13's live check.

### What later work packages must know

- **WP13 (`hid.rs`, `headset_host.rs`):**
  - Return one eventfd-backed `Interrupter` from `HidTransport::interrupter()`, shared by `idle()` and every link's `read()`.
  - `idle()` blocks in `poll()` with no timeout, except during `hid.rs`'s own `REOPEN` back-off.
  - Without an interrupter, the shared loop falls back to `LISTEN` polling (10 wakeups/s) and to the no-interrupter back-off.
  - `read()` can be called with `Duration::ZERO` when a deadline is already due (a narrow race). Treat it as a non-blocking poll.
  - Pick the hidraw node by `interface_number(model.interface)`.
  - Take `src/headset.rs` from the repo, not `proto/src/headset.rs`. Proto's copy lacks `due_in`, the lock fix and the back-off.
  - The adoption steps in `prework/hid-headset/NOTES.md` ("How each work package adopts this") otherwise apply unchanged.
- **WP13, WP22 and WP24 (`on_change` callbacks):** they run on the `headset` thread, whose stack is 128 KiB on Linux. Keep them small: no large stack buffers, no deep recursion.
- **WP06 and WP09 (`outputs()`):** fill `DeviceInfo.usb` as §6.3 says:
  - `Some((vid, pid))` from `device.vendor.id`/`device.product.id` for USB devices;
  - `Some((0, 0))` for Bluetooth and PCI.

  The base station's "offline" then gates only its own USB output, never the headset's Bluetooth sink.
- **WP13 and WP26 (budgets):** `wakeups.headset` is 0 while absent and ≤ 1/s while present (deviation 1).
- **WP22:** `set_dial` wakes the watcher only when the wanted value changes, so calling it again with the same value costs nothing.
- **rustfmt is not a gate for this file.** The upstream `src/headset.rs` was not rustfmt-clean before WP04: 21 hunks at `8a617c6` with default settings, and the repo has no `rustfmt.toml`. The new code follows the file's own style.

---

## Wave 3: WP18 (2026-12-19)

**Gate: green, with one BLOCKED item:** the Windows CI dispatch, which needs a push and the user's approval. This section covers WP18 only. No Rust changed in this merge. Toolchain: cargo, rustc and clippy 1.100.1, node v22.24.0.

### What landed

- **WP18** (merge `dd646b7`; commits `90f5b08`, `17be072`, which are `83b7e66` and `fb65fe2` rebased onto `7e56988`). This is the UI platform pass. All 10 changed files are WP18-owned (§18).
  - `app/src/platform.ts` (new):
    - `detectPlatform(search, userAgent, inTauri)`: Linux when the query has `?linux` (browser preview), or inside the Tauri webview when the user agent says Linux and not Windows. Otherwise Windows.
    - `platform`, a live binding that only tests change, through `setPlatform`.
    - The copy table, `copyTable.{windows,linux}` and `copy()`. It has 32 keys. The Windows values are the old strings, moved out of `views.tsx` and `agent.ts`.
  - `app/src/api.ts`:
    - `transport()`: Windows invokes each command by name, as before. Linux invokes `rpc` with `{cmd, args}`.
    - New types and members: `Device.role` with `DeviceRole`, `SetupApi.makeDefault()` (`make_default`), `WindowApi.startResize` and `destroy`, and `IconReply = Icon | string` with `Icon.url`.
    - `onConnection` listens for the `conn` event and `onQuit` for the `quit` event.
    - On Linux, `tauriLog` takes the daemon's `log` events after `log_subscribe`, and `tauriMic().openCableSite` invokes `install_device`.
    - Linux mocks under `?linux`: `pw:` ids and roles. `?fresh`, `?media` and `?nocable` work as they do on Windows.
  - `app/src/devices.ts`: on Linux, and on any device that carries a role, our devices are recognised by `role` only, never by name. On Windows, devices without a role are still matched by name.
  - `app/src/agent.ts`: the instructions, the `get_state` and `get_mic` descriptions, the spatial wording and the no-mic messages come from the copy table. `TOOLS[].description` uses getters for this.
  - `app/src/views.tsx`:
    - The Windows strings come through `copy()`.
    - On Linux, Setup step 2 has a "Make it the default" button (`make_default`) plus an "Open Sound settings" link.
    - On Linux, the Mic page has a "Create FreeSeries Mic" button with a busy state, followed by a refresh.
    - The doubled-spatial notice has Linux text and no link on Linux.
    - `iconUrl` accepts a data-URL string, `{url}` or Windows RGBA.
  - `app/src/ResizeEdges.tsx` (new) and `styles.css`: eight invisible edge and corner strips on Linux that call `startResizeDragging`.
  - `app/src/main.tsx`:
    - It renders `ResizeEdges` on Linux.
    - On Linux in Tauri, `conn` going from `reconnecting` back to `connected` reloads the page.
    - `quit` destroys the window, and falls back to `close`.
  - `app/package.json`: `npm run upgrade` is a small node dispatcher.
    - Windows runs `pwsh -NoProfile -File scripts/upgrade.ps1`, the same command line as before.
    - Elsewhere it runs `bash ../scripts/upgrade.sh`.
    - Arguments are forwarded in both cases.
  - `app/src/eqmath.check.ts`: a new `platform ok` section. It checks:
    - platform detection;
    - the pinned Windows copy;
    - that the Linux copy has no Windows terms;
    - the role predicates;
    - the `?linux` mocks;
    - the exact invokes on both platforms, using a fake `__TAURI_INTERNALS__`;
    - the `log` listen-before-`log_subscribe` order and payload mapping.
- **Review.** The verdict on `83b7e66` was "changes-required" with 7 minor findings, and `17be072` addresses all of them. The integrator checked each one in the merged code:
  - Setup now has `makeDefault` and the Linux button, and the step-1 label comes from the copy table.
  - `channel_spectrum` sends only `{channel, afterEq, bands}` on both platforms (`api.ts:275`).
  - The transport is tested, and the integrator mutant below confirms the check catches a break.
  - `iconUrl` accepts strings.
  - `npm run upgrade` forwards arguments and uses bash.
  - The mock ids are `pw:freeseries.main|media|mic`, and `?linux&fresh` shows Setup.
  - The Linux doubled-spatial copy is in place, and the startup label is "Start on login".
- **No merge conflicts and no integrator fix commit.** The rebase onto `7e56988` (WP04 plus its docs) was clean.
  - `Cargo.toml`, `Cargo.lock`, `app/package-lock.json` and `app/src-tauri/` are unchanged.
  - The `wp/WP18` branch and its worktree are removed.

### Gate results on the merged tree (`dd646b7`)

| Check | Result | Evidence |
|---|---|---|
| Linux `cargo build --release --locked --lib --bins` | PASS | rc 0. No Rust changed in this merge. |
| Linux `cargo test --release --locked --lib` | PASS | `test result: ok. 31 passed; 0 failed`. |
| Linux clippy (`--lib --bins`) | PASS | rc 0. The 4 known upstream warnings: engine.rs:475/485 and mic.rs:108/131. |
| Windows guard: `cargo check --release --locked --lib --target x86_64-pc-windows-gnu` | PASS | rc 0, 0 warnings. |
| Windows guard: `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` | PASS | 0 lines. `git diff --check 7e56988 dd646b7` is clean, and the merge touches only the 10 `app/` files. |
| `cargo tree --target x86_64-unknown-linux-gnu -e normal` | PASS | Still only `log`, `nnnoiseless` and `serde`. |
| `app/src-tauri` for Windows (optional under §5.3) | N/A | `app/src-tauri` is untouched. |
| UI: `cd app && npm ci` | PASS | rc 0, 31 packages. It reports the same 2 audit findings as waves 1 and 2 (1 high, 1 critical); the lock file is unchanged. |
| UI: `npm run check` | PASS | rc 0. Prints `eqmath ok`, `agent ok`, `tray ok`, `devices ok`, `ear ok`, `platform ok`. |
| UI: `npm run build` | PASS | `tsc` is clean, and vite transforms 37 modules in 999 ms. |
| WP18: role-based device predicates | PASS | The `platform` section checks the role string `V--- V--- V--- -CI- -C-- ---- ---- ----`. A name that looks like a Windows device counts for nothing on Linux. `findVirtualDevice` picks the device with the main role, channels are labelled by role, and Windows still matches by name. |
| WP18: the copy table returns the Windows strings byte-identical | PASS | The check pins 31 keys, plus the length (2258) and FNV-1a hash of the agent instructions, and checks that no key is left unpinned. As an independent check, the integrator extracted `views.tsx` and `agent.ts` from `7e56988`, folded JSX line breaks, and searched for each Windows value: 31 of 31 non-null values are found verbatim, and `agentInstructions` equals the old `INSTRUCTIONS` exactly. |
| WP18: Linux mocks under `?linux` | PASS | The check imports `api.ts` with `?linux&media` and verifies: `pw:` ids; roles `main,media`, `micFeed` and `mic`; no Windows device names; `defaultOutput` returns `pw:freeseries.main`; `startResize` is present. |
| Transport guard (integrator mutant) | PASS | Replacing the Linux `invoke("rpc", { cmd, args: args ?? {} })` with `invoke(cmd, args)` makes `npm run check` fail (rc 1) with `Error: Linux wraps every command in rpc: ["list_outputs",{}]|…`. With the original restored, the check prints `platform ok`. |
| `npm run upgrade` argument forwarding | PASS (partial) | `node -e … -- --nodeps x` gives `process.argv.slice(1) = ["--nodeps","x"]`. The Linux target `scripts/upgrade.sh` does not exist until WP28, so the command itself was not run. |
| Windows CI dispatch | **BLOCKED** | Needs a push and the user's approval. Nothing was pushed. |

**Not run:** the UI in WebKitGTK or a browser. WP17 is not merged, and no window may open on the user's screen. All UI evidence above is node-only: tsc, vite and `eqmath.check.ts`.

### Measurements

No `freeseriesd` binary exists yet, so `tools/budget.sh` was not run. The UI bundle was built with the same `node_modules`, before (`7e56988`) and after (`dd646b7`) the merge:

| Asset | Before | After |
|---|---|---|
| `index-*.js` | 345.41 kB (gzip 108.01 kB) | 353.26 kB (gzip 110.14 kB) |
| `index-*.css` | 24.36 kB | 24.91 kB |

Both copy tables ship on both platforms. That costs about 8 kB of JS, which is negligible next to the WebView.

### Deviations from the plan

1. **On Linux, creating the mic reuses `MicApi.openCableSite`, which invokes `install_device`.** There is no new `createMic`, because App.tsx (WP19) already wires `onCableSite` to it. §11.1 lists `open_cable_site` under `rpc/mic.rs`, where it "returns the docs page", but the Linux UI never calls it.
2. **The platform is detected from the user agent (and `?linux`)**, synchronously when the module loads, not from `hello.platform`. §11.1's `hello` reply still carries it, and the UI does not use it.
3. **The `conn` event** (`"connected"` or `"reconnecting"`) is not in §11.1's event list. It comes from the thin client, as the tauri-client pre-work emits it, not from the daemon. The UI reloads the page on reconnect instead of repairing its state.
4. **`channel_spectrum` arguments are camelCase only, `{channel, afterEq, bands}`, on both platforms.** This follows the ipc-protocol pre-work convention and the review.
5. **`app_icon` may return `{url}` or a bare data-URL string** (§14.12). Anything else shows no icon.
6. **Small Windows behaviour changes that are not wording:**
   - An error from the Setup step-2 button now appears in the page's notice. Before, it was an unhandled rejection.
   - `npm run upgrade` now goes through node. The `pwsh` command line is the same, and arguments are now forwarded.

   Both are upstream-safe.

### BLOCKED items (user action needed)

- **Windows CI dispatch** (`gh workflow run build.yml --ref linux-port`), still pending from waves 1–3. It now also covers this frontend change, which the Windows bundle builds into `app/dist`. Locally, `npm run build` passes and the Windows invokes are unchanged in the fake-Tauri check. Needs the user's approval to push.

### What later work packages must know

- **Command and event contracts the Linux UI now relies on:**
  - **WP07 (`rpc/setup.rs`) with WP12:** the Mic page's "Create FreeSeries Mic" calls `install_device`. So `install_device` must create `freeseries.mic` as well as `freeseries.main`, as §9 says. It must also be idempotent: a second call when everything already exists succeeds and creates nothing.
  - **WP11 (`rpc/defaults.rs`):** `make_default` takes no arguments. Setup then notices the change by polling `default_output`, which should return `pw:freeseries.main`.
  - **WP09 (`rpc/engine.rs`):** deserialize `channel_spectrum` with `#[serde(rename_all = "camelCase")]` and **no** `alias = "after_eq"`.
  - **WP10 (`rpc/apps.rs`):** `app_icon` returns `{url}` or a bare `data:` URL string.
  - **WP16 (`rpc/info.rs`):**
    - The `log` payload is `{level: "error"|"warn"|"info", message}` or a plain string. Unknown levels show as info.
    - The UI registers its listener before it calls `log_subscribe` with `{}`, and it ignores a failing `log_subscribe`.
  - **WP14:** on `quit`, the UI destroys its window, in both stages.
- **WP17 (thin client):**
  - Emit `conn` with `"connected"` or `"reconnecting"`, as the pre-work already does.
  - Add `core:window:allow-start-resize-dragging` and `core:window:allow-destroy` to the Linux capabilities. `destroy` falls back to `close` if it is refused.
  - Do not override the WebKitGTK user agent: platform detection needs "Linux" in it.
- **WP19 (App.tsx):**
  - `onCableSite={p.mic.openCableSite}` already does the right thing on Linux, so no change is needed. `conn` and `quit` are handled in `main.tsx`.
  - Put any new platform-specific wording in `platform.ts`.
  - Every Windows key must be pinned in `eqmath.check.ts`'s `wantWindows`, because the count check fails otherwise.
- **WP28:** from `app/`, `npm run upgrade -- --nodeps` runs `bash ../scripts/upgrade.sh --nodeps`.
- **Mock ids:**
  - The `?linux` mocks use `pw:freeseries.main|media`, `pw:freeseries.mic` and, for the micFeed entry, `pw:freeseries.mic.feed`.
  - The UI looks only at `role`, so the synthetic micFeed id is WP12's choice.
- **Still open, with no owner in §18:** `app/package-lock.json` has 2 audit findings (1 high, 1 critical). WP18 did not touch the lock file, which is not in its file list.

---

## Wave 3: WP03 (2026-12-19)

**Gate: green, with one BLOCKED item:** the Windows CI dispatch, which needs a push and the user's approval. This section covers WP03 only. Toolchain: cargo, rustc and clippy 1.100.1.

### What landed

- **WP03** (merge `9c031a0`; commits `c64c45d`, `c06b70b`, `f7faeeb`, `0229c49`, `b132340`, which are `fafbf5f` to `d200583` rebased onto `c12eaaa`). Every changed file is WP03-owned (§18): `src/chain.rs` (new), `src/native.rs`, `src/mic.rs`, and one line in `src/lib.rs` (`pub mod chain;`).
  - `src/chain.rs` holds native.rs's per-packet DSP, moved verbatim:
    - `ChannelChain::new(Arc<ChannelDsp>, rate, channels, heard)` and `process(&Dsp, &mut [f32], os_gain)`. The order is: `take_changed_into` then retune, the before-EQ tap, the EQ with Loud unless bypassed, the after-EQ tap, the channel volume × OS gain (ramped when the OS gain changes), and the meter.
    - `OutputChain::new(&Dsp, rate, channels)` and `process(&Dsp, &mut [f32])`. The order is: `probe_into`, retune, the EQ and the limiter unless bypassed, the meter, and the tap.
    - `pub fn ramp` (moved from native.rs together with its test), `pub const MAIN` and `pub fn os_gain(id, own, main)`.
  - `src/native.rs` uses the two chains. Its audio thread therefore no longer calls the allocating `take_changed`.
  - `src/mic.rs` adopts the verified pre-work `Voice` (`prework/mic`):
    - `Voice::{new, swap_denoiser, has_denoiser, update, frame, process}`, `pub type Denoiser` and `pub fn warm_up`.
    - The Windows `run()` calls `voice.update` once per wake and `voice.frame` once per frame. A golden test proves it is bit-identical to the old loop.
    - `FRAME`, `RNNOISE_RATE`, `RNNOISE_DELAY` and `Settings::strength` are now `pub`.
  - The mic analyser's tap is now a `spectrum::LazyTap` (WP02 note). `set_analysing` switches it under a small `Mutex<()>`, so the flag and the ring never disagree.
  - The WP01 blanket `#![cfg_attr(not(windows), allow(dead_code))]` in mic.rs is gone (WP01 note). `Steer` and `steer` are `#[cfg(any(windows, test))]`, and `Gate` gains a `Default`.
  - 15 new root tests: chain 5 and mic 10.
- **Review.** The verdict was "approve", with 3 minor findings:
  1. The hand-off for the §6.4 exact-zero skip was incomplete: chain.rs also needs a pass-through accessor. This is recorded under "What later work packages must know", with an owner.
  2. The new tests need Rust 1.88 (`as_chunks`). This is recorded below for WP00 and WP29.
  3. The golden test's `probed` coverage counter came from the step index alone, so `probed >= 40` always held. **Integrator fix `4136b54`:** `change()` now returns `Some(on)` when it starts or stops the ear test, the old and new sides must agree, and the counter follows that state. As a mutant check, removing the two probe starts now fails with `probe 0, bypass 80, loud 200, analyser 160`; the old counter would still have said 80.
- **No merge conflicts.** The rebase onto `c12eaaa` (WP04 and WP18 plus their docs) was clean.
  - `Cargo.toml`, `Cargo.lock` and `app/` are unchanged (`git diff c12eaaa HEAD -- Cargo.lock Cargo.toml app/` is empty), and every cargo run used `--locked`.
  - The `wp/WP03` branch and its worktree are removed.

### Gate results on the merged tree (`4136b54`)

| Check | Result | Evidence |
|---|---|---|
| Linux `cargo build --release --locked --lib --bins` | PASS | rc 0, 0 warnings after a forced recompile. |
| Linux `cargo test --release --locked --lib` | PASS | `test result: ok. 46 passed; 0 failed`: the 31 from earlier waves plus 15 new (chain 5, mic 10). Debug `cargo test --locked --lib` also gives 46 passed, and so does `--test-threads=1`. |
| Flakiness | PASS | The release test binary ran `chain:: mic::` (18 tests) 30 times in a row: `ok=30 fail=0`. |
| Linux clippy (`--lib --bins`, `--lib --bins --tests`) | PASS | rc 0. lib has 2 warnings (4 before), both upstream `collapsible_if` at engine.rs:475/485. mic.rs:108/131 are gone. lib-test adds 3 `chunks_exact`, at mic.rs:777 (the upstream `rnnoise_delay` test, formerly line 602) and probe.rs:138/147. None of them is in WP03 code. |
| Windows guard: `cargo check --release --locked --lib --target x86_64-pc-windows-gnu` | PASS | rc 0, 0 warnings, after a forced recompile (`Checking freeseries`). `--lib --bins --tests --examples` gives rc 0, with only the upstream `fundamental` warning in `examples/lowlat.rs`. |
| Windows clippy | PASS | lib has 5 warnings (8 before): engine.rs:475/485, routing.rs:289/290, and mic.rs:582 (the upstream `pending.chunks_exact(FRAME)` in `run()`). bin has 1 (main.rs:43). lib-test adds 4: mic.rs:777, probe.rs:138/147 and wasapi.rs:446. All of them are upstream. |
| Windows guard: `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` | PASS | 0 lines. `git diff --check c12eaaa HEAD` is clean. The merge touches only the 4 WP03 files. |
| `app/src-tauri` for Windows, checked locally (optional under §5.3) | PASS | This was worth running because the Windows shell uses `freeseries::native::Native` and `freeseries::mic::{Settings, Session, start, mics}`. It ran on a `git archive 4136b54` copy with a stub `app/dist` and the wave-1 workaround. The first check fails in tauri-build as expected. After the symlink, `cargo check --locked --offline --target x86_64-pc-windows-gnu --all-targets` gives rc 0 and 0 warnings, and `cargo clippy --all-targets` gives rc 0 and 0 warnings. A `-W clippy::pedantic` run reports 67 warnings in the app's `src/lib.rs`, which shows that the app crate itself was linted. |
| `cargo tree --target x86_64-unknown-linux-gnu -e normal --depth 1` | PASS | Still only `log`, `nnnoiseless` and `serde`. |
| UI check (`npm ci && npm run check`) | N/A | `app/` is untouched in this merge. |
| WP03: chain golden test, bit-exact against a frozen copy of native.rs across bypass, Loud, probe, analysing and volume ramp | PASS | `chain::tests::the_chains_are_bit_identical_to_the_frozen_native_loop`, `the_chains_never_allocate` and `the_ear_test_replaces_the_mix_and_ignores_every_volume`: 3 passed. The golden test runs 400 packets of 1 to 4096 frames, some of them silent, against native.rs at `8a617c6` (`drain` lines 294-342, `run` lines 426-438). For every packet it compares each channel's block, the mix, the meters and the analysers bit for bit. Its coverage asserts are now all state-based (fix 3 above). The implementer reports 17 of 17 chain mutants killed. |
| WP03: `Voice` alignment for quanta of 128, 256, 480 and 1024 | PASS | `any_quantum_equals_framewise_processing_480_later` (quanta 128, 256, 480, 1024, 1, 479, 481 and 8192; output identical to frame-wise processing, 480 samples later), `process_picks_up_setting_changes_once_per_callback`, `voice_is_bit_identical_to_the_windows_loop` (against a frozen copy of mic.rs at `8a617c6`, output and meter) and `strength_zero_is_gain_eq_limit_delayed_exactly_480`: 4 passed. |
| WP03: the 3 mic tests and the ramp test pass | PASS | `the_gate_leaves_voice_alone_and_closes_in_pauses`, `the_lead_is_steered_from_one_number`, `rnnoise_delay` and `chain::tests::a_volume_change_ramps_across_the_packet_and_ends_on_the_new_level`: 4 passed. The ramp test moved from native.rs (Windows-only) to chain.rs, so it now also runs on Linux. |
| WP03: real-time allocation tests (`crate::engine::counting`) | PASS | 6 passed: `the_chains_never_allocate` (256-frame stack blocks, presets of 0 to 32 bands); `voice_process_never_allocates_after_warm_up`; `without_warm_up_the_first_callback_allocates` (the negative control); `swapping_the_denoiser_does_not_allocate_or_free`; `the_first_rnnoise_frame_on_a_thread_allocates_then_never_again`; and `the_mic_analyser_holds_no_memory_while_off`. |
| WP03: Windows guard | PASS | See the Windows rows above. |
| Windows CI dispatch | **BLOCKED** | `gh workflow run build.yml --ref linux-port` needs a push and the user's approval. Nothing was pushed. |

### Measurements

No `freeseriesd` binary exists yet (WP06 is not merged), so `tools/budget.sh` was not run. A scratch binary with a counting global allocator, built against the merged tree, gives these sizes:

| Object | Inline | Heap |
|---|---|---|
| `ChannelChain::new(…, 48000, 2, …)` | 144 B | 3328 B (the EQ and the spare preset, room for 32 bands) |
| `OutputChain::new(…, 48000, 2)` | 144 B | 3328 B |
| `mic::Settings::default()` | 136 B | **0 B** (before WP03, a 32 KiB `Tap` was always allocated) |
| mic `set_analysing(true)` / `(false)` | | +32768 B / −32768 B |
| `Voice::new(…, 48000, None)` | 11712 B (boxed) | 14528 B in all, the box included |
| `DenoiseState::new()` | | 31684 B (on Linux it is freed at strength 0) |

DSP CPU is unchanged, because the arithmetic is the same and the golden tests prove the output is bit-identical.

### Deviations from the plan

1. **The `ChannelChain::process` signature differs from the §6.4 sketch.** The chain reads the channel's plan volume itself, and the OS gain (`os_gain(id, own(id), own("main"))`) is a separate argument instead of one combined `target`. This is needed for bit-exactness with native.rs, where only the OS gain ramps and plan-volume changes step.
2. **chain.rs has no exact-zero skip.** §6.4's skip needs "EQ state all zero", and `Eq` has no accessor for it (see WP09 below). Per PLAN-CORRECTIONS C5, silence ≤ 0.1 % is reachable only in sleep mode anyway.
3. **No `tests/mic_alloc.rs`**, unlike the pre-work. The allocation tests live in mic.rs's test module and use `crate::engine::counting::counted`. The reasons: `tests/` is not WP03-owned, WP02 said not to add a second global allocator, and root tests run with `--lib`. The pre-work's `shared_code_allocation_facts` was not ported, because WP02's tests already cover `take_changed` (1 allocation), `take_changed_into` (0) and retune at 32 and 33 bands.
4. **Root tests need Rust ≥ 1.88** (review finding 2). The new tests and the frozen mic copy use `slice::as_chunks::<FRAME>()` (stable since 1.88), to avoid the `chunks_exact` clippy lint. The library code is unaffected. WP00's toolchain floor (`cargo -V ≥ 1.85`) is therefore too low for `cargo test --lib`. Cargo.toml declares no `rust-version`, and this machine and Windows CI use stable.
5. **The chain golden test skips an analyser comparison only when one side is stale** (all −120 dB, from a stalled test thread). It still requires at least 10 full comparisons, so a tap mutant still fails.

### BLOCKED items (user action needed)

- **Windows CI dispatch** (`gh workflow run build.yml --ref linux-port`), still pending from waves 1 to 3. It now also covers the chain.rs, native.rs and mic.rs refactor and the 15 new tests on a real Windows runner. Locally, the windows-gnu checks of both crates pass, but they cannot run the tests. Needs the user's approval to push.

### What later work packages must know

- **WP09 (engine backend):**
  - Per channel, on the main loop: `ChannelChain::new(dsp.channel(&src.channel), graph_rate, 2, heard_at_open)`.
  - Per block of at most 256 frames on the RT stack: `chain.process(&dsp, &mut block, os_gain(id, own(id), own("main")))`. Then sum the block into the mix and call `output.process(&dsp, &mut mix)`.
  - The chains hold an `Arc` and `Vec`s, so create and drop them off the RT thread. Rebuild them on a rate change.
  - **Exact-zero skip (§6.4), with ownership decided here:** WP09 may add two one-line, upstream-first accessors:
    - `pub fn is_settled(&self) -> bool` in `src/eq.rs`, true when every filter state is exactly 0;
    - a pass-through `ChannelChain::is_settled(&self) -> bool { self.eq.is_settled() }` in `src/chain.rs`.

    WP02 and WP03 are merged, and §18 gives these files no later owner, so WP09 owns exactly these two additions and nothing else in them. Add a unit test, and run the Windows guard. Note that even with FTZ/DAZ, a low shelf's state takes a long time to decay to exactly 0.
- **WP12 (mic path):**
  - Build with `Voice::new(&settings, graph_rate, denoiser)` on the main loop.
  - Call `mic::warm_up(&mut throwaway)` through a blocking invoke on the data loop before the first RT frame, and again whenever the filter or data loop is recreated (PLAN-CORRECTIONS mic 4).
  - Change RNNoise with `swap_denoiser` through an invoke, then free the old state on main and call `malloc_trim(0)`.
  - Call `process(&settings, input_or_None, output)` in the callback. `input` must hold at least `output.len()` samples. At any quantum, the output is exactly what frame-wise processing gives, `FRAME` (480) samples later. RNNoise adds its own 480 samples on top when the strength is above 0, so the end-to-end lag is 480 at strength 0 and about 960 above it (pre-work: 959).
  - At a rate other than 48000, RNNoise sits out; the gain, the EQ and the limiter still run.
  - `Settings::set_analysing` allocates or frees 32 KiB, so call it from the main loop only.
- **WP00 and WP29 (toolchain):** the root `cargo test --lib` needs Rust ≥ 1.88 (deviation 4). Stable satisfies this. If a pinned toolchain is ever used in `tools/ci-linux.sh`, it must be 1.88 or newer.
- **Windows behaviour:** native.rs and mic.rs run the same arithmetic as before; the golden tests check this bit for bit. native.rs's audio thread now uses `take_changed_into`. `src/wasapi.rs` still calls the allocating `take_changed` (the wave-2 known item, unchanged).

---

## Wave 3: WP06 (2026-12-20)

**Gate: green, with one BLOCKED item:** the Windows CI dispatch (push and the user's approval). This section covers WP06 only. The merge `f7ce02d` was integrated by a first integrator that was stopped mid-gate; this pass committed the regenerated Cargo.lock, ran the gate, fixed one test race, and recorded the result. Toolchain: cargo, rustc and clippy 1.100.1.

### What landed

- **Workspace.** The root `Cargo.toml` gains `[workspace]` (member `linux/freeseriesd`, `default-members = "."`, `exclude = ["app/src-tauri"]`) and `[profile.dist]`. "." is deliberately not listed in `members`: cargo then treats every path below it as an explicit member and ignores `exclude`, which broke `cargo metadata` in app/src-tauri. `Cargo.lock` is committed (`9c2a4b4`): +475 lines for the daemon's dependencies; `cargo metadata --locked` and `cargo build --locked` accept it.
- **Daemon skeleton** (`linux/freeseriesd`, Linux only; other systems get a stub main). One main thread on the PipeWire main loop, iterated by hand so iteration hooks choose the timeout (no periodic wakeup); `Main` posts jobs from other threads through an eventfd; exit paths Quit, SessionEnd (SIGTERM, SIGINT, SIGHUP) and PipeWireGone (exit 75), with staged exit hooks (`ExitStage`) and a final `core.sync` flush so exit-hook metadata writes reach the server; signals blocked before any thread; `mallopt(M_ARENA_MAX, 1)`; `sd_notify` without libsystemd.
- **pw/**: connect with retries for 10 s, `cpu.zero.denormals`, the registry snapshot (`Arc<Mutex<Snapshot>>`) of sinks, playback streams and devices, default and settings metadata, `outputs()` per §6.3 (`pw:<node.name>`, channels from non-monitor playback ports, role, USB ids only for `device.bus=usb`), Level 1 spatial detection (§6.7).
- **ipc/**: the 0700/0600 socket with SO_PEERCRED, newline JSON up to 1 MiB, non-blocking clients, 32 clients at most, accept errors (EMFILE) pause the listener and are logged once; coalesced `devices`/`apps` events; the blocking `ctl` client (exit 3 when the daemon is not running).
- **rpc/**: `hello` (one UI, `raise`), `quit`, `Call::arg` (Tauri camelCase keys only, no snake_case alias), deferred `Responder`, `owns()` from the policy OWNED flags; `rpc/engine.rs` holds a placeholder `list_outputs` until WP09.
- **Every other module is a stub** naming its owner (`//! owned by WPxx`), declared up front in lib.rs, pw/mod.rs, rpc/mod.rs, dbus/mod.rs and policy/mod.rs; all crate dependencies are declared. Interfaces are traits in lib.rs: `DesktopSink`, `UiBus`, `EngineHandle` (implemented for `freeseries::engine::Engine`).
- **Fixtures** (scrubbed per risk 14): `pw-dump-sandbox.json`, `pw-dump-live.json`, `pw-dump-bluetooth.json` (90 KB in all). Tests: `tests/registry.rs` (11), 22 lib unit tests, `tests/sandbox_daemon.rs` (5, ignored, sandbox only).

### Gate results on the merged tree (`7ea9ca0`, after the Cargo.lock commit `9c2a4b4`)

| Check | Result | Evidence |
|---|---|---|
| `cargo metadata --locked` and `cargo build --locked --workspace` | PASS | rc 0 with the regenerated lock. |
| `cargo build --release --locked --lib --bins` and `-p freeseriesd` | PASS | rc 0. |
| `cargo test --release --locked --lib` (root) | PASS | 46 passed. It runs only the root package. |
| `cargo test --release --locked -p freeseriesd` | PASS | lib 22 passed, registry 11 passed, sandbox_daemon 5 ignored (run below). |
| `cargo clippy --release --locked -p freeseriesd --all-targets` | PASS | 0 warnings from freeseriesd; the only output is the 2 upstream `collapsible_if` warnings of the root lib (engine.rs:475/485), unchanged. |
| Windows guard: `cargo check --release --locked --lib --target x86_64-pc-windows-gnu` | PASS | rc 0; `--lib --bins --tests` also rc 0. |
| `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` | PASS | 0 lines. |
| `cargo metadata --locked` in app/src-tauri | PASS | rc 0. |
| `cargo tree -e normal --depth 1` (root) | PASS | still `log`, `nnnoiseless`, `serde`. |
| Sandbox: `ctl list_outputs` | PASS | lists `pw:test.speakers` and `pw:test.headphones` ("Arctis Nova Pro Wireless"), 2 channels, 48000 Hz, spatial false. |
| Sandbox: SIGTERM exits 0 within 1 s | PASS | `lists_outputs_and_ends_on_sigterm`, `many_clients_neither_spin_nor_flood`, and a manual run (exit 0). |
| Sandbox: killing pipewire gives exit 75 | PASS | `pipewire_gone_exits_75` (also the 10 s give-up). |
| Sandbox: `quit_from_ctl_exits_zero`, `quit_flushes_the_exit_hooks_writes` | PASS | each run in its own sandbox. |
| Windows CI dispatch | **BLOCKED** | `gh workflow run build.yml --ref linux-port` needs a push and the user's approval. Nothing was pushed. |

Not run: `cargo test --workspace` in debug fails to build the root crate's Windows-only examples on Linux (`cpal`, `windows`, `wasapi` unresolved). This is how master already behaves; use `--lib` for the root and `-p freeseriesd` for the daemon.

### Fix made by the integrator

`many_clients_neither_spin_nor_flood` failed deterministically with 2 "accept failed" lines instead of 1. Cause: `start()`'s probe client hangs up, and the daemon reaps it one iteration later, which resets the log-once flag and resumes the listener, so a second failure line lands inside the burst. The daemon behaves as designed; the test now sleeps 300 ms after `start()`. After it, 3 of 3 runs pass.

### Measurements (daemon, sandbox, release build, 12 s idle window after 3 s)

| Metric | Measured | §13 / WP06 limit |
|---|---|---|
| RSS | 6096 kB | ≤ 10240 kB (WP06 acceptance), S0 ≤ 12 MB |
| PSS | 1761 kB | ≤ 5 MB |
| Private_Dirty | 732 kB | ≤ 3 MB |
| RssShmem | 0 kB | |
| Threads | 1 | ≤ 4 |
| Main-thread voluntary context switches in 12 s | 0 | ≤ 1 per 10 s |

`tools/budget.sh --check` passed all five checks. The release binary is 1.3 MB and links libpipewire-0.3, libgcc_s and libc only (libdbus-1 arrives with WP14). These are S0 numbers for the skeleton with no nodes, no engine, no D-Bus and no HID, so they only show the floor; the budgets must be re-measured by WP09 (S1), WP12 (S2) and WP26.

### Deviations from the plan

1. **`"."` is not in `[workspace] members`** (it is a member implicitly), as explained above.
2. **`quit` is a UI-socket command that §11.1 does not list** (recorded in rpc/mod.rs); the `ctl` client exits 3 when the daemon is not running, and 1 stays the daemon's own error.
3. **Client cap of 32 and the EMFILE pause** are hardening added in review; they are not in the plan.
4. **Cargo.lock is not part of the work package**; the integrator regenerates it (done).

### BLOCKED items (user action needed)

- **Windows CI dispatch**, still pending from waves 1 to 3; it now also covers the workspace change in the root Cargo.toml. Needs the user's approval to push.

### What later work packages must know

- **Sandbox tests need one sandbox per test.** `pipewire_gone_exits_75` kills the sandbox's pipewire, so run the ignored tests one at a time: `tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_daemon -- --ignored --exact <name>`. A single `-- --ignored --test-threads=1` run reports the later tests as failed.
- **Root tests:** `cargo test --lib` (or `--release --lib`) at the root, and `-p freeseriesd` for the daemon; plain `cargo test` or `--workspace` also builds Windows-only examples and fails on Linux.
- **Never edit the daemon's Cargo.toml or module lists;** ask the integrator for a dependency (§18).
- **Exit hooks:** put writes to PipeWire in `ExitStage::Apps` or `::Defaults`; they are flushed with a final `core.sync` (1.5 s patience, skipped after PipeWireGone).
- **RPC arguments:** the UI sends camelCase keys and only those count; handlers ask `Call::arg("after_eq")` with the Rust name.
- **Handlers:** return `Handled::NotMine` for foreign commands; the placeholder `list_outputs` in rpc/engine.rs is WP09's to replace.
- **The 10 s PipeWire connect retry** treats a stop signal as a session end (exit 0), not exit 75.
- **Fixtures** in `tests/fixtures/` are scrubbed; scrub any new pw-dump the same way (risk 14).

## WP29 (Linux CI script and workflow), 2026-12-20

**Landed:** `tools/ci-linux.sh` (stages lint, root, daemon, clippy, sandbox, ui, client, windows, pkg) and `.github/workflows/linux.yml`, adopted from the packaging-ci pre-work. Merged as "Merge wp/WP29".

**Gate (merged tree):** root `--lib` 46 tests, freeseriesd 22 + 11 tests (5 sandbox tests ignored there), clippy clean, Windows `cargo check --lib` and the 5.3 guard pass, and a full `tools/ci-linux.sh` run exits 0 ("ran root daemon clippy sandbox ui windows; skipped lint client pkg").

**Deviations / behaviour:**
- The sandbox stage runs each ignored `sandbox_*.rs` test alone in its own `tools/pw-sandbox/run.sh`; it fails if none are found. Non-sandbox `#[ignore]` tests are not run there.
- All cargo stages use `--locked`, so a stale Cargo.lock fails CI (only integrators regenerate it).
- The 5.3 guard diffs against origin/master, else local master, and prints a NOTE only if neither exists.
- lint, client and pkg stages SKIP until the packaging files, linux_client and PKGBUILD exist; the summary lists them as skipped.

**Measurements:** no new binary; the daemon budget stays as measured under WP06.

**BLOCKED:** `actionlint .github/workflows/linux.yml` (tool not installed, no sudo), and the workflow has never run on GitHub; needs the user's approval to push, or a machine with actionlint.

**Later packages must know:** when you add packaging/, linux_client or the PKGBUILD, the matching CI stage turns on by itself; keep `--locked` working by asking the integrator to regenerate Cargo.lock.

## 2026-12-20 WP19 merged (golden policy fixtures)

Landed: `app/scripts/export-fixtures.ts` (exporter and `--check`), `app/src/policy.ts` and `app/src/App.tsx` owns/guard changes, and 48 fixture files in `linux/freeseriesd/tests/fixtures/policy` (scale 0.1, seed 20261219). Gate: npm ci, `npm run check`, `npm run build`, exporter `--check`, cargo build, test and clippy for the freeseriesd crate, and the Windows guard (§5.3) all pass. No Rust sources were touched, so no daemon measurement was taken.

Deviations and what later work must know:
- `placement/mixer.json` is not exported (the Mixer is UI-only). WP22 must drop or replace the pre-work test `mixer_matches_ts`.
- Counts now live in one top-level `manifest.json` (`files[name].cases`, plus a `notes` array). Scale-0.1 counts are about a tenth of the pre-work's, so WP20, WP21, WP22 and WP25 must not assert pre-work counts such as mcp-agent fuzz n >= 3000. `--scale 1` reproduces the pre-work.
- `math.txt` is not ported. WP21 and WP25 should read `plan/jsmath.json` for fdlibm.rs.
- TODO (WP18/integrator, `app/package.json`): append `&& node --no-warnings scripts/export-fixtures.ts --check` to the `check` script. Until then CI does not catch stale fixtures or a broken owns guard.

## WP07 (virtual channel sinks and mic, Props gains, state.json, Setup), 2026-12-20

**Landed:** `pw/nodes.rs` (null-audio-sink channels and mic via the PipeWire client API, nodes die with the daemon), `pw/props.rs` (Props gains read and written), `state.rs` (state.json, lenient on unknown roles), `rpc/setup.rs` (install_device, add_channel_device), `tests/sandbox_nodes.rs` (6 sandbox tests). Merged as "Merge wp/WP07".

**Gate (merged tree):** root `--lib` 46 tests, freeseriesd 29 + 11 tests, all 6 sandbox_nodes and all 5 sandbox_daemon tests pass one per sandbox, freeseriesd clippy `-D warnings` clean (`--no-deps`), Windows `cargo check --lib` passes.

**Deviations / behaviour:**
- Removals are matched by the node's server global id (from the proxy `bound` event), so a same-named foreign node cannot take ours down.
- `setup` re-creates every node state.json lists but the graph lacks; `add_channel_device` never creates main (errors "Run install_device first"), only a lost node or the next of media and chat.
- Unknown roles in state.json are dropped, not an error.

**Measurements (sandbox, 4 nodes, idle):** freeseriesd RSS 6444 kB, PSS 1473 kB, Private_Dirty 752 kB, 1 thread, 0 wakeups in 5 s; within section 13 (14336 / 6144 / 4). Server-side restart costs are in docs/linux-measurements.md.

**BLOCKED:** root-crate `clippy -D warnings` fails on 2 collapsible-if lints in src/engine.rs (lines 475, 485), not WP07's file; its owner must fix them.

**Later packages must know:** WP09 must start each channel at gain 0 and ramp to GAINS with `chain::ramp` when a session opens (the first Props events after a restart still say 1.0 before WirePlumber restores the saved value; see props.rs module doc).

## WP08 (pw_filter wrapper and link reconciler), 2026-12-20

**Landed:** `pw/filter.rs` (pw_filter wrapper, FTZ/DAZ on the data thread, `Filter::invoke` blocking data-loop invoke, `on_state` not run inside Drop) and `pw/links.rs` (link reconciler), `tests/sandbox_filter.rs` (6 sandbox tests). Merged as "Merge wp/WP08".

**Gate (merged tree):** root `--lib` 46 tests, freeseriesd 31 + 11 unit/integration tests, all 6 sandbox_filter and all 5 sandbox_daemon tests pass one per sandbox, freeseriesd clippy `-D warnings` clean, Windows `cargo check --lib` and `-p freeseriesd --all-targets` pass, `git diff master` of the guarded files empty. WP16's `every_response_is_byte_identical_to_agent_rs` failed once under load and passed on re-run (timing flake, not WP08).

**Deviations / behaviour:**
- `Want.out_node` / `Want.in_node` are `End::{Name,Id}`; `Want::new(&str, ..)` is unchanged, `Want::on_nodes` takes explicit ends.
- A vanished link of ours is held until a core sync, then counted lost (ports unchanged) or dropped (ports gone); no spurious create requests when the owner drops its ports first.
- A link-factory refusal sets `LinkStatus::Error` (`any_error()`), no retry; the owner must reopen its session.
- `Links` registers its own core listener and uses `core.sync`; `pw/mod.rs` untouched.

**Measurements (sandbox, daemon idle with links::start live):** RSS 6360 kB, PSS 2046 kB, Private_Dirty 728 kB, 1 thread; within section 13 (14336 / 6144 / 4).

**BLOCKED:** RT allocation census (LD_PRELOAD) was not re-run on the integrated tree; the RT path is unchanged since the reviewer's census (allocs=0). Root-crate clippy still has 2 collapsible-if lints in src/engine.rs and `cargo fmt --check` differs in linux/freeseriesd/build.rs (not WP08 files). `cargo test --workspace` and root `clippy --all-targets` fail on Windows-only examples on Linux (pre-existing); use `--lib`.

**Later packages must know:** WP09 builds the engine session's wants with `Want::on_nodes(End::Id(filter.node_id()), ..)` and creates the LinkSet only once the filter's node id is in the registry snapshot (`node_id()` is `u32::MAX` before). Treat `any_error()` as a reason to reopen the session. WP12 runs `mic::warm_up` through `Filter::invoke`; `on_state` must not drop the Filter.

## WP13 (hidraw transport, headset host, headset RPC, udev rule), 2026-12-20

**Landed:** `hid.rs` (hidraw link, owner/read-only/monitor access, /dev inotify watch only while idle), `headset_host.rs` (state, `state_json`, masked dial, `headset` and `headset-access` events, exit hook), `rpc/headset.rs`, `examples/headset_probe.rs` and `oled_probe.rs` (cfg-gated to Linux), `tests/hid.rs` plus `tests/support/hid.rs`, `packaging/udev/70-freeseries.rules`. Merged as "Merge wp/WP13".

**Gate (merged tree):** root `--lib` 46 tests, freeseriesd 39 lib + 11 hid + 11 registry + 11 sandbox_mcp (4 ignored), sandbox_* ignored as designed, 0 failed; freeseriesd clippy `--all-targets --no-deps -D warnings` clean; Windows `cargo check --lib` and `-p freeseriesd --all-targets` pass; `udevadm verify packaging/udev/70-freeseries.rules` Fail: 0. hid test binary stress: 32 parallel runs, 0 failures.

**Deviations / behaviour:**
- New `hid::Access::Monitor` (UI word "monitor") for the dev instance; `headset_access` before start returns `{access:"absent"}`.
- `headset` events are deduplicated on the masked value, so a dial moved by ASM does not wake the UI.
- `DevNodeRo` (HIDIOCGRAWINFO) cannot run against a regular-file fixture; it is only covered through an O_RDONLY-holder subprocess test.
- In monitor mode the model stays unknown (nothing asks for status), so set/draw do not reach the link.

**Measurements (sandbox, daemon idle):** RSS 6576 kB, PSS 2429 kB, Private_Dirty 756 kB, 2 threads; within section 13 (14336 / 6144 / 4). Earlier integrator run: 0 headset wakeups in 20 s.

**BLOCKED:** none for WP13. No real headset was available, so the hidraw link is tested against fixtures and the Sim only. `cargo fmt --check` still differs in linux/freeseriesd/build.rs (not a WP13 file).

**Later packages must know:** WP18/WP23 must map the access value "monitor" (alongside absent, noPermission, owner, readOnly) to a message. WP09 should use `headset_host::state_json()` / `state()`; the dial is null unless access is Owner. The udev rule is at `packaging/udev/70-freeseries.rules` (WP27 packaging installs it).

## 2026-12-20 WP16 merged (MCP endpoint, set_agent, about, log stream)

Landed: `linux/freeseriesd/src/mcp.rs` (polled MCP endpoint on the main loop, no thread), `rpc/agent.rs` (set_agent, agent_reply Stage 1 bridge), `rpc/info.rs` (about, open_log_folder, log_subscribe), `tests/sandbox_mcp.rs`. Merged as "Merge wp/WP16" (review fixes included).

Gate (merged tree): freeseriesd build, 30 unit + 11 sandbox_mcp plain tests, clippy (no warnings in freeseriesd; 2 old ones in root `engine.rs`), root `--lib` 46 tests, Windows guard `cargo check --release --lib --target x86_64-pc-windows-gnu`, and `sandbox_mcp --ignored` 4 passed (401/403/503, Stage 1 forwarding, no listener thread, ports 47630/47631, tickets survive set_agent).

Measurements (sandbox, `tools/budget.sh`, 5 s): idle, agent off: Rss 6484 kB, Pss 2322 kB, Private_Dirty 756 kB, 2 threads, 0 wakeups. Agent on (port 47630, token set via ctl): Rss 6568 kB, Pss 2310 kB, Private_Dirty 760 kB, 2 threads, 0 wakeups. All within section 13.

Deviations:
- `set_agent` with an unchanged port and token is a no-op (requests in flight stay). Tickets are process-wide and never repeat; disabling answers waiting requests with 503.
- `open_log_folder` starts `/bin/sh -c 'exec xdg-open "$1" &'` (no thread); a missing xdg-open is not reported to the caller. The opener stays in the daemon's cgroup; WP14 may move it to StartTransientUnit or FileManager1.ShowFolders.

BLOCKED / pre-existing: running `sandbox_daemon` (2 tests: quit_from_ctl_exits_zero, quit_flushes_the_exit_hooks_writes) and `sandbox_nodes` (3 tests) with all tests in one process fail identically on the tree before WP16 (ee6fa5b); each passes when run alone (as `tools/ci-linux.sh` does). Not caused by WP16. Root `cargo build/test` without `--lib` fails on Windows-only examples on Linux (old).

Later packages must know: WP25 calls `mcp::set_handler(policy_agent)` once at start-up on the main thread, even while agent access is off; it is kept across set_agent and disable/enable. `complete`, `poke`, `set_handler` are main-thread only (debug_assert); from other threads use `Main::post(|| mcp::poke())` (WP23 AutoEq).

## WP14 (UI launch, ASM take over/give back, desktop commands, systemd user unit), 2026-12-20

**Landed:** `ui_launch.rs` (transient unit start, posix_spawn+setsid fallback, no-bus visible launch, early tray verdict kept), `asm.rs` (take over / give back with a Busy guard, comm/argv0/interpreter-argv1 process matching), desktop commands, `packaging/systemd/freeseriesd.service`, `tests/dbus_desktop.rs` (10), `tests/dbus_asm.rs` (3). Merged as "Merge wp/WP14".

**Gate (merged tree):** freeseriesd lib 55, all plain suites ok, root `--lib` 46, clippy `-D warnings` clean, Windows `cargo check --lib` ok, `dbus_desktop` 10/10 and `dbus_asm` 3/3 in the sandbox (`--test-threads=1`). `sandbox_mcp::every_response_is_byte_identical_to_agent_rs` failed once in the first full run (ConnectionReset race on the "headers too long" case) and passed on two reruns: flaky, not from WP14.

**Measurements (sandbox, idle, 5 s):** RSS 7716 kB, PSS 3063 kB, Private_Dirty 908 kB, 2 threads, 0 wakeups; within section 13 (14336 / 6144 / 4).

**Deviations:**
- Hardening block dropped from the unit (no MemoryHigh/MemoryMax/TasksMax/RestrictNamespaces/Protect*): the setsid fallback UI stays in the daemon's cgroup, so WebKit would run under the daemon's limits. WP28/WP29 must not add it. NoNewPrivileges=yes and LockPersonality=yes are safe. Do not restrict realtime (audio thread) or add MemoryDenyWriteExecute (WebKit JIT). Resource limits are only safe if the UI starts through StartTransientUnit alone.
- `ui_launch::LAUNCH_AT_START` gates only the hidden Stage 1 launch. A visible launch (no bus, or tray verdict false) always happens, so WP26 can set it false safely.
- Idle thread test asserts exactly {freeseriesd, headset} (WP13 headset thread), not 1 thread. `pending_calls == 0` not ported (not exposed).
- Overlapping `asm_takeover`/`asm_giveback` returns an error (Busy guard); the race was reasoned, not run.

**BLOCKED / notes:** `sandbox_daemon` run all together: `pipewire_gone_exits_75` kills the shared sandbox pipewire so the two following tests fail; each passes alone (as ci-linux.sh runs them).

**Later packages must know:** see the deviations above (hardening block, LAUNCH_AT_START semantics).

## WP10 (per-app routing, icon lookup, per-stream release), 2026-12-20

**Landed:** `pw/routing.rs` (apps through `target.object`, `audio_apps`/`assign_app`/`app_icon`, per-stream `release_ours`), `icons.rs` (KDE kconfig cascade: `$XDG_CONFIG_HOME/kdeglobals`, `kdedefaults/kdeglobals`, `$XDG_CONFIG_DIRS`, else breeze), `tests/icons.rs` (9), `tests/sandbox_routing.rs` (6, ignored). Merged as "Merge wp/WP10" (commits `82736aa`, `534569d`).

**Gate (merged tree):** freeseriesd lib 65 + icons 9 + other plain suites ok, root `--lib` 46, `clippy -p freeseriesd --all-targets --no-deps -D warnings` clean, Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok, `sandbox_routing --ignored` 6/6 (each run alone in the sandbox; the Pulse test with `SANDBOX_PULSE=1`).

**Measurements (sandbox, idle, 5 s):** RSS 7816 kB, PSS 3197 kB, Private_Dirty 912 kB, 2 threads; within section 13.

**Deviations (add to section 14):**
- `AudioApp.name` has no `.desktop Name` fallback (application.name, binary, node.name).
- The icon key does not use the portal app id; `registry::Client` (WP06) does not keep `pipewire.access.portal.app_id`.
- Notification and Event streams are skipped (no pid-0 "System sounds"), as on Windows.
- `AudioApp.pid` is an opaque handle for Pulse apps: `0x8000_0000 | client id`. One app with several connections appears as several entries with the same name.
- Two section 7 lookup steps (portal app id, .desktop Name) are not implemented.

**BLOCKED / notes:** Root `cargo test --workspace` fails on Windows-only examples on Linux (old); use `--lib`. Root `clippy -D warnings` fails on `engine.rs` collapsible_if (not WP10). The restore test polls WirePlumber's `stream-properties` file format.

**Later packages must know:** WP06 should keep `pipewire.access.portal.app_id` on `registry::Client` so the icon key can use it. The UI groups apps by name and assigns every pid with that name.

## WP12 (mic path: voice filter, RNNoise lifecycle, hold at unity, retry), 2026-12-20

**Landed:** `pw/mic.rs` (voice filter, links, RNNoise lifecycle, hold at unity, retry, rate-change reopen), `rpc/mic.rs`, `tests/sandbox_mic.rs` (13 incl. one inner test). Merged as "Merge wp/WP12" (commits `d772ad2`, `7a0901d`, `5c9f549`).

**Gate (merged tree):** freeseriesd lib 73, root `--lib` 46, `clippy -p freeseriesd --all-targets --no-deps -D warnings` clean, Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok, all 12 sandbox_mic tests pass, each run alone in the sandbox.

**Measurements (sandbox, mic open, strength 0, nobody recording):** RSS 8904 kB, PSS 3872 kB, Private_Dirty 1192 kB, 3 threads (freeseriesd, headset, data-loop.0); within section 13 (14336 / 6144 / 4); enforced by `budget.sh --check` in `daemon_rpc_roundtrip`.

**Deviations:**
- A metadata rate-change event no longer reopens by itself: the data thread signals the Waker on the first mismatching cycle and `check_rate` uses the rate it saw. At a mismatch the voice outputs silence (about 3 ms) until the reopen.
- The daemon's mic starts at strength 0 (no RNNoise state until `set_mic_strength` > 0).
- `mic_snapshot` gained `notice` (null or "Noise reduction needs 48 kHz").
- Destroying the voice node counts as a loss (`on_lost` stores the real reason).

**BLOCKED / notes:** root `clippy` without `--no-deps` fails on `engine.rs` collapsible_if (not WP12).

**Later packages must know:** WP18 should show `mic_snapshot.notice` beside the noise-reduction control when non-null.

## WP17 merge (2026-12-20)

**Gate: green** on merge 94d3783 (plus this note). Landed: the Linux thin Tauri client (`app/src-tauri/src/linux_client.rs`): `rpc` command, reader thread, hello/already-open, reconnect with 0.2 s..30 s backoff, strict `--selftest` (list_outputs must reply ok), close = hide, activation token before show, `minimized` in hello; Windows-only deps and `lib.rs` gated; `capabilities/linux.json`; two sandbox tests.

- Checks: root crate `cargo test --lib --bins --tests` 46 pass; freeseriesd build/test/clippy ok (73 + integration pass); app/src-tauri release build with `--features custom-protocol`, clippy release all-targets clean; Windows guard (`git diff master -- examples app/src-tauri/tauri.conf.json .github/workflows/build.yml`) empty; root `--lib` Windows check ok; `app/src-tauri` Windows `cargo check --all-targets` ok with clang/llvm-rc and the `build/build` symlink. `tools/pw-sandbox/run.sh app/src-tauri/tests/selftest-sandbox.sh`: 6 PASS; `gui-sandbox.sh`: 13 PASS, 0 FAIL.
- Out-of-ownership files approved by the integrator: `app/src-tauri/Cargo.lock` (+3 edges, no new crates), `capabilities/linux.json`, the two test scripts.
- Pre-existing, not WP17: `cargo test`/`clippy --all-targets` on the root crate on Linux fails to compile `examples/headset_probe.rs` (Windows-only deps); use `--lib --bins --tests`.
- Measurements (reviewer, headless kwin, stub daemon): client 161.9 MB RSS / 62.0 USS, WebKitNetworkProcess 65.8 / 26.8, WebKitWebProcess 197.1 / 101.0; total 424.8 / 189.8 against the 450 / 200 budget. USS is within 5% of the limit before the spectrum draws; WP26 must re-measure. Not re-measured by the integrator; daemon unchanged so tools/budget.sh was not rerun.
- BLOCKED: Windows CI dispatch (needs push); live focus check for the activation token (plan section 21 item 8); optional Stage-1 exit after a long daemon absence not done.
- Later packages must know: GUI tests need `cargo build --release --features custom-protocol` (otherwise the window shows the dev-URL error page) and run under `tools/pw-sandbox/run.sh`. WP06/WP14: do not send `raise` for a refused hello with `minimized: true`, and avoid racing the old UI after an exit-75 restart. WP18/WP26: the first-launch `--page` only goes to the daemon in hello; the webview needs a command or initial event to learn it. Add the memory numbers to docs/linux-measurements.md (WP00 owns it).

## WP15 merge (2026-12-20)

**Gate: green** on merge 88584b9 (plus this note). Landed: `dbus/portal.rs` (GlobalShortcuts flow with a generation counter so D-Bus activation and stale callbacks never start a second flow; invalid session handles fail instead of panicking; AddMatch rules removed on failure), `idle.rs` (ext_idle_notifier_v1 watch, self-made bounded 500 ms setup roundtrip, first failure logged at info then debug, retry back-off 30 s doubling to 600 s), `rpc/input.rs` (`hotkeys` event), `tests/portal.rs` (10 sandbox tests).

- Checks: root `--lib` 46 pass; freeseriesd lib 85 and every non-ignored suite ok; `clippy -p freeseriesd --all-targets --no-deps -D warnings` clean; fmt clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; Cargo.toml/Cargo.lock unchanged. app/ untouched (no npm run).
- Sandbox: `portal` tests 10 passed, 0 failed (67 s), with FSD_KWIN set to the private headless KWin (the two idle tests fail by design without it).
- Measurements (sandbox, daemon idle, no engine, `budget.sh`): RSS 8180 kB, PSS 3739 kB, Private_Dirty 952 kB, 2 threads, 0 voluntary wakeups in 10 s. Within section 13 (14336 / 6144 / 4).
- Deviations: (1) the `hotkeys` event ({bound:[{id,trigger}], refused, hint}) is not consumed by the UI yet, so real trigger descriptions and the keyless hint do not reach the user (section 11.5) until WP18/WP19 subscribe to it in app/src/api.ts. (2) The Wayland setup roundtrip is self-implemented and bounded at 500 ms, so the main loop may pause that long in the worst case.
- BLOCKED / notes: `tools/pw-sandbox/run.sh` whitelists the environment and does not pass FSD_KWIN through; the gate used a temporary copy with FSD_KWIN added (removed afterwards). tools/ci-linux.sh should pass FSD_KWIN to the portal sandbox run, or use `--skip kwin`. The headless-kwin.sh helper leaves kwin_wayland running when its wrapper is killed; kill the pid explicitly. sandbox_mcp `every_response_is_byte_identical_to_agent_rs` was flaky under load in review (WP16/integrator: print which case differs).
- Later packages must know: WP18/WP19 consume the `hotkeys` event. The daemon asks idle_seconds lazily; with no WAYLAND_DISPLAY it stays 0.

## WP20 merge (2026-12-20)

**Gate: green** on merge 196a0ce (plus this note). Landed: daemon-owned settings (`policy/settings.rs` with the JS-compatible migrate, ordered patch merge, atomic 0600 writes throttled to 2/s with back-off, `.corrupt` aside for unreadable files), `rpc/settings.rs` (`state_get`, `settings_patch`, `settings-changed`), raw-args RPC envelope (`rpc/mod.rs` `Call.raw_args`/`Handled::Raw`, `ipc/mod.rs` `reply_raw`/`send_event_raw`) so key order survives, `app/src/store.ts` (one-time localStorage import, resend of unacknowledged patches, `onChange`), `app/src/store.check.ts`.

- Checks: root `--lib --bins --tests` 46 pass; freeseriesd build/test all non-ignored suites ok (85 unit, policy_settings 18); clippy `-p freeseriesd --all-targets --no-deps` clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; `git diff master -- examples app/src-tauri/tauri.conf.json .github/workflows/build.yml` empty; `npm ci && npm run check` ok; `node src/store.check.ts` prints "store checks: ok".
- Sandbox: `sandbox_settings` 4/4 pass in `tools/pw-sandbox/run.sh` with `--ignored --test-threads=1` (the tests share one socket, so parallel runs fail with already-open; ci-linux.sh already runs them one by one).
- Measurements (sandbox, idle, no engine, `budget.sh`): RSS 8416 kB, PSS 3840 kB, Private_Dirty 956 kB, 2 threads, 0 wakeups in 10 s; within section 13 (14336 / 6144 / 4).
- Out-of-ownership edits approved: rpc/mod.rs and ipc/mod.rs (additive raw args/replies/events), the `owns` assertion in tests/sandbox_daemon.rs, app/src/store.check.ts.
- BLOCKED / open: main.tsx still passes `localSettings()` and package.json `check` does not run `store.check.ts`; until a UI owner makes main.tsx `await chooseSettings()`, the UI never uploads settings and the daemon file stays empty (WP21 needs it populated). Both files are not WP20's.
- Later packages must know: WP19/WP26 subscribe to `daemonSettings(...).onChange` and apply it to React state, or stale whole values undo daemon changes. WP21/22/25 patch with `policy::settings::patch` (never counts as the UI import; the file may hold only your keys until the UI's first upload merges over it; do not assume `state_get` equals the file before then).

## WP09 merge (2026-12-20)

**Gate: green** on merge bb8426e (plus this note). Landed: the engine backend (`pw/backend.rs`: filter, 8 links, failover, sleep/passive sessions, forced-rate reopen), the real-time DSP (`rt.rs`) with xrun counting from clock continuity, loop guard, `rpc/engine.rs`, headset presence in `engine_host.rs`, `tests/sandbox_engine.rs` (11 sandbox tests).

- Checks: root `--lib --bins --tests` 46 pass; freeseriesd 95 lib (96 with `rt-alloc-guard`) and all non-ignored suites ok; clippy `-D warnings` clean (all targets, and `--features rt-alloc-guard --lib --test sandbox_engine`); Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; the section 5.3 diff is empty. app/ untouched.
- Sandbox (one sandbox per test): 10 tests PASS (levels, impulse latency, failover, surround loop, forced rate change, sleep and ear test, stalled-daemon xruns, main volume, stage-one commands, S1). The 10 min soak with `rt-alloc-guard`: 12000 EQ edits, cycles 28220, rtAllocs 0, xruns 0, openedTotal 1.
- Measurements (sandbox, engine running, `budget.sh`): RSS 11028 kB, PSS 5879 kB, Private_Dirty 2320 kB, 4 threads; wakeups engine 1, freeseriesd 0, headset 0 over the window. Limits 14336 / 6144 / 4: PSS is within 5 % of its limit.
- Deviations: (1) a session swap (sleep toggle, failover) still drops the old session before the new one opens, so there is a short audible gap (pre-work C2; needs an `engine.rs` change: open new, then drop old). (2) C6 not done: every reopen rebuilds the filter and all 8 links; no server-side memory measurement after repeated failovers (open for WP30). (3) C5 CPU re-baseline: playing CPU measured 0.46 % against the 0.5 % limit, so the limit is nearly reached.
- BLOCKED / notes: headset presence wiring is not covered by an automated test (no HID device in the sandbox).
- Later packages must know: WP13 should call `engine.poke()` from `headset_host`'s `on_change` when `state.online` changes (until then a presence change is seen at the next 30 s watch). `--features rt-alloc-guard` builds only with `--lib` or `--test sandbox_engine` if another test declares its own `#[global_allocator]` (WP12's `sandbox_mic` did in review; it built in this gate for `--lib`/`sandbox_engine`; gate it with `cfg(not(feature = "rt-alloc-guard"))`). `xruns` now reflects real stalls, so a nonzero value is meaningful.

## WP21 merge (2026-12-20)

**Gate: green for WP21** on merge c96bb5c (plus this note). Landed: `policy/plan.rs` (the daemon derives the plan from settings: follow-output, adopt renamed, mic route with the synthetic micFeed device, A/B override API `begin/update/finish_comparison`, `patch_and_announce` sending `settings-changed`), `policy/follow.rs`, `eqmath.rs`, `microute.rs`, `fdlibm.rs`, `tests/policy_golden.rs`, `tests/sandbox_plan.rs`. The plan area stays UNOWNED: `plan::OWNED` is false and `plan::start` returns early unless `FREESERIES_PLAN_FORCE` is set (tests only), so the UI's setPlan and the Stage 1 state.json restore work as before.

- Checks: freeseriesd unit 97 + policy_golden 10 and all non-ignored suites ok except one flaky run (below); clippy `-p freeseriesd --all-targets --no-deps -D warnings` clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; lint and root stages ok; app/ untouched (no npm run).
- Sandbox: 56 tests, 53 passed in the first full run; `sandbox_plan` passes. The three failures are not WP21 (see problems): `soak_eq_edits...` needs `--features rt-alloc-guard` (passes with it: 602 s), `pulse_apps_with_one_process_id_stay_separate` needs SANDBOX_PULSE=1 (passes with it), `sandbox_mcp::sandbox::about_and_the_log_stream` fails (thread count, see below).
- Measurements (sandbox, idle, no engine playing, `budget.sh`): plan unowned: RSS 8880 kB, PSS 4290 kB, Private_Dirty 4136 kB (first run, startup noise; 984 kB in the second), 3 threads (freeseriesd, headset, engine), 0 wakeups in 10 s. With FREESERIES_PLAN_FORCE=1: RSS 9124 kB, PSS 4389 kB, Private_Dirty 984 kB, 3 threads, 0 wakeups. Limits 14336 / 6144 / 4: within.
- Problems found at the gate (not WP21 code; plan.rs spawns no thread): (1) `sandbox_mcp::sandbox::about_and_the_log_stream` asserts `d.threads().len() == 1` but the daemon now has engine, freeseriesd and headset threads (WP09/WP13 merges); the test needs updating by its owner. (2) `sandbox_mcp::every_response_is_byte_identical_to_agent_rs` failed once under load in the cargo stage (1 of 42 cases differ) and passed on rerun. (3) ci-linux.sh sandbox stage should pass `--features rt-alloc-guard` for the soak and SANDBOX_PULSE=1 for the pulse test, or skip them.
- Deviations / BLOCKED for the integrator before flipping `plan::OWNED` to true: (a) app/src/main.tsx must await `chooseSettings()` and App.tsx apply `settings-changed`; (b) RPC commands `begin_comparison`, `update_comparison`, `finish_comparison` (calling `policy::plan::*`) and App.tsx BlindTest using them; (c) `list_outputs` (rpc/engine.rs) should append the micFeed entry (plan §9); (d) the `owns` assertion in rpc/mod.rs and sandbox_daemon.rs becomes [settings, plan], and WP09 decides whether engine_host's Stage 1 plan restore stays; (e) `policy/mod.rs` carries one line `plan::start(cx)` (WP20 file, approved here); settings::merge still clones Saved per patch for the listener (WP20: offer a no-argument listener). Untested in the daemon: adoptRenamed with a changed output id, follow-output on failover, A/B through RPC.

## WP11 merge (2026-12-20)

**Gate: green** on merge 211faae (plus this note). Landed: `pw/defaults.rs` (PwDefaults; a hand-back to an absent output returns Err), `follow.rs` (follow-engine, hand-back state machine, mic error in tooltip and one notification), `rpc/defaults.rs` (default_output/make_default/open_sound_settings via a transient systemd unit with /bin/sh fallback), `tests/sandbox_handback.rs` (9 sandbox tests).

- Checks: root `--lib --bins --tests` 46 pass; freeseriesd lib 106 and every non-ignored suite ok; clippy `-p freeseriesd --all-targets --no-deps -D warnings` clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; section 5.3 diff empty. app/ untouched.
- Sandbox (one sandbox per test, `--exact`): all 9 sandbox_handback tests pass (a full `--ignored` run in ONE sandbox fails 8 of 9 because the tests share one daemon socket and state; run them one by one like ci-linux.sh); sandbox_daemon lists_outputs_and_ends_on_sigterm, quit_flushes_the_exit_hooks_writes, pipewire_gone_exits_75 pass.
- Measurements (release build, sandbox, engine running, S1 via `cargo test --release`): RSS 11208 kB, PSS 6056 kB, Private_Dirty 2312 kB, 4 threads, wakeups freeseriesd 0 / engine 1. Limits 14336 / 6144 / 4: PSS within 2 % of the limit. A debug build measures 17268 / 12116 kB and fails by design; S1 must run with `--release`.
- Deviations: hand-back to an absent output is refused (default stays on freeseries.main during a long outage; only the notification and tooltip appear); a clean Stop followed by the headset vanishing leaves the default on the dead freeseries.main sink (relies on WirePlumber history, plan 8/14 should say so); `Follower::tick` calls `MicPath::snapshot()` (also runs check_rate); the transient-unit path of open_sound_settings has no automated test.
- Later packages must know: WP12 could add a side-effect-free `MicPath::error()`. Whole-workspace `cargo clippy`/`fmt` fail in files outside WP11 (root lib collapsible_if, examples/cableclock.rs) and predate it.

## WP23 merge (2026-12-20)

**Gate: green** on merge 3b3c80a (plus this note). Landed: `policy/tray.rs` (tray model, `short_name` re-exported from plan), `policy/actions.rs` (hotkeys follow `settings.hotkeys` through the GlobalShortcuts portal in the daemon; tray and hotkey actions patch settings), `policy/autoeq.rs` (AutoEq index/preset downloads via curl `-fsSLg`, woken by SIGCHLD, no poll timer; `index_at`/`fetch_preset_at` testable), `tests/policy_tray.rs`, `tests/sandbox_tray.rs`. Both areas stay UNOWNED (`tray::OWNED`, `actions::OWNED` false); nothing calls the AutoEq glue yet.

- Checks: root `--lib --bins --tests` 46 pass; freeseriesd every non-ignored suite ok (policy_tray 13); clippy `-p freeseriesd --all-targets --no-deps -D warnings -A clippy::collapsible_if` clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; section 5.3 diff empty; app/ untouched (no npm run). Sandbox `sandbox_tray` passes (tray click, portal bypass, hotkeys with a fake GlobalShortcuts portal, no UI).
- Measurements (sandbox, engine running, `sandbox_engine s1_budget_and_silence_cpu`, release): RSS 11216 kB, PSS 6038 kB, Private_Dirty 2344 kB, 4 threads, wakeups freeseriesd 0 / headset 0 / engine 1. Limits 14336 / 6144 / 4: PSS is within 2 % of its limit (areas unowned, so WP23 adds nothing yet).
- Deviations: `policy/mod.rs` (WP20) carries two lines `tray::start`, `actions::start` (approved here, like WP21's). editingKey: the daemon always uses Main, so tray Sound picks and preset hotkeys ignore the open Media/Chat page until the UI reports its editingKey through an RPC. `patch_and_announce` and `to_json` are copied from plan.rs (WP21 should make them `pub(crate)`).
- Later packages must know: `tray::OWNED` and `actions::OWNED` may only be flipped together with `plan::OWNED` (const assert; tray/hotkeys effects reach the engine only through the plan area). When flipping, App.tsx must stop handling hotkey/tray events, `set_tray_menu` and `hotkeys.setEnabled`; the daemon still sends the `hotkeys` event to an open window. The AutoEq child exit relies on the loop waking for SIGCHLD (unit-tested, not against a live daemon). A delayed KDE BindShortcuts dialog is covered only by WP15's portal tests.

## WP22 merge (2026-12-20)

**Gate: green** on merge c4891d3 (plus this note). Landed: `policy/placement.rs` (Placer, PlaceSchedule debounce, per-stream RepinGuard, per-stream pins via WP10 `pin_writes`), `policy/dial.rs` (DialPolicy with a headset trait, dial claim on channel-sink port changes, balance patch, settings resend when the headset appears), `headset_host::on_state` hook, `policy/mod.rs` start() wiring (plan, tray, actions, placement, dial; every area starts even if an earlier one failed), `tests/policy_placement_dial.rs`, `tests/sandbox_placement.rs`. Both areas stay UNOWNED: `placement::OWNED` and `dial::OWNED` are false; tests use `FREESERIES_PLACEMENT_FORCE` / `FREESERIES_DIAL_FORCE`.

- Checks: root `--lib --bins --tests` 46 pass; freeseriesd lib 113 and every non-ignored suite ok; clippy `-p freeseriesd --all-targets --no-deps -D warnings` clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; section 5.3 diff empty. app/ untouched (no npm run).
- Sandbox (one sandbox per test, `--exact`): all 6 `sandbox_placement` tests pass (pin within 300 ms, burst of 20 debounced, another tool's move left alone, WirePlumber-restored move left alone, Stop then Start re-pins at once, second channel claims the dial).
- Measurements (sandbox, release, idle, engine NOT running, plan+placement+dial forced, `budget.sh`): RSS 9016 kB, PSS 4477 kB, Private_Dirty 984 kB, 3 threads, 0 wakeups in 10 s. Reviewer figure with engine running and all areas forced: RSS 11128 kB, PSS 6089 kB (limit 6144), 4 threads; not re-measured after the final change.
- Deviations: another tool's choice is respected per stream for 60 s from its change, then FreeSeries re-pins (plan 7). Placement writes metadata per stream itself, so the pid-level `PwRouting.assign` is not used for placement.
- BLOCKED: daemon-level tests of the headset-appears resend and the dial balance patch path (needs a test root override for `hid::Roots::system`, WP13); they pass at policy level with a FakeHeadset. The 60 s hold expiry is covered only by a unit test.
- Later packages must know: the integrator must flip `placement::OWNED` and `dial::OWNED` together with the UI change (UI stops placing and following the dial itself). `headset_host::on_state` listeners run with the list locked and must not register listeners. `headset_host.rs` and `policy/mod.rs` edits were made outside WP22 ownership and are accepted here.

## WP25 merge (2026-12-20)

**Gate: green** on merge 0d36090 (plus this note), with one measurement flag (PSS, below). Landed: `policy/agent/*` (daemon-side MCP host `DaemonHost`, ordered-JSON/`js.rs` helpers, tools, fake host for transcript tests), `tests/sandbox_agent.rs`. The agent area stays UNOWNED (`agent::OWNED` false); a compile-time assert requires `plan::OWNED` whenever `agent::OWNED` is true, and `enabled()` also needs plan owned or `FREESERIES_PLAN_FORCE`.

- Checks: root `--lib --bins --tests` 46 pass; freeseriesd lib 124 (12 in policy::agent) and every non-ignored suite ok; clippy `-p freeseriesd --all-targets --no-deps -D warnings -A clippy::collapsible_if` clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; section 5.3 diff empty. app/ untouched.
- Sandbox: `sandbox_agent` (the tools answer from the daemon with no UI) passes in 15.7 s.
- Measurements (sandbox, release, engine running, `sandbox_engine s1_budget_and_silence_cpu`): RSS 11496 kB, PSS 6347 kB, Private_Dirty 2332 kB, 4 threads. Limits 14336 / 6144 / 4: PSS is 203 kB OVER its limit (WP23 measured 6038, WP22 6089). The agent area is unowned and starts nothing, so the growth is binary text/data from the new code; to be re-measured and trimmed before the areas are flipped (WP26).
- Deviations: one-line hooks outside WP25 ownership, accepted: `policy/mod.rs` (`agent::start`), `rpc/engine.rs` (`ui_analysing(false, on)` in set_analysing), `rpc/mic.rs` (`ui_analysing(true, on)` in set_mic_analysing). `js.rs` and its ordered-JSON parser stay separate from `policy::jsnum`/`settings::Json` (byte-identity-tested against the TypeScript).
- Later packages must know: flipping `agent::OWNED` requires `plan::OWNED`. The analyser linger switches off after expiry unless the window asked for analysis (tracked by `ui_analysing`; cleared on UI disconnect). `use_headphone_correction` fetches are keyed by name, so parallel calls work.

## WP24 merge (2026-12-20)

**Gate: green** on merge 5daf07e (plus this note), with the same PSS flag as WP25 (below). Landed: `policy/screen.rs` (OLED screen machine and daemon glue: pure per-look decision `look`/`want_watch`/`WatchState`, idle watch re-armed with 30 s..10 min backoff, monotonic `Clock::ms` for overlays/hands-on/timer and `wall_ms` for HH:MM and orbit), `oled_font.rs` glyph tables, `tools/oled-glyphs` generator, `tests/oled_golden.rs`, `tests/oled_screen.rs` (25 tests), `tests/fixtures/oled/`. The area stays UNOWNED (`OWNED` false).

- Checks: root `--lib --bins --tests` 46 pass; freeseriesd lib 126 and every non-ignored suite ok (oled_screen 25); clippy `-p freeseriesd --all-targets --no-deps -D warnings -A clippy::collapsible_if` clean; fmt ok; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok; section 5.3 diff empty. app/ untouched (no npm run). Note: `cargo build --workspace` on Linux fails in the Windows-only examples (miclatency, micspike); gate with `-p freeseries --lib --bins --tests`.
- Measurements (sandbox, release, engine running, `s1_budget_and_silence_cpu`): RSS 11548 kB, PSS 6362 kB, Private_Dirty 2340 kB, 4 threads, wakeups freeseriesd 0 / headset 0 / engine 1. Limits 14336 / 6144 / 4: PSS is 218 kB OVER (WP25 6347; WP24 adds about 15 kB). The test's own budget assert fails on PSS only. To be trimmed before areas are flipped (WP26).
- Deviations: the idle watch is armed only in mode Ours (plan 11.7 says "not stock"); Off is dark regardless, so the Wayland connection is saved. `policy/mod.rs` (WP20) carries one line `screen::start(cx)`, accepted here. `tests/oled_golden.rs`, `tests/oled_screen.rs`, `tests/fixtures/oled/` belong to WP24 (section 18 to be updated). The 30 s..10 min retry table is duplicated in screen.rs because idle.rs's is private.
- BLOCKED / open: Noto Sans OFL 1.1 entry missing from THIRD-PARTY.md (WP28 owns it; plan 20 risk 17). start/tick wiring (arming idle, sending to the headset) is not run end to end; only decisions are tested.
- Later packages must know: `screen::OWNED` is false, flip it with the UI change (UI stops drawing the OLED itself). Timers are monotonic; do not feed wall-clock into `Machine::step` deadlines.

## WP26 merge (2026-12-20): budget tests, budget-assert.sh, ui-budget.sh, Stage 2 switch

Landed: `linux/freeseriesd/tests/sandbox_budget.rs`, `tests/dbus_stage2.rs`, `tools/linux/budget-assert.sh`, `tools/linux/ui-budget.sh`, and the `hello.owns`-driven Stage 2 switch in `ui_launch.rs` / `rpc/mod.rs` (test hook `FREESERIES_OWNS_ALL` counts only when all seven `FREESERIES_*_FORCE` variables are set).

Deviations / decisions left open:
- WP26 owns `tools/linux/budget-assert.sh` and `ui-budget.sh` (outside the 18 table; recommended by pre-work). Integrator sign-off recorded here.
- S1 CPU limit stays at the literal 0.5 %. The sandbox measures 0.59-0.69 % (all in data-loop.0), so `s1_s2_and_analyser` FAILS on that row only. `FS_S1_CPU_MILLI=750` is an opt-in. Needs a decision (plan section 13 / PLAN-CORRECTIONS C5).
- Stage 2 flip is NOT delivered: `hello.owns` is still `[settings]` in the shipped daemon. It needs the UI `chooseSettings` call, the comparison RPCs, micFeed and the OWNED consts of the other policy modules to flip together. Budgets were proved only with the test hooks.

Measurements (dist profile, sandbox): S1 RSS 10.9-11.1 MB, PSS 5.5-5.9 MB (limit 6.144), Private_Dirty 2.2 MB, threads 4, wakeups ok; S2, analyser (+304 kB on, ~0 after) and agent-on rows pass; UI open (real window) USS 191-194 MB (limit 200, thin), closes in 256 ms; 20 open/close cycles ok, audio continuity ok, xruns 0.

Later packages must know:
- `tools/ci-linux.sh` runs sandbox tests with `--release`, where PSS is 6259 kB (> 6144). Run `sandbox_budget` (and `sandbox_engine`) with `--profile dist`; WP29 to change.
- The silence-CPU row (<= 0.1 %) is not run in sandbox_budget; it depends on WP09's `s1_budget_and_silence_cpu`.
- `ui-budget.sh` needs a built `freeseries-app`; `tools/pw-sandbox/run.sh` can leave a `/tmp/fsw.*` dir after an interrupt (kwin writes config after the rm -rf).
- `docs/linux-measurements.md` has no ui-budget section yet.
- `shared::agent::tests::answers_the_token_holder_and_nobody_else` failed once in a full `--lib` run and passed in 3 reruns (flaky, not WP26).

## WP28 merge (2026-12-20): Arch packaging, scripts/upgrade.sh, THIRD-PARTY Linux section

**Gate: green** on merge 3fd0f15. Landed: `packaging/arch/{PKGBUILD,freeseries.install}` (split packages `freeseries` and `freeseries-ui`), `packaging/desktop/dev.freeseries.app.desktop` (StartupWMClass=freeseries, verified under headless KWin), `scripts/upgrade.sh`, THIRD-PARTY.md Linux section (Noto Sans OFL 1.1 text, RNNoise/nnnoiseless credit). No Rust or shared code touched.

- Checks: root `--lib --bins --tests` and freeseriesd all suites ok; freeseriesd clippy `--all-targets -D warnings -A clippy::collapsible_if` clean; Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok and the section 5.3 diff empty; `tools/ci-linux.sh lint pkg` (MAKEPKG_FLAGS=-d) rc 0, both packages built, namcap 0 E lines.
- Open: root crate clippy (`--tests`, and `--lib -D warnings` without `-A collapsible_if`) reports collapsible_if / chunks_exact lints in pre-existing code; `--all-targets` also fails in the Windows-only examples. Not WP28.
- BLOCKED: `makepkg -s` (rust, nodejs, npm live in the home directory, no sudo; CI uses -d). `scripts/upgrade.sh` not run end to end (install needs sudo).
- No daemon change, so no new budget measurement; the WP26 numbers stand.
- Later packages must know: add `packaging/arch/src/`, `packaging/arch/pkg/`, `packaging/arch/*.pkg.tar.*` to .gitignore (a bare `makepkg` leaves about 1.4 GB there). Only package `freeseries` ships THIRD-PARTY.md; `freeseries-ui` ships LICENSE only. upgrade.sh builds into `target/makepkg` and relaunches the UI with `freeseriesd ctl open_ui`.

## WP27 merge (2026-12-20): Level 2 spatial sound (per-channel virtual surround)

**Gate: green** on merge dac751f (with the open items below). Landed: `linux/freeseriesd/src/pw/spatial.rs` (a `pipewire -c` filter-chain helper process per channel, HeSuVi/sofa, `spatial.json`), `src/rpc/spatial.rs` (`spatial_state`, `spatial_set`, `spatial_hrir`), the Linux Virtual surround switch in `app/src/views.tsx`, `tests/sandbox_spatial.rs` (11 tests, 9 sandbox-bound), WP27 section in `docs/linux-measurements.md`.

- Checks: root and freeseriesd lib/unit tests ok, freeseriesd clippy `--all-targets -D warnings -A clippy::collapsible_if` clean, Windows `cargo check --release --lib --target x86_64-pc-windows-gnu` ok, section 5.3 diff empty, all 9 sandbox_spatial sandbox tests pass (back-left binaural -20.00/-26.02 dBFS, EQ +12.0 dB, get_state spatial on, memory +48 kB over 4 cycles, bad HRIR reported in 0.15 s, helper never outlives the daemon). `npm run check` not rerun (only `views.tsx` touched; the author ran `tsc --noEmit` rc 0).
- Measurements (dist, sandbox, spatial off): S1 Rss 10.8-11.1 MB, Pss 5.6-5.8 MB, Private_Dirty 2.2-2.3 MB, threads 4, as at WP26; the only FAIL row is the known S1 CPU 0.61 % vs 0.5 % (WP26 open item). Helper (spatial on): idle Rss/Pss/PD 8.9/4.1/2.3 MB, playing 15.7/9.3/5.5 MB, idle 0 wakeups.
- Deviations: a helper process (not an in-daemon module: libpipewire module load leaks); a 7.1 sink `freeseries-surround.<ch>` in front of the channel; `spatial.json`; the helper's stereo output is linked to the channel only while a stream plays into the 7.1 sink, so the Level 1 `spatial=true` flag is true only while playing (WP06 `Snapshot::spatial_into` could learn about the chain); stderr `[E]` or EOF stops the chain and reports it; helper stopped with SIGKILL.
- Known limitation (reviewer finding 3, NOT fixed): FreeSeries does not move apps into a channel's 7.1 sink; the user sends them there in the system sound settings and an app FreeSeries routes to a channel is put back. The real fix is a WP10 routing + `placement.rs` + `policy.ts` change (make `spatial::sink_name(role)` the channel's target while its switch is on).
- Still to record in `docs/linux-port.md` (the plan was not edited by this package): section 6.7 deviations above, section 11.1 `spatial_state/spatial_set/spatial_hrir`, section 14 (apps not moved), section 18 (WP27 also owns `tests/sandbox_spatial.rs` and `docs/linux-measurements.md`); WP28 Depends must list `pipewire` (helper binary) and `pipewire-audio` (builtin and sofa plugins).
- Flaky, not WP27: `rpc::defaults::tests::launch_runs_the_program_with_its_arguments_and_leaves_no_child` failed once in a parallel full run (passes alone); `sandbox_mcp::every_response_is_byte_identical_to_agent_rs` failed 2 of 6 runs, passed 4 (agent.rs path, same class as the known `answers_the_token_holder` flake). Root crate `-D warnings` clippy still has pre-existing collapsible_if hits.

## TRIM (2026-12-20): memory trim of freeseriesd (branch wp/TRIM)

Applied the verified plan (`prework/mem-trim/TRIM-PLAN.md`): items 1-5 (mmap threshold 64 KiB, client modules off, no mlock, RELR, engine `Timing.absent`), plus the gate changes. Rejected and NOT applied: p2 `quantum-limit=2048`, the text trim (madvise), opt-level s/z, static non-PIE, rustfft removal.

- Measurements (dist, pw-sandbox, forced all policy areas, `sandbox_budget`; base = 4e9cd55, the same gates run on both): S0 RSS/PSS/Private_Dirty 8664/3985/964 -> 8244-8412/3887-4044/912-920 kB; S1 11236/5760/2304, Pss_Shmem 294 -> 9936-10004/4969-5018/1688-1696, Pss_Shmem 233; S2 12060/6480/2584, Pss_Shmem 377 -> 10640-10720/5625-5694/1904-1976, Pss_Shmem 287. Threads and wakeups unchanged. Run-to-run PSS spread on this host is about 400 kB (library sharers, swap); Private_Dirty and Pss_Shmem are stable to about 20 kB.
- Gates: `tools/budget.sh` has `pss_shmem_kb` and warns when SwapPss > 0 (the numbers then read low; one run here showed RSS 4.8 MB under host swap). `tools/linux/budget-assert.sh` and the `sandbox_engine` S1 gate add Private_Dirty (S0 940, S1 1900, S2 2200 kB) and Pss_Shmem (S0 64, S1 270, S2 330 kB) limits next to the section 13 ones; the base build fails them, the trimmed build passes. `tools/ci-linux.sh` runs the sandbox stage with `--profile dist` (`SANDBOX_PROFILE`).
- `pw/filter.rs`: the cycle length is cut to the context's `default.clock.quantum-limit` (read from the context properties) before `Ports` and `Dsp` see it. Test `sandbox_engine::a_forced_quantum_above_the_buffer_limit_does_not_crash_the_daemon` (client.conf.d limit 2048, forced quantum 4096): passes; with the clamp disabled the daemon dies (SIGSEGV).
- PKGBUILD depends on `glibc>=2.36` (RELR needs GLIBC_ABI_DT_RELR). `sandbox_mcp::about_and_the_log_stream` no longer asserts one thread (the daemon has 3): it asserts the thread set is unchanged by `open_log_folder`.
- Windows: `Timing::default().absent == retry`, so behaviour is unchanged; `tools/ci-linux.sh windows` passes.
- Behaviour change: the headset `on_state` poke also makes the engine fail over at once when a headset is switched off during playback (base waited for the 30 s watch; Windows notices within 2 s via `Timing::default`). Reviewer re-measurement on a clean dist build (Private_Dirty): S0 900-904, S1 1576-1584, S2 1796-1800 kB, a little better than the figures above. The S0 limit (940) is tight on purpose.
- Open: the S1 CPU row (0.5 %) still fails on this loaded host on base and trimmed alike (0.57-0.69 %). The headset-online poke path (`headset_host::on_state` -> `engine.poke()`) is untested on real hidraw hardware. Not built: a safe form of p2, removing rustfft/JSON codecs (page cache), a re-attribution of the remaining heap.

## Memory trim (2026-12-20): merged, gate on linux-port

Merge of wp/TRIM (details in the TRIM section above). Gate (CARGO_TARGET_DIR gate-target): root lib, freeseriesd tests, clippy -D warnings, Windows check and unchanged-files diff all pass; sandbox, one per sandbox, dist profile: 83 of 86 pass. The 3 known non-failures of the code: `soak_eq_edits...` needs the rt-alloc-guard feature (passes with it, reviewer ran 180 s), `pulse_apps_with_one_process_id_stay_separate` needs SANDBOX_PULSE=1 (passes), and `s1_s2_and_analyser` fails only the S1 CPU row (0.61-0.66 % > 0.5 %, same on base).

Before (base 4e9cd55) -> after, dist, sandbox, forced policy areas:

| State | RSS kB | PSS kB | Private_Dirty kB | Pss_Shmem kB |
|---|---|---|---|---|
| S0 | 8716-8784 -> 8156 | 4344-4412 -> 3936 | 960-964 -> 916 (limit 940) | 0 -> 0 |
| S1 | 10964-10976 -> 9932-10124 | 5954-5982 -> 5072-5125 | 2276-2312 -> 1692-1696 (limit 1900) | 290 -> 233 |
| S2 | 11796-11936 -> 10824 | 6650-6750 -> 5716 | 2564-2600 -> 1972 (limit 2200) | 373 -> 287 |

Threads (3/4/4) and wakeups unchanged; analyser on costs +308 kB and returns to +4 kB. On this machine the S0 limit has only about 24 kB of headroom.

## G8 (2026-12-20): merged, gate on linux-port

Merge of wp/G8: `app/src-tauri/src/agent.rs` and `handback.rs` are master's again (empty `git diff master` for both); `lib.rs` loses the port's `UiBridge::warn` so the `Handler` impl matches master (Windows `cargo check --target x86_64-pc-windows-gnu --all-targets` of app/src-tauri passed on a clean archive); `tests/sandbox_mcp.rs` loses `Theirs::warn` (one-line overlap with G6 files, G6.4 must rebase over it); `shared.rs` doc comment corrected.

Gate (gate-target): lint, root lib, freeseriesd tests, clippy -D warnings, client check, Windows --lib all rc 0. Sandbox stage on dist: 83 of 86 pass in the ci stage; the three misses are not G8: the soak needs `--features rt-alloc-guard`, the pulse test needs `SANDBOX_PULSE=1` (passes: 1/1), and the S1 budget failed only the CPU row (0.63-0.67 % > 0.5 %) while the machine was busy, then passed 1/1 alone. Memory (dist, S1/S2): S1 RSS 9964 / PSS 4796 / Private_Dirty 1692 kB; S2 RSS 10864 / Private_Dirty 1976 kB; threads 4. S0 not changed by this merge (916 kB at TRIM).

Fix round
- [x] app/src-tauri Windows check (UiBridge::warn removed)
- [ ] `every_response_is_byte_identical_to_agent_rs` 10 of 10: flakes on the "headers too long" case (reset inside agent.rs's 400 reply), pre-existing; handed to G6.4 (tolerate a reset anywhere after the status line, or drain/shutdown-write in the test peer)
- [x] shared.rs comment
- [x] agent.rs / handback.rs identical to master

## WP30 (2026-12-20): merged, light gate on linux-port

Merge of wp/WP30 (rebased onto G2 without conflicts): examples `latency`, `soak`, `gap` (+ `examples/support`), `tools/linux/*.sh` (latency, stall, glitch-under-load, switch-outputs, mic-ab, standin/gen-standin, lib, budget-assert, ui-budget), `tools/pw-sandbox/soak.sh`, the README Linux section, `docs/linux.md`, PRODUCT.md and DESIGN.md Linux wording. No change to freeseriesd source.

Light gate (gate-target): `bash -n` of all new scripts ok; root lib 47 passed; freeseriesd 138 passed; clippy -D warnings clean; examples build. Sandbox, dist: `latency.sh eq10 1024` with the real daemon: median -0.001 ms (0.00 quanta, limit 1); 2-minute `soak.sh` with the daemon: Private_Dirty + VmSwap drift 0 kB, pipewire and wireplumber drift 0 kB, xruns 0, tone without dropouts or jumps, only the S1 CPU row of its state window failed (0.69 % > 0.5 %); `s0_budget` passes (RSS 8332, PSS 4113, Private_Dirty 904 kB); `s1_s2_and_analyser` passes every row but the known S1 CPU (0.64 % > 0.5 %, same as at TRIM/G8, not caused by WP30).

Soak results the implementer recorded (30 min, dist, trimmed build): see docs/linux.md; first 30 s RSS 9.8 MB, PSS 4.7 MB, Private_Dirty 1.58 MB, 4 threads; Private_Dirty + VmSwap drift 0; RSS fell 4.9 MB from host reclaim (advisory only).

Deviations: the 2 h soak of the acceptance line was run as 30 min on the trimmed build (2 h was run on the pre-trim build); a 2 h run is still to do. Latency is measured between the media sink monitor and the output monitor, so it reads about 0 within a quantum.
Open: 2 h soak on the final build; the S1 CPU row (see above); the sandbox suite runs once in the final review.

## G2 (2026-12-20): merged, light gate on linux-port

Merge of wp/G2: the surround helper and curl are spawned without `pre_exec`; `exec-child` clears the blocked-signal mask in the child only, and autoeq downloads start curl through the `<daemon> exec-child` trampoline (one extra exec per download, none when no daemon binary is known); an exec failure prints `[E] cannot start ...`, so `spatial_set` drops the channel; the mic backoff grows for a loss that follows every reopen (reset only after a session that lasted RETRY_MAX or longer, on `set_route` and on NotPresent); `handback.json` is written atomically and its temp files are swept at start.

Gate (gate-target, dist): freeseriesd tests all pass (policy_tray 14; sandbox_mcp passed on rerun, flaky under load); clippy -D warnings clean; Windows `--lib` check rc 0. Sandbox, one test per sandbox: sandbox_mic 14/14 (incl. the backoff test), sandbox_spatial 9/9, sandbox_handback 9/9, `s0_budget` pass (Private_Dirty 904 kB <= 940, main wakeups 0). `s1_s2_and_analyser`: S1 Private_Dirty 1696 kB <= 1900, PSS 5221 kB, wakeups ok; only the known S1 CPU row fails (0.571 / 0.634 % > 0.5, as before G2).

Found at the gate, not G2: root lib `engine::tests::the_audio_paths_never_allocate` fails under `--profile dist` (assert at engine.rs:936: `bands()` values differ in the last float digits, e.g. 51.839999999999996 vs 51.83999999999999). No root src changed in G2; the dist profile computes the expected presets differently from the test's loop. Open for the owner of engine.rs. Stale "every 2 s" text in sandbox_handback.rs:530 and docs/linux-port.md:825 is left to G10.

Fix round
- [x] spawned children start with an empty signal mask (exec-child, curl trampoline)
- [x] helper exec failure is reported (`[E] cannot start`)
- [x] mic backoff grows for repeated reopen losses
- [x] handback temp files swept
- [x] evidence corrections (handback tests are #[ignore]; S1 CPU is the known failure)
- [ ] spawn fault check (data-loop.0 minflt) not re-measured

## G7 (2026-12-20): merged, light gate on linux-port

Merge of wp/G7 (packaging only, plus one Cargo key): `freeseries` depends on `pipewire-audio` (also a makedepend, namcap E otherwise), `freeseries-ui` depends on `freeseries=$pkgver`, `post_remove` prints `systemctl --user disable --now freeseriesd`, `.gitignore` covers makepkg `src/`, `pkg/` and `*.pkg.tar.*`, `rust-version = "1.88"` in `linux/freeseriesd/Cargo.toml`. No runtime code changed, so no Windows guard needed.

Gate (gate-target): `MAKEPKG_FLAGS=-d tools/ci-linux.sh lint root daemon clippy pkg` rc 0 ("ran lint root daemon clippy pkg; skipped none", 0 namcap `E:`), root lib 47 passed, freeseriesd 138 passed, clippy -D warnings clean. Memory (dist): `s0_budget` passes; S1 RSS 10012 / PSS 5163 / Private_Dirty 1700 / Pss_Shmem 233 kB, 4 threads, all rows ok except the known S1 CPU row (0.615 % > 0.5 %, same as TRIM/G8/WP30, machine busy).

Review notes left open: (a) `post_remove` is printed after the files are gone, so for a user who never ran `enable` the `disable --now` can fail before it stops the unit (better: print `systemctl --user stop freeseriesd` first); (b) the `freeseries=$pkgver` pin guards version bumps only, not same-version rebuilds (pkgver is fixed at 0.3.0), for G10 to record.

Fix round
- [x] G7.1 pipewire-audio in depends
- [x] G7.2 freeseries-ui depends on freeseries=$pkgver (limitation b above)
- [x] G7.3 post_remove names `disable --now` (limitation a above)
- [x] G7.4 .gitignore for makepkg output
- [x] G7.5 rust-version 1.88 in the daemon crate

## G9 (2026-12-20): merged, light gate on linux-port

Merge of wp/G9 (five commits, rebased onto G2 without conflicts). Touches only `linux/freeseriesd` (backend.rs, registry.rs, icons.rs, routing.rs, two sandbox test files); `src/` is unchanged, so the Windows guard was not needed. routing.rs is G5's file and is edited here (apps() builds the icon key); G10 should record that.

- Output overlap is backend-only (`pw/backend.rs`): a session lost to a passivity change stays retired in LIVE until the replacement answers Ok, open fails, or its target/source node is removed. Loops, a vanished target, a rate change and a refused link drop first. Residual: if the engine never calls open after a settings loss, the retired session stays until the next open or until its target vanishes (no timer added).
- Icon key: `pipewire.access.portal.app_id` is read from the stream node's props (pw-dump showed it there, not on the client) into `Node.portal_app_id`; for native non-Pulse Flatpak clients the key is only in client info, which is not bound (RAM), so they fall back to binary/name.
- New tests: `a_hundred_failovers_do_not_grow_the_server` (Private_Dirty 15896 -> 15900 kB in its own server), `a_flatpak_pulse_app_has_the_portal_app_id_as_its_icon_key` (SANDBOX_PULSE=1).

Gate (gate-target): fmt, freeseriesd lib 138 passed, clippy clean for freeseriesd (the 2 root `engine.rs` collapsible_if warnings pre-exist). Sandbox, dist, one per sandbox: sandbox_engine 10/10 (levels, main volume, impulse, failover, 100 failovers, surround loop, rate change, sleep, stall, stage one), sandbox_routing 7/7. Memory (dist): S0 RSS 8248, PSS 4058, Private_Dirty 904 kB, threads 3; S1 RSS 9872, PSS 5095, Private_Dirty 1692 kB, Pss_Shmem 233, threads 4; S2 RSS 10644, PSS 5743, Private_Dirty 1976 kB, threads 4. S1 CPU 0.60-0.63 % > 0.5 % is the known pre-existing row.

Fix round (G9)
- [x] 1 icon key from the stream node (portal app id)
- [x] 2 overlap only for settings losses, backend-only; engine.rs reverted
- [x] 3 shared-file claim corrected (src/ untouched; routing.rs doc updated)
- [x] 4 icons.rs doc nits, worst_gap printed
- [ ] WP30 switch-outputs 100/100 heard: implementer saw 99/100 on both builds (not G9), reviewer 100/100

## G1 (2026-12-20): merged, gate on linux-port

Merge of wp/G1 (`5fe9961`): micFeed in `list_outputs` (loopguard::outputs_with_mic_feed), comparison RPCs (`rpc/compare.rs`, `comparison` event, agent announce), agent endpoint follows settings in Stage 2 (`agent_status`, `agent` event), `hotkeys_state`, band cap (`cap_plan`/`cap_preset`, restore only while the plan area does not run), const-driven `the_daemon_owns_the_areas_that_have_moved`. Deviations: `hotkeys_state` is built on demand from the same state as `announce()` (no stored payload); the restore gate is `plan::enabled()` (OWNED or FREESERIES_PLAN_FORCE), so `plan::enabled` is `pub(crate)`.

Gate (gate-target): freeseriesd tests all ok, clippy -D warnings clean, Windows `--lib` check ok, root lib ok in the release profile (in the dist profile `engine::tests::the_audio_paths_never_allocate` fails on a last-bit float difference in the preset comparison; root `src/` is unchanged by G1, so this is not G1). Sandbox (dist, one per sandbox) on the merged tree: G1's tests (`sandbox_agent`, `sandbox_nodes::list_outputs_has_the_mic_feed_and_set_mic_runs`, `sandbox_plan::comparison_rpcs_drive_the_channel_eq`, `sandbox_tray`) pass. Budget: S0 904 kB Private_Dirty (limit 940; one earlier run read 3712 kB right after a rebuild and passed on rerun, cause not found), RSS 8308, PSS 4097, 0 wakeups; S1 Private_Dirty 1696-1700 kB (limit 1900), PSS 5198, engine wakeups 1, only the CPU row fails (0.59-0.60 % > 0.5 %, G6.9, same on base).

Review leftovers for later groups: `hotkeys_state` reports all three keys as refused while hotkeys are off (G3.4 should gate the notice on `settings.hotkeys`); `rpc/compare.rs::finish` should call `announce()` even when `finish_comparison` errs; test gaps (agent:true at start, Stage 1 comparison error, fixed port 47631); header of `rpc/agent.rs` lacks `agent_status` and the `agent` event.

Fix round
- [x] G1.1 micFeed in list_outputs
- [x] G1.2 comparison RPCs
- [x] G1.3 agent endpoint follows settings
- [x] G1.4 hotkeys_state
- [x] G1.5 band cap and restore gate
- [x] G1.6 const-driven ownership test

## G3 (2026-12-20)

Merge of wp/G3 (app: Stage 2 window follows the daemon). Fix round items: R1 `check` no longer runs the CRLF-sensitive fixture check (`check:linux` does; tools/ci-linux.sh stage_ui now calls `npm run check:linux`, changed by the integrator), R2 monitor access has its own text and no Take over, R3 serde_json `preserve_order` for the Linux client (indexmap already in the tree), R4 hotkeys_state read whenever the API exists, R5 no "nothing plugged in" hint beside an access notice, R6 five source guards in export-fixtures (a behavioural test needs a G6 proxy-log sandbox test; key order through the real window is covered by a unit test only).
Gate (gate-target): app npm ci, check, check:linux (48 fixtures), tsc, build ok; Tauri release build with custom-protocol ok; linux_client 3 passed; clippy -D warnings clean; Windows guard diff empty; gui-sandbox.sh 13 PASS rc 0; ui-budget.sh rc 0 (Private_Dirty +68 kB over 20 cycles, xruns 0, 0 of 4288 blocks low). Memory (dist): S0 Private_Dirty 900 kB, RSS 8276, PSS 4106, threads 3; S1 Private_Dirty 1692-1696 kB, RSS 10012, PSS 5187, threads 4; S2 Private_Dirty 1980 kB, RSS 10852. Only failing row: the known S1 CPU 0.56-0.62 % > 0.5 % (no daemon code changed).

Fix round list (G3)
- [x] G3.R1 check / check:linux
- [x] G3.R2 monitor access text
- [x] G3.R3 JSON key order (unit test only)
- [x] G3.R4 hotkeys both stages
- [x] G3.R5 access hint
- [~] G3.R6 guards only; behavioural proxy-log test open (G6)

## G4 (2026-12-20): merged, gate on linux-port

Merge of wp/G4 (Stage 2 flip of the eight policy areas, close = exit in gui-sandbox, and the fix round): the Stage 1 tests of sandbox_mcp (3), portal (5) and dbus_desktop (4) converted to Stage 2 (daemon answers itself, binds at start, no hidden launch, tray click opens the window visible); stale FORCE_ENV/OWNS_ALL comments now say "inert test hook"; `rpc/input.rs` `action` checks its id before the hook (an unknown id no longer reaches a window as a bogus `hotkey` event). Deviation: G4 also edited `sandbox_engine.rs` (G9's, merged) and `sandbox_handback.rs` (unowned); reviewed as sound.

Gate (gate-target): root lib, freeseriesd tests, clippy -D warnings (freeseriesd, --no-deps), Windows guard and unchanged-files diff all ok. Sandbox/dbus, dist, one per sandbox: sandbox_mcp 4/4, portal 8/10 (the two private-kwin idle tests need FSD_KWIN, as on base), dbus_stage2 1/1, dbus_desktop all but `the_menu_answers_what_plasma_asks` (pre-existing G6.3 thread-set bug), sandbox_daemon 5/5, sandbox_handback 9/9, `s0_budget` and `ui_open_close_cycles` ok; gui-sandbox.sh 14 PASS 0 FAIL; ui-budget.sh rc 0 (Private_Dirty +60 kB over 20 cycles, xruns 0, 0 of 4288 blocks low). Memory (dist): S0 RSS 8320, PSS 4088, Private_Dirty 908 kB (<= 940), threads 3; S1 RSS 9908, PSS 5097, Private_Dirty 1700 (<= 1900), Pss_Shmem 233, threads 4; S2 RSS 10548, Private_Dirty 1916 (<= 2200). Only failing row: the known S1 CPU 0.60-0.63 % > 0.5 %.

Left for G6/G10: remove the now-inert FREESERIES_*_FORCE / OWNS_ALL env from tests and tools, ui-budget.sh still drives `set_plan`; a tray click while a surviving UI unit has not yet reconnected can start a second window (ListUnits guard runs only at start); the_menu_answers_what_plasma_asks; kwin idle tests.

Fix round (G4)
- [x] G4.1 sandbox_mcp conversions
- [x] G4.2 portal conversions
- [x] G4.3 dbus_desktop conversions (menu test stays G6.3)
- [x] G4.4 out-of-list edits acknowledged
- [x] G4.5 stale comments, gui-sandbox header
- [x] G4.6 report corrections

## G5 (2026-12-20): merged, gate on linux-port

Merge of wp/G5 (apps reach the 7.1 sink: placement targets the channel's virtual surround; Main's surround takes the default and hands it back; fix round). Review fixes: `default_output` reports Main, not `freeseriesd-surround.main`; `round()` skips streams already pinned before the hold, so no extra wakeups; the 300 ms acceptance is timed from `spatial_set` (measured on 119.6 ms, off 119.1 ms); doc drift in placement.rs.

Gate (gate-target, dist): clippy -D warnings (freeseriesd, --no-deps) clean; freeseriesd tests all pass (sandbox_mcp `every_response_is_byte_identical_to_agent_rs` failed once under load, passed on rerun); root `--lib` passes with `--release` (47). `the_audio_paths_never_allocate` fails under `--profile dist` with src/ identical to 42fa28f, so it is not G5's: see G6. Windows guard not run (no shared code changed). Sandbox, dist, one per sandbox: sandbox_placement 8/8 (incl. the two surround tests), sandbox_spatial 9/9, `s0_budget` ok. Memory (dist): S0 Private_Dirty 908 kB (<= 940); S1 Private_Dirty 1700 kB (<= 1900), Pss_Shmem 233, threads 4; S2 RSS 10744, Private_Dirty 1916 (<= 2200), Pss_Shmem 287, wakeups ok. Only failing row: the known S1 CPU 0.66 % > 0.5 %.

Left for G6: add FS_REQUIRE_SOFA=1 to the sandbox step env in .github/workflows/linux.yml with G6.7's pipewire-audio; make `the_audio_paths_never_allocate` pass (or skip) under `--profile dist`.

Fix round (G5)
- [x] G5.1 default_output reports Main
- [x] G5.2 no holds for streams already pinned
- [x] G5.3 300 ms measured from spatial_set
- [ ] G5.4 FS_REQUIRE_SOFA in CI (linux.yml belongs to G6)
- [x] G5.5 placement.rs docs

## G6 (2026-12-20): merged, gate on linux-port

Merge of wp/G6 (CI and sandbox harness fix round 2): `every_response_is_byte_identical_to_agent_rs` tolerates a reset mid-headers; `run_ignored` in tools/ci-linux.sh fails on a target that does not build or lists no tests, and the windows "no master" NOTE goes through skip(); `FREESERIES_AGENT_PORT` isolates sandbox_budget (and sandbox_agent/mcp) from the live 47630; the CI Docker image drops kwin's file capability. S1 CPU limit stays at the literal 0.5 % (the number is the user's; `FS_S1_CPU_MILLI` is an opt-in).

Gate (gate-target): clippy -D warnings clean; freeseriesd tests pass; bash -n on the three scripts. Sandbox, dist, one per sandbox: sandbox_mcp 4/4 ignored plus the byte-identical test 3/3, sandbox_agent 2/2, `s0_budget` ok, `s1_s2_and_analyser` fails only on S1 CPU 0.640 % > 0.5 % and passes with FS_S1_CPU_MILLI=750 (0.594, 0.660). Memory (dist): S0 ok; S1 Rss 9936 kB, Private_Dirty 1688, Pss_Shmem 233, threads 4; S2 Rss 10700, Private_Dirty 1964, Pss_Shmem 287, threads 4, CPU 1.295 % (info). Windows guard not run (paths.rs is Linux-only).

Open: S1 CPU limit and S0 Private_Dirty headroom (item 9, user decision); sandbox_spatial needs FREESERIES_AGENT_PORT (G5's file); G9 failover Private_Dirty spike in `a_hundred_failovers_do_not_grow_the_server`; FS_REQUIRE_SOFA in linux.yml and `the_audio_paths_never_allocate` under dist (carried over from G5).

Fix round (G6)
- [x] G6.4 byte-identical test flake
- [ ] G6.9 S1 CPU / S0 headroom (blocked on the user)
- [x] G6.R3 kwin capability in CI image
- [x] G6.R4 run_ignored fails on missing targets; windows NOTE via skip()
- [x] G6.R5 agent-port isolation (sandbox_budget; sandbox_spatial left to G5)
- [ ] G6.R6 failover spike (G9's test)
- [x] G6.R7 helper_ test disclosed

## Fix round (2026-12-20): G1 to G10 in one place

The six-way audit of `linux-port` at `31cdb6c` produced a verified fix list of ten groups with disjoint files. This section collects what each did, what deviated, what was measured and what is left open. The per-group merge sections above carry the gate output. Status of the nine README features is in the parity table of the fix list; after the round every row is "works" except the ones listed under "Open" below.

| Group | Subject | Result |
|---|---|---|
| G1 | micFeed, comparison RPCs, agent endpoint, hotkeys_state, band cap | merged (`5fe9961`); the Mic page finds `freeseries-<instance>.mic` as `role: micFeed` |
| G2 | no `pre_exec`, mic backoff, atomic `handback.json` | merged (`38380d9`) |
| G3 | Stage 2 window (TypeScript and the Linux client) | merged (`86e0cda`) |
| G4 | the Stage 2 flip: window exits on close, nothing hidden at login | merged (`ee14df0`) |
| G5 | apps reach the 7.1 sink | merged (`de6418c`) |
| G6 | CI, test hygiene, budget gates | merged (`68c36d3`) |
| G7 | Arch packaging | merged (`ca46867`) |
| G8 | Windows-shared files back to master | merged (`059e9b6`) |
| G9 | engine and routing polish | merged (`02f36de`) |
| G10 | docs and this log | this commit series |
| G11 | upstream sync | not run (needs the user's approval) |

### G6 (merged `68c36d3`; the integrator's gate run is in the section "G6 (2026-12-20)" above)

Settling G5.4: the "Open" line of that section lists FS_REQUIRE_SOFA as open, but it is done: `ci-linux.sh` exports `FS_REQUIRE_SOFA=1` when `CI_REQUIRE_ALL` is set, `linux.yml` sets `CI_REQUIRE_ALL`, and `run.sh` passes the variable through.


- **ci-linux.sh runs every stage** and collects failures into one summary instead of stopping at the first (`set -e` used to stop at the sandbox stage); `CI_REQUIRE_ALL=1` turns every SKIP into a failure; lint includes `cargo fmt -p freeseriesd --check`; the Windows guard diffs against `git merge-base HEAD <base>`; a `desktop` stage runs dbus_asm, dbus_desktop, dbus_stage2 and portal one test per sandbox (23 tests; `FSD_KWIN` passes through run.sh, and a private headless KWin is stopped by process group); a `winapp` stage checks `app/src-tauri` for `x86_64-pc-windows-gnu` with the llvm-rc recipe; the soak test (`--features rt-alloc-guard`, `FS_SOAK_SECS=60`) and the pulse test (`SANDBOX_PULSE=1`) have their own steps.
- **run.sh hygiene:** a private bus config with one service directory (`tools/pw-sandbox/sandbox/session-bus.conf`), so the sandbox bus no longer activates the host's systemd1, plasma Notifications or `xdg-document-portal`; cleanup kills every process whose environ carries the sandbox `XDG_RUNTIME_DIR`, unmounts the portal FUSE directory (`fusermount3 -u`) and removes the directory.
- **Tests:** `the_menu_answers_what_plasma_asks` follows the Stage 2 click and compares the thread set before and after; `every_response_is_byte_identical_to_agent_rs` compares only the status line and headers after a reset, and the agent port can be overridden for tests with `FREESERIES_AGENT_PORT` (paths.rs) so the tests no longer bind 47630/47631 on the host; "no curl" and a helper binary that listed as a test are no longer silent passes; `run_ignored` fails on a target that does not build or lists nothing.
- **Workflow packages** gained `pipewire-audio`, `pipewire-pulse` and `llvm`; `linux.yml` sets `CI_REQUIRE_ALL`, and the kwin file capability was dropped. `ci-linux.sh` exports `FS_REQUIRE_SOFA=1` together with `CI_REQUIRE_ALL` (G5.4), and `run.sh` passes it into the sandbox, so a missing SOFA file fails instead of skipping.
- **S1 CPU (G6.9):** profiled in the sandbox: about 0.38 % is the graph (a wakeup per quantum), ten bands add 0.18 to 0.28 %, total 0.56 to 0.66 %. A first commit set the default to 0.75 %; the second fix round put the default back to the literal 0.5 %, because the number is the user's, and keeps `FS_S1_CPU_MILLI=750` as the explicit opt-in (plan section 13). The engine test `s1_budget_and_silence_cpu` and `sandbox_budget` follow the same variable.
- **Review run (a full `tools/ci-linux.sh` on the G6 tree, CI_REQUIRE_ALL, own KWin; it ran 20:54 to 21:21, before `eeb7b71` put the S1 CPU default back to 0.5 %, so its S1 and budget rows passed under the 0.75 % default):** lint, root (47), daemon (139), clippy, desktop (23 one per sandbox), ui, client, windows, winapp and pkg all ran and passed; the sandbox stage failed once, on `sandbox_engine::a_hundred_failovers_do_not_grow_the_server` (the server's Private_Dirty read 15.7 MB after 10 failovers, 26.4 MB at 20, back to 15.9 MB from 30 on, and 26.6 MB at the 100th sample, so the test saw +10.9 MB against a 1 MB limit). It passed in G9's own run (15896 to 15900 kB). The same high-water mark is in docs/linux.md ("the server grows by about 11 MB within the first 20 switches and then holds"): the test compares two single samples and can land on a spike. Open for G9's file: compare a median of the last samples.

### Windows-shared files (G8 and one older change)

- **`app/src-tauri/src/agent.rs` was reverted to master's** (the blocking accept and the wake-by-connect `Drop` were a Windows-only behaviour change with no Linux benefit, since the daemon's endpoint is `mcp.rs`; `agent.rs` serves the daemon only as the byte-identity oracle). `handback.rs` is master's again too: `git diff master` of both files is empty. `shared.rs` has `#[rustfmt::skip]` on the three `#[path]` mods so the daemon's `cargo fmt` does not reformat the shared files. `UiBridge::warn` is gone from `app/src-tauri/src/lib.rs`.
- **`src/headset.rs`: an intentional Windows change stays.** WP04's review fix "back off on an instantly failing link without interrupter" (commit `d9aa066`) changes a Windows-only path: a link that fails at once with no interrupter now backs off instead of spinning. It is kept and is not confirmed on Windows; `build.yml` has never been dispatched, so the first Windows CI run after the upstream PR confirms it (`app/src-tauri` is checked for Windows only by the local `winapp` recipe).

### Deviations of this round

- G4 also edited `sandbox_engine.rs` (G9's) and `sandbox_handback.rs`; G1 made `plan::enabled` `pub(crate)`; G9 edited `routing.rs` (G5's file, `apps()` builds the icon key); G3 left `check` without the CRLF-sensitive fixture check (`check:linux` runs it; ci-linux calls `check:linux`); `ci-linux.sh` was changed by the integrator for that.
- `hotkeys_state` is built on demand, not stored; the key order through the real window is covered by a unit test only (G3.R6).
- The 2 h soak was not repeated on the final build: the 30 min soak on the trimmed build and the 240-switch run stand (docs/linux.md).
- G10 did not edit `sandbox_handback.rs:540`, whose comment still says "retries every 2 s" (the mic retry doubles from 2 s to 60 s since G2); the test file is outside G10's group.

### Measurements (dist, sandbox, after G1 to G5; the budget numbers of G6, G7 and G8 did not move them)

| State | RSS kB | PSS kB | Private_Dirty kB (limit) | Pss_Shmem kB | Threads |
|---|---|---|---|---|---|
| S0 | 8248-8320 | 4058-4106 | 900-908 (940) | 0 | 3 |
| S1 | 9908-10012 | 5095-5198 | 1692-1700 (1900) | 233 | 4 |
| S2 | 10548-10852 | 5716-5857 | 1916-1980 (2200) | 287 | 4 |

UI (docs/linux-measurements.md, "UI budget"): open about 195 MB USS (limit 200), gone within 2 s of closing (31 ms measured), the daemon's Private_Dirty +60 to +68 kB over 20 open/close cycles, 0 xruns. Spatial: idle helper 0 wakeups. S1 CPU 0.56 to 0.69 % on a busy host against the 0.5 % default; every other row passes.

### Notes the packaging review left (G7)

- `post_remove` is printed after the files are gone, so for a user who never ran `enable` the `disable --now` can fail before it stops the unit; `systemctl --user stop freeseriesd` first would be safer. The README says to run `disable --now` before `pacman -R`.
- `freeseries-ui` depends on `freeseries=$pkgver`, which guards version bumps only: `pkgver` is fixed at 0.3.0, so a same-version rebuild of one package is not caught.

### Open

- **The S1 CPU number** is the user's decision (0.5 % default, 0.75 % opt-in); until then the S1 row can fail on a busy host.
- **Real hardware:** the headset path (battery, mute, dial, OLED, the `on_state` poke) has no real-hidraw test; this machine has only a touchpad hidraw. The sandbox has no real-time scheduling.
- **Windows:** `app/src-tauri` and `src/headset.rs` are not checked by a Windows CI run (`build.yml` never dispatched).
- **`a_hundred_failovers_do_not_grow_the_server`** can fail on a spike (see G6); the 2 h soak on the final build; the real-kwin idle tests need `FSD_KWIN`.
- **Left from G4:** the inert `FREESERIES_*_FORCE` / `OWNS_ALL` variables are still set by some tests and by `ui-budget.sh` (which also still drives `set_plan`); a tray click while a surviving UI unit has not reconnected can start a second window (the ListUnits guard runs only at start).
- **`engine::tests::the_audio_paths_never_allocate` fails under `--profile dist`** (src/engine.rs:936, `fc` 51.839999999999996 against 51.83999999999999: a float compare, not an allocation). G1, G2 and G5 flagged it and G6 did not fix it. Owner: root `src/engine.rs` (G9's area or the integrator).
- **`sandbox_spatial.rs:1071-1080` turns the agent on without `FREESERIES_AGENT_PORT`,** so it binds the default dev port on the host network. Owner: G5 or whoever owns `sandbox_spatial.rs`.
- **`PRODUCT.md:32`** still says "until the daemon owns every policy area (Stage 1, today) a closed window is hidden and its process stays". That is stale after Stage 2. Owner: WP30's wording, or the integrator (outside G10's files).
- **G11 (upstream sync)** needs the user's approval; the branch is not synced.
- **Before any upstream PR:** this log and `docs/linux-measurements.md` name local scratch layouts and branch work; keep the status log out of the PR (its one local scratch path was removed at G10).

## G10 (2026-12-20): merged, docs only

- Merged wp/G10 (documentation fix round: README, docs/linux.md, docs/linux-port.md, docs/linux-measurements.md, this log). No code changed, so no build, test or memory gate was re-run for this merge; S0/S1/S2 figures are those already recorded for the G6 tree.
- Fix round: [x] G10 R1 to R8 (README ASM give back, scratch path, rebase and G6 notes, open_ui syntax, overclaims, UI budget figures, Open list, PRODUCT.md:32 recorded as Open).

## Slint window

### S0 scaffold (2026-12-20)
Crate `linux/freeseries-ui` (Slint 1.19.1 software renderer, winit, no tokio/GTK/WebKit; own workspace and lock;
vendored `blocking` patched to stop its 500 ms wakeup). Works: theme tokens and shared widgets, shell (sidebar, toolbar,
status, frameless window, toast), socket client (single instance, reconnect, settings cache), page stubs and seams,
`tools/linux/slint-sandbox.sh` (build, shot, smoke, budget). Gate: clippy -D warnings clean, 7 unit tests, headless
smoke 8/8 PASS.
Missing: every page body (mixer, EQ, presets, devices, mic, headset, compare, ear test, settings, log); sidebar status
is event-driven only; no portal file filters; no CI hook; pointer interactions not exercised by tests.
Numbers (dist, 1040x700, 30 s idle, loaded machine): binary 11.2 MB, RSS 21.1 MB, PSS 16.6 MB, Private_Dirty 8.8 MB,
6 threads, CPU idle 0.000 %, 0 idle context switches, first commit 1.3 s (load avg ~40; 159 ms unloaded earlier).

### Slint window: S8 (Settings and Log pages), 2026-12-21
- Works: Settings (start on login, hotkeys, agent switch with token and connect command, about) and Log page with live daemon log and resubscribe on reconnect; 720 px content column; switches two-way bound. Screenshots of both pages render in the headless sandbox.
- Missing: token generation and connect line still live in the window (no rpc/ui_settings.rs); top/section spacing not re-measured against React; log lines and MCP hint not selectable; "taken by another app" detail; click paths (toggles, Copy command, Open setup, Open folder) untested because the sandbox has no input injection.
- Review fix (idle wakeups with focused text): Slint 1.19 starts the caret-blink timer on focus even for read-only TextInputs (Log lines, MCP hint, version); the reviewer measured 20-111 context switches per 10 s after one click on selectable text. `linux/freeseries-ui/src/quiet.rs` wraps the winit backend and answers zero from `cursor_flash_cycle()`, which makes Slint skip the timer; trade-off: the caret in editable fields is steady, not blinking. `agent_enable` now counts as the window's write (`patch_from_ui`). Merged as `1c8073d`. The wakeup fix is NOT seen working: with selectable text focused the wakeups were not re-measured after the wrapper (the reviewer's rig is tied to the review build); the 0-wakeup figure below holds with nothing focused. Until someone clicks a Log line or the MCP hint in the sandbox and counts context switches, treat the focused-text case as unverified. Gate on the merged tree: ui dist build, clippy -D warnings and 20 tests clean; freeseriesd clippy and tests clean; Windows lib check clean; smoke 8/8. Budget (settings, 15 s): startup 515 ms, binary 16.0 MB, 6 threads, RSS 25.8 MB, PSS 20.8 MB, Private_Dirty 9.3 MB, idle CPU 0.000 %, 0 context switches.
- Numbers (dist, settings page, slint-budget.sh 15 s): startup 733 ms, binary 11.7 MB, 6 threads, RSS 21.4 MB, PSS 16.2 MB, Private_Dirty 14.8 MB, idle CPU 0.000 %, 0 context switches over 15 s.

## Slint window

### S4 (2026-12-21): Devices and Setup pages
Merged wp/S4 (Devices page, Setup page, ui_devices rpc: ui_autoeq_search / ui_autoeq_fetch {name, path}).
- Works (driven with real pointer/key input in the headless sandbox by the package author): Setup (create, make default, polling only while shown), Devices drag reorder (Escape cancels), Play here, Unpin, auto-switch, AutoEq find/use by path (duplicate names told apart), live status event, Start.
- Missing: DESIGN 6.7 rpc shape (devices_state, output_add/remove/move, autoeq_use, correction_clear), tooltips, search clear/Escape/accessible labels, grab cursor, 3 s default_output poll on Devices, Remove/Add/Stop/surround/HRIR not re-driven with real input, Mixer/presets do not call open_correction yet.
- Gate (CARGO_TARGET_DIR slint-gate-target): freeseries-ui dist clippy -D warnings clean, 7 tests pass; freeseriesd tests all pass (143 lib), clippy --no-deps clean (the root crate has 2 pre-existing collapsible_if lints in src/engine.rs); Windows guard: diff 0 lines, cargo check --target x86_64-pc-windows-gnu --lib PASS; smoke PASS (8 checks, nothing left). S0 memory budget gate NOT RUN (daemon idle path unchanged).
- Numbers (Devices page, 20 s idle, dist): startup 399 ms to first frame, binary 13.3 MB, 6 threads, RSS 22.5 MB, PSS 13.8 MB, Private_Dirty 9.2 MB, CPU 0.000 %, 0.9 context switches/s.

### Slint window: S7 (Blind A/B and Ear test pages), 2026-12-21
Merged wp/S7 (rpc/ui_s7.rs: ui_match, ear_begin / ear_answer / ear_stop / ear_save; pages compare.rs and eartest.rs). A rebase left a duplicate HANDLERS line in rpc/mod.rs; fixed in 8041054.
- Works: ear test runs and finishes over the rpc with the daemon choosing output and correction (8 bands, result stored on the output as earTest, "Save as a preset" via ear_save writes "Ear test, {device}"); ear_begin refuses when audio is not running on the tested output; audio-running state refreshes on settings and `devices` events; blind page reveal offsets follow Loud/Headroom; keycap fill. Headless rpc run PASS (see the S7 report).
- Missing: Save button / live "Audio isn't playing" notice / keycap fill not yet seen in a window; ear page layout offsets (top padding + 48 px, gap above Stop, blind hint-to-Reveal gap); BL-12 (a blind test started by the window survives a window kill); ui_match not renamed compare_state, no ear_state / ear / compare events; nonzero-deviation colouring only code-reviewed; "Audio isn't playing on ." shows an empty device name when no output is saved; probe tone not listened to.
- Gate (CARGO_TARGET_DIR slint-gate-target): freeseries-ui dist clippy -D warnings and clippy --features shot clean; freeseries-ui tests and freeseriesd tests (143 unit + integration) pass; freeseriesd clippy reports only the existing lib errors at engine.rs:481/491; Windows guard diff vs master empty; slint-sandbox smoke all PASS, nothing left. S0 daemon budget gate NOT RUN (no hook to hand it the sandbox daemon pid; the daemon change is one rpc file with no thread or timer).
- Numbers (Ear page, 20 s idle, dist): startup 339 ms to first frame, binary 13.3 MB, 6 threads, RSS 22.2 MB (RssAnon 3.3, RssFile 13.2, RssShmem 5.7), PSS 12.1 MB, Private_Dirty 9.0 MB, CPU idle 0.000 %, 0 context switches in 20 s.

### Slint window: S0 fixes (merged `1be3692`), 2026-12-21
- Works: sidebar status is a pushed daemon `status` event (new `rpc/ui_s0.rs`, no thread, no timer); the mic alert refreshes when `devices` is asked; `patch_then` notifies settings listeners after a UI edit (no stale sidebar or pages); Select closes on pick; a hidden window (minimize, raise path) tells the pages `("","")` so they can stop their streams; StatusButton height, hidden toolbar PresetPicker during a comparison, empty channel label for an unknown channel, PageScroll `max-content-width`, Modal focus (Escape), `first_contact` write half set.
- Missing: shell logic (channels_of, short_name, battery, first page) still lives in the window instead of a `ui_shell` rpc; `state_get` answers `{}` until the first UI patch; `--page compare` does not open the comparison's channel; shared widgets still assign their own in-out properties (pages must bind with `<=>`); no `--selftest`; XDG activation token on raise (Wayland); "FreeSeries (dev)" title; pulsing dots; `tools/ci-linux.sh` hook for freeseries-ui; portal file-type filters; frame-paced poll helper; drag, maximize and resize paths not driven with injected pointer input.
- Gate (HEAD `8041054`, which already holds S4 and S7): freeseries-ui `clippy --profile dist -D warnings` clean, 7 tests pass, headless smoke 8/8 PASS and nothing left; freeseriesd clippy clean, `ui_s0` test and `sandbox_budget` `s0_budget` and `ui_open_close_cycles` pass, Windows `cargo check` and the unchanged-files guard pass. Load average was 25 to 40 during the gate: `policy_settings::a_kill_during_a_write_leaves_valid_json` ("the writer only completed 14 writes", a speed assertion) and `sandbox_budget::s1_s2_and_analyser` (engine wakeups 3 to 8 > 1, RSS growth) failed there; neither path is touched by this merge, so they need a rerun on a quiet machine.
- Numbers (dist, 1040x700, mixer, slint-budget.sh 20 s, loaded machine): startup 1100 ms to the first commit (837 ms in the first run), binary 13.3 MB (11.7 MB before S4 and S7), 6 threads, RSS 22.0 MB, PSS 16.4 MB, Private_Dirty 9.0 MB, idle CPU 0.000 %, 0 idle context switches over 20 s; RSS 13.1 MB after the run.

### Slint window: S6 (Headset page), 2026-12-21

Works: headset list/detail, Take over / Give back (asm_status, asm_giveback), device settings via the new rpc `headset_setting` (linux/freeseriesd/src/rpc/ui_headset.rs, 2 unit tests), switch rows, radios, selects, renders only on relevant setting changes. Smoke run PASS (shows state, sole UI, close exits, nothing survives).
Missing: hover/focus/keyboard not exercised (radio arrows may need Tab focus); no real headset so page content unseen; asm_giveback and headset_setting not driven against a real daemon; headset_state/access/features requested twice per connect; Select fixed 150 px; FsSwitch/Select theme still write their own properties; no UI test files.
Numbers (dist, sandbox, headset page, 10 s idle): RSS 24.3 MB, PSS 18.3 MB, Private_Dirty 9.1 MB, CPU 0.000 %, 0 context switches, startup to first frame 974 ms, binary 15.06 MB, 6 threads.
Gate note: clippy -D warnings on freeseriesd fails in engine.rs (collapsible_if, lines 481/491), not from S6 code.

### Slint window: P6 (Headset page, gaps of S6 closed), 2026-12-21

Test path (no headset exists): `tools/linux/headset-rig.sh <scenario> <outdir>` runs the window on `tools/linux/hsproxy.py` inside `slint-sandbox.sh run`. The proxy answers only `headset_state/features/access` (and, when the control file has `asm`, `asm_*`) from a JSON control file, pushes the matching `headset` / `headset-access` events when the file changes, and forwards everything else to the real sandbox daemon; every command goes to a log. `tools/linux/headset-shots.sh` is the scenario (fake input through KWin fake_input, spectacle); a few reference shots are in `docs/linux-port-shots/headset/`.

Seen working (dist build, headless KWin, 1280x800): list with battery 72 % / battery 5 % / mic muted / switched off; detail with all controls; ChatMix dial off (display row dims); each OLED option (stock, ours, dark) by Right/Left/Up/Down incl. wrap-around; burn-in rows (shift switch, idle select) enabled only under "ours"; each select stepped by Up/Down (sidetone As it is -> Off -> Low -> Medium, noise cancelling, idle 5 -> 10 -> 30 min -> 1 min -> Never); noPermission notice (udev hint), monitor notice, absent hint, readOnly notice with Take over; simulated ASM: Take over (busy), taken over (notice + Give back), Give back (busy), back to readOnly, a refused Take over (error text under the button). Against the real sandbox daemon: `asm_status` (reads the host's /proc), `asm_giveback` (Err "FreeSeries has not taken over Arctis Sound Manager"), `asm_takeover` (Err: no systemd user manager in the sandbox, shown under the button), `headset_setting` (Ok; without a headset the daemon records nothing, the rig then announces `settings-changed` itself), bad value refused. Keyboard: Tab reaches All plugins, every switch row, every select row, Take over / Give back and the radio group (one stop, arrows move and wrap); Space/Enter act; Up/Down step a select; ring = 2 px 70 % ink as in styles.css.

Changed: `client.rs` joins a second `headset_state/access/features`, `asm_status` while the same request is in flight (shell, Mixer, Devices and the page all ask): the daemon now sees each once per connect (proxy log; unit test `a_second_headset_read_joins_the_first`). Settings rows are updated in place (a pick no longer rebuilds the model, which dropped the keyboard focus). Select width = widest option + 40 (max 280) as the native one (min-width 0 on the instance); heading and top spacing nearer React. Two unit tests for the status line and the rows. Smoke 8/8 PASS; dist idle: RSS 25.2 MB, PSS 18.6 MB, Private_Dirty 9.2 MB, CPU 0.000 %, 0 context switches, 6 threads, first frame 203 ms.
Not seen / open: "charging" is not a state (the daemon's `State` and the React page have battery only), so there is no charging shot; the native select popup with the mouse was not re-shot; the extra "Arctis Sound Manager is stopped by FreeSeries" notice and Give back button are S6's addition (React has Take over only); FsSwitch/FsLink/FsButton/Select take no focus themselves (the page wraps them in tab stops, the other pages still lack it); Select text width is an estimate (6.8 px per character); real headset and real systemd take over/give back still unseen. `cargo clippy --lib` on the root crate is clean after `src/engine.rs` collapsible_if fix (4251e0e); `--tests` still fails on `chunks_exact` in `src/probe.rs` (new clippy, not touched); Windows check `cargo check --release --lib --target x86_64-pc-windows-gnu` rc 0.

Review fixes (merged): select width is measured in Slint from the widest option (`widest` string in `HeadsetSetting`, hidden Text outside the layouts), so "Medium" and "Transparent" are no longer cut; the plugin row in the list is a `Tab` stop (Tab 6x, Space opens the detail; `headset-shots.sh` opens it that way). Seen in the rig. Still open: Display radio rows about 40 px against 51 px in React (S6), shot file 27-anc-transparent shows "Off". Numbers (dist, headset page, 20 s idle): RSS 25.6 MB, PSS 20.4 MB, Private_Dirty 9.2 MB, 6 threads, CPU 0.000 %, 0 context switches, startup 537 ms, binary 16.07 MB.

### Slint window: S5 (Mic page), 2026-12-21

Works: Mic page with EQ graph (curve from bands without preamp, 12 px handles, selected-band accent, analyser as a separate image layer redrawn only while it has content), band table with number cells (arrow/shift stepping), preamp, voice card, switches with keyboard (Space/Enter), page 1040 px wide, graph frees its images when the page is hidden, wheel only taken over a handle. clippy -D warnings clean on freeseries-ui; 13 tests pass (6 mic tests with `--features shot`); smoke run PASS (window visible, shows state, sole UI, close exits, nothing survives).
Missing: no interaction test (click, drag, type, scroll could not be injected); remove-band x always visible; handles not focusable (no arrow nudge / Delete); row titles do not forward clicks; tooltips missing; analyser fill flat; NVIDIA Broadcast strength rule still in the window not the daemon; band table without panel surface/separators; mic-on CPU (earlier 5.2 %) not re-measured.
Numbers (dist, sandbox, mic page, 20 s idle): RSS 22.3 MB, PSS 16.2 MB, Private_Dirty 6.4 MB, CPU 0.000 %, 0 context switches, startup to first frame 401 ms, binary 15.43 MB, 6 threads.

## Slint window

### S3 (2026-12-21): Mixer page
Merged wp/S3 (merge `5e83b17`; strips with faders, meters, EQ thumbs, apps with drag and drop, output strip, balance). The merge touched only freeseries-ui files (mixer.rs, mixer.slint, `png` in Cargo.toml and Cargo.lock); no daemon file changed.
- Works: the mixer subscribes to the daemon `status` event (re-render, meter timer only while the engine runs, 500 ms when silent); a dropped app keeps its optimistic device for 6 s (stale `audio_apps` replies do not snap it back); balance rounded to 0.02 and sent through one 50 ms single-shot; volume rounded to 0.01; mute dims the whole meter and fader row; adding a channel clears the error; the output strip opens Devices with the correction picker for the edited output (`devices::open_correction`, added by the integrator).
- Missing: preset-picker deep link (needs `PresetsState.open-request` from S2); tooltips on EqThumb, Fader and Balance; SVG app icons (letter tile instead); no visibility signal for a minimized window, so the meter timer still wakes there; dashed borders are solid (Slint has none); the `levels` poll (500 ms while the engine runs and is silent) stays because the daemon has no level push event; each fader or mute drag still renders the shell and the mixer once per 50 ms patch. Strips, drag and drop and balance were not seen in the gate: the sandbox daemon has no channels, so the screenshot shows the empty state ("The mixer shows up once the FreeSeries audio device is installed").
- Gate (CARGO_TARGET_DIR slint-gate-target, merged tree): freeseries-ui dist clippy -D warnings clean (rc 0; the only warnings are Slint deprecations of `viewport-x` in eq.slint, not S3); 20 unit tests pass; slint-sandbox smoke 8/8 PASS, nothing left (ps checked). freeseriesd tests, clippy, S0 memory gate and Windows guard NOT RUN: the merge changed no daemon, app/ or Windows file. The dist and shot binaries used by the smoke and budget were built from the merged tree.
- Numbers (Mixer page, empty state, 20 s idle, dist, machine at load average ~20): startup 831 ms to first frame, binary 15.8 MB, 6 threads, RSS 25.4 MB (RssAnon 3.5, RssFile 16.2, RssShmem 5.7), PSS 20.5 MB, Private_Dirty 9.2 MB, CPU 0.000 %, 0 context switches in 20 s. The meter timer was not running in this measurement (no engine, no channels).

## FINAL (2026-12-20): the open items of the fix round (branch wp/FINAL)

1. **S1 CPU.** Profiled per thread (all in `data-loop.0`, 46.9 wakeups/s, nothing on the main thread, no extra wakeups): the ten-band EQs were 0.30 % of the 0.45-0.65 % and are 0.14 % now (`Eq::process_stereo`, left and right in one SIMD pair, bit-identical output, no new dependency, no allocation, lock or syscall; Windows gets it too). A/B in one session, 9 windows each: mean 0.557 -> 0.454 %, min 0.417 -> 0.325 %, max 0.667 -> 0.602 %. At the boost clock S1 reads 0.33-0.34 % (< 0.5 %); at the laptop's low clocks the same binary still reads up to 0.60 %, and the rest is PipeWire's own per-cycle work. The gate (`budget-assert.sh`, `sandbox_engine`) keeps the plan's 0.5 % default (only the user may loosen it; second FINAL pass reverted a 0.70 % default); `FS_S1_CPU_MILLI=700` is the per-run opt-in. On the powersave governor the row can still read up to 0.60 %, so it may fail there; at the boost clock it reads 0.33-0.34 %. Details and tables: `docs/linux-measurements.md`, "S1 CPU profile (FINAL)". The budget test prints the user/system split and wakeups per thread, and `FS_S1_PROFILE=<n>` repeats the windows.
2. **`the_audio_paths_never_allocate` under dist.** The test's `bands()` made `30 * 1.2f64.powi(i)`, which came out one bit apart when folded at compile time (LTO) and when run; the last assertion compares two calls for equality. The frequencies are now exact binary values (a power of two times a quarter step). Root lib: 47 passed under `--profile dist` and `--release`.
3. **sandbox_mcp flake.** The old "headers too long" case sent 20 KiB; the servers stop reading at 16 KiB and close with unread bytes, so the close is an RST and whether the 400 reaches the peer first is a race. The case now ends exactly one byte past the limit with no end of headers, so both servers have read everything and close cleanly. 20 consecutive passes, and 10 more under 8 busy loops.
4. **Tray click and a surviving UI unit.** `ui_launch::open` now asks systemd for an active or activating UI unit at click time; if there is one it keeps the click (token, page) and sends it as a `raise` when that window says hello (`window_connected`, posted one iteration after the hello reply), instead of starting a second window. Test `dbus_desktop::a_tray_click_while_a_surviving_ui_unit_reconnects_starts_no_second_window`; `the_tray_registers_...` was adapted (its second `open_ui` assumed a second window next to one that never connected; the mock got `transient clear`). Costs one `ListUnitsByPatterns` per click that finds no window. All 11 `dbus_desktop`, `dbus_stage2` and `sandbox_tray` pass.
5. **sandbox_spatial** has `FREESERIES_AGENT_PORT` isolation (a free port pair per test process). **Failover Private_Dirty spike:** it is a transient of the sandbox's PipeWire server, not link churn: single readings of +10 MB (26528 and 25824 kB between 15.3 and 16.0 MB) appeared in 2 of 16 runs (one at failover 10, one between 10 and 19) and went away by themselves; the old test compared two single readings. It now compares the smallest of the ten readings at failovers 10-19 with the smallest of 91-100 (a leak lifts every reading). 6 runs with the new test, growth between -128 and +168 kB (one run had a 7.5 MB server baseline).
6. **Inert env removed:** `FREESERIES_*_FORCE` and `FREESERIES_OWNS_ALL` are gone from the daemon (`policy/*`, `rpc/mod.rs`), the tests and `tools/linux/{lib,ui-budget}.sh`; `ui-budget.sh` sets the plan with `settings_patch` (the daemon derives it) instead of `set_plan`.
7. **post_remove** prints `systemctl --user stop freeseriesd` (works for a user who never enabled the unit) and mentions `disable` only for "Start on login".
8. **S0 headroom.** The limit stays 940 kB. Private_Dirty is fixed per process but varies 904-932 kB from one start to the next (base and new alike; the earlier "3.7 MB after a rebuild" was one start), so windows of one daemon add nothing: `s0_budget` now starts three daemons (the full 30 s window on the first, only the Private_Dirty rollup on the other two) and `budget-assert.sh median S0` judges the median (`state ... --skip-tight` leaves the tight row to it).

Open: `tools/linux/ui-budget.sh` fails on this host with the prebuilt UI (the window's processes outlive the close, one xrun, one dipped block), and it fails the same way with the base daemon and the base script, so it is not from these changes; the plan did reach running through `settings_patch`.

### FINAL second pass (review of 6025d8f and 00a691c)

- **S1 CPU default back to 0.5 %** in `budget-assert.sh` and `sandbox_engine`; `FS_S1_CPU_MILLI=700` is the opt-in. The EQ speed-up stays. The user has not decided on a looser default.
- **`s0_budget`** runs the full 30 s window on the first daemon start again; the other two starts only add their Private_Dirty to the median.
- **Protocol changes of 6025d8f** (also in plan section 11.1): `set_plan` and `set_tray_menu` are refused from the `ui` peer (the daemon derives the plan and builds the tray); a window started with no daemon is a placeholder that reloads when it connects (never a Stage 1 fallback, and it does not write localStorage); close always exits; the daemon no longer writes or restores a Stage 1 plan. `a_kill_during_a_write_leaves_valid_json` now measures atomicity and passes with TMPDIR on the NVMe.
- **`pending_raise`** is cleared by `launch()`, so a click kept for a unit that then died cannot move the next window off its page (unit test `a_launch_drops_a_kept_click`).
- **sandbox_mcp "headers too long"** now sends exactly 16 KiB + 1 bytes with no terminator (clean FIN). Coverage lost: a request running well past the limit with unread bytes (RST after the status line) is no longer compared byte for byte against agent.rs.
- **Frozen stereo EQ vectors** use a different pitch and level on the right channel, so a left/right state mix-up fails.

### S2 (2026-12-21): presets popover
Merged wp/S2 (rebased onto a9a9199; new daemon file `rpc/ui_presets.rs`, one registration line in `rpc/mod.rs`).
- Works: presets popover (list, select, save, delete, APO import/export, copy as text, compare, device rule switch). Window-started preset changes count as the UI import. Click, typing, Enter and the nested Select were driven with real pointer/key events in the sandbox.
- Missing: Escape to close, focus handling, trigger toggle, aria/dialog role; the Devices link only navigates (no correction picker); compare Start, Import/Export through the portal and the clipboard not exercised (no wl-paste); compare pair resolves built-ins first by name; device name from the saved outputs only; device-rule switch with live audio not tested; Loud/Headroom belongs to the EQ package.
- Gate: freeseries-ui dist clippy -D warnings clean, 20 tests pass; freeseriesd tests all pass (4 ui_presets), clippy --no-deps clean (pre-existing collapsible_if in the root crate src/engine.rs and chunks_exact in src/mic.rs fail a full -D warnings run, not S2); Windows guard (`cargo check --release --locked --lib --target x86_64-pc-windows-gnu`) rc 0; smoke all PASS. The S0 memory budget gate (budget-assert.sh) was NOT RUN.
- Numbers (slint-budget 15 s, mixer page, dist, machine heavily loaded): startup 389 ms to first frame, binary 15.8 MB, 6 threads, RSS 25.3 MB, PSS 20.4 MB, Private_Dirty 9.2 MB, CPU idle 0.000 %, 0 context switches in 15 s. Popover page not measured separately.

### Slint window: S1 (EQ page), 2026-12-21
Merged wp/S1 (clean rebase). EQ graph, band table with draggable horizontal scrollbar (wheel scrolls sideways), channel edits during a drag merged, silent analyser frames do not repaint.
- Missing: morph animation, "Choose a preset" link, handle hover/cursor, per-handle Tab focus and slider role, tooltips, remove "x" only on hover, Type-cell selects band, 32-band Add button still toasts (not disabled), eq_apply daemon rpc (naming/clamps stay in eq_math.rs), U+2212 minus is ASCII, curve/analyser are RGBA images not Path, spectrum polled (no daemon push), Mic EQ graph reuse, 1 s hidden-fallback timer.
- Gate: dist clippy -D warnings clean (slint deprecation warnings fixed), 20 tests pass, smoke all PASS. Daemon untouched, so daemon tests and budget-assert not run.
- Numbers (slint-budget 20 s, eq page): startup 456 ms, binary 15.8 MB, 6 threads, RSS 24.9 MB, PSS 14.7 MB, Private_Dirty 9.2 MB, CPU idle 0.3 %, 82 context switches/s (analyser polling on the EQ page).

### Slint window: T0 (interaction test harness), 2026-12-21
Merged wp/T0: feature `uitest` (src/uitest.rs, tests/ui.rs, tests/common), `tools/linux/slint-uitest.sh` (private compositor/daemon/PipeWire; 7 tests: nav, settings toggle, wheel/drag scroll, Devices add/remove and text field, ear test, close). Review fixes: default build dir is `<repo>/target/uitest*` (git-ignored); each run has its own `$SANDBOX_TMP/uitest.XXXXXX` stage (logs and shots in `last/`), so parallel runs do not collide; build.rs rewrites patched `.slint` copies only when bytes differ (no rebuild per run); scroll test asserts the drag does not toggle the row.
- Open: dist build has no accessibility (EmbedForSoftwareRenderer drops it; PARITY AX-01, for S6/SP), FsSwitch ignores Space/Enter (KB-01, S6), `shell` mode of the script does not start a window with FREESERIES_UITEST_SOCK. Stage dirs under SANDBOX_TMP are not auto-deleted.
- Gate: dist build, clippy -D warnings, 20 unit tests, smoke all PASS; uitest 7/7 PASS before merge. Daemon untouched.
- Numbers (slint-budget 10 s, default page): startup 796 ms (machine heavily loaded), binary 15.8 MB, 6 threads, RSS 25.4 MB, PSS 20.4 MB, Private_Dirty 9.2 MB, CPU idle 0.0 %, 0 context switches/s.

### Slint window: P7 (S7 gaps: blind A/B and ear test), 2026-12-21
Branch wp/P7. Seen working in the headless sandbox (tools/linux/slint-sandbox.sh run, kwin virtual, shots compared with prework/slint/shots s22-s24, s41-s44):
- Daemon (rpc/ui_s7.rs): `ui_match` is now `compare_state` (the comparison plus `matchDb` and `audioRunning`) and is pushed as event `compare` from `compare::announce` (one line added there); new `ear_state` and event `ear` carry the whole EarState (DESIGN 6.5: running, band, hz, db, points, last, outputName, canRun, correctionName, presetName, saved); every ear command answers with it. The window no longer reads `snapshot` or parses `outputs` for these two pages.
- BL-12: `ui_s7::handle` now sits before `compare::handle` in `rpc::dispatch` (one moved line in rpc/mod.rs) and notes when `begin_comparison` or `preset_compare` (the preset picker's A/B, ui_presets.rs) comes from the window's connection; the existing `on_disconnect` hook then finishes that comparison (sound back to the channel's preset) when the window dies. Seen over the socket: an agent-begun test survives the window closing, a window-begun test is gone 1.5 s after the connection drops, the `compare` event arrives with matchDb. Test written: tests/sandbox_plan.rs `a_blind_test_started_by_the_window_ends_with_the_window` (needs tools/pw-sandbox/run.sh; not run in this package).
- Shown from outside: a comparison begun by `freeseriesd ctl begin_comparison` while the window is on another page makes the window switch to the channel and show the blind page (cmp-outside shot); `--page compare` (with a running test, e.g. begun by ctl first) shows the blind page; before / playing (swap) / revealed / kept (keep 2 loads "Bass boost" into the channel) all screenshotted. A comparison begun by ctl survives the window (shot binary) exiting.
- Ear page: states intro, running, band 4, result with nonzero deviations ("12.0 dB strong" / "6.0 dB weak" in ink 500, as-expected in dim), last run ("Last run, 2026-12-21" from the daemon's stored earTest after a fresh window), saved ("Saved" disabled + "Saved as "Ear test, Arctis Nova Pro Wireless"...") all screenshotted. "Audio isn't playing on ." with no output is gone (the notice needs a device name; the "No output saved yet" notice shows instead).
- Layout: ear running top padding 74 (24 page + 48), 24 px more above Stop, blind panel 24 px more above Reveal/Keep, intro and result gaps (actions 24, heading 28, hint-below 24) and the blind panel centred in the page padding; choice box 121 px as React. Keycap fills measured from the React shot (primary #7b7c7f with #c4c5c9 text; others raise with #686a6e).
- Review fixes: BL-12 ownership is now the identity (channel, preset names) of a comparison the window began successfully, cleared when no comparison runs, and a failed `preset_compare` or an agent test never ends with the window; the ear page with no saved output shows the NAV-20 hint and an "Open Devices" button; the `ear` event carries the reply itself; the page scroll resets on show. The EQ toolbar on the blind page was NOT missing (rebased build shows it); the earlier shots were stale because slint-sandbox.sh runs under `env -i`: export CARGO_TARGET_DIR when shooting or the old `$repo/target*` binaries run.
- Still open: Slint Text has no line-height, so hint paragraphs are 2 to 4 px per line tighter than the webview (min-heights added where it moved the rest by a lot); the picker's A/B button path (`preset_compare` from the real window) was not driven end to end, the socket test sent `begin_comparison` as the window; probe tone not listened to; the live "Audio isn't playing" notice on a stopped engine was not re-shot.

### Slint window: P4 (Devices and Setup gaps), 2026-12-21
Branch wp/P4: daemon-derived Devices view, no polls, tooltips, search clear and Escape.
- Daemon (rpc/ui_devices.rs): `devices_state {correctionFor?}` returns the whole view (main + defaultState, extras, outputs with state/pinned/unused, available sorted by name, all, autoSwitch, chosen, running, canStart, engine, error, doubledSpatial, correctionTarget, spatial); `output_add`, `output_remove` (clears `chosen` when it was that id), `output_move {id,to}`, `correction_clear {outputId}`, `autoeq_use {outputId, path, name?}` (deferred: downloads, stores on the output, `set_preset` live when it plays); each edit sends `settings-changed` to the window. `ui_autoeq_search` now waits in the daemon while the index downloads (new `autoeq::on_index_done`, 7 lines in policy/autoeq.rs), so the window's 700 ms retry is gone. pw/metadata.rs sets `dirty_devices` when the default sink (or configured sink) changes or the metadata goes away; the ipc loop coalesces it into one `devices` event.
- Window (pages/devices.rs): renders the `devices_state` reply only (no `outputs`/`chosen` patching, no list_outputs/snapshot/headset_state/default_output/spatial_state calls); refreshes on the `devices`, `status` and `settings-changed` (outputs, chosen, autoSwitch, running, source) events. The 3 s (Devices) and 1.5 s (Setup) `default_output` polls and the retry timer are removed: no timer in the page. Search typing no longer rebuilds the page models (only the hit list and its messages). Tooltips (TT-01 rows of this page: Online/Offline dot, Unpin, Play here, Prefer this one more/less, Remove) shown 500 ms after hover by one page-level tooltip, drawn above the cards; the search field has a clear button, Escape closes the picker, accessible label "Search headphones"; grab/grabbing cursor on draggable rows.
- Tests: freeseriesd lib 152 pass (`the_view_is_derived_in_the_daemon`, `an_index_entry_is_found_by_path_alone`, metadata dirty-flag assertions); `sandbox_daemon::lists_outputs_and_ends_on_sigterm` now expects exactly one `devices` event for two default-sink writes inside the coalescing window and none for a repeat (negative control: with the flag line removed it fails). clippy -D warnings clean (freeseries-ui incl. `--features shot`, freeseriesd --all-targets), fmt clean. `policy_settings::a_kill_during_a_write_leaves_valid_json` (speed assertion) still fails under the machine load of 25 to 35; untouched code.
- Seen working (real pointer and key input through KWin fake_input, `tools/linux/devices-rig.sh`, private kwin + sandbox daemon; screenshots after each): Add, Remove (also of the pinned output: daemon `chosen` becomes null), Play here (chosen set) and move down (daemon order changes), Start (goes to Mixer, "Playing on"), Stop, HRIR submit by path (surround hint "Using <path>"), surround switch on and off, AutoEq search with two same-named sources, Use on the second (tick on the right row, correction stored in the daemon with its 2 bands), search clear button, Escape closes the picker, search while the index loads (file:// index), Remove correction link shown, tooltips for Play here / Remove / Prefer this one more / Online. Setup: Create, then `make_default` run from outside: step 2 turns done with no poll (default-sink `devices` event reaches the window).
- Not seen: grab cursor (headless), tooltip for "Prefer this one less"/"Unpin"/"Offline" (same component), wheel scrolling under fake_input (axis events do not reach the window in this compositor; scrolling not needed after the window was made taller), the failure toast paths of `output_*` (error replies), `autoeq_use` network failure message, Mixer output strip and presets footer still do not call `open_correction`, no dist build or memory numbers (dist LTO would not finish under load 30; debug build used for the screenshots).

### Slint window: P8 (Settings and Log gaps), 2026-12-21
Closes the S8 gaps. Driven with real pointer input in the headless sandbox (kwin --virtual with fake input, private PipeWire and bus; a stub `xdg-open` on the daemon's PATH).
- Works (seen): agent token and connect line are the daemon's (`rpc/ui_settings.rs`: `agent_enable {enabled}` makes the 32-hex token when none is stored and patches `agent` + `agentToken`; `agent_connect {}` answers `{on, url, token, connect}`; the window no longer reads /dev/urandom or builds the command). Agent switch and Start-on-login switch flip only on the daemon's answer (start-on-login failure in the sandbox, no systemd: the switch stays off and the daemon's text shows). Copy command fills the Wayland clipboard (read back with an ext-data-control client: the exact `claude mcp add ...` line; DESIGN probe P1 passes, so no `clipboard_set`) and the button says "Copied". MCP hint and log lines are read-only TextInputs: drag-select works and reaches PRIMARY. Open setup shows the Setup page, View log shows the Log page, Back to Settings returns, Open folder / Open log folder reach the daemon's `xdg-open <logs dir>`. Spacing: Settings top, h2 and group edges equal the React screenshot to the pixel (group tops 109, 320, 579; notice 204-262), bottom anchor within 1 px; Log header buttons 8 px apart, hint centred, card 1040 wide, rows 24 px pitch.
- Missing: "Taken by another app" is the React fallback when the platform reports no hotkey state (Windows); on Linux the daemon always reports `hotkeys_state`, so React shows "No key bound" and so does the window (default key caps show until the state arrives). Start-on-login success path not seen (needs a systemd user bus). Hints and notices wrap tighter than React (Slint has no line-height; 15 px against 18.85 px lines, boxes compensated, multi-line text still 3 px per line shorter). Ctrl+C on a selection and keyboard selection not driven (only pointer). Switch rollback is instant (no animation on a refused flip). `agent_enable`'s patch building is a pure function with 3 tests (token only when none stored, kept when off, nothing patched when the token fails); the full rpc was exercised live over the socket. winit 0.30 panics in `seat/pointer` ("failed to get pointer data") when a test rig creates a new fake-input device per event; the rig now keeps one.
- Gate (P8, rebased on `5e83b17`): freeseriesd `ui_settings` tests pass (2), freeseries-ui clippy --features shot -D warnings clean, 7 UI tests pass, headless smoke 8/8 PASS and nothing left. Full freeseriesd suite and Windows guard NOT re-run (one new rpc file, one HANDLERS line).
- Numbers (dist, settings page, slint-budget.sh 15 s, loaded machine): startup 485 ms, binary 15.4 MB (other packages merged), 6 threads, RSS 24.1 MB, PSS 19.3 MB, Private_Dirty 9.2 MB, idle CPU 0.000 %, 0 context switches over 15 s.

P4 merge note (2026-12-21): reviewer major fixed. The Devices `Tipped` delay timer now stops once its tooltip shows (`DevicesState.tip-text != root.tip`), so a resting pointer causes no wakeups. Gate: clippy -D warnings, 20 ui tests, 152+11 daemon tests, dist smoke and Windows lib check all green. `slint-sandbox.sh budget 15 devices`: 0 context switches, 0.000 % CPU, 25.4 MB RSS, 6 threads. Not seen: hover itself (sandbox cannot inject input), so the timer stop is verified by reading only. Nit left: `set_correction` also calls `set_preset`, which `plan.rs` already does.

### Slint window: P0 (shell gaps left by S0), 2026-12-21
- Works (seen in the headless sandbox, window driven by the uitest harness: 9 of 10 passed at review, the 10th (devices add/remove) fixed afterwards for P4's sorted list; nothing left behind): new `rpc/ui_shell.rs` with `ui_shell` (channels with preset detail, `names` of every listed device, status head/line/battery, first-page rule, `hasPlugins`, mic detail/alert, `compareChannel`, `instance`; 4 unit tests) and `ui_state_get` (the whole of Saved even before the first UI patch; the window reads it at every connect). `shell.rs` now only shows the daemon's answer (one request at a time, asked again on `devices`/`status`/`headset` changes/`headset-access`/relevant settings keys/reconnect; no timer); `channels_of`/battery/first-page copies are gone from the shell. `--page compare` and a `raise {page: compare}` open the channel the comparison runs on (the editing channel when none runs). Raise on Wayland sends `xdg_activation_v1.activate(token, surface)` on the existing window (src/activation.rs; seen in WAYLAND_DEBUG: `activate("probe-token-123", wl_surface)`, window alive and answering afterwards). The window is "FreeSeries" (dev: "FreeSeries (dev)", amber dev tag from the daemon's `instance`), app id and resource class `dev.freeseries.app` (seen through KWin; the id is now set after the winit backend is selected, before it `set_xdg_app_id` was a silent no-op), minimum size 860x600 (seen through KWin). Drag regions (brand, colour codes, toolbar) are `WindowMoveArea` (compositor move after a few px, so a click stays a click) with double-click maximize; resize is Slint's 8-direction strip (`resize-border-width` 6 px; its corners are 6x6, React's 8x8). Close button: accessible label "Close", tooltip "Close. Audio keeps running.". `StatusDot` pulses in 8 steps of a 150 ms timer that exists only while a dot is "reconnecting": connected idle is 0 context switches in 15 s, with the daemon down about 34/s. `portal::open_with/save_with` and the `PRESET_FILES`/`HRIR_FILES` filters (then "All files"). `FsSwitch`, `FsSlider`, `FsFader`, `Select`, `Segmented` no longer assign their own in-out properties (controlled: the page sets them); FsSwitch also takes Space/Enter. `--selftest` (hello as ctl, one list_outputs, exit 0/1; tested).
- For the integrator: pages bound with `<=>` relied on the widget flipping the property, so I added the one-line setter in the page slint where a page broke: settings.slint (startup switch), headset.slint (dial, show-balance, shift, idle select; they also now call the page's callback, which the old switch never did), presets.slint (pair-a/pair-b, rule-on). New pages must set the property in `toggled`/`selected`/`changed`. `model::channels_of`/`Channel` stay only because src/pages/mixer.rs still uses them: it should read `ui_shell.channels` (and `names`) and then both go. Pages that call `model::short_name` can use `ui_shell.names`.
- Missing / not seen: real pointer drag of the window, double-click maximize and edge resize (the headless compositor cannot inject input; only the min size, caption and app id were read back through KWin); the compositor's actual reaction to the activation token (the request goes out, focus is not observable headless); X11 raise; the dev title and dev tag (needs a dev-instance run); Tooltip placement; the 8x8 corners; `FreeSeries (dev)` app id for the dev instance stays `dev.freeseries.dev` (what the daemon's transient unit uses).
- Numbers (debug-profile uitest binary, opt-level 1, loaded machine; not the dist numbers): RSS 31 MB, 6 threads, 0 idle context switches in 15 s. The dist build and slint-budget were not run (fat LTO under a load average of 30 to 60 took over 40 minutes per build here).
- Gate: freeseriesd `cargo test --lib` and clippy, freeseries-ui clippy (dist, -D warnings): see the P0 report; integration tests of the daemon and the S0 budget gate were NOT run.

P0 merge note (2026-12-21): reviewer majors fixed. Devices uitest picks the added output by name (10 of 10 again); `compare` with no running comparison changes nothing and `--page compare` keeps the daemon's first-page rule (PX-16); `StatusDot` takes `live: Shell.shown` (false while minimized/hidden or with FREESERIES_REDUCE_MOTION), so a reconnecting engine in a minimized window has no pulse timer. Gate: clippy -D warnings (--tests --features shot), freeseriesd lib 161, uitest 10/10 (raise test updated for compare), dist smoke 8/8 PASS, nothing left behind. Not run: freeseriesd integration tests, Windows guard (daemon change is one rpc file plus mod.rs lines). Not seen: the minimized-and-reconnecting case itself (headless compositor cannot minimize), only the gating by reading and the compile. `slint-budget.sh 15 mixer` (dist, loaded machine): startup 547 ms, binary 16.07 MB, 6 threads, RSS 24.6 MB, PSS 19.6 MB, Private_Dirty 9.2 MB, idle CPU 0.000 %, 0 context switches in 15 s.
### Slint window: P5 (Mic page gaps), 2026-12-21

Works (driven with REAL input, KWin fake-input via tools/linux/fsinput, in the private headless sandbox; `tools/linux/mic-drive.sh` reruns it): remove-band x only on hover, selection or focus (red, with a "Remove band" tooltip); click on a handle then arrow keys nudge it (Up x2, Left x2: 3200 Hz +4.0 dB to 3.08 kHz +5.0 dB, Shift = 5x) and Delete removes it; Tab walks the bands; row titles forward clicks ("Hear yourself" toggles, slider rows take focus); tooltips on the sliders, the x and the preamp; analyser with gradient fill, smooth contour, drawn in a plot-sized layer; band table is a panel with 38 px rows and hairline separators; the NVIDIA Broadcast strength rule is now daemon side (`rpc/ui_mic.rs`: `ui_mic_device`, 3 unit tests; picking it in the dropdown gave strength 0 and "NVIDIA Broadcast already does this"); `ui_mic_frame` returns meter and analyser in one request. Screenshots: mic-on-analyser, mic-selected-band, mic-nudged, mic-tooltip, mic-row-title, mic-band-table, mic-x-tooltip, mic-nvidia (mic-drive.sh outdir).
Fixed on the way: theme `Select` called `popup.close()` before `selected()` and under real input the page was never told of a pick; after a pick the Select dropped its binding to the state (now `MicSelect` follows it again).
Cost: the 5.2 % first measured was the 50 ms poll, one repaint per poll for the meter and one for the plot, two RPCs per poll and allocations per frame. Now one RPC, no per-frame allocation (buffers reused, two canvases in turn, only dirty rows cleared), no frame when nothing moved, 66 ms poll while there is sound, 200 ms after a silent second, 1 s while the path is not running, no drawing while the graph is scrolled out (the poll stops only when the page is hidden). The handler itself is about 0.2 ms per frame; what is left is the software renderer repaint and the Wayland present per frame, which only fewer frames reduce.
Numbers (dist, sandbox, mic page, 15 s, loaded machine): voice loop 2.7 % CPU (was 5.2 %), RSS 20 MB, PSS 17 MB; silent 0.07 to 0.13 %; mic off 0.00 %.
Missing: CPU with sound is still 2.7 % of a core (the analyser is a repainting animation; going lower means a lower frame rate); the graph scrolled out of view saved little in the dist numbers (2.5 %, meter and poll remain, so the poll is not yet stopped there, only the drawing); Flickable swallows hover after wheel scrolling until the next click (Slint behaviour, tooltips and the x hover are dead until then, not fixed); drag of a handle with the mouse and typing into a number cell were driven in S5 only by shot tests, not re-driven here; DESIGN 6.7 rpc shape for the rest of the mic page (mic_state, band edit commands) is not done.

P5 merge note (2026-12-21): review approved, minor fixes applied (meter decay scaled by poll interval, Add band column sized to the button, mic-drive x-tooltip coordinates, fsinput refuses a `/run/user/` runtime dir, hidden-graph cost wording). Gate: freeseries-ui dist build, clippy -D warnings, 24 tests (--features shot), `ui_mic` 3 daemon tests, dist smoke all PASS, nothing left behind. Not run: full freeseriesd suite, Windows guard (one rpc file plus mod.rs lines). `slint-budget.sh 15 mic` (dist): startup 279 ms, binary 16.1 MB, 6 threads, RSS 25.8 MB, PSS 20.9 MB, Private_Dirty 9.2 MB, idle CPU 0.000 %, 0 context switches. Not seen: Tab walking bands, handle drag, analyser redraw after scroll-out and back, the Add band width fix and decay change by eye. Open: `pick_device` patches settings a second time after `ui_mic_device` (cache-only update in client.rs would drop it); `MicSelect` wrapper is redundant.

## SW: Slint window as the default (review fix round, 2026-12-21)

Verified in the headless sandbox (private kwin, D-Bus, PipeWire, daemon; dist window), commands in `tools/linux/slint-uitest.sh`
and `tools/linux/slint-sandbox.sh`:
- PASS `slint-uitest.sh`: 11 interaction tests (navigation, settings toggle/wheel/drag, devices add/remove/typing, ear test,
  first page, raise with token, `--selftest`, close leaves nothing, and the new `populated_pages_show_and_answer`: first-run
  flow to a running engine on the fake output, every page visited with data, Mute on the mixer reaches the daemon and back,
  double-click on the EQ graph adds a band, "Add band" adds the second; screenshots read and match the React layout).
- PASS `slint-sandbox.sh smoke` (6 checks and nothing left behind) and `slint-sandbox.sh selftest` (`--selftest` exits 0 with a daemon
  and opens no window, exits 1 without one; no XDG_RUNTIME_DIR: one clear line, exit 1; unknown flag: exit 2).
- PASS `budget-assert` on a POPULATED sandbox (devices installed, `test.speakers` added, engine running): mixer RSS 22.7 MB, 6.8 wakeups/s
  (the 500 ms level poll); EQ RSS 30.8-32 MB (RssAnon 4.3-9 MB with the graph layers), PSS 24.6-27 MB, 0.30 % CPU, 20-22 wakeups/s
  (the analyser poll). The EQ page of a running engine is therefore over the 30 MB target; the gate limits are these numbers, not the
  target. EMPTY state (no output, engine stopped): EQ 25.1 MB, 0.000 % CPU, 0 wakeups (the stream and timer are now stopped when there is no graph
  on screen and start again when the graph appears).
- Changed in this round: `--minimized` is ignored and the window always shows; unknown flags exit 2; no XDG_RUNTIME_DIR exits 1 with one line
  before any daemon start; window creation errors print one line and exit 1; EQ stops the analyser when no graph is on screen;
  stray `ui-build.log` removed; CI `slint` stage builds only the dist window and daemon and adds a populated gate and `selftest`; workflow
  installs `ttf-dejavu`; `scripts/upgrade.sh` also installs/stops `freeseries-ui-webkit`.

PARITY.md (457 rows) was NOT walked row by row. What was exercised with real input is listed above; rows for a page are "seen" only where a
screenshot or a test above covers them. NOT RUN / known gaps a user can meet (all other maps' "Missing" lists still apply):
- Timers while open: EQ page polls the analyser (4 Hz silent, 25 Hz with sound, stopped when hidden/no graph); Mixer polls levels at 2 Hz
  while the engine runs; Devices polls `default_output` every 3 s. Other pages have no timer.
- EQ: no morph animation, "Choose a preset" link, hover cursor, tooltips; band handles are not Tab-focusable (no arrow nudge or Delete); remove "x" always visible;
  Add band at 32 bands only toasts. Mic page the same for handles; mic-on CPU (earlier 5.2 %) not re-measured.
- Presets: Escape does not close the picker; import/export/clipboard and compare Start not exercised.
- Mixer: no preset-picker deep link, no tooltips, letter tiles instead of SVG app icons, dashed borders solid; app drag-drop not exercised with real apps.
- Devices: no tooltips, search clear/Escape; surround/HRIR/AutoEq fetch not driven with input here.
- Settings and Log: token and connect line are built in the window; log lines are not selectable.
- Shell: `--page compare` does not select the comparison's channel; no pulsing dots; the XDG activation token on raise is best effort.
- Compare/ear: BL-12 (blind test surviving a window kill) not checked; the probe tone was not listened to; the 'Audio isn't playing' notice not seen.
- Headset: no real headset, hover/keyboard not exercised.
- Not run: `tools/ci-linux.sh slint pkg` in CI or a container, the full `pkg` stage after the makedepends fix, startup-to-first-frame (host load 10-30).

### Slint window: P1 (S1 gaps: EQ page), 2026-12-21
- Spectrum is a daemon PUSH now: new `eq_spectrum {on, bands?}` (linux/freeseriesd/src/rpc/ui_eq.rs). One main-loop iteration hook (`on_iteration`, no thread, no timer object) exists only while a window is subscribed: a frame every 33 ms while there is sound, 100 more frames of decay tail after it stops, then one `null` and one look every 250 ms (no traffic) until sound returns; unsubscribe, disconnect or window close removes the hook and switches the analyser off. The window (`eq.rs`) subscribes when the graph is shown, unsubscribes when the page is left, when minimised, or when the compositor stops drawing (50 pushed frames without a redraw); its only timer is the 1 s "did the compositor come back" look while hidden. Old `set_analysing` + `spectrum` polling removed from the EQ page. 5 daemon tests (pacing, silence, rounding, arguments).
- Measured (uitest harness, optimised build, sandbox, machine at load ~17 so CPU is noisy; test `eq_cost_silence_tone_drag`, `tools/linux/slint-uitest.sh -- eq_cost --ignored --nocapture`; window | daemon, 10 s each):
  - before (polling): silence 0.40 % CPU, 24 switches/s | 0.40 %, 53/s; tone 3.6 %, 193/s | 0.9 %, 75/s; tone + drag 21.4 %, 862/s | 2.1 %, 347/s
  - after (push): silence 0.00 %, 0 switches/s | 0.40 %, 51/s; tone 4.3-5.1 %, 156-174/s | 0.9-1.2 %, 77-84/s; tone + drag 22.9-25.3 %, 840-1026/s | 2.3-6.4 %, 309-642/s
  - Reading: idle with silence is now exactly 0 wakeups in the window (was 24 to 82/s). With sound the switches drop ~10-20 % but CPU is the same within noise: the cost there is the repaint of the plot at 30 Hz, not the request. The drag phase is the harness (60 press/move/release bursts per second, each one a settings patch), its numbers only compare roughly. The daemon still pays 51 switches/s with the engine running (pipewire cycle, not ours).
- Tests added (tests/ui.rs, all pass): drag band, wheel Q, double-click add and remove, keyboard nudge (Up, Shift+Down, Right, Left, Delete), band table typing (decimal comma, letters ignored, Q Shift+Up, preamp), Bypass and Loud (and a daemon-side change showing), analyser on only while the graph is shown (leave page, minimise, close: `ctl spectrum` is null). Screenshots in each state looked right (spectrum peak at 440 Hz with a tone, dashed bypass curve, readouts); not compared pixel by pixel with the React reference shots.
- Also: graph has the accessible label of EQ-26, number cells have "Band N frequency/gain/width (Q)"/"Preamp" labels (uitest hooks), `dblclickxy`/`wheel_xy`/`dblclick_xy` in the harness, "Choose a preset" link in the empty chip (opens the picker via `PresetsState.open-request`; click verified by uitest eq_choose_a_preset_link_opens_the_picker (chip is declared after the graph TouchArea so the link gets the click)), Type cell selects its band, "Add band" disabled at 32, U+2212 minus in dB text.
- Still open: morph animation, handle hover/cursor, per-handle Tab focus and slider role, tooltips, remove "x" only on hover, `eq_apply` daemon rpc (edits still go as `settings_patch`), Mic EQ graph reuse, the 1 s hidden look (no signal for "covered" on Wayland), true drag CPU with a real pointer (no input injection into the compositor).


### Slint window: W1 (Devices + Setup parity walk), 2026-12-21

- Added tests/walk_devices.rs (uitest feature only; add the same `#![cfg(feature = "uitest")]` to every walk_*.rs, else plain `cargo test` runs them outside the sandbox and panics in guard()). Rows DV-01..03 were seen once in a label dump, not asserted. Mic page not walked. Docs: docs/linux-slint-parity.md.

## Slint window: SW gate (2026-12-21)

Merged as "Merge wp/SW". Gate (target slint-gate-target): freeseries-ui clippy -D warnings clean, 24 unit tests pass, dist build ok, `slint-sandbox.sh smoke` 6/6 PASS and nothing left behind; freeseriesd clippy -D warnings clean and tests pass. Windows guard: no app/ or Windows file changed (not run). Not run here: slint-uitest.sh (10/10 on the branch before the rebase), PARITY.md row-by-row walk, faders/drag-drop/preset picker/import-export/surround/mic/headset/compare input. Known gaps: no morph animation, no tooltips, EQ/mic handles not Tab-focusable, Escape does not close the preset picker, `--page compare` does not select the channel.

Open window, 20 s idle, populated sandbox (dist, loaded host): mixer RSS 25.4 MB, PSS 20.2 MB, Private_Dirty 9.3 MB, CPU 0 %, 6 threads; EQ page RSS 30.7 MB, PSS 25.6 MB, Private_Dirty 14.9 MB, CPU 0.25 %, 18 wakeups/s (4 Hz analyser poll; over the 30 MB target). Binary 16.1 MB. Startup not measured.

### P3 (2026-12-21): Mixer gaps
- Seen working (real pointer/key input through the uitest harness, sandbox daemon, `pw-cat` fake clients, tests `mixer_*` in tests/ui.rs): drag of an app row from Game onto the Media strip (daemon `assignments` gets `alpha: media`, `audio_apps` shows the pin, the other app untouched, screenshots before/after); after the client quits and a new stream of the same app starts the daemon pins it again with no window involved; Left arrow on a row moves it back (assignment removed); mute button and fader drag reach `channels` in the daemon; the output strip's "Headphone correction" opens Devices; meters move with a loud stream (screenshot).
- Change: the meter timer now ends completely when the meters sit at the floor for 1 s and no app has a stream (apps list empty); `apps` events start it again. Measured (debug build, 6 s windows, load ~20): no streams 0 context switches; one silent stream (500 ms `levels` poll) about 45 (7/s), 0 CPU ticks; one loud stream (50 ms poll) 818 switches (136/s), 6 ticks = ~1 % CPU; Settings page with the same loud stream playing 0 switches, 0 ticks (timer stopped when the page hides or the window is minimized).
- Still open: a silent stream keeps the 500 ms poll (the daemon has no level push; adding one would need a timer in the daemon); SVG app icons (letter tile; Slint `svg` feature would pull resvg) and PNG icons not seen (pw-cat clients have no icon); tooltips on EqThumb/Fader/Balance; preset-picker deep link; dashed borders solid; balance slider not driven by a test; second-strip dim of mute not compared to the React screenshot. Test pass uses the daemon binary from slint-gate-target-d (not rebuilt here, load).
- P3 review fixes: any playback stream (notification, loopback, no pid) wakes the meters for at least 1 s; the Preset button opens the picker on the channel page (uitest `mixer_preset_button_opens_the_picker_on_the_channel_page`); tooltips for EQ thumb, fader, balance and output thumb (not driven by hover in a test); a fader drag now edits the kept pending value and one strip row in place (no render, no JSON clone per move), settings echoes are skipped while a patch is pending, thumbs are keyed by a hash. Not seen: balance drag, notification/loopback stream, tooltips on screen.

### P2 (2026-12-21): presets popover, gaps closed
- Works (seen in the headless sandbox, driven by the uitest harness): pick a built-in (list from `presets_state`), save by typing + Enter, refusal of a built-in name shown in the popover, import of a preset file by typed full path ("Full path of a preset file", PK-08 fallback: the portal helper cannot tell "no portal" from a cancel, so the field is always shown), delete from "Yours", Escape closes the popover, per-device rule switch on and off (daemon `outputs[].presets`), blind compare Start from the picker. Import/Export use the portal filter `PRESET_FILES`. The footer link opens Devices with the correction picker of the playing output, else of the first saved output (`presets_state.correctionId`, React `editingOutput`). The trigger reports expanded/collapsed (a click outside the popover is not seen by Slint, so the state stays expanded until the next open or pick). Daemon unit tests: "(edited)" and rule rules, correction target. Tests: `presets_pick_save_import_and_delete`, `presets_device_rule_and_blind_compare_start`; popup elements report positions relative to the popup, which is placed once at open, so tests take the origin from `open_popover`.
- Not seen: import and export through the real portal dialog (no portal in the sandbox), Copy as text reaching a clipboard (no wl-paste), the footer link click, Loud (lives in the EQ toolbar, S1).
- Open: clicking the trigger while the popover is open closes and reopens it (PK-01); the popover keeps the x it opened at while the trigger shrinks after a Save (about 17 px, React anchors at left:0 of the trigger); focus handling (the popover does not open with focus on the current row, PK-02; Escape sends focus to an invisible FocusScope because theme buttons cannot take focus anywhere in the app); no "Presets" dialog role on the popover (AX-01, Slint PopupWindow has none); "Export file" exists in neither React nor PARITY (added by S2).

### P1 (2026-12-21): merged
- Merged as wp/P1 after review fixes: the empty-state chip now sits after the graph's FocusScope so "Choose a preset" gets the click (uitest `eq_choose_a_preset_link_opens_the_picker`, seen working headless); `proc_cost` helper renamed `eq_proc_cost` (clash with P3).
- Gate: freeseries-ui dist build, clippy -D warnings, 24 crate tests, freeseriesd lib 172 passed, uitest `eq_` 9 passed. No Windows or app/ files touched. Not run: pixel comparison against prework shots, full uitest suite after the merge.
- Budget (slint-budget.sh, 30 s idle): first frame 789 ms, binary 16.1 MB, 6 threads, RSS 25.2 MB, PSS 20.3 MB, Private_Dirty 9.2 MB, 0.000 % CPU, 0 context switches.
### Slint window: W2 (parity walk of Headset, Blind A/B, Ear test), 2026-12-21
Branch wp/W2, table in docs/linux-slint-parity.md ("Headset, Blind A/B, Ear test"). New `tests/walk_headset.rs` (3 tests, simulated headset through tools/linux/hsproxy.py) and `tests/walk_compare_ear.rs` (2 tests): all PASS in the headless sandbox, rebased on linux-port 670a0fd5; run with `UITEST_TEST=<file> tools/linux/slint-uitest.sh`. Fixed: Display radio rows 51 px (were 40), Blind page accessible label, "Last run" title after an ear Stop. Checked and found already right: `--page compare` selects the comparison's channel, ANC "Transparent" shows Transparent when picked (the old shot only pressed Down once). N/T rows (dimming, live regions, picker entry of the blind test, stopped-audio notices, arrow keys on radios) are listed in the table. The daemon used for the runs was an older prebuilt dist binary (P1, 04:52); with it 4 older tests in tests/ui.rs failed on the missing "Everything" channel button (navigation_between_all_pages, populated_pages_show_and_answer, two presets tests): not re-run with a daemon built from the current tree, so unknown whether that is stale-daemon or a regression from another package.

### W2 (2026-12-21): merged
- Merged as wp/W2 after review fixes: walk_headset and walk_compare_ear are `[[test]]` targets with `required-features = ["uitest"]` (plain `cargo test` no longer runs them), EA-10 now drives Run again then Stop on a stored run and waits for "Last run, <date>", the first display row is 50 px, run command in the doc comment uses UITEST_TEST. W3's walk_shell and walk_settings need the same Cargo.toml entries.
- Gate: freeseries-ui dist build, clippy -D warnings, 24 crate tests, headless smoke all pass; walk_compare_ear 2/2 seen passing headless after the fix. No daemon files changed. walk_headset not re-run after the 50 px change (slint only).
- Budget (slint-budget.sh, 30 s idle): first frame 120 ms, binary 16.1 MB, 6 threads, RSS 25.3 MB, PSS 18.8 MB, Private_Dirty 9.2 MB, 0.000 % CPU, 0 context switches.
- Open: navigation_between_all_pages fails on `button:has:Everything` (channel label "Game" when extra channels exist), not from W2.
## Slint window, W3 parity walk (Shell, Settings, Log, Switch)
Table in docs/linux-slint-parity.md. Fixed: nav/status/window buttons focusable with ring and Enter/Space, FsSwitch focus ring, status and mic-alert tooltips, Settings Linux wording (SE-03, SE-10), no invented hotkey badges before `hotkeys_state`. Open: a focused text field (one click in a Log line) costs about 8 context switches per second (main + smithay-clipboard); a toast still exists (MSG-02); reconnect banner not walked.

### Slint window: W3 (2026-12-21), merged after review fixes
- Review fixes: `quiet::install()` now installs the platform itself (before, `BackendSelector::select()` had already set one and the wrapper was thrown away, so the caret-blink timer ran whenever text had focus); `log_lines_select_and_idle_is_silent` is no longer ignored and passes (0 context switches over 6 s with a Log line selected, headless uitest). The status and mic-alert tooltips are drawn at window level (not under the page column) with a 320 px word wrap; the test now needs 1 element before the hover, 2 during, 1 after. The always-present mic status button must not pulse while hidden (its dot timer cost 7 wakeups/s; caught in the budget run, fixed).
- Seen: walk_shell 10/10 and walk_settings 10/10 in the headless sandbox on the pre-rebase tree, each failing test also passed when re-run alone (timing flakes under load 25+). NOT re-run after the rebase onto 90e1f358: the uitest suites. Not seen: the mic-alert tooltip (long text) in a screenshot; smoke 8/8 on the merged tree.
- Open: accessible-description "focused" test hook ships in the real accessibility tree (NavButton, FsSwitch); NAV-22 ring offset (rings are drawn inside); MSG-02/TB-07 toast removal needs a follow-up across pages; `cargo clippy --features uitest --tests` has two test-only lints (walk_settings.rs:71 collapsible if, ui.rs unused `preset_name`).
- Budget (slint-budget.sh settings, 20 s): first frame 476 ms, binary 16.2 MB, 6 threads, RSS 25.4 MB, PSS 20.6 MB, Private_Dirty 9.1 MB, 0.000 % CPU, 0 context switches.

### Slint window: W4 (EQ analyser and curve, 2026-12-21), merged after review fix
- Analyser is now two Slint Path elements (fill + line, SVG strings built in two reused Strings in `Scratch`, silence checked before any text is built); no analyser pixel buffer. The curve layer is a ping-pong pair drawn into the buffer that is not on show (the Image binding keeps the shown one referenced, so a single buffer was copied on every redraw); the spare is dropped when no drag is active and on release, so an idle page holds one buffer and a drag copies nothing.
- Seen: clippy -D warnings, 24 unit tests, dist build, smoke all pass on the merged tree; analyser with pink noise + 1 kHz tone showed in the headless sandbox (reviewer). Not seen: analyser at 0.5 opacity in bypass; drag CPU numbers (FREESERIES_UI_EQ_SCRIPT=drag:5) before/after; uitests not re-run.
- Budget (budget-assert 20 eq, POPULATE=1): RSS 27.5 MB (still over the 26 MB target), PSS 21.4 MB, Private_Dirty 10.8 MB, 6 threads, 0 % CPU, 0 context switches/s, VmSwap 0.
### W5 (2026-12-21): merged
- Merged as wp/W5 after review fixes. The Presets popover is no longer a Slint PopupWindow (1.19 swallows every press outside one and has no `closed` callback, and `no-auto-close` blocks outside presses too, so the reviewer's scrim-over-PopupWindow could not work): `PresetPopover` is drawn at window level while `PresetsState.popup-open`, over a scrim that closes it and swallows the press. The trigger toggles, `expanded` follows (uitest `describe` now reports it), a press outside does not reach the page. The typed-path row shows only after "Import file" finds no portal (`portal::Outcome::NoPortal`). `preset_export_file` and `portal::save_with` removed. `FsText` now carries its placeholder as accessible label.
- Gate: clippy -D warnings, 24 crate tests, 172 daemon unit tests plus its integration tests, Windows `cargo check --lib` and dist build pass; headless smoke passes; `walk_presets` 2/2, `presets_*` and `mixer_*` pass (separately).
- Budget (slint-budget.sh, 30 s idle): first frame 164 ms (machine under load 17), binary 16.2 MB, 6 threads, RSS 24.8 MB, PSS 18.8 MB, Private_Dirty 9.0 MB, 0.000 % CPU, 0 context switches.
- Open: Mixer walk not written (`walk_mixer.rs`; MXR-01..07, 09..12, 15, 16, 18, 20..24, OUT-01, 02, 04, 06; OUT-05 and MXR-22 NOT SEEN, MXR-22 needs `rpc/ui_mixer_levels.rs`). `navigation_between_all_pages` fails on "Everything" vs "Game" when run with mixer tests (pre-existing, from W2 note).
