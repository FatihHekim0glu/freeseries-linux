#!/usr/bin/env bash
# Drives the Mic page of the native window with REAL input (KWin's fake-input protocol) in a private sandbox, takes
# screenshots and measures the window's CPU and memory with the mic on and the analyser running, then silent.
# Nothing reaches the user's screen or audio: private PipeWire (tools/pw-sandbox), private D-Bus, a private headless
# kwin_wayland (started with KWIN_WAYLAND_NO_PERMISSION_CHECKS=1, which is what lets fsinput inject events there).
#
#   tools/linux/mic-drive.sh [outdir]        outdir default: $SANDBOX_TMP or ~/.cache/freeseries-wt/tmp/mic-drive
#
# Env: UI (window binary, default <repo>/linux/freeseries-ui/target-ui/dist/freeseries-ui or $CARGO_TARGET_DIR/dist/...),
#      FSD (daemon binary), SECS (CPU measuring time per state, default 20), CPU_ONLY=1 (no scenario, numbers only).
# Needs: gcc, wayland-scanner, spectacle, python3 with PIL (crop only), pw-cat, pw-link, pw-cli.
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
T=${CARGO_TARGET_DIR:-$repo/linux/freeseries-ui/target-ui}
UI=${UI:-$T/dist/freeseries-ui}
FSD=${FSD:-${T}-d/dist/freeseriesd}
export TMPDIR=${SANDBOX_TMP:-$HOME/.cache/freeseries-wt/tmp}; mkdir -p "$TMPDIR"
out=${1:-$TMPDIR/mic-drive}; mkdir -p "$out"
if [ "${MIC_DRIVE_INNER:-}" != 1 ]; then
  [ -x "$UI" ] && [ -x "$FSD" ] || { echo "missing binary: $UI or $FSD (tools/linux/slint-sandbox.sh build)" >&2; exit 2; }
  FSI=$("$here/fsinput/build.sh" "$TMPDIR/fsinput" | tail -1) || exit 2
  exec "$repo/tools/pw-sandbox/run.sh" env MIC_DRIVE_INNER=1 UI="$UI" FSD="$FSD" FSI="$FSI" OUT="$out" SECS="${SECS:-20}" CPU_ONLY="${CPU_ONLY:-0}" TMPDIR="$TMPDIR" \
    PATH="$PATH" "${BASH_SOURCE[0]}" "$out"
fi

