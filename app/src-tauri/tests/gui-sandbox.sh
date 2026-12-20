#!/usr/bin/env bash
# WP17 live-ish acceptance in a headless compositor (kwin_wayland --virtual), inside the PipeWire sandbox, so no
# window reaches the user's screen:  tools/pw-sandbox/run.sh app/src-tauri/tests/gui-sandbox.sh
# Checks: the window opens (kwin sees it), a second launch exits 0 at once (already-open + raise), close = hide in
# Stage 1 (process survives, window not visible), raise shows it again, the client says hello again after a daemon
# restart, `quit` ends the client and every WebKit child.
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
T=${CARGO_TARGET_DIR:-$repo/target}/release; UI=$T/freeseries-app; D=$T/freeseriesd
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: live XDG_RUNTIME_DIR" >&2; exit 1;; esac
export FREESERIES_START_CMD=/bin/true
W=$SANDBOX_DIR; fail=0; pids=()
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1 (got $2, want $3)"; fail=1; fi; }
cleanup() { for p in "${pids[@]}"; do kill "$p" 2>/dev/null; done; wait 2>/dev/null; }
trap cleanup EXIT
desc() { local c; for c in $(pgrep -P "$1"); do echo "$c"; desc "$c"; done; }
start_daemon() { "$D" >"$W/daemon.log" 2>&1 & dpid=$!; pids+=("$dpid"); for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] && return 0; sleep 0.1; done; return 1; }
kscript() { # JS body -> run in KWin, output lands in kwin.log
  printf '%s\n' "$1" >"$W/k.js"
  local id; id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss "$W/k.js" "k$RANDOM" | awk '{print $2}')
  busctl --user call org.kde.KWin /Scripting/Script$id org.kde.kwin.Script run >/dev/null 2>&1 || busctl --user call org.kde.KWin /$id org.kde.kwin.Script run >/dev/null 2>&1
  sleep 0.5
}
# How many "FreeSeries" windows KWin shows (a hidden Tauri window is unmapped and drops out). The script reports
# through a D-Bus call that busctl monitor records, because KWin's print() output is not reachable.
vis() {
  : >"$W/mon.txt"
  busctl --user monitor >"$W/mon.txt" 2>&1 & local m=$!
  sleep 0.3
  kscript 'var n = 0; workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") n++; }); callDBus("fs.probe", "/p", "fs.probe", "count", "N" + n);'
  kill $m 2>/dev/null; wait $m 2>/dev/null
  grep -o 'N[0-9]' "$W/mon.txt" | tail -1
}
exitcode_within() { local s=$1; shift; timeout "$s" "$@" >/dev/null 2>&1; echo $?; }

start_daemon || { echo "daemon did not start"; exit 1; }
kwin_wayland --virtual --socket fsw0 --no-lockscreen --width 1280 --height 800 >"$W/kwin.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/fsw0" ] && break; sleep 0.1; done
export WAYLAND_DISPLAY=fsw0 GDK_BACKEND=wayland
"$UI" >"$W/ui.log" 2>&1 & ui=$!; pids+=("$ui")
for _ in $(seq 20); do [ "$(vis)" = N1 ] && break; sleep 1; done
check "client alive after start" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
check "window visible in kwin" "$(vis)" N1
echo "descendants: $(desc $ui | wc -l) ($(for p in $(desc $ui); do cat /proc/$p/comm; done | tr '\n' ' '))"
t0=$(date +%s%N); rc=$(exitcode_within 5 "$UI"); t1=$(date +%s%N)
check "second launch exits 0 (already-open)" "$rc" 0
echo "(second launch took $(( (t1-t0)/1000000 )) ms)"
check "first client survives the second launch" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });'
sleep 1
check "close = hide: client still alive (Stage 1)" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
check "close = hide: window gone from the compositor" "$(vis)" N0
echo "after close: windows=$(vis)"
"$UI" >/dev/null 2>&1; sleep 1
check "raise shows the hidden window again" "$(vis)" N1
kill "$dpid"; wait "$dpid" 2>/dev/null; rm -f "$XDG_RUNTIME_DIR/freeseries/daemon.sock"
sleep 1; start_daemon; sleep 2
check "after daemon restart the client said hello again (second launch exits 0)" "$(exitcode_within 5 "$UI")" 0
check "client still alive after the restart" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
kids=$(desc $ui | tr '\n' ' ')
"$D" ctl quit >/dev/null 2>&1
sleep 1.5
left=0; for p in $ui $kids; do [ -d /proc/$p ] && left=$((left+1)); done
check "quit ends the client and its WebKit children" "$left" 0
exit $fail
