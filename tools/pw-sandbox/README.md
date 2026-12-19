# pw-sandbox

Private PipeWire + WirePlumber for FreeSeries tests (docs/linux-port.md section 17.3).

- `run.sh [--keep] <cmd...>`: starts the sandbox, runs `<cmd>`, tears it down. Environment is whitelisted
  (`env -i`), `XDG_RUNTIME_DIR`/`CONFIG`/`STATE`/`CACHE`/`DATA` are temp dirs, D-Bus is a private
  `dbus-run-session`. `SANDBOX_PULSE=1` also starts pipewire-pulse.
- `sandbox/pipewire.conf`: Dummy-Driver, `test.speakers`, `test.mic`. No ALSA/udev/BlueZ/rtkit modules.
- `sandbox/wireplumber-sandbox.conf`: installed as a conf.d fragment; disables the audio, Bluetooth and
  video-capture hardware profiles (mandatory, otherwise WirePlumber grabs real hardware).
- `fake-device.sh start|stop|status`: `test.headphones` ("Arctis Nova Pro Wireless") in its own client;
  `stop` simulates an unplug. `run.sh` starts it unless `SANDBOX_NO_HEADPHONES=1`.
- `live-snapshot.sh`: read-only normalised snapshot of the LIVE session (run outside the sandbox).
- `check-isolation.sh`: WP00 acceptance (sandbox shows only test nodes, live snapshot unchanged).
- `delta.sh`: server-side RSS/PSS cost of N null nodes (`SANDBOX_PULSE=1 run.sh delta.sh`).
- `../budget.sh <pid> [secs] [--check key=max ...]`: smaps_rollup + per-thread wakeups.

Known limitation: with no real device WirePlumber 0.5.21 does not publish `default.audio.sink` by itself in
the sandbox (session items are created, but no `select-default-node` rescan fires). Tests that need a
default set it directly:
`pw-metadata -n default 0 default.audio.sink '{"name":"test.speakers"}' Spa:String:JSON`.