# ---- inside the PipeWire sandbox ----
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: live XDG_RUNTIME_DIR" >&2; exit 1;; esac
unset WAYLAND_DISPLAY DISPLAY
export FREESERIES_START_CMD=/bin/true
W=$SANDBOX_DIR; pids=(); fail=0
cleanup() { for ((i=${#pids[@]}-1; i>=0; i--)); do kill "${pids[i]}" 2>/dev/null; done; wait 2>/dev/null; }
trap cleanup EXIT
ctl() { "$FSD" ctl "$@"; }
note() { echo "== $*"; }

"$FSD" >"$W/daemon.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] && break; sleep 0.1; done
KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 kwin_wayland --virtual --socket fsw-mic --no-lockscreen --width 1280 --height 800 >"$W/kwin.log" 2>&1 & pids+=($!)
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/fsw-mic" ] && break; sleep 0.1; done
export WAYLAND_DISPLAY=fsw-mic

kscript() {
  printf '%s\n' "$1" >"$W/k.js"
  local id; id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss "$W/k.js" "k$RANDOM" | awk '{print $2}')
  busctl --user call org.kde.KWin /Scripting/Script"$id" org.kde.kwin.Script run >/dev/null 2>&1 || busctl --user call org.kde.KWin /"$id" org.kde.kwin.Script run >/dev/null 2>&1
  sleep 0.4
}
pin() { kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") { w.frameGeometry = {x:0,y:0,width:1040,height:700}; } });'; }
inp() { { for c in "$@"; do echo "$c"; done; } | "$FSI" >/dev/null; }   # fake input: inp "m 570 112" "c" "w 300"
shot() { # name [x y w h]  (window coordinates; default the whole window)
  spectacle -b -n -f -o "$W/raw.png" >/dev/null 2>&1
  python3 -I -c "
import sys
from PIL import Image
im = Image.open('$W/raw.png').convert('RGB')
x, y, w, h = [int(v) for v in sys.argv[2:6]] if len(sys.argv) > 5 else (0, 0, 1040, 700)
im.crop((x, y, x + w, y + h)).save('$OUT/' + sys.argv[1] + '.png')" "$@"
  echo "wrote $OUT/$1.png"
}
cpu() { # label secs -> CPU %, RSS of the window over secs
  local pid=$1 s=$2 a b
  a=$(awk '{print $14+$15}' /proc/"$pid"/stat); sleep "$s"; b=$(awk '{print $14+$15}' /proc/"$pid"/stat)
  echo "CPU $3: $(awk -v d=$((b - a)) -v s="$s" -v t="$(getconf CLK_TCK)" 'BEGIN{printf "%.2f", d/t/s*100}') % over $s s ($((b - a)) ticks), RSS $(awk '/VmRSS/{print $2}' /proc/"$pid"/status) kB, PSS $(awk '/^Pss:/{print $2}' /proc/"$pid"/smaps_rollup) kB, threads $(ls /proc/"$pid"/task | wc -l)"
}

# the virtual microphone, the test mic with a voice-like loop (a 2 s loop of harmonics under a slow envelope), the mic settings
ctl install_device >/dev/null
python3 -I -c '
import array, math, random, sys
sr = 48000; random.seed(1); b = array.array("f")
for i in range(sr * 2):
    t = i / sr; env = 0.5 + 0.5 * math.sin(math.tau * 1.5 * t)
    b.append(max(-0.9, min(0.9, sum(math.sin(math.tau * 140 * k * t) / k for k in range(1, 12)) * 0.12 * env + random.uniform(-1, 1) * 0.01)))
open(sys.argv[1], "wb").write(b.tobytes())' "$W/voice.f32"
tone_on() {
  ( python3 -I -c '
import sys
d = open(sys.argv[1], "rb").read()
try:
    while True:
        sys.stdout.buffer.write(d); sys.stdout.buffer.flush()
except BrokenPipeError:
    pass' "$W/voice.f32" | pw-cat -p --raw -P "{ node.autoconnect=false node.name=fs.mic.tone }" --rate 48000 --channels 1 --format f32 - >/dev/null 2>&1 ) &
  TONE=$!; pids+=("$TONE")
  for _ in $(seq 50); do pw-link -o 2>/dev/null | grep -q '^fs.mic.tone:output_MONO' && break; sleep 0.1; done
  pw-link fs.mic.tone:output_MONO test.mic:input_MONO
}
tone_off() { pw-link -d fs.mic.tone:output_MONO test.mic:input_MONO 2>/dev/null; }
# settings.mic is replaced as a whole by a patch: micset <device> <on> <strength>
micset() {
  ctl settings_patch "{\"patch\":{\"mic\":{\"device\":\"$1\",\"on\":$2,\"strength\":$3,\"volumeDb\":0,\"monitor\":false,\"eq\":{\"preampDb\":-2,\"bands\":[{\"kind\":\"lowShelf\",\"fc\":120,\"gainDb\":3,\"q\":0.9},{\"kind\":\"peak\",\"fc\":900,\"gainDb\":-4,\"q\":1.4},{\"kind\":\"peak\",\"fc\":3200,\"gainDb\":4,\"q\":1.2},{\"kind\":\"highShelf\",\"fc\":9000,\"gainDb\":2,\"q\":0.8}]}}}}" >/dev/null
}
micset pw:test.mic true 1
tone_on

FREESERIES_UI_TRACE=1 "$UI" --page mic >"$W/ui.log" 2>&1 & ui=$!; pids+=("$ui")
sleep 4; micset pw:test.mic true 1; sleep 2; pin; sleep 1
ok() { echo "ok   $*"; }; bad() { echo "FAIL $*"; fail=1; }

if [ "$CPU_ONLY" != 1 ]; then
  note "mic on, analyser running"
  shot mic-on-analyser
  # real input: a click on band 3's handle selects it, the arrow keys nudge it (Up x2 = +1 dB, Left x2 = 4 %), Delete removes it
  inp "m 805 421" "w 100" "c" "w 300"
  shot mic-selected-band 0 280 1040 380
  inp "k 103" "w 150" "k 103" "w 150" "k 105" "w 150" "k 105" "w 400"
  shot mic-nudged 0 280 1040 380
  # hover: the slider's tooltip (wheel scrolling leaves the page's Flickable swallowing hover until the next click, so no wheel before this)
  inp "m 530 162" "w 200" "m 535 163" "w 500"
  shot mic-tooltip 340 100 700 160
  # a click on a row title goes to its control: "Hear yourself" toggles
  inp "m 320 249" "w 100" "c" "w 800"
  shot mic-row-title 340 100 700 240
  inp "m 320 249" "w 100" "c" "w 500"
  # the band table: scroll down (wheel), click once on empty space (releases the Flickable), hover a band column: the x appears
  args=(); for _ in $(seq 25); do args+=("a 30" "w 30"); done
  inp "m 580 400" "${args[@]}" "m 780 300" "w 100" "c" "w 300" "m 440 416" "w 200" "m 443 417" "w 500"
  shot mic-band-table 0 330 1040 370
  inp "m 485 416" "w 200" "m 489 417" "w 500"
  shot mic-x-tooltip 0 330 1040 370
  # NVIDIA Broadcast: the daemon sets the strength to 0 when it is picked (needs a source named like that in the graph)
  args=(); for _ in $(seq 30); do args+=("a -30" "w 30"); done
  inp "m 580 400" "${args[@]}" "m 780 300" "w 100" "c" "w 300"
  mkfifo "$W/nvb.fifo"; sleep infinity >"$W/nvb.fifo" & pids+=($!)
  pw-cli <"$W/nvb.fifo" >"$W/nvb.log" 2>&1 & pids+=($!)
  echo 'create-node adapter { factory.name=support.null-audio-sink node.name=nvb.mic node.description="Microphone (NVIDIA Broadcast)" media.class=Audio/Source/Virtual audio.position=[MONO] }' >"$W/nvb.fifo" &
  sleep 2
  inp "m 570 112" "w 100" "c" "w 600" "m 546 214" "w 100" "c" "w 1200"
  shot mic-nvidia 340 100 700 240
  s=$(grep -o '"strength":[0-9.]*' "$XDG_CONFIG_HOME/freeseries/settings.json" | head -1)
  [ "$s" = '"strength":0' ] && ok "picking NVIDIA Broadcast: the daemon set the strength to 0 ($s)" || bad "strength after picking NVIDIA Broadcast is $s"
  grep -h "trace: mic pick\|trace: ui_mic_device" "$W/ui.log" | head -3
  micset pw:test.mic true 1
  sleep 1
fi

note "CPU and memory of the window (mic on, page shown)"
cpu "$ui" "$SECS" "mic on, analyser running (voice loop)"
tone_off
sleep 3
cpu "$ui" "$SECS" "mic on, analyser silent"
micset pw:test.mic false 1
sleep 3
cpu "$ui" "$SECS" "mic off"
exit $fail
