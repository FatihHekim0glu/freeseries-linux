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

Notes: `test.mic` must be `Audio/Source/Virtual`; a plain null `Audio/Source` stalls WirePlumber 0.5.21
(the node stays at 0 ports and every later node is never configured). With that class WirePlumber sets
`default.audio.sink` (test.headphones, else test.speakers) and `default.audio.source` (test.mic) by itself.
`run.sh` waits until the test nodes have ports and fails with the WirePlumber log otherwise.
