# FreeSeries on Linux: port plan (2026-12-19)

Target: a one-to-one Linux port of FreeSeries 0.3.0 for PipeWire and WirePlumber on CachyOS/Arch with KDE Plasma (Wayland). It has the same features as the Windows README and is as light as we can make it. Branch: `linux-port`. The Windows build must keep compiling and upstream merges must stay cheap.

This plan merges three competing designs (min-ram, one-to-one, linux-native) and fixes every flaw the reviewers found. The base is **min-ram**: a headless Rust daemon with a UI that runs only on demand. **linux-native** contributes the staged migration and the golden fixtures. **one-to-one** contributes the upstream-first refactors and the Windows guard. Section 2 lists what came from where.

Marking used in this document:
- **[verified]**: checked on this machine (PipeWire 1.6.12, WirePlumber 0.5.21, Plasma 6.8.4), in an installed header or script, or by a reviewer running a private PipeWire instance.
- **[verify]**: reasoned but not run. Every [verify] item is turned into an acceptance check in some work package.
- Nothing has been compiled yet: Rust, Node and WebKitGTK are not installed (section 16).

---

## 1. Hard requirements and how the plan meets them

| Requirement | How it is met | Where |
|---|---|---|
| (a) Parity with every feature in the Windows README | Section 3 maps each README feature to its Linux implementation and its work package. Deliberate deviations are listed in section 14. | §3, §14 |
| (b) Minimal RAM: the always-running part is a small headless Rust daemon with no GUI toolkit, every window is a separate process that fully exits when closed, idle RSS budgets are stated | `freeseriesd` links only libpipewire, libdbus-1 and libc. The React UI is a thin Tauri client that exits when its window closes (end of Stage 2). The budgets are enforced by tests. | §4, §13 |
| (c) The Windows build keeps compiling | Changes to shared files are mostly in-file `#[cfg(windows)]` attributes and additive new files. Neutral refactors go upstream first. Every work package runs `cargo check --target x86_64-pc-windows-gnu` locally, and Windows CI is the final authority. | §5 |
| (d) Coexist with, or cleanly take over from, arctis-sound-manager | When ASM is detected, FreeSeries runs a read-only "coexist" mode. "Take over" is an explicit, reversible action through systemd. FreeSeries never touches ASM's files. | §12 |
| (e) Work packages for one agent each, with file ownership, dependency order and a headless acceptance check | 31 work packages (WP00–WP30), each owning a set of files. The ownership rules are in §18 and the waves in §19. | §18, §19 |

---

## 2. Decisions at a glance

| # | Decision | Taken from | Reviewer flaw it fixes or avoids |
|---|---|---|---|
| D1 | **Two processes:** `freeseriesd` is a headless daemon run as a systemd user service. `freeseries` is the React UI in a thin Tauri/WebKitGTK client that exits on close. No watchdog process. | min-ram, linux-native | one-to-one's 150–245 MB resident WebKit |
| D2 | **Staged migration.** Stage 1: the UI talks to the daemon over a socket but still runs its TypeScript policy, and stays resident while it does. Stage 2: the policy moves into the daemon one area at a time, controlled by `owns` flags; when every area has moved, the UI exits on close. The socket transport is built once, never twice. | linux-native, refined | min-ram's big-bang WP16; linux-native's "transport built twice" |
| D3 | **TypeScript policy extracted first.** App.tsx's policy closures become pure exported functions in `policy.ts` (no behaviour change, upstream-first), so a Node exporter can write golden JSON fixtures for the Rust port. | new | min-ram's WP11 fixtures were impossible ("closures inside App()") |
| D4 | **PipeWire graph:** three `support.null-audio-sink` channel sinks and one `Audio/Source/Virtual` mic, all owned by the daemon's client (`object.linger=false`). One engine `pw_filter`, created with **`pw_filter_new(core)`** on the shared core. Explicit `link-factory` links managed by a desired-state reconciler. | all three, plus fixes | `pw_filter_new_simple` creates a second context and client, so `cpu.zero.denormals` does not reach it **[verified]** |
| D5 | **OS volume follow:** `monitor.channel-volumes=false` on the channel sinks. The engine applies own × Main gain from Props with the existing `ramp`, exactly as native.rs does. | min-ram, one-to-one | linux-native's unramped server-side volume (zipper noise) |
| D6 | **Persistent virtual mic** `freeseries.mic`. It exists while the daemon runs and the mic is set up, and outputs silence when the mic is off, as an idle VB-CABLE does. Links go to `input_MONO`. It has `monitor.channel-volumes=true` so the KDE mic-mute key works. Volume is held at 100 %; mute is respected. | one-to-one, linux-native, fixes | min-ram's mic disappearing (Discord fell back to the raw mic); wrong port name `playback_MONO` |
| D7 | **Idling** uses `node.passive=true` on our filters, never `link.passive`. The mic DSP is passive unless meters, the analyser or "hear yourself" need it. The engine is active by default, matching Windows keep-awake; "Let the output sleep" sets the engine passive. | fixes | `link.passive` is ignored by link-factory at creation **[verified]** |
| D8 | **Neither `node.latency` nor `node.always-process`** is set on any of our nodes. | fixes | `node.latency=480/48000` forced the quantum to 256 (power-of-two quantum) **[verified]**; always-process kept the engine scheduled while unlinked |
| D9 | **Feedback-loop guard:** an output whose audio would come back into a `freeseries.*` sink is rejected, for example a HeSuVi filter-chain input whose output stream follows the default. | fix | all three designs |
| D10 | **Output mapping by position:** FL←L, FR←R, MONO←(L+R)/2. When there is no FL/FR (pro-audio sinks), AUX0←L and AUX1←R. Every other position stays unlinked, so it is silent. | fix | linux-native silenced AUX-only sinks; min-ram linked FL/FR only |
| D11 | **D-Bus over libdbus** (`dbus` and `dbus-crossroads` crates) on the PipeWire main loop. One connection carries the tray (StatusNotifierItem and dbusmenu), the portal, notifications and systemd. No tokio, no zbus. | min-ram | linux-native had 7–8 threads and two zbus code copies; one-to-one had two zbus majors |
| D12 | **Headset over raw hidraw** (libc only), with inotify hotplug on `/dev` that includes `IN_ATTRIB`, so it starts once udev's uaccess ACL is in place. Detects other processes holding the device and drops to read-only. | min-ram, linux-native | netlink uevents arrive before the ACL (linux-native) |
| D13 | **Per-app routing:** `default` metadata key `target.object` set as `Spa:Id` to the sink's object.serial; deleting the key unpins. WirePlumber persists the choice per app. | all three **[verified]** | — |
| D14 | **Default output:** `default.configured.audio.sink`; all three Windows `Role`s map to that one key. `handback.rs` is reused unchanged. Crash hand-back is free through WirePlumber's default history. | all three **[verified]** | — |
| D15 | **PipeWire restart:** the daemon exits with code 75 and systemd restarts it (`Restart=on-failure`). The UI client reconnects with backoff. | linux-native, plus UI reconnect | linux-native's missing UI reconnect |
| D16 | **Device identity:** ids are `pw:<node.name>`. `DeviceInfo` gains `role` (`main`, `media`, `chat`, `mic`, `micFeed`), which is serialised, and `usb` (`(vid, pid)`, which is not). Bluetooth and PCI nodes get `usb=Some((0,0))`, so HID state never gates them. | one-to-one, linux-native | — |
| D17 | **Volumes of the virtual nodes** are persisted by WirePlumber's state-stream, not by us. | fix | one-to-one's racing `devices.json` store **[verified]**: state-stream restores Props for `Audio/*` nodes that have no routes |
| D18 | **OLED text:** a dev-only generator turns Noto Sans into glyph tables at the sizes screen.ts uses (bold 11/13/30 px, regular 11 px); the tables are committed as rodata. Noto Sans is what canvas `sans-serif` resolves to on this machine (`fc-match`, package noto-fonts) **[verified]**, so the output matches Stage-1 captures. No runtime font engine. | fix | fontdue's heap (linux-native); Spleen's mismatched look (min-ram) |
| D19 | **Upstream-first neutral refactors:** `chain.rs`, `mic::Voice`, RT hygiene, `DeviceInfo.role`/`usb`, headset hooks, blocking accept in `agent.rs`, the `failing.rs` split, and `policy.ts`. | one-to-one | keeps the fork's diff small |
| D20 | **Tray, hotkeys, autostart:** our own SNI with `ProvideXdgActivationToken`; the XDG GlobalShortcuts portal plus a `freeseriesd action …` CLI fallback; a systemd user unit toggled over D-Bus. | min-ram | Tauri's Linux tray has no left click and no tooltip |
| D21 | **Release builds** use a `dist` cargo profile (fat LTO, panic=abort, strip), so the existing `release` profile, and with it Windows, does not change. | fix | changing the root release profile would also change Windows |

---

## 3. Feature parity matrix (README → Linux)

| README feature | Linux implementation | WPs |
|---|---|---|
| Parametric EQ on everything you hear: peak and shelf bands, preamp, peak limiter, "Loud", APO text import and export, live spectrum | `eq.rs`, `spectrum.rs` and `probe.rs` unchanged; the DSP order is shared through `chain.rs`; the engine `pw_filter` runs in PipeWire's RT data loop; taps are allocated only while analysing | WP02, WP03, WP09 |
| Mixer: Game, Media and Chat with their own volume and EQ | Three null sinks `freeseries.main`, `freeseries.media`, `freeseries.chat` (descriptions "FreeSeries", "FreeSeries Media", "FreeSeries Chat"); per-channel `ChannelChain` | WP07, WP09 |
| Drag Discord onto Chat; pins survive a restart | `target.object` metadata (serial) plus WirePlumber's per-app restore; FreeSeries re-pins by saved app name (event-driven in Stage 2) | WP10, WP22 |
| Volume keys, the taskbar slider and mute move everything; a channel's own slider moves that channel | KDE's volume keys act on the default sink, which is FreeSeries Main. The engine reads each sink's Props: main gets its own gain, the other channels get own × Main. Ramped. | WP07, WP09 |
| Headphone correction per output from AutoEq | Stage 1: the UI fetches it as today. Stage 2: the daemon fetches with `curl` (no TLS stack in the daemon) and caches in `$XDG_CACHE_HOME` | WP23 |
| Outputs that follow you: an ordered list; headset off moves audio to the monitor and back | `engine.rs` unchanged. `Presence` uses the USB id from the PipeWire device props, falling back to the name. Registry events poke the engine. | WP04, WP09, WP13 |
| Per-output preset rule ("On this device") | `followOutput`, ported to Rust in Stage 2 | WP21 |
| Blind A/B, level-matched | UI-interactive; the comparison is a plan override held by the daemon | WP21 |
| Ear test | `Dsp::probe_into` unchanged; the probe is never skipped as silence and is not scaled by Main's volume | WP09 |
| Microphone: RNNoise, strength, volume −12 to +12 dB (system slider held at 100 %), mic EQ, hear yourself, "FreeSeries Mic" for Discord | `freeseries.mic` (Audio/Source/Virtual) fed by the `freeseries.voice` pw_filter running `mic::Voice`. Hear yourself is two links, not a stream. No VB-CABLE. | WP03, WP07, WP12 |
| Headset plugins: Arctis Nova Pro Wireless battery, mute, dial, OLED (time, battery, preset) | `headset.rs` and the model tables unchanged; hidraw transport; OLED renderer in Rust (Stage 2) with ext-idle-notify for burn-in blanking | WP04, WP13, WP22, WP24 |
| Tray (switch outputs and presets), hotkeys, start with Windows | SNI tray with tooltip and left click; GlobalShortcuts portal; "Start on login" through a systemd user unit | WP14, WP15, WP23 |
| AI agent (MCP): spectrum, mic spectrum, save curves, blind A/B, ear test, set EQ, `get_state` with spatial and headset state | `agent.rs` reused byte-for-byte via `#[path]`. Stage 1 forwards to the UI (as on Windows); Stage 2 has `agent.ts` ported to Rust with identical tool JSON | WP05, WP16, WP25 |
| EQ after Dolby Atmos or DTS (the headline) | Linux has no Atmos or DTS. Level 1: detect a user spatializer (a PipeWire filter-chain such as HeSuVi) that feeds a FreeSeries channel, set `spatial=true`, keep the "applied twice" warning. Level 2 (optional): an in-process HRTF filter-chain per channel, ahead of the EQ. | WP06, WP27 |
| Default output while audio runs; handed back on stop, quit or crash | `PwDefaults` plus the unchanged `handback.rs`; on a crash, WirePlumber's history fallback | WP11 |
| Closing the window leaves audio running in the tray | The daemon owns audio; the window is a separate process | D1 |
| Setup with one admin prompt | No driver and no admin. The sinks are created at runtime and the udev rule ships with the package. "Add channel" is instant. | WP07, WP28 |
| `npm run upgrade` | `scripts/upgrade.sh` (makepkg, then restart the user unit) | WP28 |
| A dev build runs next to the installed one | `FREESERIES_INSTANCE=dev`: node names `freeseries-dev.*`, socket `freeseries-dev/`, MCP port 47631, no HID writes, never opens the mic path | WP06 |
| Measured added latency | Expected 0 added quanta when the real sink drives the graph **[verified: 0 samples]**; measured again in WP30 | WP09, WP30 |

