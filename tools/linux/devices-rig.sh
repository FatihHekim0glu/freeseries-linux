#!/usr/bin/env bash
# Drives the Devices page of the native window with real pointer and key input (test rig).
#   tools/linux/devices-rig.sh <scenario.sh> <outdir>
# Runs the scenario inside tools/pw-sandbox/run.sh (private D-Bus, PipeWire) with the daemon and a private kwin_wayland
# --virtual whose fake_input is allowed (KWIN_WAYLAND_NO_PERMISSION_CHECKS; slint-sandbox.sh starts it without), starts
# the window on it and gives the scenario:
#   click X Y | dclick X Y | hover X Y | resize H | scroll X Y AMOUNT | drag X1 Y1 X2 Y2 | key CODE | type TEXT | pause MS | shot <name>   (fake input, screenshot of the window)
#   ctl <cmd> [json]        a daemon command over the socket (stdout is the JSON reply)
#   events                  nothing: the window log is $OUT/ui.log
# Needs: spectacle, python3 with PIL, the fsinput helper (prework/slint/shots/tools/fsinput.c, built to $FSINPUT).
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
if [ "${1:-}" != --inner ]; then
  [ $# -eq 2 ] || { sed -n '2,10p' "${BASH_SOURCE[0]}"; exit 2; }
  exec "$repo/tools/pw-sandbox/run.sh" "${BASH_SOURCE[0]}" --inner "$(readlink -f "$1")" "$(mkdir -p "$2" && readlink -f "$2")"
fi
shift; scenario=$1; OUT=$2
T=${CARGO_TARGET_DIR:-$repo/target}
UI=${FREESERIES_UI_BIN:-$T/dist/freeseries-ui}; D=${FREESERIESD:-${T}-d/dist/freeseriesd}
FSINPUT=${FSINPUT:-$HOME/.cache/freeseries-wt/slint-shots-tools/fsinput}
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: live XDG_RUNTIME_DIR" >&2; exit 1;; esac
unset WAYLAND_DISPLAY DISPLAY
export FREESERIES_START_CMD=/bin/true
W=$SANDBOX_DIR; pids=()
cleanup() { for ((i=${#pids[@]}-1; i>=0; i--)); do kill "${pids[i]}" 2>/dev/null; done; wait 2>/dev/null; }
trap cleanup EXIT
# fixtures: a tiny AutoEq tree (file:// base, so no network) and a 14-channel HRIR wav
mkdir -p "$W/aeq/oratory1990/over-ear/Sennheiser HD 650" "$W/aeq/crinacle/over-ear/Sennheiser HD 650" "$W/aeq/Rtings/in-ear/Apple AirPods Pro"
printf '%s\n' '# Index' \
  '- [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990' \
  '- [Sennheiser HD 650](./crinacle/over-ear/Sennheiser%20HD%20650) by crinacle' \
  '- [Apple AirPods Pro](./Rtings/in-ear/Apple%20AirPods%20Pro) by Rtings' >"$W/aeq/INDEX.md"
for d in "oratory1990/over-ear/Sennheiser HD 650" "crinacle/over-ear/Sennheiser HD 650" "Rtings/in-ear/Apple AirPods Pro"; do
  printf 'Preamp: -3.0 dB\nFilter 1: ON PK Fc 100 Hz Gain 2.0 dB Q 1.00\nFilter 2: ON PK Fc 3000 Hz Gain -4.0 dB Q 2.00\n' >"$W/aeq/$d/$(basename "$d") ParametricEQ.txt"
done
python3 -I - "$W/hrir.wav" <<'PY'
import sys, wave, struct
w = wave.open(sys.argv[1], 'wb'); w.setnchannels(14); w.setsampwidth(2); w.setframerate(48000)
w.writeframes(b''.join(struct.pack('<14h', *[16000 if i == 0 else 0 for _ in range(14)]) for i in range(128)))
w.close()
PY
export FREESERIES_AUTOEQ_BASE="file://$W/aeq"
"$D" >"$W/daemon.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] || { echo "daemon did not start"; tail "$W/daemon.log"; exit 1; }
# fake_input is only accepted by a compositor started without permission checks (the sandbox's own, private one)
KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 kwin_wayland --virtual --socket fsw-rig --no-lockscreen --width 1280 --height 1400 >"$W/kwin.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/fsw-rig" ] && break; sleep 0.1; done
export WAYLAND_DISPLAY=fsw-rig
kscript() { printf '%s\n' "$1" >"$W/k.js"
  local id; id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss "$W/k.js" "k$RANDOM" | awk '{print $2}')
  busctl --user call org.kde.KWin /Scripting/Script$id org.kde.kwin.Script run >/dev/null 2>&1 || busctl --user call org.kde.KWin /$id org.kde.kwin.Script run >/dev/null 2>&1; sleep 0.4; }
pause() { sleep "$(awk -v m="$1" 'BEGIN{print m/1000}')"; }
move() { printf '%s\n' "m $1 $2" "w 80" | "$FSINPUT" >/dev/null; }
hover() { move "$1" "$2"; pause "${3:-900}"; }
click() { printf '%s\n' "m $1 $2" "w 80" "c" "w 200" | "$FSINPUT" >/dev/null; }
dclick() { printf '%s\n' "m $1 $2" "w 80" "c" "w 60" "c" "w 200" | "$FSINPUT" >/dev/null; }
scroll() { printf '%s\n' "m $1 $2" "w 80" "a $3" "w 300" | "$FSINPUT" >/dev/null; }
drag() { printf '%s\n' "m $1 $2" "w 80" "d" "w 80" "m $3 $4" "w 120" "u" "w 300" | "$FSINPUT" >/dev/null; }
key() { printf '%s\n' "k $1" "w 150" | "$FSINPUT" >/dev/null; }
type() { printf '%s\n' "t $1" "w 150" | "$FSINPUT" >/dev/null; }
shot() { spectacle -b -n -f -o "$W/raw.png" >/dev/null 2>&1
  python3 -c "
from PIL import Image
Image.open('$W/raw.png').convert('RGB').crop((0,0,1040,$H)).save('$OUT/$1.png', optimize=True)"; echo "shot $1"; }
ctl() { "$D" ctl "$@"; }
"$UI" --page "${PAGE:-devices}" >"$W/ui.log" 2>&1 & upid=$!
sleep 2
resize() { H=$1; kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") { w.frameGeometry = {x:0,y:0,width:1040,height:'"$H"'}; workspace.activeWindow = w; } });'; sleep 0.8; }
resize 700
. "$scenario"
cp "$W/ui.log" "$OUT/ui.log"
kill $upid 2>/dev/null; wait $upid 2>/dev/null
