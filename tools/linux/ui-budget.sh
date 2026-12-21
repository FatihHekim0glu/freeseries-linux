#!/usr/bin/env bash
# tools/linux/ui-budget.sh: the REAL window against the daemon, inside the PipeWire sandbox and a headless KWin
# (plan 13 "UI closed" and "UI open", plan 17 WP26). Run it through the sandbox, with the two binaries named:
#
#   tools/pw-sandbox/run.sh env FS_DAEMON=<freeseriesd> FS_UI=<freeseries-app> [CYCLES=20] bash tools/linux/ui-budget.sh
#
# What it does: starts the daemon (Stage 2: it owns every area),
# opens the window on demand (`ctl open_ui`, the daemon launches the UI), prints RSS/USS of the UI, WebKitWebProcess and
# WebKitNetworkProcess, closes the window the way a user does (KWin closeWindow), and asserts that no UI or WebKit process
# is left within 2 s (`budget-assert.sh ui-closed`). Then CYCLES (20) open/close rounds, and the daemon's Private_Dirty
# must have grown by less than 200 KB. During the cycles a tone plays into freeseries.media through a ten-band plan and test.headphones' monitor is
# recorded: no 10 ms block may fall more than 6 dB below the median level, engine xruns must not change, and status.state
# must still be "running" (the audio level is continuous throughout).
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
cleanup() { # the compositor and every UI process of THIS sandbox are gone before run.sh removes the directory
  local p
  [ -n "${REC:-}" ] && kill "$REC" 2>/dev/null
  [ -n "${TONE:-}" ] && kill "$TONE" 2>/dev/null
  for p in $(pgrep -x 'freeseries|WebKitWebProces|WebKitNetworkPr|WebKitGPUProces' 2>/dev/null); do
    tr '\0' '\n' </proc/$p/environ 2>/dev/null | grep -qxF "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" && kill "$p" 2>/dev/null
  done
  [ -n "${D:-}" ] && kill -TERM "$D" 2>/dev/null
  [ -n "${KW:-}" ] && kill "$KW" 2>/dev/null
  wait 2>/dev/null
}
trap cleanup EXIT
trap 'exit 130' INT TERM
ok() { echo "ok   $*"; }
bad() { echo "FAIL $*"; fail=1; }

# The UI must be called `freeseries` (as installed) for `ui-closed` to find it by comm.
mkdir -p "$SANDBOX_DIR/ui"; cp "$FS_UI" "$SANDBOX_DIR/ui/freeseries"; ui=$SANDBOX_DIR/ui/freeseries

kwin_wayland --virtual --socket fsw0 --no-lockscreen --width 1280 --height 800 >"$SANDBOX_DIR/kwin.log" 2>&1 &
KW=$!
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/fsw0" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/fsw0" ] || { echo "kwin did not start" >&2; kill $KW 2>/dev/null; exit 2; }
export WAYLAND_DISPLAY=fsw0 GDK_BACKEND=wayland XDG_CURRENT_DESKTOP=KDE XDG_SESSION_TYPE=wayland

export FREESERIES_UI=$ui
env -u FREESERIES_INSTANCE "$FS_DAEMON" run >"$SANDBOX_DIR/freeseriesd.log" 2>&1 &
D=$!
ctl() { "$FS_DAEMON" ctl "$@"; }
for _ in $(seq 100); do ctl snapshot >/dev/null 2>&1 && break; sleep 0.1; done
ctl snapshot >/dev/null 2>&1 || { echo "daemon did not answer" >&2; kill $KW $D 2>/dev/null; exit 2; }
ctl install_device >/dev/null; ctl add_channel_device >/dev/null; ctl add_channel_device >/dev/null

# Audio: the ten-band plan, a tone into Media, and a recorder on the headphones' monitor.
plan=$(python3 -I - <<'PY'
import json
bands=[{"kind":["peak","lowShelf","highShelf"][i%3],"fc":60.0*1.6**i,"gainDb":2.0 if i%2==0 else -2.0,"q":0.9} for i in range(10)]
preset={"preampDb":-3.0,"bands":bands}
ch=lambda i:{"id":i,"from":"pw:freeseries."+i,"volume":1.0,"preset":preset}
# What the Stage 2 window would have saved: the daemon derives the plan from the settings (policy/plan.rs).
chan=lambda:{"volume":1.0,"muted":False,"presetName":"Budget","preset":preset}
print(json.dumps({"patch":{"running":True,"autoSwitch":True,"chosen":"pw:test.headphones",
  "outputs":[{"id":"pw:test.headphones","name":"Test Headphones","correction":{"name":"Budget","preset":preset}}],
  "channels":{"main":chan(),"media":chan(),"chat":chan()}}}))
PY
)
ctl settings_patch "$plan" >/dev/null || { echo "settings_patch failed" >&2; exit 2; }
status_state() { ctl snapshot | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["status"]["state"])' 2>/dev/null; }
xruns() { ctl engine_stats | python3 -I -c 'import json,sys; print(json.load(sys.stdin)["xruns"])' 2>/dev/null; }
for _ in $(seq 80); do [ "$(status_state)" = running ] && break; sleep 0.1; done
[ "$(status_state)" = running ] || { echo "the engine did not reach running on the plan" >&2; exit 2; }
python3 -I -c '
import array, math, sys
b = array.array("f")
for n in range(4800):
    s = 0.1 * math.sin(math.tau * 440.0 * n / 48000.0)
    b.append(s); b.append(s)