---

## 4. Process model

```
systemd --user
 └─ freeseriesd.service           headless; links libpipewire-0.3, libdbus-1, libc; no GTK, WebKit, tokio or zbus
     threads: main         pw_main_loop: PipeWire core + registry, libdbus fd, UI socket and clients,
                           signalfd, timerfds, Wayland fd (only while idle detection is needed)
              data-loop.0  libpipewire's RT thread (module-rt/RTKit, SCHED_FIFO): engine and voice process()
              engine       engine.rs control thread (unchanged logic; Linux Timing retry 500 ms / watch 30 s + poke)
              headset      headset.rs worker: poll() on hidraw, inotify, eventfd; 0 wakeups while absent
              agent        only while agent access is on (blocking accept); connection threads are short-lived
 └─ app-dev.freeseries.app@N.service   the UI, started on demand (tray click, app menu, an agent tool that needs a page)
     freeseries (Tauri thin client) + WebKitWebProcess + WebKitNetworkProcess
     Stage 1: stays resident while it runs the TS policy (close = hide). Stage 2: close = exit; all three processes end.
```

System services we only add objects to: pipewire (our 4 adapter nodes and our links live in the server), wireplumber (linking, defaults, per-app persistence), pipewire-pulse (Discord and browsers), xdg-desktop-portal-kde (shortcuts), kded6/plasmashell (StatusNotifierWatcher, notifications).

**Daemon startup**
1. Connect to PipeWire, retrying for 10 s before exiting with 75.
2. Wait for the registry and metadata roundtrip.
3. Load settings and state.
4. Create the channel sinks (count from state) and `freeseries.mic` if the mic is set up.
5. Start the headset thread, the D-Bus objects, and MCP if it is enabled.
6. `Engine::start` with the last plan (Stage 1: `last_plan.json`; Stage 2: derived from settings). Audio therefore starts at login before any UI exists, which was the point of the Windows logon task.
7. `sd_notify(READY=1)`.
8. Stage 1 only: launch the UI hidden (`--minimized`), because the policy still lives there.

**Exit paths**

| Event | What happens |
|---|---|
| Tray "Quit" | The Windows quit sequence: `release_apps`, `Handback.away`, `Headset::stop` (dial off, OLED release), exit 0, so systemd does not restart it. |
| SIGTERM, SIGINT or SIGHUP (logout, `systemctl stop`) | Session end: `Headset::stop`, flush settings, exit 0. No default writes; WirePlumber's history covers the gap and re-selects FreeSeries Main at the next start. |
| PipeWire disconnect (EPIPE) | Exit 75; systemd restarts after 1 s. `ExecStopPost` skips the headset release for code 75. |
| Crash | The sinks vanish, WirePlumber falls back, systemd restarts, and `ExecStopPost=freeseriesd headset-release` clears a frozen OLED, but only if this instance owned the headset. |

---

## 5. Repository layout and the Windows build

### 5.1 Layout

