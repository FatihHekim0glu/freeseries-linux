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
- **Concurrent sandboxes.** Other jobs may run their own sandboxes on this machine at the same time; one from `~/.cache/freeseries-wt/prework/routing-defaults` was running during this gate. Each sandbox has its own runtime dir, so they do not interact. Never `pkill pipewire` or `pkill wireplumber` by name; signal only the `SANDBOX_*_PID`s you started.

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
