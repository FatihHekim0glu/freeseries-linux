#!/usr/bin/env bash
# Interaction tests of the native window (linux/freeseries-ui, tests/ui.rs + tests/common): real clicks, drags, wheel,
# typing and keys, driven through the window's own event queue (src/uitest.rs, cargo feature `uitest`, not in the dist
# build). Fully private like tools/linux/slint-sandbox.sh: private kwin_wayland --virtual, runtime dir, D-Bus,
# PipeWire sandbox and daemon; nothing on the user's screen or audio, every process started here is stopped at the end,
# and the run fails if a freeseries-ui of this sandbox is left.
#
#   tools/linux/slint-uitest.sh [test-name-filter ...]     build what is missing, run the tests (all by default)
#   tools/linux/slint-uitest.sh -- <args for the test binary>   e.g. -- --nocapture
#   tools/linux/slint-uitest.sh shell                     daemon + compositor + the uitest window binary, then `$SHELL`-less:
#                                                         run `... shell <cmd>` to run <cmd> inside (env UI D W; see
#                                                         `ui-client` in the README to drive a window by hand)
#
# Env: CARGO_TARGET_DIR (default <repo>/linux/freeseries-ui/target-ui; the uitest build goes to UITEST_TARGET, default ${T}-uitest, the daemon
#      to ${T}-d), FREESERIESD (an existing daemon binary: skips building it), SANDBOX_TMP (scratch, never /tmp).
# Screenshots and logs of a run: $W (printed at the start; kept under SANDBOX_TMP/uitest-last).
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
ui_dir=$repo/linux/freeseries-ui
T=${CARGO_TARGET_DIR:-$ui_dir/target-ui}
UT=${UITEST_TARGET:-${T}-uitest}
export TMPDIR=${SANDBOX_TMP:-$HOME/.cache/freeseries-wt/tmp}; mkdir -p "$TMPDIR"

if [ "${1:-}" = --inside ]; then   # inside the sandbox, daemon and compositor are up (slint-sandbox.sh run)
  shift; exe=$1; shift
  keep=$TMPDIR/uitest-last; rm -rf "$keep"; mkdir -p "$keep"
  echo "scratch (logs, screenshots): $W -> copied to $keep"
  "$exe" --test-threads=1 "$@"; rc=$?
  left=0
  for p in $(pgrep -u "$(id -u)" -x freeseries-ui); do
    if tr "\0" "\n" <"/proc/$p/environ" 2>/dev/null | grep -qx "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR"; then left=$((left+1)); kill "$p"; fi
  done
  if [ $left -ne 0 ]; then echo "FAIL $left freeseries-ui process(es) left behind"; rc=1; else echo "PASS no freeseries-ui left behind"; fi
  cp -a "$W"/. "$keep"/ 2>/dev/null
  exit $rc
fi

mode=test
case "${1:-}" in shell) mode=shell; shift;; --) shift;; esac
filters=("$@")
. ~/.cargo/env
# 1. build: the window and the test binary with the uitest feature (dev profile: fast to build, plenty fast to run)
out=$(cd "$ui_dir" && CARGO_TARGET_DIR=$UT cargo test --features uitest --test ui --no-run --message-format=json 2>"$TMPDIR/uitest-build.log") \
  || { tail -30 "$TMPDIR/uitest-build.log"; exit 1; }
exe=$(printf '%s\n' "$out" | jq -r 'select(.reason=="compiler-artifact" and .target.name=="ui" and .executable!=null) | .executable' | tail -1)
uibin=$UT/debug/freeseries-ui
[ -x "$exe" ] && [ -x "$uibin" ] || { echo "no test binary built"; exit 1; }
# 2. the daemon
if [ -z "${FREESERIESD:-}" ]; then
  (cd "$repo" && CARGO_TARGET_DIR=${T}-d cargo build --profile dist -p freeseriesd 2>>"$TMPDIR/uitest-build.log") || { tail -30 "$TMPDIR/uitest-build.log"; exit 1; }
  export FREESERIESD=${T}-d/dist/freeseriesd
fi
# 3. daemon + compositor + window binary under the private sandbox, then the tests (or the command given to `shell`)
# The sandbox wrapper passes only CARGO_TARGET_DIR on, and slint-sandbox.sh finds its binaries below it: stage links.
stage=$TMPDIR/uitest-stage; rm -rf "$stage" "$stage-d"; mkdir -p "$stage/dist" "$stage-d/dist"
ln -s "$uibin" "$stage/dist/freeseries-ui"; ln -s "$FREESERIESD" "$stage-d/dist/freeseriesd"
export CARGO_TARGET_DIR=$stage
if [ $mode = shell ]; then exec "$here/slint-sandbox.sh" run "${filters[@]}"; fi
exec "$here/slint-sandbox.sh" run "$here/slint-uitest.sh" --inside "$exe" "${filters[@]}"
