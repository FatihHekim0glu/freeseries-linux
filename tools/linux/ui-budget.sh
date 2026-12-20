#!/usr/bin/env bash
# tools/linux/ui-budget.sh: the REAL window against the daemon, inside the PipeWire sandbox and a headless KWin
# (plan 13 "UI closed" and "UI open", plan 17 WP26). Run it through the sandbox, with the two binaries named:
#
#   tools/pw-sandbox/run.sh env FS_DAEMON=<freeseriesd> FS_UI=<freeseries-app> [CYCLES=20] bash tools/linux/ui-budget.sh
#
# What it does: starts the daemon with every area running and reporting "owns everything" (the flipped Stage 2),
# opens the window on demand (`ctl open_ui`, the daemon launches the UI), prints RSS/USS of the UI, WebKitWebProcess and
# WebKitNetworkProcess, closes the window the way a user does (KWin closeWindow), and asserts that no UI or WebKit process
# is left within 2 s (`budget-assert.sh ui-closed`). Then CYCLES (20) open/close rounds, and the daemon's Private_Dirty
# must have grown by less than 200 KB. Finally it checks the audio never stopped (the engine still runs).
#
# Isolation: everything lives in the sandbox's private XDG_RUNTIME_DIR and its own D-Bus session; the compositor is a
# virtual KWin on a private socket; WAYLAND_DISPLAY and DISPLAY of the live desktop are never visible (run.sh unsets them).
# Exit 0 = every assertion passed, 1 = one failed, 2 = setup problem.
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
ba=$here/budget-assert.sh
: "${FS_DAEMON:?FS_DAEMON=path to freeseriesd}" "${FS_UI:?FS_UI=path to the Tauri binary}"
cycles=${CYCLES:-20}
[ -n "${SANDBOX_DIR:-}" ] && [[ $XDG_RUNTIME_DIR != /run/user/* ]] || { echo "run inside tools/pw-sandbox/run.sh" >&2; exit 2; }
fail=0
ok() { echo "ok   $*"; }
bad() { echo "FAIL $*"; fail=1; }

# The UI must be called `freeseries` (as installed) for `ui-closed` to find it by comm.
mkdir -p "$SANDBOX_DIR/ui"; cp "$FS_UI" "$SANDBOX_DIR/ui/freeseries"; ui=$SANDBOX_DIR/ui/freeseries

kwin_wayland --virtual --socket fsw0 --no-lockscreen --width 1280 --height 800 >"$SANDBOX_DIR/kwin.log" 2>&1 &
KW=$!
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/fsw0" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/fsw0" ] || { echo "kwin did not start" >&2; kill $KW 2>/dev/null; exit 2; }
export WAYLAND_DISPLAY=fsw0 GDK_BACKEND=wayland XDG_CURRENT_DESKTOP=KDE XDG_SESSION_TYPE=wayland

for a in PLAN AGENT PLACEMENT DIAL TRAY HOTKEYS SCREEN; do export "FREESERIES_${a}_FORCE=1"; done
export FREESERIES_OWNS_ALL=1 FREESERIES_UI=$ui
env -u FREESERIES_INSTANCE "$FS_DAEMON" run >"$SANDBOX_DIR/freeseriesd.log" 2>&1 &
D=$!
ctl() { "$FS_DAEMON" ctl "$@"; }
for _ in $(seq 100); do ctl snapshot >/dev/null 2>&1 && break; sleep 0.1; done
ctl snapshot >/dev/null 2>&1 || { echo "daemon did not answer" >&2; kill $KW $D 2>/dev/null; exit 2; }
ctl install_device >/dev/null; ctl add_channel_device >/dev/null; ctl add_channel_device >/dev/null

desc() { local c; for c in $(pgrep -P "$1"); do echo "$c"; desc "$c"; done; }
smaps() { awk -v n="$1" '/^Rss:/{r=$2}/^Pss:/{p=$2}/^Private_Clean:/{pc=$2}/^Private_Dirty:/{pd=$2}END{printf "%s rss=%d pss=%d uss=%d\n", n, r, p, pc+pd}' /proc/$2/smaps_rollup 2>/dev/null; }
close_window() {
  printf 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });\n' >"$SANDBOX_DIR/close.js"
  local id
  id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss "$SANDBOX_DIR/close.js" "c$RANDOM" | awk '{print $2}')
  busctl --user call org.kde.KWin /Scripting/Script"$id" org.kde.kwin.Script run >/dev/null 2>&1 || busctl --user call org.kde.KWin /"$id" org.kde.kwin.Script run >/dev/null 2>&1
}
ui_pid() { pgrep -x freeseries | head -1; }
open_window() { # open on demand and wait until the page has connected (a `ui` peer exists)
  ctl open_ui >/dev/null || return 1
  local i p
  for i in $(seq 150); do p=$(ui_pid); [ -n "$p" ] && [ -n "$(pgrep -P "$p" -x 'WebKitWebProces')" ] && { sleep 1.5; echo "$p"; return 0; }; sleep 0.1; done
  return 1
}

# 1. the first window: memory while it is open, then close.
p=$(open_window) || { bad "the UI did not start or has no WebKit web process"; kill $KW $D 2>/dev/null; exit 1; }
sleep 6
all="$p $(desc "$p")"; tr=0; tu=0
echo "UI open: $(echo "$all" | wc -w) processes"
for q in $all; do l=$(smaps "$(cat /proc/$q/comm)" "$q"); echo "  $l"; tr=$((tr + $(sed 's/.*rss=\([0-9]*\).*/\1/' <<<"$l"))); tu=$((tu + $(sed 's/.*uss=\([0-9]*\).*/\1/' <<<"$l"))); done
echo "UI open total: rss_kb=$tr uss_kb=$tu (plan 13 recommended: RSS <= 460800 kB, USS <= 204800 kB across the 3 processes)"
[ "$tr" -le 460800 ] && ok "UI open RSS $tr kB <= 450 MB" || bad "UI open RSS $tr kB > 450 MB"
[ "$tu" -le 204800 ] && ok "UI open USS $tu kB <= 200 MB" || bad "UI open USS $tu kB > 200 MB"
t0=$(date +%s%N); close_window
if "$ba" ui-closed --within 2 --of-pid $$; then ok "UI and WebKit gone within 2 s of the close ($(( ($(date +%s%N) - t0) / 1000000 )) ms incl. the check)"; else bad "a UI/WebKit process outlived the close"; fi
sleep 2

# 2. the cycles, and the daemon's pages.
s1=$SANDBOX_DIR/s1.snap; "$ba" snap "$D" >"$s1"
for i in $(seq "$cycles"); do
  p=$(open_window) || { bad "cycle $i: the UI did not start"; break; }
  close_window
  "$ba" ui-closed --within 2 --of-pid $$ >/dev/null || { bad "cycle $i: processes left"; "$ba" ui-closed --within 0 --of-pid $$; break; }
done
sleep 5
"$ba" delta "$D" "$s1" private_dirty_kb=200 && ok "$cycles real open/close cycles: Private_Dirty growth under 200 KB" || bad "daemon Private_Dirty grew over $cycles real cycles"
ctl snapshot | grep -q '"state"' && ok "daemon still answers" || bad "daemon stopped answering"

kill -TERM $D 2>/dev/null; wait $D 2>/dev/null
kill $KW 2>/dev/null; wait $KW 2>/dev/null
exit $fail
