#!/usr/bin/env bash
# tools/pw-sandbox/run.sh [--keep] <command> [args...]
#
# Runs <command> against a private, fully isolated PipeWire + WirePlumber:
#   * temporary XDG_RUNTIME_DIR / XDG_CONFIG_HOME / XDG_STATE_HOME / XDG_CACHE_HOME
#   * its own D-Bus session bus (dbus-run-session)
#   * pipewire -c sandbox/pipewire.conf   (Dummy-Driver, test.speakers, test.mic,
#     plus test.headphones owned by fake-device.sh)
#   * wireplumber with the ALSA/BlueZ/v4l2/libcamera monitors disabled
# The live session is never contacted: every live-session variable is dropped, and only
# processes started here are ever signalled.
#
# Env: SANDBOX_PULSE=1        also start pipewire-pulse (for server-delta measurements)
#      SANDBOX_NO_HEADPHONES=1  do not start the fake test.headphones device
# Exported to <command>: SANDBOX_DIR, SANDBOX_PW_PID, SANDBOX_WP_PID, SANDBOX_PULSE_PID,
#      XDG_RUNTIME_DIR (the sandbox socket is $XDG_RUNTIME_DIR/pipewire-0).
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if [ "${1:-}" = "--inner" ]; then shift; INNER=1; else INNER=0; fi

if [ "$INNER" = 0 ]; then
  [ $# -ge 1 ] || { sed -n '2,19p' "${BASH_SOURCE[0]}"; exit 2; }
  keep=0; [ "$1" = "--keep" ] && { keep=1; shift; }
  command -v dbus-run-session >/dev/null || { echo "dbus-run-session missing" >&2; exit 1; }
  dir=$(mktemp -d "${TMPDIR:-/tmp}/fsw.XXXXXX")
  chmod 700 "$dir"
  mkdir -p "$dir"/{run,config,state,cache,data}
  chmod 700 "$dir/run"
  mkdir -p "$dir/config/wireplumber/wireplumber.conf.d"
  cp "$here/sandbox/wireplumber-sandbox.conf" "$dir/config/wireplumber/wireplumber.conf.d/10-sandbox.conf"
  # Whitelist environment: nothing that points at the live session survives.
  env -i HOME="$HOME" PATH="$PATH" LANG="${LANG:-C.UTF-8}" TERM="${TERM:-dumb}" \
      CARGO_HOME="${CARGO_HOME:-}" RUSTUP_HOME="${RUSTUP_HOME:-}" CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-}" \
      SANDBOX_PULSE="${SANDBOX_PULSE:-}" SANDBOX_NO_HEADPHONES="${SANDBOX_NO_HEADPHONES:-}" \
      SANDBOX_KEEP="$keep" SANDBOX_DIR="$dir" WIREPLUMBER_DEBUG="${WIREPLUMBER_DEBUG:-}" PIPEWIRE_DEBUG="${PIPEWIRE_DEBUG:-}" \
      XDG_RUNTIME_DIR="$dir/run" PIPEWIRE_RUNTIME_DIR="$dir/run" \
      XDG_CONFIG_HOME="$dir/config" XDG_STATE_HOME="$dir/state" \
      XDG_CACHE_HOME="$dir/cache" XDG_DATA_HOME="$dir/data" \
      dbus-run-session -- "${BASH_SOURCE[0]}" --inner "$@"
  rc=$?
  [ "$keep" = 1 ] || rm -rf "$dir"
  exit $rc
fi

# ---- inner: runs inside the private D-Bus session -------------------------------
pids=()
cleanup() {
  trap - EXIT INT TERM
  [ -x "$here/fake-device.sh" ] && "$here/fake-device.sh" stop >/dev/null 2>&1 || true
  for ((i=${#pids[@]}-1; i>=0; i--)); do kill "${pids[i]}" 2>/dev/null || true; done
  for p in "${pids[@]}"; do wait "$p" 2>/dev/null || true; done
}
trap cleanup EXIT INT TERM
# Refuse to run if anything could still point at the live session.
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: XDG_RUNTIME_DIR is a live path" >&2; exit 1;; esac
unset PIPEWIRE_REMOTE PULSE_SERVER PULSE_RUNTIME_PATH WAYLAND_DISPLAY DISPLAY

pipewire -c "$here/sandbox/pipewire.conf" >"$SANDBOX_DIR/pipewire.log" 2>&1 & SANDBOX_PW_PID=$!; pids+=("$SANDBOX_PW_PID")
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/pipewire-0" ] && break; sleep 0.05; done
[ -S "$XDG_RUNTIME_DIR/pipewire-0" ] || { echo "sandbox pipewire did not start"; cat "$SANDBOX_DIR/pipewire.log"; exit 1; }

wireplumber >"$SANDBOX_DIR/wireplumber.log" 2>&1 & SANDBOX_WP_PID=$!; pids+=("$SANDBOX_WP_PID")
SANDBOX_PULSE_PID=
if [ -n "${SANDBOX_PULSE:-}" ]; then
  pipewire-pulse >"$SANDBOX_DIR/pipewire-pulse.log" 2>&1 & SANDBOX_PULSE_PID=$!; pids+=("$SANDBOX_PULSE_PID")
fi
export SANDBOX_PW_PID SANDBOX_WP_PID SANDBOX_PULSE_PID

# WirePlumber is ready once the "default" metadata object exists.
for _ in $(seq 150); do pw-dump 2>/dev/null | jq -e '.[]|select(.type=="PipeWire:Interface:Metadata" and .props["metadata.name"]=="default")' >/dev/null 2>&1 && break; sleep 0.1; done
if [ -z "${SANDBOX_NO_HEADPHONES:-}" ]; then "$here/fake-device.sh" start >/dev/null; fi

"$@"