data = b.tobytes()
try:
    while True:
        sys.stdout.buffer.write(data); sys.stdout.buffer.flush()
except BrokenPipeError:
    pass
' | pw-cat -p --raw --target freeseries.media --latency 1024 --rate 48000 --channels 2 --format f32 - >/dev/null 2>&1 &
TONE=$!
sleep 3

desc() { local c; for c in $(pgrep -P "$1"); do echo "$c"; desc "$c"; done; }
smaps() { awk -v n="$1" '/^Rss:/{r=$2}/^Pss:/{p=$2}/^Private_Clean:/{pc=$2}/^Private_Dirty:/{pd=$2}END{printf "%s rss=%d pss=%d uss=%d\n", n, r, p, pc+pd}' /proc/$2/smaps_rollup 2>/dev/null; }
close_window() {
  printf 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });\n' >"$SANDBOX_DIR/close.js"
  local id
  id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss "$SANDBOX_DIR/close.js" "c$RANDOM" | awk '{print $2}')
  busctl --user call org.kde.KWin /Scripting/Script"$id" org.kde.kwin.Script run >/dev/null 2>&1 || busctl --user call org.kde.KWin /"$id" org.kde.kwin.Script run >/dev/null 2>&1
}
ui_pid() { pgrep -x -P "$D" freeseries | head -1; } # the daemon starts the UI: only ITS child counts (other sandboxes and the live desktop have their own)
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
x0=$(xruns)
pw-record -P "{ stream.capture.sink=true }" --target test.headphones --latency 1024 --rate 48000 --channels 2 --format f32 "$SANDBOX_DIR/level.wav" >/dev/null 2>&1 &
REC=$!
sleep 1
for i in $(seq "$cycles"); do
  p=$(open_window) || { bad "cycle $i: the UI did not start"; break; }
  close_window
  "$ba" ui-closed --within 2 --of-pid $$ >/dev/null || { bad "cycle $i: processes left"; "$ba" ui-closed --within 0 --of-pid $$; break; }
done
sleep 5
"$ba" delta "$D" "$s1" private_dirty_kb=200 && ok "$cycles real open/close cycles: Private_Dirty growth under 200 KB" || bad "daemon Private_Dirty grew over $cycles real cycles"
st=$(status_state); [ "$st" = running ] && ok "status.state is running after the cycles" || bad "status.state is '$st' after the cycles"
x1=$(xruns); [ "$x0" = "$x1" ] && ok "engine xruns unchanged over the cycles ($x0)" || bad "engine xruns went from $x0 to $x1 during the cycles"
kill -INT $REC 2>/dev/null; wait $REC 2>/dev/null; REC=""
python3 -I - "$SANDBOX_DIR/level.wav" <<'PY' && ok "audio level continuous throughout" || bad "the audio level dipped while windows opened and closed"
import array, math, struct, sys
raw = open(sys.argv[1], "rb").read()
i = raw.index(b"data") + 8
a = array.array("f"); a.frombytes(raw[i:i + (len(raw) - i) // 4 * 4])
blk = 480 * 2  # 10 ms of stereo
rms = []
for k in range(0, len(a) - blk, blk):
    e = sum(x * x for x in a[k:k + blk]) / blk
    rms.append(10 * math.log10(e) if e > 1e-12 else -120.0)
rms = rms[50:-50]  # drop the first and last half second (recorder start and stop)
if len(rms) < 1000:
    print("recording too short: %d blocks of 10 ms" % len(rms)); sys.exit(1)
med = sorted(rms)[len(rms) // 2]
low = [r for r in rms if r < med - 6.0]
print("%d blocks of 10 ms, median %.2f dB, min %.2f dB, %d blocks more than 6 dB below the median" % (len(rms), med, min(rms), len(low)))
sys.exit(1 if med < -60 or low else 0)
PY
exit $fail
