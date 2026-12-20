#!/usr/bin/env bash
# stall.sh [--stalls 60,30] [--seconds 14] [--variant eq10] [--pid PID --play-to NODE --tap NODE]   (inside run.sh)
# Linux counterpart of tools/stall.ps1: what does a stalled audio process cost? Plays the soak tone through the graph,
# freezes the engine process (SIGSTOP/SIGCONT, as a busy PC or stalling USB controller would) for each stall (ms),
# and prints what the tone measured and how many xruns pw-top counted. Without --pid it freezes the daemon (FS_DAEMON=<binary>) or, without that, the stand-in.
# Only ever signals the pid it started or was given: never by name.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd); . "$here/lib.sh"; fs_require_sandbox
root=$(cd "$here/../.." && pwd); : "${CARGO_TARGET_DIR:=$root/target}"; soak="$CARGO_TARGET_DIR/release/examples/soak"
stalls=60,30; seconds=14; variant=eq10; pid=""; play=""; tap=""
while [ $# -gt 0 ]; do case $1 in --stalls) stalls=$2; shift 2;; --seconds) seconds=$2; shift 2;; --variant) variant=$2; shift 2;;
  --pid) pid=$2; shift 2;; --play-to) play=$2; shift 2;; --tap) tap=$2; shift 2;; *) sed -n 2,7p "${BASH_SOURCE[0]}"; exit 2;; esac; done
trap 'kill -CONT "$pid" 2>/dev/null || true; fs_target_down' EXIT
if [ -z "$pid" ]; then fs_target_up "$variant"; pid=$PID; else OWN=; fi
play=${play:-${PLAY:-fsx.media}}; tap=${tap:-${TAP:-test.speakers}}
sleep 1; fs_xrun_watch_start "$SANDBOX_DIR/xw"
"$soak" --play-to "$play" --tap "$tap" --seconds "$seconds" --progress 0 --max-dropouts 1000000 --max-jumps 1000000 > "$SANDBOX_DIR/stall-soak.log" 2>&1 & sp=$!
sleep 4
IFS=, read -ra arr <<< "$stalls"
for ms in "${arr[@]}"; do
  a=$(date +%s%N); kill -STOP "$pid"; sleep "$(awk -v m="$ms" 'BEGIN{printf "%.3f", m/1000}')"; kill -CONT "$pid"; b=$(date +%s%N)
  echo "froze the engine for $(( (b-a)/1000000 )) ms (asked $ms)"; sleep 3
done
xr=$(fs_xrun_watch_stop)
wait $sp || true
echo "--- tone"; grep -v '^  t=' "$SANDBOX_DIR/stall-soak.log"
echo "--- xruns counted during the run (engine_stats, else pw-top): $xr"
echo "STALL xruns=$xr $(grep -o 'dropouts=[0-9]* jumps=[0-9]*' "$SANDBOX_DIR/stall-soak.log" | tail -n1)"
