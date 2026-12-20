#!/usr/bin/env bash
# glitch-under-load.sh [--seconds 30] [--load-cores N] [--nice 0] [--variant eq10] [--pid PID --play-to NODE --tap NODE]   (inside run.sh)
# Linux counterpart of tools/glitch-under-load.ps1: does audio glitch while the machine is busy (the Windows tool
# compiled the Tauri tree)? Plays the soak tone through the graph, runs a CPU load meanwhile, and reports tone dropouts /
# phase jumps, the xruns pw-top counted, and a VERDICT (RED if anything glitched). The load is --load-cores busy loops
# (default: half the cores, at most 4) at --nice (default 0, the same class as a normal build) that this script starts and
# kills by pid. --load cargo uses a real from-scratch compile instead:  --load cargo --manifest PATH  (heavy: all cores).
# It measures a baseline of the same length first, so "load made it worse" is separable from "the sandbox glitches anyway".
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd); . "$here/lib.sh"; fs_require_sandbox
root=$(cd "$here/../.." && pwd); : "${CARGO_TARGET_DIR:=$root/target}"; soak="$CARGO_TARGET_DIR/release/examples/soak"
seconds=30; cores=$(( $(nproc) / 2 )); [ "$cores" -gt 4 ] && cores=4; nice=0; variant=eq10; pid=""; play=""; tap=""; load=spin; manifest=""
while [ $# -gt 0 ]; do case $1 in --seconds) seconds=$2; shift 2;; --load-cores) cores=$2; shift 2;; --nice) nice=$2; shift 2;;
  --variant) variant=$2; shift 2;; --pid) pid=$2; shift 2;; --play-to) play=$2; shift 2;; --tap) tap=$2; shift 2;;
  --load) load=$2; shift 2;; --manifest) manifest=$2; shift 2;; *) sed -n 2,12p "${BASH_SOURCE[0]}"; exit 2;; esac; done
if [ -z "$pid" ]; then fs_target_up "$variant"; pid=$PID; else OWN=; fi
play=${play:-${PLAY:-fsx.media}}; tap=${tap:-${TAP:-test.speakers}}
loadpids=()
stop_load() { for p in ${loadpids[@]+"${loadpids[@]}"}; do pkill -P "$p" 2>/dev/null || true; kill "$p" 2>/dev/null || true; done; loadpids=(); }
trap 'stop_load; fs_target_down' EXIT
run_tone() { fs_xrun_watch_start "$SANDBOX_DIR/xw"; "$soak" --play-to "$play" --tap "$tap" --seconds "$1" --progress 0 --max-dropouts 1000000 --max-jumps 1000000 2>&1 | grep -E '^(SOAK|FAIL)' || true; XR=$(fs_xrun_watch_stop); }
sleep 1
echo "== baseline, ${seconds}s, no load"; run_tone "$seconds" > "$SANDBOX_DIR/base.out"; base=$(cat "$SANDBOX_DIR/base.out"); echo "$base  xruns=$XR"
echo "== under load: $load, ${cores} cores, nice $nice, ${seconds}s"
if [ "$load" = cargo ]; then
  [ -n "$manifest" ] || { echo "--manifest required for --load cargo" >&2; exit 2; }
  nice -n "$nice" cargo build -q --manifest-path "$manifest" --target-dir "$SANDBOX_DIR/loadgen" >/dev/null 2>&1 & loadpids+=($!)
else
  for _ in $(seq "$cores"); do nice -n "$nice" bash -c 'while :; do :; done' & loadpids+=($!); done
fi
run_tone "$seconds" > "$SANDBOX_DIR/load.out"; res=$(cat "$SANDBOX_DIR/load.out"); xl=$XR; stop_load
echo "$res  xruns=$xl"
d=$(sed -n 's/.*dropouts=\([0-9]*\) jumps=\([0-9]*\).*/\1 \2/p' <<<"$res")
read -r drops jumps <<<"${d:-999 999}"
echo "GLITCH load=$load cores=$cores nice=$nice dropouts=$drops jumps=$jumps xruns=$xl"
[ "$xl" = unknown ] && echo "note: xruns not measured (no daemon and no pw-top profiler); the verdict covers the tone only"
if [ "$drops" -gt 0 ] || [ "$jumps" -gt 0 ] || [ "$(fs_num "$xl")" -gt 0 ]; then echo "VERDICT: RED"; exit 1; else echo "VERDICT: green"; fi
