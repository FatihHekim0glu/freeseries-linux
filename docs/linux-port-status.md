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
