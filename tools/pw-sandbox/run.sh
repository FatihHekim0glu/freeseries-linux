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
# The session bus has ONE service directory, $SANDBOX_DIR/data/dbus-1/services (sandbox/session-bus.conf), so it
# never activates a host service. On exit every process that carries this sandbox's XDG_RUNTIME_DIR is killed, a
# FUSE mount under it (xdg-document-portal) is unmounted, and the directory is removed.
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
  # Everything that was started with this sandbox's runtime dir (a daemon a test leaked, a portal that was
  # activated anyway, dbus-daemon itself) dies; the FUSE mount of xdg-document-portal goes before the rm.
  sandbox_cleanup() {
    trap - EXIT INT TERM
    local sig f p n=0
    for sig in TERM KILL; do
      f=$(grep -lzxF "XDG_RUNTIME_DIR=$dir/run" /proc/[0-9]*/environ 2>/dev/null || true)
      [ -n "$f" ] || break
      for p in $f; do p=${p#/proc/}; p=${p%/environ}; [ "$p" = "$$" ] || kill -"$sig" "$p" 2>/dev/null || true; done
      sleep 0.3
    done
    while grep -q " $dir/run/doc " /proc/mounts 2>/dev/null && [ $n -lt 10 ]; do
      fusermount3 -u "$dir/run/doc" 2>/dev/null || fusermount3 -uz "$dir/run/doc" 2>/dev/null || true
      n=$((n + 1)); sleep 0.2
    done
    rm -rf "$dir" 2>/dev/null || { find "$dir" -depth -type d -exec rmdir {} + 2>/dev/null; rmdir "$dir" 2>/dev/null; } || true
  }
  if [ "$keep" = 0 ]; then trap sandbox_cleanup EXIT; trap 'exit 130' INT; trap 'exit 143' TERM; fi
  chmod 700 "$dir"
  mkdir -p "$dir"/{run,config,state,cache,data} "$dir/data/dbus-1/services"
  chmod 700 "$dir/run"
  sed -e "s|@RUNDIR@|$dir/run|" -e "s|@SERVICEDIR@|$dir/data/dbus-1/services|" "$here/sandbox/session-bus.conf" >"$dir/session-bus.conf"
  mkdir -p "$dir/config/wireplumber/wireplumber.conf.d"
  cp "$here/sandbox/wireplumber-sandbox.conf" "$dir/config/wireplumber/wireplumber.conf.d/10-sandbox.conf"
  # Whitelist environment: nothing that points at the live session survives.
  # Toolchain and CI variables (FSD_KWIN: socket of a private headless KWin; CI_REQUIRE_ALL, FS_REQUIRE_SOFA: a skip
  # fails) pass only when set: an empty CARGO_TARGET_DIR is an error for cargo.
  tool=(); for v in CARGO_HOME RUSTUP_HOME CARGO_TARGET_DIR FSD_KWIN CI_REQUIRE_ALL FS_REQUIRE_SOFA FS_S1_CPU_MILLI FREESERIESD FREESERIES_UI_BIN FREESERIES_UI_SHOT_BIN SANDBOX_TMP RSS_KB PSS_KB PD_KB THREADS CPU_MILLI CSW_PER_S_X100 POPULATE; do if [ -n "${!v:-}" ]; then tool+=("$v=${!v}"); fi; done
  env -i HOME="$HOME" PATH="$PATH" LANG="${LANG:-C.UTF-8}" TERM="${TERM:-dumb}" ${tool[@]+"${tool[@]}"} \
      SANDBOX_PULSE="${SANDBOX_PULSE:-}" SANDBOX_NO_HEADPHONES="${SANDBOX_NO_HEADPHONES:-}" \
      SANDBOX_KEEP="$keep" SANDBOX_DIR="$dir" WIREPLUMBER_DEBUG="${WIREPLUMBER_DEBUG:-}" PIPEWIRE_DEBUG="${PIPEWIRE_DEBUG:-}" \
      XDG_RUNTIME_DIR="$dir/run" PIPEWIRE_RUNTIME_DIR="$dir/run" \
      XDG_CONFIG_HOME="$dir/config" XDG_STATE_HOME="$dir/state" \
      XDG_CACHE_HOME="$dir/cache" XDG_DATA_HOME="$dir/data" \
      dbus-run-session --config-file="$dir/session-bus.conf" -- "${BASH_SOURCE[0]}" --inner "$@" || rc=$?
  exit "${rc:-0}"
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

# WirePlumber is ready once every node in the dump has ports (it configured them).
# $1: node name regexp to wait for. Prints the WirePlumber log and exits 1 on timeout.
wait_ports() {
  for _ in $(seq 150); do
    pw-dump 2>/dev/null | jq -e --arg re "$1" '[.[]|select(.type=="PipeWire:Interface:Node" and ((.info.props["node.name"]//"")|test($re)))] as $n
      | ($n|length) > 0 and all($n[]; (.info["n-input-ports"]+.info["n-output-ports"]) > 0)' >/dev/null 2>&1 && return 0
    sleep 0.1
  done
  echo "sandbox: WirePlumber did not configure nodes matching '$1' within 15 s" >&2
  tail -n 40 "$SANDBOX_DIR/wireplumber.log" >&2; exit 1
}
wait_ports '^test\.(speakers|mic)$'
if [ -z "${SANDBOX_NO_HEADPHONES:-}" ]; then "$here/fake-device.sh" start >/dev/null; wait_ports '^test\.headphones$'; fi

"$@"
