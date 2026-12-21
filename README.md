# FreeSeries

A free, open-source alternative to SteelSeries Sonar for Windows: a parametric EQ, a Game / Media / Chat mixer, headphone correction from AutoEq and a cleaned-up microphone. No account, no ads, no telemetry, and it works with any headset.

The one thing nobody else does: the EQ sits **after** Dolby Atmos for Headphones or DTS Headphone:X, so you keep the spatial sound you already paid for. Sonar makes you switch it off; Equalizer APO is skipped for spatial streams.

![The equalizer](docs/screenshots/equalizer.jpg)

## What it does

- **Parametric EQ** on everything you hear, drawn and dragged on a live spectrum. Peak and shelf bands, preamp, a peak limiter, "Loud" to play boosted presets at full level instead of turned down by their preamp, import and export in Equalizer APO text, so Peace and AutoEq presets just work.
- **Mixer**: Game, Media and Chat channels with their own volume and EQ. Drag Discord onto Chat and Spotify onto Media; FreeSeries pins them there and puts them back after a restart. The volume keys, the taskbar slider and mute move everything FreeSeries plays (they act on FreeSeries Main, the Windows default); a channel's own slider in the Windows mixer moves that channel.
- **Headphone correction** per output from the AutoEq database, downloaded when you pick your model. Your sound presets sit on top of it.
- **Outputs that follow you**: an ordered list of headphones and speakers. Headset off, audio moves to the monitor and its EQ; headset back, audio moves back. Optionally, an output loads a preset of its own into a channel whenever it starts playing (the "On this device" switch in the preset menu).
- **Blind A/B**: compare two presets as 1 and 2 in a random order, the louder one turned down to match, and swap with Space. Louder nearly always sounds better, so this is the fair way to pick.
- **Ear test** (Devices): noise bands against a 1 kHz reference, matched by ear, compared with how a typical ear hears (ISO 226). A rough response of your headset on your ears, pads and all, which you can save as a preset.
- **Microphone**: noise removal (RNNoise), strength slider, mic volume (-12 to +12 dB; Windows' slider on FreeSeries Mic stays at 100 %), a mic EQ, and "hear yourself". Discord and games read a virtual microphone called FreeSeries Mic.
- **Headset plugins**: the Arctis Nova Pro Wireless base station shows battery, mute and the dial, and its OLED can show the time, the battery and the preset you have on.
- **Tray, hotkeys, start with Windows.** Right-click the tray icon to switch outputs or presets without opening the window.
- **An AI agent can tune it.** A local MCP endpoint, off by default, lets Claude Code read the spectrum (the whole mix, or one channel before or after its EQ), hear the mic as a spectrum, work out and save curves without applying them, run a blind A/B and read your ear test, and set the EQ with you. `get_state` shows whether spatial sound is on and the headset's settings.

![Devices](docs/screenshots/devices.jpg)

## How it works

```
games and apps → "FreeSeries" virtual device (Atmos / DTS on, if you use it)
              → WASAPI loopback → Rust engine: per-channel EQ and volume, mix, correction, limiter
              → your headphones or speakers
real mic → RNNoise → EQ → VB-CABLE → "FreeSeries Mic" in Discord
```

The virtual device is FxSound's Microsoft-signed driver, unmodified, so there is no test-signing and no driver of our own. The engine is a user-mode Rust process; the window is Tauri and React, and closing it leaves the audio running in the tray. While audio runs FreeSeries is the Windows default output, and it hands the default back when it stops, quits or crashes.

Added latency, measured with `examples/latency.rs`: about 30 ms on the main channel to an Arctis Nova Pro Wireless, 20 ms to a wired monitor. The mic path is about 105 ms, most of it in the cable.

## Install

There is no release build yet. Build it from source on Windows 11:

```
# needs Rust (stable), Node 22+ and the Tauri 2 prerequisites (WebView2 ships with Windows 11)
cd app
npm install
npm run tauri build      # installer under app/src-tauri/target/release/bundle/nsis
```

Run the installer, open FreeSeries and let Setup install the virtual audio device (one admin prompt). For the microphone, install [VB-CABLE](https://vb-audio.com/Cable/) and reboot; FreeSeries renames its ends so the right one is obvious. Leave spatial sound off on your real headphones and on for the FreeSeries device.

`npm run upgrade` builds and installs a new version over the old one, keeping your settings.

## Linux

The `linux-port` branch runs the same features on Linux (PipeWire and WirePlumber; built and tested on CachyOS/Arch with KDE Plasma on Wayland). It is the same UI and the same engine code, with a different back end: a small daemon, `freeseriesd`, does the audio, and the window is only a window.

- **How it works:** apps play into the PipeWire sinks FreeSeries (the default, for games and everything else), FreeSeries Media and FreeSeries Chat; the daemon filters them (per-channel EQ, correction, limiter) and plays the mix into your headphones or speakers. The virtual mic is a PipeWire source. There is no driver, no admin prompt, no reboot and no VB-CABLE.
- **Light:** about 10 MB of RSS (5.1 MB PSS) for the daemon while playing, 4 threads, no wakeups of its own while idle. The window (a native Slint program with the software renderer: about 22 MB RSS and no wakeups on an idle Mixer or Settings page, 30 to 35 MB and a few wakeups a second on the EQ page of a running engine, see docs/linux-measurements.md; the optional WebKitGTK window needs about 195 MB) is a separate process that the daemon starts on demand (the tray, `freeseriesd ctl open_ui`) and that exits when you close it: with the window closed, nothing of it runs, and the tray, hotkeys, app pinning, the headset screen and the AI agent keep working in the daemon.
- **Added latency:** 0 samples on top of the output's own buffer, measured at quantum 256 and 1024 (`tools/linux/latency.sh`). The Windows figures above do not apply.
- **No Atmos or DTS:** "EQ after spatial sound" means after a PipeWire spatializer you run yourself (a HeSuVi chain, for example), or after the built-in Virtual surround switch (per channel, with a HeSuVi WAV or SOFA file of your own).
- **Install (Arch):** `./scripts/upgrade.sh` builds the two packages from the working tree (`freeseries`: daemon, user unit, udev rule; `freeseries-ui`: the window; `FREESERIES_WEBKIT=1 ./scripts/upgrade.sh` adds the optional WebKit window `freeseries-ui-webkit`) and installs them, with sudo for pacman. Use `./scripts/upgrade.sh --nodeps` when Rust and Node come from rustup or your home directory instead of pacman. The daemon depends on `pipewire-audio` (the ALSA and Bluetooth plugins, and the filter-graph plugins that Virtual surround needs). Nothing starts by itself: run `systemctl --user enable --now freeseriesd`, or turn on "Start on login" in Settings.
- **Setup:** open FreeSeries, and on the Setup page create the devices and press "Make it the default" so your apps play into FreeSeries (FreeSeries hands the default back when it stops, quits or crashes).
- **Arctis Sound Manager:** if it is running, FreeSeries shows "Take over" in the headset page (it stops and disables the ASM units, and records what it did in `~/.local/state/freeseries/asm-takeover.json`). There is no button to give them back: run `freeseriesd ctl asm_giveback` (it restores them). If you removed FreeSeries without giving back, that record file lists the units to enable and start again.
- **Uninstall:** if you took over Arctis Sound Manager, run `freeseriesd ctl asm_giveback` first; then run `systemctl --user disable --now freeseriesd`, then `sudo pacman -R freeseries-ui freeseries`. Pacman cannot stop a user unit, so the daemon would otherwise keep its sinks until you log out.
- **Headset screen:** "Go dark when you are away from the PC" needs the Wayland `ext_idle_notifier_v1` protocol, so it never fires under X11.
- **More:** [docs/linux.md](docs/linux.md) has the layout, the tools and the measurements (latency, a 30 min soak, 240 output switches); [docs/linux-port.md](docs/linux-port.md) is the design.

## Develop

```
cargo test                       # the engine crate: EQ math, mixing, routing, headset protocol, mic
cd app && npm run check          # the UI's one runnable check: curve math, agent protocol, tray menu
cd app && npm run tauri:dev      # a "FreeSeries dev" build that runs next to the installed app
```

The layout: `src/` is the audio engine crate (`cargo run` is a CLI for it), `app/src-tauri` the Tauri shell, `app/src` the React UI, `examples/` the hardware probes and latency tools, `docs/` the decisions and measurements. Start with [docs/architecture.md](docs/architecture.md), then [docs/roadmap.md](docs/roadmap.md), which is a dated log of what was built and what is still unproven.

## Status

Used daily on one PC with an Arctis Nova Pro Wireless, a monitor and Realtek speakers. Version 0.3.0. Things that are built but not yet proven on hardware are marked in the roadmap. Other headsets need a plugin table; see [docs/headsets.md](docs/headsets.md) for how to add one.

## License

AGPL-3.0-or-later. Third-party material and its licenses are listed in [THIRD-PARTY.md](THIRD-PARTY.md): the FxSound driver, Inter, AutoEq, and the projects whose protocol notes the headset support follows.