```
Cargo.toml                       root package `freeseries` + [workspace] members [".", "linux/freeseriesd"],
                                 default-members ["."], exclude ["app/src-tauri"], [profile.dist]
src/                             neutral modules + cfg(windows) backends (in-file cfg, few moves)
  chain.rs (new, neutral)        DSP order shared by native.rs and the Linux engine
linux/freeseriesd/               lib + bin crate, Linux only (other OSes compile to a stub main)
  src/main.rs                    run | ctl <cmd> [json] | action <id> | headset-release
  src/lib.rs                     declares every module up front (stub files, see §18)
  src/shared.rs                  #[path] includes of app/src-tauri/src/{agent,handback,failing}.rs
  src/pw/{mod,registry,metadata,nodes,props,filter,links,backend,loopguard,routing,defaults,mic,spatial}.rs
  src/{rt,engine_host,state,paths,log,hid,headset_host,icons,follow,mcp,idle,ui_launch,asm}.rs
  src/dbus/{conn,sni,menu,notify,systemd,portal}.rs
  src/ipc/{mod,client}.rs        UI and CLI socket
  src/rpc/{mod,engine,defaults,setup,apps,mic,headset,input,desktop,agent,info,settings,spatial}.rs
  src/policy/{mod,settings,plan,follow,eqmath,microute,placement,dial,tray,actions,autoeq,screen,oled_font}.rs
  src/policy/agent/{mod,tools,instructions}.rs
  tests/ (sandbox_*.rs are #[ignore]; fixtures/ holds scrubbed pw-dump and TS golden JSON)
  examples/{headset_probe,oled_probe,latency,soak}.rs
app/src-tauri/                   own workspace; lib.rs gains `#![cfg(windows)]`; Linux thin client in src/linux_client.rs
app/src/                         React UI; platform.ts, policy.ts (new), role-aware devices.ts, Linux transport in api.ts
packaging/{arch,systemd,udev,desktop,icons}/
tools/pw-sandbox/, tools/budget.sh, tools/ci-linux.sh, tools/linux/, tools/oled-glyphs/ (dev-only, excluded)
```

### 5.2 Changes to upstream files (the merge surface)

| File | Change | Kind |
|---|---|---|
| `Cargo.toml` | `windows`, `cpal` and `hidapi{windows-native}` move under `[target.'cfg(windows)'.dependencies]`, the `wasapi` dev-dependency under the cfg(windows) dev-dependencies; add `[workspace]` with `exclude=["app/src-tauri"]` (otherwise the app crate would think it is a member) and `default-members=["."]` (so `cargo test --lib` at the root still tests only the root package); add `[profile.dist]` | fork |
| `src/lib.rs` | `#[cfg(windows)]` on `native`, `wasapi`, `idle`; add `pub mod chain;` | fork |
| `src/default_output.rs`, `src/routing.rs`, `src/mic.rs`, `src/headset.rs` | In-file `#[cfg(windows)]` on Windows imports, impls and tests (`routing.rs`'s `raw-dylib` block is the hard blocker). Neutral items stay. | fork |
| `src/main.rs` (dev CLI) | Windows subcommands become cfg(windows); on Linux, a stub that points to `freeseriesd ctl` | fork |
| `src/engine.rs`, `src/eq.rs`, `src/spectrum.rs` | RT hygiene (no allocation in `take_changed`/`retune`), lazy taps, named thread, `Engine::poke`, `Engine::on_status`, `DeviceInfo.role`/`usb` + `Default` | upstream-first |
| `src/native.rs`, `src/mic.rs` | Use `chain.rs` and `mic::Voice` (pure extraction, golden-tested); `ramp` moves to `chain.rs` | upstream-first |
| `src/headset.rs` | `HidLink::interrupter()` and `HidTransport::idle()` default methods (Windows keeps its 100 ms LISTEN); `Presence` by USB id; `interface_number("mi_04&col01") -> 4` | upstream-first |
| `app/src-tauri/src/agent.rs` | Blocking `accept` woken by `shutdown()` on Drop (no 50 ms polling); `respond()` moves the body instead of cloning it | upstream-first |
| `app/src-tauri/src/failing.rs` (new), `lib.rs` | `Failing` and `HICCUP` split out of lib.rs with their test | upstream-first |
| `app/src-tauri/src/lib.rs` | One line, `#![cfg(windows)]`, so the whole Windows shell is unchanged | fork |
| `app/src-tauri/src/main.rs`, `Cargo.toml` | cfg dispatch to `linux_client`; Windows-only dependencies (`freeseries`, `tray-icon`, plugins) under cfg(windows) | fork |
| `app/src-tauri/tauri.linux.conf.json` (new) | JSON merge-patch overrides (no `resources`, PNG/SVG icons); `tauri.conf.json` itself is untouched | additive |
| `app/src/*` | `platform.ts`, `policy.ts` (new), role-aware `devices.ts`, a per-platform copy table, Linux transport and mocks in `api.ts`. Windows strings stay byte-identical (checked by a test). | upstream-first / fork |
| `.github/workflows/linux.yml` (new) | `build.yml` is untouched | additive |
| `examples/` | **Untouched.** Linux acceptance uses `--lib` and `-p freeseriesd`, as Windows CI does. | — |

### 5.3 Windows guard (every work package that touches shared code)

- `rustup target add x86_64-pc-windows-gnu`, then `cargo check --release --lib --target x86_64-pc-windows-gnu` at the root. It does not link, so `raw-dylib` is fine. The windows, cpal, hidapi and nnnoiseless crates are pure Rust.
- `app/src-tauri` on Windows: authoritative only on Windows CI. `build.yml` triggers on master and tags only, so run it on the branch with `gh workflow run build.yml --ref linux-port`, which needs the user's approval because it pushes. A local `cargo check --target x86_64-pc-windows-gnu` there needs a mingw `windres` for tauri-build and is optional.
- `git diff master -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml` must stay empty.

---

## 6. The PipeWire graph

### 6.1 Nodes the daemon owns

All are created by the daemon's single client with `object.linger=false`, so they vanish with the process.

**Channel sinks**, one per configured channel (main first, then media, then chat, as on Windows):
```
pw_core_create_object("adapter", {
  factory.name=support.null-audio-sink   media.class=Audio/Sink   audio.position=[FL FR]
  node.name=freeseries.main|freeseries.media|freeseries.chat
  node.description="FreeSeries"|"FreeSeries Media"|"FreeSeries Chat"   node.nick=<same>
  freeseries.role=main|media|chat         device.icon-name=dev.freeseries.app
  node.virtual=true   monitor.channel-volumes=false   # monitor = raw signal, like WASAPI loopback; we apply gains [verified]
  priority.session=0  priority.driver=0                # never auto-default, never the driver: the real sink drives
  object.linger=false })
```

**Virtual mic** (exists while the mic is set up and the daemon runs):
```
factory.name=support.null-audio-sink   media.class=Audio/Source/Virtual   audio.position=[MONO]
node.name=freeseries.mic   node.description="FreeSeries Mic"   freeseries.role=mic
monitor.channel-volumes=true   # capture_MONO then honours the source's mute (KDE mic-mute key) [verify in WP07]
priority.session=0  priority.driver=0  object.linger=false
ports [verified]: input_MONO (in, we link to it)   capture_MONO (out, apps record it)
```

**Engine filter:** `pw_filter_new(core, …)` plus `pw_filter_add_listener`, never `pw_filter_new_simple`, and `PW_FILTER_FLAG_RT_PROCESS`.
```
node.name=freeseries.engine  media.type=Audio  media.category=Filter  media.role=DSP
node.autoconnect=false  node.passive=false (true in "Let the output sleep" mode)  freeseries.role=engine
inputs  <role>_FL, <role>_FR  (F32 DSP mono ports, one pair per channel in the plan)
outputs one port per mapped target position (D10): out_FL/out_FR, or out_MONO, or out_AUX0/out_AUX1
no node.latency, no node.always-process
```

**Voice filter (mic DSP):** `node.name=freeseries.voice`, ports `in_MONO` and `out_MONO`. `node.passive=true` unless the mic meters, the analyser or "hear yourself" are on; toggled with `pw_filter_update_properties`.

The daemon's `pw_context` sets `cpu.zero.denormals=true`. Because both filters share that context, it reaches our data loop. WP08 checks MXCSR inside `process()`.

### 6.2 Links

Every link is created through `link-factory` with `object.linger=false`. A **desired-state reconciler** on the main loop creates a desired link once both of its port globals exist, so start-up races and late devices are absorbed.

```
apps ──(WirePlumber: default sink, or default-metadata target.object = sink serial)──┐
  game   ─▶ freeseries.main  ─monitor_FL/FR─▶┐
  music  ─▶ freeseries.media ─monitor_FL/FR─▶├─▶ freeseries.engine (our RT DSP) ─out_*─▶ <real sink>:playback_*
  discord─▶ freeseries.chat  ─monitor_FL/FR─▶┘
real mic ─capture_FL (or capture_MONO; first port = Windows' f[0])─▶ freeseries.voice ─out_MONO─▶ freeseries.mic:input_MONO
                                                                        └─(hear yourself)─▶ <listening sink>:playback_FL + playback_FR
measurement mode "o<n>":  <sink>:monitor_FL ─▶ freeseries.voice:in_MONO
```

**Clock.** Everything joins one driver group, driven by the real sink, because our sinks have `priority.driver=0`. App → null sink → engine → device then runs in one cycle: **0 added quanta** **[verified: 0 samples when the real sink drives]**, against about 35 ms on Windows. `Feed`, `Cushion`, `steer`, keep-awake, MMCSS, `at_rate` and the F32 checks are not used on Linux; they stay in the Windows code.

**Loop guard (D9).** `outputs()` excludes, and `open()` rejects, any target that is ours, or that is a filter-chain input (`node.link-group`) whose paired `Stream/Output/Audio` is linked or would be routed (an explicit `target.object`, or default-following while the default is ours) into a `freeseries.*` node. The guard is re-evaluated on default-metadata and link changes; if a loop forms during a session, it fires `on_lost`. On this machine, HeSuVi's `effect_output` has no target and follows the default **[verified]**, so `effect_input` is a loop once FreeSeries Main is the default.

### 6.3 Engine backend (`PwBackend: AudioBackend`; `engine.rs` logic unchanged)

- **`outputs()`** clones `Arc<Snapshot>`, so it needs no IPC and costs O(1). It lists `Audio/Sink` nodes that are not ours and pass the loop guard:
  - `id="pw:"+node.name`, `name=node.description`;
  - `channels` = the count of non-monitor playback ports (Bluetooth sinks have no `audio.channels` **[verified]**);
  - `sample_rate` = the graph `clock.rate`;
  - `role` from `freeseries.role`; `usb` from the device's `device.vendor.id`/`device.product.id`, or `(0,0)` when the device is not USB;
  - `spatial` per §6.7.
  - Our channel sinks are listed with their role, as the fxvad endpoints are on Windows.
- **`open(mix, dsp, on_lost)`** is called on the engine thread. It posts to the main loop and waits for the reply for up to 2 s:
  1. Create the filter with ports for `mix.sources` and the target's mapped positions.
  2. Let the reconciler create the links.
  3. Return Ok once the filter is STREAMING and every link is active. In sleep mode, PAUSED with negotiated links is enough.
  4. Otherwise destroy everything and return Err; the running session is untouched.
  
  "Open the better output before dropping the current one" holds: a monitor port can feed two filters for a moment.
- **Session drop** is synchronous on the main loop: destroy the links, then the filter. That synchronises with the data loop, and the state is freed afterwards.
- **`on_lost`** fires once per session (the engine's generation counter absorbs duplicates) on any of:
  - `global_remove` of the target, a source sink, the filter or one of our links;
  - the filter going to ERROR or UNCONNECTED;
  - a loop forming;
  - an RT-detected `clock.rate` change, which is reopened at the new rate.
- **Engine host.** `Engine::start_with(PwBackend, headset, Timing{retry 500 ms, watch 30 s})`. Registry `Audio/Sink` add/remove events and headset presence changes call `Engine::poke()`.

### 6.4 The RT `process()` callback

It runs on `data-loop.0` with no allocation, no blocking lock (`try_lock` only), no logging and no syscalls other than vDSO clock reads. It works in blocks of at most 256 frames using fixed stack scratch, so the existing interleaved `Eq`, `Limiter`, `Tap` and `PeakMeter` code is reused as is.

```
n = position.clock.duration; if rate != session.rate { set LOST; signal main; write zeros; return }
for each block (<=256 frames):
  mix[..] = 0
  for each channel ch (role r):
    L,R = dsp_buffer(in port) or zeros (NULL buffer = silence)
    skip = block all zero && eq state all zero && !analysing    # exact-zero skip only; output would be zero anyway
    if !skip:
      interleave -> scratch
      target = plan.volume(ch) * own(r) * (r != main ? own(main) : 1)       # native.rs drain() semantics
      ChannelChain::process(ch_dsp, dsp, scratch, 2, rate, target)          # take_changed->retune, tap(before),
                                                                            # eq+loud unless bypass, tap(after), ramp, meter
      mix += scratch
  OutputChain::process(dsp, mix, 2, rate)   # probe_into (never skipped), retune, eq+limiter unless bypass, meter, tap
  write mapped outputs: FL=L FR=R | MONO=(L+R)/2 | AUX0=L AUX1=R
```

- `own(r)` = `mute ? 0 : volume × mean(channelVolumes)` of sink `r`. It is linear, read from `SPA_PARAM_Props` by node param listeners on the main loop and stored in `AtomicU32`s. This is the same scalar semantics as native.rs `windows_gain`.
- Glitch accounting: xrun and discontinuity counters are atomics. The RT thread signals the main loop (`pw_loop_signal_event`) **only when a counter changes**, and the main loop logs at most once a second. With no glitches there is no periodic timer.
- The chain is shared with Windows through `chain.rs`. A golden test checks it bit-exact against a frozen copy of today's native.rs logic.

### 6.5 Power

The default is active links and an active engine, which keeps the real sink running while the engine runs. That is the Windows keep-awake behaviour: the start of a sound is never cut. The setting "Let the output sleep when nothing plays" sets `node.passive=true` on the engine **[verified: the chain idles and wakes when an app plays into a channel sink]**, at the cost of possibly cutting the first few hundred ms on Bluetooth or HDMI. The exact-zero skip keeps playback of silence nearly free in either mode.

### 6.6 Graph rate

`clock.allowed-rates` on this machine is [48000] **[verified]**. If the rate ever changes, the engine reopens with `Eq`, `Limiter` and `Probe` at the new rate. The mic bypasses RNNoise (gain, EQ and limiter still run) and the UI shows "Noise reduction needs 48 kHz". The UI's `eqmath` draws at 48 kHz, which is a cosmetic error only.

### 6.7 "EQ after spatial" on Linux

- **Level 1 (WP06).** Read from the registry only.
  - A *channel* reports `spatial=true` when a filter-chain spatializer's output stream (an 8-channel `Audio/Sink` input with a stereo `node.link-group` partner, such as HeSuVi on this machine) is linked into it. That is exactly the Windows architecture: spatializer → FreeSeries device → our EQ.
  - An *output* that is a spatializer input reports `spatial=true`, so the "applied twice, sounds hollow" warning keeps working.
  - The UI copy explains the setup: point your filter-chain's output at "FreeSeries".
- **Level 2 (WP27, delivered; apps routed by G5).** A per-channel "Virtual surround" switch. What was built differs from the first plan text in these ways:
  - **A helper process, not an in-daemon module.** The chain runs in `pipewire -c <conf>` (one helper per channel that has the switch on), not in `pw_context_load_module` of the daemon. PipeWire 1.6.12's filter-graph plugins keep memory after a module unload (a `pw-cli` load/unload of the same module kept about 770 kB after the first cycle and then grew about 20 kB per cycle; the `sofa` plugin about 3.3 MB per cycle on the daemon's heap), so "memory returns when the switch goes off" only holds when the graph lives in a process that ends. The helper dies with the daemon (`PR_SET_PDEATHSIG`) and is stopped with SIGKILL when the switch goes off, links first. G2 removed the `pre_exec` from its spawn: it starts through the `<daemon> exec-child` trampoline, and an exec failure prints `[E] cannot start ...`, so `spatial_set` drops the channel.
  - **A 7.1 sink in front of the channel, not the channel itself.** The capture side is an 8-channel `Audio/Sink`, `freeseries-surround.<channel>` (`spatial::sink_name`), and its stereo playback side is linked into the channel's own sink. The channel sink stays, because recreating it would drop the engine session, the apps' stored targets and the user's volume.
  - **Apps reach the 7.1 sink (G5).** While a channel's switch is on, placement pins that channel's apps to its 7.1 sink (`placement.rs`) and no longer puts back an app the user moved there. Main's surround sink takes the default while Main's switch is on and hands it back with the rest; `default_output` still reports Main.
  - **The chain is linked only while something plays into the 7.1 sink.** An idle chain then costs 0 wakeups (with the link held it cost 469 wakeups and 8 ticks per 10 s, eight times the silence budget). Consequence: Level 1's `spatial=true` shows for a channel only while a stream plays into its 7.1 sink, and `get_state` has one `freeseries_device` (Main), so Media and Chat surround is not visible there.
  - **The HRIR is the user's** (a HeSuVi 14-channel WAV through the builtin convolver, or a SOFA file through the `sofa` plugin); none ships, because of licensing. The choice survives a restart in `spatial.json` next to `state.json`. A bad HRIR or a missing plugin is found out from the helper's stderr (an `[E]` line or its end) and reported with a `devices` event.
  - **Package.** The helper needs `pipewire` and `pipewire-audio` (the builtin and sofa plugins); `freeseries` depends on `pipewire-audio` since G7. Measurements are in docs/linux-measurements.md.

---

## 7. Per-app routing (`PwRouting: AppRouting`)

- **`apps()`** reads the cached `Stream/Output/Audio` nodes.
  - Fields: `pid=application.process.id`; `name=application.name`, else the `.desktop` Name, else the binary; `path` = the icon key (`application.icon-name` > `application.id`/portal app id > binary); `device` = the stream's `target.object` mapped serial → `pw:<node.name>`, or None.
  - Excluded: our pid; `freeseries*` binaries; `node.link-group` members (filter-chain and loopback internals); capture streams. `media.role=Notification|Event` streams stand in for Windows' pid 0 "System sounds".
  - Sorted by lowercased name, as today.
- **`assign(pid, Some(dev))`** sets `default` metadata `target.object` (`Spa:Id`, the target's **object.serial**) on every stream node of that pid. WirePlumber moves the stream live and its state-stream stores the target per app **[verified, state-stream.lua:164, :297-320]**.
- **`assign(pid, None)`** deletes the key, and WirePlumber forgets the stored target **[verified]**. `release()` is the neutral code: it unpins only streams pinned to our sinks.
- **Placement.** Stage 1 keeps the UI's 5 s loop. Stage 2 is event-driven: a new stream node whose app has a saved assignment is pinned at once (debounced 200 ms per app name for browsers). Re-pinning is limited to once per stream per minute, so FreeSeries never fights another tool (§12).
- **Icons.**
  - Lookup order: the `.desktop` file found through `XDG_DATA_DIRS` (including Flatpak exports) by app id, `StartupWMClass` or the `Exec` basename; then `Icon=` resolved through the KDE icon theme (`kdeglobals [Icons] Theme`), then hicolor, then `/usr/share/pixmaps`, at 32 px, then 48 px, then scalable.
  - `app_icon` returns `Icon{url:"data:image/png|svg+xml;base64,…"}` (`url` is a new optional field; Windows keeps `rgba`).
  - The lookup map is built lazily and dropped (then `malloc_trim`) when the UI disconnects.

---

## 8. Default output and hand-back (`PwDefaults: DefaultOutput`)

- **`get(role)`** returns the effective `default.audio.sink` as `pw:<name>`. **`set(role, id)`** writes `default.configured.audio.sink={"name":"<node.name>"}` (`Spa:String:JSON`) on the bound metadata, with no `wpctl` or `pactl`. All three `Role`s map to that one key, and repeated sets are deduplicated. `handback.rs` (via `#[path]`), `hand_back` and `take_back` are unchanged; `handback.json` lives in `$XDG_STATE_HOME/freeseries/`.
- **follow_engine** (`follow.rs`) is event-driven from `Engine::on_status` plus a one-shot 10 s HICCUP timer, not a 1 Hz thread.
  - Running → `Handback.running` (take_back).
  - Stop, Quit, or reconnecting for more than 10 s → `Handback.away` to the engine's last output, plus `release()`.
  - A failure lasting 10 s → one notification, and the tray tooltip shows the problem (`Failing`, unchanged).
- **Crash or kill -9.** The sinks vanish. WirePlumber falls back to the most recent configured default still present and moves streams; pinned streams fall back too, because we never set `node.dont-fallback` **[verified, state-default-nodes.lua, find-defined-target.lua]**. After the restart, `freeseries.main` is re-selected because it is still the configured default. **Deviation:** after a crash the fallback is WirePlumber's history, not "the output the engine was on". A clean Stop or Quit is exact.
- **The Setup page's "make it your default" step** becomes a button that writes the metadata (`make_default`). `open_sound_settings` launches `systemsettings kcm_pulseaudio`, then `kcmshell6 kcm_pulseaudio`, then `pavucontrol`.

---

## 9. Mic path

- **`freeseries.mic`** (§6.1) is created by `install_device` / the Setup or Mic page button ("Create FreeSeries Mic") and on every daemon start once it is set up. It outputs silence when the mic switch is off, so Discord keeps it selected.
  - `list_mics` includes it with `role:"mic"`, which the UI's `isCable` hides.
  - `list_outputs` (the RPC layer, not the engine's `outputs()`) appends a synthetic `role:"micFeed"` entry, so the UI's `isCableInput` and `cable` gating work unchanged.
  - `set_mic(from, into, monitor)` ignores `into`.
- **`mics()`** lists `Audio/Source` and other `Audio/Source/Virtual` nodes, but not ours and not monitors. Ids are `pw:<node.name>`, which is stable, so `sameDevice` follows renames.
- **`start(from, into, monitor, settings, on_lost)`** runs on the main loop:
  1. Create `freeseries.voice` and link the source's first capture port → `in_MONO`, and `out_MONO` → `freeseries.mic:input_MONO`.
  2. If `monitor` is set, add `out_MONO` → `<monitor sink>:playback_FL` and `playback_FR`.
  3. A missing source returns a typed `NotPresent`, which replaces the Windows HRESULT string matching at lib.rs:362.
- **RT `process()`:**
  1. Input goes into a fixed FIFO.
  2. Each complete 480-sample frame runs through `mic::Voice`: ×32767 → RNNoise at strength with the 480-delayed dry line → `Gate` → gain → EQ (live retune) → `eq::limit` → meter and tap.
  3. Output comes from a fixed FIFO primed with 480 zeros, so any quantum works. That adds a constant 10 ms on top of RNNoise's own 480-sample alignment, which Windows also has.
  
  No `node.latency` is set (D8).
- **RNNoise lifecycle.** `Box<DenoiseState>` is created on the main loop only while strength > 0. It is handed to RT through a slot, and the old one is returned for freeing off the RT thread.
- **Hold at unity.** A Props listener on `freeseries.mic` resets `channelVolumes` to 1.0 when an app's automatic gain control lowers it, and logs that once. **Mute is respected** (deviation; Windows forced unmute).
- **Retry.** `global_remove` of the source, or a filter error, calls `on_lost`. The existing `Mic`/`MicShared` generation and retry logic moves into the daemon, with a backoff that doubles from 2 s to 60 s (G2: it also grows for a loss that follows every reopen, and resets only after a session that lasted 60 s or on `set_route` / `NotPresent`), and a registry "node added" event pokes it early. The dev instance never opens the mic path, as on Windows.
- **Privacy.** Because the voice filter is passive, the real mic runs only while an app records FreeSeries Mic, or while meters or "hear yourself" are on, so KDE's mic-in-use indicator stays honest.

---

## 10. Headset (hidraw) and Presence

- **`hid.rs`** uses libc only, about 300 lines.
  - Enumeration: scan `/sys/class/hidraw/hidraw*/device/uevent` (`HID_ID=0003:00001038:000012E0`) and the parent USB interface's `bInterfaceNumber`. The model table's `"mi_04&col01"` is parsed to interface 4 by the neutral `interface_number()`, so **the model tables are unchanged**. `event_interfaces` is ignored, because Linux gives one hidraw node per interface.
  - I/O: `write()` with the report id in byte 0; `ioctl(HIDIOCSFEATURE(1024))` for OLED strips; `poll()` on the hidraw fd and an eventfd (the interrupter for orders and stop).
  - The 50 ms command pacing stays.
  - Thread stack is 128 KiB.
- **Hotplug.** inotify on `/dev` (`IN_CREATE|IN_ATTRIB|IN_DELETE` for `hidraw*`). `IN_ATTRIB` fires when udev applies the uaccess ACL. While no headset is attached there are zero wakeups; while it is attached, 0.5 per second (the 2 s status poll the firmware needs). ENODEV means the link is lost.
- **udev.** `/usr/lib/udev/rules.d/70-freeseries.rules`:
  `KERNEL=="hidraw*", SUBSYSTEM=="hidraw", ATTRS{idVendor}=="1038", ATTRS{idProduct}=="12e0|12e5|225d", TAG+="uaccess"`.
  It has no `MODE=0666`, a different filename from ASM's 70-/91- rules, and is harmless next to them.
- **Ownership.** When the headset appears, the daemon scans `/proc/[0-9]*/fd` (same uid) for other holders of that hidraw node.
  - If another process holds it, the headset goes **read-only**: battery, mute and Presence still work, but there is no dial take-over (`06 49`/`06 8d`), no OLED and no sidetone or ANC writes.
  - Otherwise it is **owner**. The daemon writes `$XDG_RUNTIME_DIR/freeseries/headset-owner`, and `headset-release` acts only if that file exists and `$EXIT_STATUS` is not 75.
- **Presence** (neutral, WP04).
  - `usb == Some(model ids)`: the HID online state decides.
  - `usb == Some((0,0))` (Bluetooth or PCI): always on, so the base station's "offline" state can never gate the Bluetooth "Arctis Nova Pro Wireless" sink **[verified, it is connected over Bluetooth now]**.
  - `usb == None` (Windows): today's name match.
- **To verify on hardware:**
  - that `07 45` dial events arrive on the same hidraw node as the `06 b0` replies (fallback: choose by report-descriptor usage page);
  - that the OLED works through HIDIOCSFEATURE.
  
  The USB base station is not attached now.

---

## 11. Desktop integration

### 11.1 UI socket and protocol

- **Socket:** `$XDG_RUNTIME_DIR/freeseries/daemon.sock`. The directory is 0700 and the socket 0600; the peer uid is checked with `SO_PEERCRED`. The dev instance uses `freeseries-dev/`.
- **Framing:** newline-delimited JSON, at most 1 MiB per line:
  - request `{"id":n,"cmd":"<tauri command name>","args":{…}}`
  - reply `{"id":n,"ok":…}` or `{"id":n,"err":"…"}`
  - event `{"event":"<tauri event name>","data":…}`
- **Commands and events keep their Tauri names,** so `api.ts` maps them one to one. The table below says which file implements each; the Stage 2 commands listed above have their own rows.
- **`hello`** `{client:"ui"|"ctl", pid, token?, page?}` returns `{protocol:1, platform:"linux", instance, version, commit, owns:[…], virtualMic:true}`.
  - A second UI's hello gets `err:"already-open"`, and the first UI receives `raise{token,page}`. **The launch page:** `open_ui {page?}` (`ear` or `compare`) is passed to the window as `--page`, and the Linux client takes the page of its own command line (`launch_page`, once) and of every `raise` (event `page`), so `--page ear` from the agent or the tray reaches the webview whether the window is starting or already open (G3.6).
- **New commands:** `make_default`, `open_ui`, `state_get`, `settings_patch`, `log_subscribe`, `asm_status`, `asm_takeover`, `asm_giveback`, and the ones added by the Stage 2 and fix-round work packages:
  - `spatial_state`, `spatial_set {channel, on}`, `spatial_hrir {path}` (WP27, `rpc/spatial.rs`): Level 2 virtual surround, Linux only.
  - `begin_comparison`, `update_comparison`, `finish_comparison`, `comparison` (G1.2, `rpc/compare.rs`): Blind A/B as a plan override held by the daemon, so the window and the agent drive the same comparison.
  - `agent_status` (G1.3, `rpc/agent.rs`): what the MCP endpoint last did (`{url, error}`); in Stage 2 the endpoint follows `settings.agent` and `agentToken` at start and on change.
  - `hotkeys_state` (G1.4, `rpc/input.rs`): the payload of the last `hotkeys` event (`{bound, refused, hint?}`), for a window that opens after the event was sent.
- **New events:** `settings-changed`, `raise`, `quit`, `log`, `devices`, `apps`, `comparison` (null once it ended), `agent` (the same payload as `agent_status`), `hotkeys`.
- `levels` and `spectrum` stay request/response at the UI's existing cadence and are computed on the main loop (a spectrum is about 0.1–0.3 ms).

| Handler file (owner) | Commands |
|---|---|
| `rpc/engine.rs` (WP09) | list_outputs, snapshot, set_plan (refused from the `ui` peer), set_preset, set_bypass, set_loud, set_analysing, spectrum, channel_spectrum, set_probe, levels, parse_preset |
| `rpc/defaults.rs` (WP11) | default_output, make_default, open_sound_settings |
| `rpc/setup.rs` (WP07) | install_device, name_device (no-op), add_channel_device |
| `rpc/apps.rs` (WP10) | audio_apps, assign_app, app_icon |
| `rpc/mic.rs` (WP12) | list_mics, set_mic, set_mic_strength, set_mic_volume, set_mic_eq, set_mic_analysing, mic_spectrum, mic_snapshot, mic_level, open_cable_site (returns the docs page) |
| `rpc/headset.rs` (WP13) | headset_state, headset_features, headset_set, display_draw, display_release, set_dial; event `headset` |
| `rpc/input.rs` (WP15) | set_hotkeys, idle_seconds; event `hotkey` |
| `rpc/desktop.rs` (WP14) | set_tray_menu (refused from the `ui` peer), starts_with_windows, set_starts_with_windows, open_ui, asm_*; events `tray`, `raise`, `quit` |
| `rpc/agent.rs`, `rpc/info.rs` (WP16) | set_agent, agent_reply, about, open_log_folder, log_subscribe; events `agent-request`, `log` |
| `rpc/compare.rs` (G1.2) | begin_comparison, update_comparison, finish_comparison, comparison; event `comparison` |
| `rpc/spatial.rs` (WP27) | spatial_state, spatial_set, spatial_hrir |
| `rpc/agent.rs` (G1.3), `rpc/input.rs` (G1.4) | agent_status; hotkeys_state; events `agent`, `hotkeys` |
| `rpc/settings.rs` (WP20) | state_get, settings_patch; event `settings-changed` |

### 11.2 Thin Tauri client (`app/src-tauri/src/linux_client.rs`), now the OPTIONAL window

**The default window is the native Slint one (`linux/freeseries-ui`, installed as `/usr/bin/freeseries`).** It speaks the same UI socket protocol (11.1) as this client, keeps the look of `app/src/styles.css` and has the same pages (mixer, EQ with presets, devices and setup, mic, headset, compare and ear test, settings, log); the known differences are listed in `docs/linux-port-status.md`, "SW". It is one process with no WebKit, GTK, GPU or async runtime, and no timer on a page that has nothing live (the EQ page polls the analyser while the engine runs, the Devices page polls the default output every 3 s) (`freeseries-ui/README.md` has the seams; `docs/linux-measurements.md`, "Slint window", the numbers; a budget test, `tools/linux/slint-sandbox.sh budget-assert`, is the `slint` stage of `tools/ci-linux.sh`). The Tauri client below stays buildable (package `freeseries-ui-webkit`, `/usr/bin/freeseries-webkit`, `FREESERIES_WEBKIT=1`); the daemon starts it when it is the only one installed or when `FREESERIES_UI` names it.

- **Process.** One Tauri command, `rpc(cmd, args)`. A reader thread demultiplexes replies and re-emits daemon events with `app.emit`, under the same names the Windows shell uses.
  - On EOF it reconnects with backoff and emits a "reconnecting" state; this covers the exit-75 restart path.
  - If the daemon is not running, it runs `systemctl --user start freeseriesd` once and retries for 5 s.
- **Dependencies on Linux:** `tauri` without `tray-icon`, `serde_json`, and `webkit2gtk` (already transitive). No plugins: no single-instance (the daemon mediates), no global-shortcut (X11 only), no notification, no log (logs come from the daemon). `ldd` must show no libayatana-appindicator; `Cargo.lock` has no libxdo, so `xdotool` is not needed **[verified: muda 0.19.3, no libxdo in the lock]**.
- **Memory knobs** (WP17 measures each and keeps what helps):
  - `with_webview` settings: cache model DocumentViewer, WebGL off, hardware-acceleration-policy NEVER;
  - tokio capped at 1 worker.
- **Focus.** On a `raise{token}` event: `gtk_window.set_startup_id(token)`, then present.
- **Window.** `decorations:false` and the custom title bar stay; CSS resize edges call `startResizeDragging` (the capability is added); `dragDropEnabled:false` stays.
- **Stage 1:** close = hide. **Stage 2** (`owns` contains every area): close = exit, and the WebKit children exit with it.
- `--selftest` connects, does `hello` plus one RPC, and exits 0 without a window. This is the headless acceptance hook.

### 11.3 Tray (`dbus/sni.rs`, `dbus/menu.rs`)

- A StatusNotifierItem plus `com.canonical.dbusmenu`, exported with dbus-crossroads and registered with `org.kde.StatusNotifierWatcher` **[verified present]**.
- `ItemIsMenu=false`, so a left click is `Activate`, which opens or raises the UI. `IconName=dev.freeseries.app`. `ToolTip` carries the status and problem lines. `Status=NeedsAttention` marks a failure.
- `ProvideXdgActivationToken` (a KDE extension) stores the token for the next UI launch or raise **[verify]**.
- Menu model:
  - Stage 1: the `TrayItem` tree from `set_tray_menu`.
  - Stage 2: built from settings (`policy/tray.rs`, a port of `tray.ts`).
  - Diffed: `LayoutUpdated` is emitted only on change.
- Re-registers on the watcher's `NameOwnerChanged`, so it survives a plasmashell restart. If there is no watcher (no SNI host), the UI is opened at start, so the app is never invisible.
- **Fallback** if WP14 overruns its budget: `ksni` 0.3.9 with `async-io`, a single zbus major. Its extra RSS and threads must be measured and recorded.

### 11.4 Launching the UI (`ui_launch.rs`)

systemd `StartTransientUnit` creates `app-dev.freeseries.app@<n>.service` with `ExecStart=/usr/bin/freeseries [--page ear|compare] [--minimized]` and `Environment=XDG_ACTIVATION_TOKEN=…`. The user manager's environment has `WAYLAND_DISPLAY` and `XDG_CURRENT_DESKTOP` **[verified]**. The UI therefore gets its own cgroup and app id and survives a daemon restart. The fallback is `posix_spawn` plus `setsid`. `FREESERIES_UI=<path>` overrides the binary, for tests and dev builds.

### 11.5 Hotkeys (`dbus/portal.rs`)

1. `org.freedesktop.host.portal.Registry.Register("dev.freeseries.app")`.
2. `GlobalShortcuts.CreateSession`.
3. `BindShortcuts` with `previous-sound`, `next-sound` and `bypass`, preferred triggers `CTRL+SHIFT+F9/F10/F11` **[verified: portal version 2 and Registry are present]**.

`Activated` emits `hotkey` (Stage 1) or runs the action (Stage 2). Shortcuts returned unbound fill `refused`, and the UI shows the real `trigger_description`. Fallback: `freeseriesd action <id>` over the socket, which any compositor can bind.

### 11.6 Autostart

- **Unit** `/usr/lib/systemd/user/freeseriesd.service`:
  ```
  [Unit]
  Description=FreeSeries audio mixer
  After=pipewire.service wireplumber.service graphical-session.target
  Wants=pipewire.service wireplumber.service
  PartOf=graphical-session.target
  StartLimitIntervalSec=60
  StartLimitBurst=10
  [Service]
  Type=notify
  ExecStart=/usr/bin/freeseriesd run
  ExecStopPost=/usr/bin/freeseriesd headset-release
  Restart=on-failure
  RestartSec=1
  Environment=MALLOC_ARENA_MAX=1
  [Install]
  WantedBy=graphical-session.target
  ```
- "Start on login" keeps the command names `starts_with_windows` and `set_starts_with_windows`. They call `EnableUnitFiles`/`DisableUnitFiles` and `GetUnitFileState` over D-Bus. Debug builds refuse, as on Windows.
- Nothing is auto-enabled by the package (Arch guidelines). Without autostart, the UI starts the unit on demand.

### 11.7 Idle (`idle.rs`)

- Uses `ext_idle_notifier_v1.get_input_idle_notification(T, seat)` **[verified: KWin advertises version 2]**. It ignores inhibitors, like `GetLastInputInfo`; `GetSessionIdleTime` is not supported on this Plasma **[verified]**.
- `idle_seconds` = 0 while active, otherwise T + (now − idled_at).
- T is 60 s in Stage 1 (the UI threshold is in minutes) and `idleMinutes`×60 in Stage 2.
- The Wayland connection exists only while a headset with a display is online, the screen mode is not stock and `idleMinutes` > 0. Without `WAYLAND_DISPLAY`, the idle time is 0, as today's failure path.

### 11.8 MCP, notifications, logs

- **MCP.** `agent.rs` is reused via `#[path]`: `127.0.0.1:47630` (dev 47631), Bearer token, Host and Origin checks, 503 rule. The listener thread exists only while agent access is on. Stage 1 forwards to the UI exactly like the Windows `UiBridge` (`agent-request` event, `agent_reply`, 30 s timeout, 503 without a UI). Stage 2 answers in the daemon (WP25).
- **Notifications:** `org.freedesktop.Notifications.Notify`, called once per failure after HICCUP.
- **Logs:** `$XDG_STATE_HOME/freeseries/logs/freeseries.log`, rotated at 1 MB × 3, as on Windows, plus a 64 KiB in-memory ring for the Log page (`log_subscribe`). Stderr is used only when not under systemd (`JOURNAL_STREAM` unset). `open_log_folder` runs `xdg-open` on the folder. Nothing logs from RT.

---

## 12. Coexistence with, and takeover from, arctis-sound-manager

Installed and running today **[verified]**: arctis-sound-manager 1.7.22.
- User units: `arctis-manager` (asm-daemon), `arctis-video-router` (asm-router), `arctis-stream-guard` (asm-stream-guard), and `filter-chain` (a second `pipewire -c filter-chain.conf` providing the HeSuVi `effect_input.virtual-surround-7.1-hesuvi`).
- Clients `arctis-sound-manager` and `asm-ducking`.
- udev rules `70-steelseries-arctis-uaccess.rules` and `91-steelseries-arctis.rules` (MODE 0666 on hidraw).

| Conflict | Handling |
|---|---|
| HID writes (ChatMix `06 49`/`06 8d`, OLED, sidetone/ANC) | When another process holds the hidraw node, FreeSeries is read-only (§10). The UI says "Arctis Sound Manager controls the headset" and offers **Take over**. |
| Stream moves and default changes (router, stream-guard, ducking) | Detected from registry clients and from `target.object`/default changes FreeSeries did not make. Re-pinning is limited to once per stream per minute, never a loop. The UI warns. |
| Node names | No overlap: ours are `freeseries.*`. We never write to ASM's nodes or its HeSuVi chain. |
| HeSuVi chain | The loop guard (§6.2) prevents feedback. Level 1 spatial detection uses it as the user's spatializer. |
| udev | Our rule has a different name and only `TAG+="uaccess"`; we never edit or remove theirs. |

- **Take over** (UI button or `freeseriesd ctl asm_takeover`; an explicit user action that is recorded):
  1. Over systemd D-Bus, `StopUnit` and `DisableUnitFiles` for whichever of `arctis-manager`, `arctis-video-router` and `arctis-stream-guard` are enabled.
  2. Leave `filter-chain` (HeSuVi) running unless the user ticks "also stop its virtual surround".
  3. Record the exact list in `state.json`.
  4. Once the fd holders are gone, the headset switches to owner mode.
- **Give back** (`asm_giveback`): FreeSeries first releases the headset (dial off, OLED release), then calls `EnableUnitFiles` and `StartUnit` for exactly the recorded units.
- FreeSeries never uninstalls packages or edits ASM's configs. If a takeover is recorded when FreeSeries is removed, the package's `post_remove` prints the `systemctl --user enable --now …` line to restore ASM; pacman cannot start user units.
- **Tests:** the PipeWire sandbox never touches ASM. Live-session tests require the **user** to choose: stop ASM for the test session (`systemctl --user stop arctis-manager arctis-video-router arctis-stream-guard`) or use Take over.

---

## 13. Memory and CPU budget

Measured references on this machine **[verified]**:

| Process | RSS | PSS | Private_Dirty |
|---|---|---|---|
| `pw-mon` (minimal C libpipewire client, 1 thread) | 6.6 MB | 1.7 MB | 1.5 MB |
| `pw-record` | 8.0 MB | 2.1 MB | 1.3 MB |
| `pipewire -c filter-chain.conf` | 9.2 MB | | 2.4 MB |
| `pipewire` | 19 MB | | |
| `wireplumber` | 26 MB | | |
| `pipewire-pulse` | 18 MB | | |
| ASM's three Python daemons | about 135 MB in total | | |

**Daemon states:**
- **S0 stopped:** no plan, UI closed, agent off, no headset.
- **S1 playing:** 3 channels, music into Media, 10-band EQs.
- **S2 mic:** S1 plus an app recording FreeSeries Mic at strength 1.

| Item | Budget, enforced by `tools/budget.sh` in sandbox tests (WP09, WP26) | Basis |
|---|---|---|
| `freeseriesd` S0 | RSS ≤ 12 MB, PSS ≤ 5 MB, Private_Dirty ≤ 3 MB, threads ≤ 4 | 6.6 MB of library baseline + about 1–2 MB of private binary text (counted in PSS) + registry snapshot, settings and D-Bus objects of about 0.5 MB |
| `freeseriesd` S1 | RSS ≤ 14 MB, PSS ≤ 6 MB, Private_Dirty ≤ 4 MB, threads ≤ 4 (main, data-loop.0, engine, headset) | + port buffers sized to `clock.quantum-limit` (8192 × 4 B per buffer, mlocked by default: about 0.25–0.5 MB shmem) + DSP state of about 20 KB (no taps) |
| `freeseriesd` S2 | RSS ≤ 15.5 MB, Private_Dirty ≤ 5 MB | + RNNoise state and the voice filter, about 0.5–1 MB |
| Analyser on (UI open) | +0.5 MB transient; back to within 100 KB of S1 10 s after it is switched off | lazy taps (7 × 32 KiB) + FFT scratch, freed, then `malloc_trim(0)` |
| Agent on | +1 thread, ≤ +0.2 MB | |
| Headset with OLED | ≤ +0.5 MB | Wayland connection; the glyphs are rodata |
| Server-side deltas (soft; measured in WP07 and recorded) | pipewire ≤ +3 MB, wireplumber ≤ +1.5 MB, pipewire-pulse ≤ +1 MB | 4 adapter nodes with audioconvert, links, session items |
| UI closed | **0 processes** (`pgrep` finds no `freeseries` UI or WebKit\* within 2 s of closing) | D1 |
| UI open | Soft target ≤ 250 MB RSS across the UI, WebKitWebProcess and WebKitNetworkProcess; the gate is the tool's 204800 kB USS | measured: 195 MB USS (passes), 431 MB RSS (the 250 MB RSS soft target is exceeded; WebKitGTK's own cost) |

**Wakeups** (per-thread `voluntary_ctxt_switches` deltas):
- S0: main ≤ 1 per 10 s, engine 0 (blocked with no plan), headset 0 when absent.
- S1: engine 1 per 30 s; main ≤ 1 per 10 s while there are no glitches; data-loop at the graph quantum rate only (47/s at quantum 1024). We never force a smaller quantum.
- Headset present: 0.5/s.

**CPU:** the daemon in S1 ≤ 0.5 % of one core (4 chains × 2 ch × 10 biquads × 48 kHz, about 4 M biquad steps/s); silence ≤ 0.1 % (exact-zero skip).

**S1 CPU limit, as decided (G6.9, 2026-12-20).** Profiled in the sandbox (dist, three channels, music into Media, `data-loop.0` over 20 s, three alternating rounds): flat EQs cost about 0.38 % (a wakeup per quantum, port copies and the node's process callback: the graph floor of PLAN-CORRECTIONS C5), ten bands add 0.18 to 0.28 % (4 chains × 2 ch × 10 biquads = 3.8 M steps/s), total 0.56 to 0.66 %. The sum cannot meet the literal 0.5 % on this machine. The number is the user's, so the gate was not loosened on its own: `tools/linux/budget-assert.sh` and the engine test `s1_budget_and_silence_cpu` keep 0.5 % as the default and `FS_S1_CPU_MILLI=750` (thousandths of a percent) is the explicit per-run opt-in to the re-baselined limit that C5 recommended; `run.sh` passes it through. Until the user picks a number, the S1 CPU row can fail by 0.07 to 0.16 points on a busy host; every other row is unaffected. The silence limit (0.1 %) is unchanged.

**Private_Dirty and Pss_Shmem gates (memory trim, 2026-12-20).** PSS moves by about 400 kB with the libraries other processes share, so `budget-assert.sh` also gates the daemon's own pages, stable to about 20 kB from run to run (dist build, measured plus about 15 %; S0 is tight on purpose):

| State | Private_Dirty limit | Pss_Shmem limit | Measured after the trim and the fix round |
|---|---|---|---|
| S0 | 940 kB | 64 kB | 900 to 916 kB (about 24 kB of headroom), Pss_Shmem 0 |
| S1 | 1900 kB | 270 kB | 1692 to 1700 kB, Pss_Shmem 233 kB |
| S2 | 2200 kB | 330 kB | 1916 to 1980 kB, Pss_Shmem 287 kB |

The older RSS and PSS rows above stay as ceilings (S1 RSS 14 MB, PSS 6 MB, 4 threads). Measured on the dist profile: S0 RSS 8.2 MB, PSS 4.0 MB; S1 RSS 9.9 MB, PSS 5.1 MB; S2 RSS 10.6 MB, PSS 5.7 MB; threads 3, 4, 4. The budget tests must run with `--profile dist` (a `--release` build reads PSS 6259 kB, over the limit).

**Other RAM measures:**
- `M_ARENA_MAX=1`.
- `malloc_trim(0)` after transient work (icon map, AutoEq parse, analyser).
- No tokio, zbus, hidapi, TLS or font engine in the daemon.
- Taps allocated only while analysing.
- 256-frame stack scratch, never sized to quantum-limit.
- Fixed FIFOs.
- AutoEq is fetched through `curl` and its parse is dropped after 5 idle minutes.

**Cost of not doing this,** for comparison: keeping the Windows design of a resident hidden WebView would hold 150–300 MB at all times.

---

## 14. Deliberate deviations from Windows

1. **No Dolby Atmos, DTS or Windows Sonic.** "EQ after spatial" means after a PipeWire spatializer (Level 1 detection; optional Level 2 built-in HRTF). PRODUCT.md, DESIGN.md, the README and the agent's instructions get Linux wording.
2. **Output mapping:** R is no longer copied into C, LFE and the rears (the Windows `frame[min(i,in_ch-1)]` quirk). Windows code is unchanged.
3. **Crash fallback** uses WirePlumber's history; clean Stop or Quit is exact.
4. **Hotkeys** are preferred triggers: KDE asks once, and the user may rebind them. The UI shows the real triggers.
5. **Virtual mic:** volume is held at 100 %, but mute is respected (KDE's mic-mute key works). The real mic runs only while something records FreeSeries Mic, or while meters or "hear yourself" are on.
6. **Logout (SIGTERM)** writes no defaults. Tray Quit runs the full Windows hand-back.
7. **`Restart=on-failure`** under systemd is an improvement on Windows.
8. **The app list is thinner:** Linux apps destroy their streams when idle. WirePlumber's restore covers new streams.
9. **No driver, no admin, no reboot.** Adding a channel is instant. VB-CABLE, the cable renames, the 16ch hiding and `open_cable_site` are gone; credit RNNoise and PipeWire instead of VB-CABLE.
10. **Graph rate ≠ 48 kHz:** RNNoise is bypassed, with a message.
11. **OLED text** is near, but not pixel-identical, to the canvas rendering. Characters outside Latin-1 show as `?`.
12. **Icons** are sent as data URLs instead of RGBA arrays.
13. **Channel gain** follows the sink's overall volume (mean of `channelVolumes`), not its L/R balance, which is the same scalar semantics as Windows.
14. **Spatial sound and the apps.** The built-in virtual surround (Level 2) is a per-channel helper process with its own 7.1 sink (section 6.7). While a channel's switch is on, FreeSeries pins that channel's apps to the 7.1 sink instead of the channel sink, and it does not put back an app the user moved there; Main's surround sink takes the default and gives it back. Windows has no such switch and no HRIR to choose.
15. **The window process.** On Windows the hidden window stays resident in the tray. On Linux the window exits on close and is started on demand, and the daemon starts nothing at login unless there is no tray host or no session bus, when the window opens visibly (Stage 2, section 15; 11.3). Hotkeys, the tray, placement, the OLED and the agent therefore run in the daemon, not in the window.
16. **The S1 CPU limit** is decided by the user, not by the plan: 0.5 % stays the default gate and 0.75 % is an explicit opt-in (section 13).

---

## 15. Policy migration (Stage 1 → Stage 2)

**Areas:** `settings`, `plan` (plan derivation, follow-output, mic route, A/B and ear-test overrides), `placement`, `dial` (dial → balance, headset settings resent when the headset appears), `tray`, `hotkeys`, `screen` (OLED and idle), `agent` (MCP tools), `autoeq`.

**Mechanism:**
- `hello.owns` lists the areas the daemon runs.
- `App.tsx` (WP19) wraps each policy `useEffect` in `if (!owns(area))`. On Windows `owns` is empty, so behaviour is byte-for-byte unchanged.
- Each Stage-2 work package ports one or more areas, proves them against golden fixtures, and adds them to `owns`.
- When `owns` covers every area (WP26), the UI switches to close = exit and the daemon stops launching it at login.

**Golden fixtures:**
- WP19 refactors App.tsx's closures (`gainOf`, planned channels and outputs, the level-match use, the mic route, placement decisions, dial mapping) into pure functions in `policy.ts`.
- `app/scripts/export-fixtures.ts` (Node) writes deterministic JSON for:
  - `migrate`, `followOutput` and plan derivation;
  - `trayMenu`/`trayPick`, `toPreset`, the `TOOLS` schemas, and agent transcripts against a fake host;
  - `eqmath`.
- The Rust tests compare byte for byte, or within 1e-9 for floats. Live Stage-1 RPC traces (`FREESERIES_TRACE=rpc`) are a supplementary end-to-end check.

**Settings** move first (WP20):
- `$XDG_CONFIG_HOME/freeseries/settings.json`, mode 0600 (it holds the agent token).
- A serde mirror of `store.ts`'s `Saved` with `#[serde(flatten)] extra`, so fields only the UI knows survive.
- `migrate` is ported; writes are atomic (tmp, fsync, rename) and debounced to 500 ms.
- The UI's `DaemonSettingsStore` uploads Stage-1 localStorage once when the daemon's file is empty.

**Stage 2 is delivered (G1 to G6, 2026-12-20).** All nine policy areas are the daemon's (`OWNED = true` in `policy/{plan,placement,dial,tray,actions,screen,autoeq}.rs` and `policy/agent/mod.rs`, plus settings), so `hello.owns` lists every area and `rpc::owns_all()` is true. The consequences:
- The daemon starts no UI at login or at start, unless there is no tray host (no StatusNotifierWatcher) or no session bus: then the window opens visibly, plan 11.3. The window is started on demand (tray click, `ctl open_ui`, `--page`), and closing it exits it and its WebKit children: with the window closed there are 0 UI processes (`ui_budget` and `gui-sandbox.sh` check it within 2 s).
- Everything the UI used to run every few seconds is the daemon's now and event-driven: placement 300 ms after a stream appears (`placement.rs`), the dial balance, the OLED screen, the tray model, the hotkey actions, AutoEq downloads (curl), the MCP tools without a window (`sandbox_agent`), and the Blind A/B override.
- The `FREESERIES_<AREA>_FORCE` and `FREESERIES_OWNS_ALL` variables are inert test hooks now; no Stage 1 daemon exists any more (every `OWNED` is a compile-time `true`); the Stage 1 code paths are dead or test-only.
- The agent endpoint is opened by the daemon from `settings.agent` and `agentToken` (G1.3); before G1 a Stage 2 flip would have left it closed.
- `micFeed` is in `list_outputs` (G1.1), so the Mic page, the tray's Mic entry and the agent's `cable` find the virtual mic.

---

## 16. Build, packaging, CI

**Install first (user, needs sudo):**
```
sudo pacman -S --needed rustup nodejs npm webkit2gtk-4.1 namcap
rustup default stable
rustup target add x86_64-pc-windows-gnu
```
- Rust 1.85 or newer is needed for edition 2024. Repo versions as of today: nodejs 26.15, webkit2gtk-4.1 2.54.5, rustup 1.29.4.
- Already present: clang, pkgconf, libpipewire and libspa headers, dbus, gtk3, libsoup3, librsvg, curl, jq, pw-\* tools, dbus-run-session.
- **Not needed:** libayatana-appindicator (no Tauri tray on Linux) and xdotool (no libxdo in the lock).

**Daemon crate dependencies.** WP06 declares all of them up front:

| Crate | Version | Features | Used for |
|---|---|---|---|
| `pipewire`, `pipewire-sys`, `libspa`, `libspa-sys` | `=0.10.1` | | pipewire-rs has no filter wrapper **[verified]**, so `pw_filter_*` goes through `pipewire-sys` |
| `dbus` | 0.9.12 | default-features off | |
| `dbus-crossroads` | 0.5.3 | | |
| `wayland-client` | 0.31.15 | pure-Rust backend | |
| `wayland-protocols` | 0.32.13 | `client`, `staging` | |
| `libc` | 0.2 | | |
| `serde` / `serde_json` | 1 | | |
| `log` | 0.4 | | |
| `freeseries` | path | | |

Rejected crates: tokio, zbus, ksni (fallback only), ashpd, hidapi, cpal, reqwest/ureq/rustls, resvg/image, fontdue (runtime), clap, anyhow, alternative allocators.

**Profiles.** `[profile.dist] inherits="release"` with `lto="fat"`, `codegen-units=1`, `panic="abort"`, `strip="symbols"`, `debug=false`. Used by the PKGBUILD. `release` is unchanged.

**PKGBUILD** (`packaging/arch/`), `pkgbase=freeseries`:
- `freeseries`: `freeseriesd`, the user unit, the udev rule, the desktop file (app id `dev.freeseries.app`, `TryExec=freeseries`), hicolor icons, licences. Depends: pipewire, wireplumber, libpipewire, curl, dbus.
- `freeseries-ui`: the Slint window, `/usr/bin/freeseries`. Depends: freeseries, dbus, fontconfig, libxkbcommon, wayland.
- `freeseries-ui-webkit` (optional, only built with `FREESERIES_WEBKIT=1`): the WebKit client, `/usr/bin/freeseries-webkit`. Depends: freeseries, webkit2gtk-4.1, gtk3.
- makedepends: rustup or rust, clang, pkgconf (nodejs, npm, webkit2gtk-4.1, gtk3 only with `FREESERIES_WEBKIT=1`).
- No AppImage (it bundles its own WebKit and breaks the units and the udev rule) and no Flatpak.

**Other:**
- `scripts/upgrade.sh` replaces `npm run upgrade`'s PowerShell: makepkg, install, `systemctl --user restart freeseriesd`.
- **CI:** a new `.github/workflows/linux.yml` in an `archlinux:latest` container (Ubuntu ships WirePlumber 0.4) runs `tools/ci-linux.sh`:
  - the root and daemon `cargo test --release`;
  - clippy `-D warnings` on the daemon;
  - the sandbox suite under `dbus-run-session`;
  - `npm ci && npm run check && npm run build`;
  - the windows-gnu check;
  - makepkg and namcap;
  - sha256sum.
  
  `build.yml` (Windows) is untouched.

---

## 17. Test strategy

1. **Root crate unit tests:** `cargo test --release --lib` on Linux. 19 existing neutral tests: engine 4, eq 4, spectrum 2, probe 1, headset 1, Nova Pro 2, mic 3, default_output 1, routing::release 1. New tests:
   - the chain golden test and `ramp`;
   - `Voice` alignment for quanta of 128, 256, 480 and 1024;
   - zero allocations in `take_changed`, `retune`, `Eq::process`, `Limiter`, `Tap::push` and `probe_into` (a test-only counting allocator);
   - lazy taps;
   - `Engine::poke` and `on_status`;
   - Presence by USB id;
   - `interface_number`;
   - `DeviceInfo` JSON unchanged when `role` is None.
2. **Daemon unit tests:** `cargo test --release -p freeseriesd`:
   - shared tests: agent, handback and Failing via `#[path]`;
   - registry → `outputs()`/`apps()`/spatial/loop guard from **scrubbed** pw-dump fixtures of this machine (MAC addresses and serials replaced);
   - the Props pod parser;
   - IPC framing;
   - a hidraw sysfs fixture tree and a socketpair `HidLink`;
   - the icon lookup with a temporary `XDG_DATA_DIRS`;
   - fake D-Bus services on a private bus: watcher, notifications, portal;
   - policy golden fixtures;
   - OLED golden frames (PBM).
3. **PipeWire sandbox** (`tools/pw-sandbox/run.sh`, `#[ignore]` tests run with `-- --ignored --test-threads=1`):
   - Isolation: a temporary `XDG_RUNTIME_DIR`, `XDG_CONFIG_HOME` and `XDG_STATE_HOME`; `dbus-run-session`; `pipewire -c sandbox/pipewire.conf` (Dummy-Driver, null sinks `test.headphones` described as "Arctis Nova Pro Wireless", `test.speakers`, and a source `test.mic`, all with `priority.driver` high so they drive); `wireplumber -c sandbox/wireplumber.conf` with the **ALSA, BlueZ, v4l2 and libcamera monitors disabled** (mandatory: otherwise it grabs real hardware).
   - `tools/pw-sandbox/fake-device.sh` owns `test.headphones` in its own client, so killing it simulates an unplug.
   - Signals: `pw-cat`, `pw-record -P stream.capture.sink=true`; levels analysed in `tests/support/audio.rs` (WAV, RMS, Goertzel, impulse lag).
   - Assertions: `pw-dump | jq -e …`, `pw-metadata`, `pw-link -l`.
   - The live session must be unchanged afterwards: node and metadata snapshots taken before and after are compared.
4. **Budgets as tests:** `tools/budget.sh <pid> <seconds>` reports smaps_rollup (Rss, Pss, Private_Dirty, Shmem), threads, and per-thread voluntary context-switch deltas. Thresholds come from §13. The RT counting allocator (`--features rt-alloc-guard`) panics if `data-loop.0` allocates.
5. **UI:** `npm run check` (Node 22.18 or newer), `npm run build`, the `?linux` browser preview with Linux mocks, `freeseries --selftest`.
6. **Windows guard:** §5.3.
7. **Manual, in the live Plasma session** (needs the user's choice about ASM, §12):
   - tray left and right click and the tooltip;
   - the portal dialog;
   - focus on open;
   - the KDE volume keys;
   - Discord on FreeSeries Mic;
   - autostart after re-login;
   - with the USB base station: dial, OLED, read-only mode next to asm-daemon;
   - a 2 h soak.

---

## 18. Work packages

**Ownership rules**
- Each listed file belongs to exactly one work package at a time; others must not edit it.
- WP06 creates every daemon module as a stub (`//! owned by WPxx`), declares them in `lib.rs`, `pw/mod.rs`, `rpc/mod.rs`, `dbus/mod.rs` and `policy/mod.rs`, and declares every crate dependency. Later work packages therefore never edit the crate's `Cargo.toml` or module lists; a work package that needs a new dependency asks the integrator.
- `Cargo.lock` is regenerated only by the integrator when merging.
- Interfaces between work packages are traits fixed in WP06: `DesktopSink { tooltip, notify }`, `UiBus { emit, request }`, `EngineHandle`.
- Every work package runs the Windows guard (§5.3) when it touches shared code, and leaves `cargo clippy` clean in the crates it owns.

| ID | Title | Owns (files) | Depends on |
|---|---|---|---|
| WP00 | Toolchain check, PipeWire sandbox, budget tool | tools/pw-sandbox/*, tools/budget.sh, docs/linux-measurements.md | — |
| WP01 | Cfg-gate the root crate | Cargo.toml (deps), src/{lib,default_output,routing,mic,headset,main}.rs (cfg only) | WP00 |
| WP02 | Engine core hygiene + DeviceInfo contract | src/{engine,eq,spectrum}.rs, DeviceInfo literals in src/{native,wasapi,mic,headset}.rs | WP01 |
| WP03 | chain.rs + mic::Voice extraction | src/chain.rs, src/native.rs, src/mic.rs, src/lib.rs (1 line) | WP02 |
| WP04 | Headset hooks + Presence by USB id | src/headset.rs | WP02 |
| WP05 | Reusable shell pieces | app/src-tauri/src/{agent,failing}.rs, lib.rs (Failing split) | WP00 |
| WP06 | Daemon skeleton, PipeWire core, registry, IPC | Cargo.toml ([workspace], [profile.dist]), linux/freeseriesd/{Cargo.toml,build.rs,src/{main,lib,log,paths,shared,state(stub)}.rs,src/pw/{mod,registry,metadata}.rs,src/ipc/*,src/rpc/mod.rs,all stubs,tests/registry.rs,tests/fixtures/pw-dump-*.json} | WP02, WP05 |
| WP07 | Virtual devices, Props gains, Setup | src/pw/{nodes,props}.rs, src/state.rs, src/rpc/setup.rs, tests/sandbox_nodes.rs | WP06 |
| WP08 | pw_filter wrapper + link reconciler | src/pw/{filter,links}.rs, tests/sandbox_filter.rs | WP06 |
| WP09 | Engine backend | src/pw/{backend,loopguard}.rs, src/{rt,engine_host}.rs, src/rpc/engine.rs, tests/sandbox_engine.rs, tests/support/audio.rs | WP03, WP07, WP08 |
| WP10 | Per-app routing + icons | src/pw/routing.rs, src/icons.rs, src/rpc/apps.rs, tests/{sandbox_routing,icons}.rs | WP07 |
| WP11 | Defaults, hand-back, follow-engine | src/pw/defaults.rs, src/follow.rs, src/rpc/defaults.rs, tests/sandbox_handback.rs | WP09, WP10 |
| WP12 | Mic path | src/pw/mic.rs, src/rpc/mic.rs, tests/sandbox_mic.rs | WP03, WP07, WP08 |
| WP13 | Headset over hidraw + ownership | src/{hid,headset_host}.rs, src/rpc/headset.rs, packaging/udev/70-freeseries.rules, examples/{headset_probe,oled_probe}.rs, tests/hid.rs | WP04, WP06 |
| WP14 | D-Bus: tray, notifications, systemd, UI launch, ASM | src/dbus/{conn,sni,menu,notify,systemd}.rs, src/{ui_launch,asm}.rs, src/rpc/desktop.rs, packaging/systemd/freeseriesd.service, tests/dbus_*.rs | WP06 |
| WP15 | Hotkeys (portal) + Wayland idle | src/dbus/portal.rs, src/idle.rs, src/rpc/input.rs, tests/portal.rs | WP14 |
| WP16 | MCP edge, logs, about | src/mcp.rs, src/rpc/{agent,info}.rs, tests/sandbox_mcp.rs | WP06 |
| WP17 | Tauri thin client | app/src-tauri/{Cargo.toml,src/main.rs,src/linux_client.rs,src/lib.rs (1 line),tauri.linux.conf.json,capabilities/default.json} | WP06 |
| WP18 | UI platform pass | app/src/{platform.ts,api.ts,devices.ts,views.tsx,agent.ts,eqmath.check.ts,styles.css,main.tsx,ResizeEdges.tsx}, app/{vite.config.ts,package.json} | WP02 |
| WP19 | TS policy extraction + fixture exporter + owns guards | app/src/{App.tsx,policy.ts}, app/scripts/export-fixtures.ts, linux/freeseriesd/tests/fixtures/policy/* | WP18 |
| WP20 | Settings owned by the daemon | src/policy/{mod,settings}.rs, src/rpc/settings.rs, app/src/store.ts | WP06, WP19 |
| WP21 | Plan, follow-output, mic route, overrides | src/policy/{plan,follow,eqmath,microute}.rs | WP09, WP12, WP20 |
| WP22 | Placement, dial→balance, headset settings resend | src/policy/{placement,dial}.rs | WP10, WP13, WP21 |
| WP23 | Tray model, hotkey actions, AutoEq | src/policy/{tray,actions,autoeq}.rs | WP14, WP15, WP21 |
| WP24 | OLED renderer + glyph tables | src/policy/{screen,oled_font}.rs, tools/oled-glyphs/* | WP13, WP15, WP22 |
| WP25 | MCP tools in the daemon | src/policy/agent/* | WP16, WP21, WP23 |
| WP26 | Flip to the on-demand UI; budgets | src/rpc/mod.rs (owns), src/ui_launch.rs (no hidden launch), app/src-tauri/src/linux_client.rs (close=exit), tests/sandbox_budget.rs | WP11, WP17, WP22, WP23, WP24, WP25 |
| WP27 | (optional) Level 2 spatial | src/pw/spatial.rs, src/rpc/spatial.rs, app/src/views.tsx (toggle only), tests/sandbox_spatial.rs, docs/linux-measurements.md (WP27 section) | WP09, WP26 (the helper needs `pipewire`; WP28 must depend on `pipewire-audio`, G7.1) |
| WP28 | Packaging | packaging/{arch,desktop,icons}/*, scripts/upgrade.sh, THIRD-PARTY.md | WP14, WP17, WP26 |
| WP29 | Linux CI | .github/workflows/linux.yml, tools/ci-linux.sh | WP06 |
| WP30 | Soak, latency tools, docs | linux/freeseriesd/examples/{latency,soak}.rs, tools/linux/*, tools/pw-sandbox/soak.sh, README.md (Linux section), docs/linux.md, PRODUCT.md/DESIGN.md wording | WP26, WP28 |

Paths written as `src/pw/…`, `src/rpc/…` and so on in WP07–WP26 are under `linux/freeseriesd/` unless they start with `app/`.

### Acceptance checks (all headless unless marked "live")

- **WP00:**
  - `cargo -V` ≥ 1.85, `node -v` ≥ 22.18, `pkg-config --exists webkit2gtk-4.1 libpipewire-0.3`.
  - `tools/pw-sandbox/run.sh pw-dump | jq` shows only the test nodes; the live session's node and metadata snapshot is identical before and after.
  - `tools/budget.sh` reports pw-mon's numbers.
  - The server delta for 4 null sinks is recorded.
- **WP01:**
  - On Linux `cargo test --release --lib` runs the 19 neutral tests and they pass.
  - `cargo clippy --release --lib` has no errors.
  - The windows-gnu check passes.
  - `git diff master --stat` touches only the owned files; `examples/` is unchanged.
- **WP02:**
  - Existing tests pass, plus: zero allocations (counting allocator) for presets of 32 bands or fewer; spectrum and EQ outputs bit-identical on the existing vectors; no `Tap` allocated while analysing is off; poke runs a tick within 50 ms; `on_status` fires once per transition; DeviceInfo JSON with `role:None` is identical.
  - Windows guard.
- **WP03:**
  - The chain golden test is bit-exact against a frozen copy of native.rs across bypass, loud, probe, analysing and volume ramp.
  - `Voice` alignment: quanta of 128, 256, 480 and 1024 give output identical to frame-wise processing.
  - The 3 mic tests and the ramp test pass.
  - Windows guard.
- **WP04:**
  - The existing headset test passes.
  - With an interrupter, converse sleeps until the next POLL or REASSERT deadline and wakes within 5 ms on set, draw or stop.
  - Presence cases for `Some(model)`, `Some((0,0))` and `None`.
  - `interface_number("mi_04&col01")==Some(4)`.
  - Windows guard.
- **WP05:**
  - `rustc --edition 2021 --test app/src-tauri/src/agent.rs` passes, and so does the same for failing.rs.
  - Drop returns within 100 ms, and the listener thread has no wakeups over 10 s idle.
  - Windows CI dispatch is green (user-approved).
- **WP06:**
  - `cargo test --release -p freeseriesd` passes: fixtures give the Bluetooth sink channels=2 from its ports, HeSuVi detected as a spatializer, our nodes excluded; the shared tests pass.
  - Sandbox: `freeseriesd ctl list_outputs` lists `pw:test.headphones` and `pw:test.speakers`.
  - SIGTERM exits 0 within 1 s; killing the sandbox pipewire gives exit 75.
  - S0-like budget: RSS ≤ 10 MB, main thread ≤ 1 context switch per 10 s.
  - `cargo metadata` in app/src-tauri still works; root `cargo test --lib` runs only the root package.
- **WP07** (sandbox):
  - `pw-dump | jq` asserts the props and ports above, including `input_MONO` and `capture_MONO`, `priority.driver=0` and `monitor.channel-volumes`.
  - After `kill -9`, the nodes are gone within 1 s.
  - `wpctl set-volume <media> 0.5` → `ctl gains` shows media 0.5; mute gives 0; Main's gain is reported as master.
  - The volume survives a daemon restart with no store of our own (WirePlumber).
  - `wpctl set-mute freeseries.mic 1` silences `capture_MONO` (pw-record RMS).
  - `add_channel_device` creates media, then chat.
  - The dev instance creates `freeseries-dev.*`.
- **WP08** (sandbox):
  - A passthrough filter carries a 1 kHz tone from a null-sink monitor to `test.headphones` within ±0.01 dB.
  - `pw-dump` shows exactly **one** Client for the daemon pid.
  - An MXCSR probe inside `process()` reads FTZ and DAZ set.
  - Links are created only after a late port appears and are removed on drop (`pw-link -l`).
  - The `node.passive` toggle is visible in pw-dump.
- **WP09** (sandbox):
  - Levels: −20 dBFS 1 kHz into Media arrives at −20 ±0.1 dB; a +6 dB peak gives −14 ±0.2; bypass is exact; Loud; the limiter keeps peaks at or below −1 dBFS; the probe replaces the mix and does not depend on Main's volume; Main at 0.5 gives −6.02 ±0.1 dB on Media, ramped (no step); mute gives silence.
  - Impulse latency ≤ 1 quantum (0 expected).
  - Killing fake-device gives Running on `test.speakers` within 2.5 s and back afterwards, each output keeping its EQ.
  - A HeSuVi-like loop is excluded.
  - A forced rate change reopens the session.
  - Sleep mode lets `test.headphones` go idle within 10 s and resumes on a stream.
  - 10 min with EQ edits every 50 ms: 0 RT allocations (`rt-alloc-guard`) and 0 xruns.
  - S1 budget passes; silence CPU ≤ 0.1 %.
- **WP10** (sandbox):
  - `pw-cat --properties application.name=Foo` appears in `audio_apps`.
  - `assign_app` → `pw-metadata` shows `target.object` = Spa:Id serial and the stream moves live.
  - After a stream restart, WirePlumber restores it to Media.
  - `None` deletes the key and the stream follows the default.
  - `release` frees only our pins.
  - The icon fixture tests return data URLs.
- **WP11** (sandbox):
  - Running → configured default = `freeseries.main`.
  - Stop → configured default = last output, our pins released, user pins to real devices kept.
  - Start again → take_back, except when `wpctl set-default` ran in between.
  - `kill -9` → WirePlumber falls back; the restart re-selects Main.
  - Reconnecting longer than 10 s → hand-back plus exactly one notification (fake notifier); no 1 Hz thread.
- **WP12** (sandbox):
  - A tone from `test.mic` reaches the `freeseries.mic` capture.
  - Strength 0 equals offline `Voice` on the captured input.
  - RNNoise lag is 480 ±4; noise is reduced at strength 1; latency ≤ quantum + 960.
  - With no consumer, the voice node and `test.mic` are not running; with `pw-record --target freeseries.mic` they run.
  - Hold-at-unity resets 0.3 to 1.0 within 100 ms and logs once; mute is kept.
  - Removing the source fires on_lost within 1 s, retries with a backoff from 2 s to 60 s and returns `NotPresent`.
  - No RNNoise state while strength is 0.
  - Hear-yourself links exist; measurement mode works.
- **WP13:**
  - sysfs fixture tests; socketpair framing (report id byte 0, 1024 B feature report).
  - The headset thread has 0 wakeups in 60 s with no device.
  - Read-only mode when a fake holder process has the node open.
  - `headset-release` does nothing when not owner or when `EXIT_STATUS=75`.
  - `udevadm verify packaging/udev/70-freeseries.rules`.
  - Live, with hardware: battery, dial, OLED.
- **WP14:**
  - Under `dbus-run-session`, a fake watcher receives the registration; GetLayout mirrors the TrayItem tree; Activate launches `FREESERIES_UI` (a recorder script); the tooltip updates; re-registration after the watcher restarts.
  - A fake Notifications service receives one Notify.
  - `systemd-analyze --user verify packaging/systemd/freeseriesd.service`.
  - ASM detection from a fixture `/proc` and unit list.
  - Take over and give back run against fake systemd D-Bus objects.
  - Live: the tray in Plasma.
- **WP15:**
  - A fake portal sees Register, CreateSession and BindShortcuts with the 3 ids and triggers; Activated gives a `hotkey` event on the socket; unbound shortcuts give `refused`.
  - `freeseriesd action bypass` works.
  - The idle state machine test passes.
  - No Wayland fd unless needed (`/proc/<pid>/fd`).
  - Live: idle after T seconds.
- **WP16** (sandbox):
  - curl: 401 without a token, 403 for a foreign Origin, 503 with no UI; Stage-1 forwarding to a fake UI client returns its JSON.
  - No listener thread while disabled.
  - Ports 47630 and 47631 per instance.
- **WP17:**
  - `cargo build --release` in app/src-tauri on Linux.
  - `ldd` shows no appindicator.
  - `freeseries --selftest` against the sandbox daemon exits 0.
  - Reconnect after a daemon restart (selftest loop).
  - Windows CI dispatch is green.
  - Live: the window opens, and closing it in Stage 1 hides it.
- **WP18:**
  - `npm run check` and `npm run build` pass.
  - New checks: role-based device predicates; the copy table returns the original Windows strings byte-identical; Linux mocks under `?linux`.
- **WP19:**
  - `npm run check` and `npm run build` pass.
  - The existing assertions are unchanged plus policy.ts checks.
  - The exporter output is identical across two runs.
  - `owns` is empty on Windows (check).
- **WP20:**
  - Rust `migrate` equals the fixtures; unknown fields round-trip.
  - Atomic writes (a kill during the write leaves valid JSON); mode 0600.
  - 30 patches per second produce 2 writes per second or fewer.
  - `settings-changed` events; one-time localStorage import (npm check).
- **WP21:**
  - Golden plans are byte-equal; eqmath matches within 1e-9.
  - Sandbox with no UI process: a settings file alone produces audio with the expected gains.
  - `owns` gains `plan`.
- **WP22** (sandbox, no UI):
  - A new stream with a saved assignment is pinned within 300 ms; a burst of 20 browser streams is debounced.
  - Fake dial events give the fixture balance.
  - Settings are resent when the headset appears.
- **WP23:**
  - The tray menu equals the `trayMenu` fixture; tray clicks and hotkeys act with no UI.
  - AutoEq through `curl file://` fixtures: cached, then dropped after idle.
- **WP24:**
  - Golden PBM frames for balance, volume, idle and time.
  - Timers (2 s overlay, 10 s hands-on, minute orbit) with a fake clock.
  - The glyph generator is reproducible and the rodata is 32 KiB or less.
  - Live: pixel difference ≤ 3 % against Stage-1 captures when the hardware is attached.
- **WP25:**
  - `tools/list` is byte-identical to the TS export.
  - Transcripts equal the fixtures.
  - curl end-to-end with no UI.
  - `ear_test`/`compare_presets` launch the UI recorder.
- **WP26:**
  - Within 2 s of closing, no UI or WebKit process remains, and the audio level is continuous throughout.
  - After 20 open/close cycles the daemon's Private_Dirty has grown by less than 200 KB.
  - Every §13 daemon budget passes.
  - Tray, hotkeys and MCP work with the UI absent.
- **WP27:**
  - A 7.1 back-left tone arrives binaural at the engine input.
  - The channel spectrum after EQ shows the EQ.
  - `spatial=true` appears in `get_state`.
  - Memory returns to S1 within 100 KB after the switch is turned off.
- **WP28:**
  - `makepkg -s` succeeds.
  - `namcap` reports no errors on the PKGBUILD and the packages.
  - The file list matches §16; the unit verifies.
  - Removing the packages leaves no enabled units.
- **WP29:** `tools/ci-linux.sh` passes locally from a clean checkout; the workflow only calls it. Stages whose inputs do not exist yet (no PKGBUILD, no sandbox tests) are skipped with a printed notice, so the script can land early and grow with the work.
- **WP30:**
  - 2 h sandbox soak: RSS drift under 100 KB, 0 xruns caused by us, 100 output switches with no gap over 1 s.
  - Added latency of 1 quantum or less, measured.
  - The README's Linux section and the measurements are recorded.

---

## 19. Parallel schedule (waves)

| Wave | Work packages | Milestone |
|---|---|---|
| 0 | WP00 | toolchain and sandbox |
| 1 | WP01, WP05 | |
| 2 | WP02 | M1: the root crate is green on Linux and Windows |
| 3 | WP03, WP04, WP06, WP18 | |
| 4 | WP07, WP08, WP13, WP14, WP16, WP17, WP19, WP29 | |
| 5 | WP09, WP10, WP12, WP15, WP20 | M2: headless engine drivable from `ctl` |
| 6 | WP11, WP21 | M3: Stage 1, every page works through the daemon with the UI resident; not released |
| 7 | WP22, WP23 | |
| 8 | WP24, WP25 | |
| 9 | WP26 | M4: Stage 2, the UI exits on close and the budgets pass |
| 10 | WP28, WP30, (WP27) | M5: package and soak; optional Level 2 spatial |

Critical path: WP00 → WP01 → WP02 → WP03 → WP09 → WP11/WP21 → WP22 → WP24 → WP26 → WP28/WP30.

---

## 20. Risks and mitigations

| # | Risk | Mitigation |
|---|---|---|
| 1 | `pw_filter` through raw `pipewire-sys` is unsafe FFI: versioned events, buffer and io lifetimes | A wrapper of about 250 lines, `pipewire` pinned at `=0.10.1`, sandbox tests, the single-client check, and `process()` never touches objects the main loop can free |
| 2 | WirePlumber behaviour is version-dependent (history fallback, target restore and forget, Props restore of null sinks) | Verified on 0.5.21 only; pinned by sandbox tests; CI on Arch |
| 3 | The hand-written SNI, dbusmenu and portal over libdbus take more effort than expected | Fake-service tests; fallback to `ksni` with async-io, its cost measured and recorded |
| 4 | The Rust policy drifts from the TS policy | WP19 extraction plus byte-equal fixtures; per-area `owns` flags; Windows keeps TS until upstream chooses otherwise |
| 5 | HID is unproven on hardware: one hidraw node for `07 45`, HIDIOCSFEATURE for the OLED; the base station is not attached | Probes ported in WP13; usage-page fallback; read-only default when another tool is present |
| 6 | ASM fights over HID, stream moves and defaults | §12: coexist mode, rate-limited re-pinning, explicit reversible takeover |
| 7 | Bluetooth A2DP↔HFP switches change `node.name` | The engine sees the output as gone and moves; users add both profiles as outputs; documented |
| 8 | Active links keep the Bluetooth or ALSA output running (power, headset battery) | Parity default; "Let the output sleep" uses `node.passive` [verified to idle and wake] |
| 9 | WebKitGTK: HTML5 drag-and-drop, clipboard, undecorated resize, activation-token focus, open-window RAM | Keep the arrow buttons; resize edges; set_startup_id; measured in WP17 and WP26 |
| 10 | The portal needs an installed desktop file and a one-time dialog | Dev builds install a desktop file into `~/.local/share/applications`; the CLI action fallback |
| 11 | Restart loops (`panic=abort`, exit 75) | `StartLimitBurst=10` per 60 s; the 10 s PipeWire connect retry before exiting |
| 12 | RT safety of shared code (nnnoiseless, Eq, PresetCell) | Counting-allocator tests; RNNoise boxed off RT; no logging in RT |
| 13 | Feedback loops through user filter-chains | Loop guard, re-evaluated on every default and link change |
| 14 | Privacy in fixtures (Bluetooth MAC, serials in pw-dump) | Scrub before committing; reviewed in WP06 |
| 15 | Windows CI only runs on master or tags | `gh workflow run build.yml --ref linux-port` (user-approved); local windows-gnu check |
| 16 | Upstream may refuse the neutral refactors | Carry them as small fork patches; they are already isolated |
| 17 | The OLED font (Noto Sans) licence and look | OFL 1.1 entry in THIRD-PARTY; golden frames; manual comparison |
| 18 | The graph rate is not 48 kHz | Engine reopens; RNNoise bypass message |

---

## 21. Verify-first list (each is an acceptance check above)

1. `pw_filter_new(core)` gives one client, and `cpu.zero.denormals` reaches `process()` (WP08).
2. `node.passive` idles and wakes the chains; `link.passive` at creation is ignored (WP08, WP09, WP12).
3. `freeseries.mic` ports are `input_MONO` and `capture_MONO`, and `monitor.channel-volumes=true` makes mute apply (WP07).
4. WirePlumber restores null-sink Props across restarts (WP07).
5. Configured-default history fallback and re-select (WP11).
6. `target.object` by serial persists, and deleting it forgets the stored target (WP10).
7. Zero added latency when the real sink drives (WP09).
8. The KDE SNI `ProvideXdgActivationToken`, and GTK3 focus through set_startup_id (WP14, WP17, live).
9. The Nova Pro's dial on one hidraw node; the OLED through HIDIOCSFEATURE (WP13, live).
10. WebKit RSS with the window open (WP17, WP26).
