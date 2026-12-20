#!/usr/bin/env bash
# WP17 live-ish acceptance in a headless compositor (kwin_wayland --virtual), inside the PipeWire sandbox, so no
# window reaches the user's screen:  tools/pw-sandbox/run.sh app/src-tauri/tests/gui-sandbox.sh
# Checks: the window opens (kwin sees it), a second launch exits 0 at once (already-open + raise), close = exit in
# Stage 2 (the client and every WebKit child are gone within 2 s), a new launch opens a fresh window, the client says
# hello again after a daemon
# restart, `quit` ends the client and every WebKit child. Also: the page's own invoke('rpc') reaches the daemon
# and is answered `ok` (a socat logging proxy between client and daemon sees the pair), the reader does not poll
# while the daemon is gone. Window activation by token is NOT checked here (the live focus check, plan section
# 21 item 8, stays open).
# Build first with the page embedded:  cargo build --locked --release --features custom-protocol  (without it the
# window loads devUrl http://localhost:1420 and shows a connection error, and the rpc checks fail).
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
T=${CARGO_TARGET_DIR:-$repo/target}/release; UI=$T/freeseries-app; D=$T/freeseriesd
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: live XDG_RUNTIME_DIR" >&2; exit 1;; esac
export FREESERIES_START_CMD=/bin/true
W=$SANDBOX_DIR; fail=0; pids=()
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1 (got $2, want $3)"; fail=1; fi; }
cleanup() {
  for p in "${pids[@]}"; do kill "$p" 2>/dev/null; done; wait 2>/dev/null
  # WebKit/GTK activate xdg-document-portal on the sandbox bus; its FUSE mount would make run.sh's rm race.
  # Only portal processes whose environment carries THIS sandbox's runtime dir are touched, never the live ones.
  for p in $(pgrep -u "$(id -u)" -f "xdg-(document|permission)"); do
    tr '\0' '\n' <"/proc/$p/environ" 2>/dev/null | grep -qx "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" && kill "$p" 2>/dev/null
  done; sleep 0.3
  fusermount3 -uz "$XDG_RUNTIME_DIR/doc" 2>/dev/null || fusermount -uz "$XDG_RUNTIME_DIR/doc" 2>/dev/null
}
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
# Everything goes through a logging proxy so the page's traffic is visible.
export FREESERIES_SOCK="$XDG_RUNTIME_DIR/proxy.sock"
socat -v UNIX-LISTEN:"$FREESERIES_SOCK",fork UNIX-CONNECT:"$XDG_RUNTIME_DIR/freeseries/daemon.sock" 2>"$W/proxy.log" & pids+=($!)
for _ in $(seq 50); do [ -S "$FREESERIES_SOCK" ] && break; sleep 0.1; done
kwin_wayland --virtual --socket fsw0 --no-lockscreen --width 1280 --height 800 >"$W/kwin.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/fsw0" ] && break; sleep 0.1; done
export WAYLAND_DISPLAY=fsw0 GDK_BACKEND=wayland
"$UI" >"$W/ui.log" 2>&1 & ui=$!; pids+=("$ui")
for _ in $(seq 20); do [ "$(vis)" = N1 ] && break; sleep 1; done
check "client alive after start" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
check "window visible in kwin" "$(vis)" N1
sleep 3
# The page asks list_outputs through invoke('rpc'): find its request id, then the reply with that id and `ok`.
rid=$(grep -o '"cmd":"list_outputs"[^}]*}\|{[^{}]*"cmd":"list_outputs"[^}]*}' "$W/proxy.log" | grep -o '"id":[0-9]*' | head -1)
check "page invoke('rpc') list_outputs reached the daemon" "$([ -n "$rid" ] && echo yes || echo no)" yes
check "daemon answered it ok" "$(grep -c "${rid:-NOID},\?.*\"ok\"\|\"ok\".*${rid:-NOID}[,}]" "$W/proxy.log" | awk '{print ($1>0)?"yes":"no"}')" yes
echo "descendants: $(desc $ui | wc -l) ($(for p in $(desc $ui); do cat /proc/$p/comm; done | tr '\n' ' '))"
t0=$(date +%s%N); rc=$(exitcode_within 5 "$UI"); t1=$(date +%s%N)
check "second launch exits 0 (already-open)" "$rc" 0
echo "(second launch took $(( (t1-t0)/1000000 )) ms)"
check "first client survives the second launch" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
kids0=$(desc $ui | tr '\n' ' ')
kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });'
for _ in $(seq 20); do [ -d /proc/$ui ] || break; sleep 0.1; done; sleep 0.2
left=0; for p in $ui $kids0; do [ -d /proc/$p ] && left=$((left+1)); done
check "close = exit: no client or WebKit process within 2 s (Stage 2)" "$left" 0
check "close = exit: window gone from the compositor" "$(vis)" N0
echo "after close: windows=$(vis)"
"$UI" >"$W/ui2.log" 2>&1 & ui=$!; pids+=("$ui")
for _ in $(seq 20); do [ "$(vis)" = N1 ] && break; sleep 1; done
check "a new launch opens a fresh window" "$(vis)" N1
check "the new client is a new process" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
kill "$dpid"; wait "$dpid" 2>/dev/null; rm -f "$XDG_RUNTIME_DIR/freeseries/daemon.sock"
# With the daemon gone the reader must back off, not poll: count its voluntary context switches over 8 s.
tid=$(for t in /proc/$ui/task/*; do [ "$(cat $t/comm)" = fs-reader ] && basename $t; done)
sw() { awk '/^voluntary_ctxt_switches/ {print $2}' /proc/$ui/task/$tid/status; }
sleep 8; a=$(sw); sleep 8; b=$(sw)
echo "fs-reader wakeups while the daemon is gone (8 s window, 8..16 s after it left): $((b-a))"
check "reader backs off while the daemon is gone (<= 6 wakeups in 8 s; was ~50 at 10 Hz)" "$([ $((b-a)) -le 6 ] && echo ok || echo many)" ok
start_daemon
# Wait for the OLD client to say hello again (a launch now would race it and become the UI itself).
ok=1; for _ in $(seq 60); do grep -c "\"pid\":$ui[,}]" "$W/proxy.log" | grep -qx 1 || { ok=0; break; }; sleep 1; done
[ $ok = 0 ] && ok=$(exitcode_within 5 "$UI")
check "after daemon restart the client said hello again (second launch exits 0)" "$ok" 0
check "client still alive after the restart" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
kids=$(desc $ui | tr '\n' ' ')
"$D" ctl quit >/dev/null 2>&1
sleep 1.5
left=0; for p in $ui $kids; do [ -d /proc/$p ] && left=$((left+1)); done
check "quit ends the client and its WebKit children" "$left" 0
exit $fail
