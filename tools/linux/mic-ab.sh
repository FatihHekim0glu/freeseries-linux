#!/usr/bin/env bash
# mic-ab.sh [--raw NODE] [--processed NODE] [--seconds 10] [--out DIR]
# Linux counterpart of tools/mic-ab.ps1: records the raw microphone and "FreeSeries Mic" (what Discord hears) AT THE SAME
# TIME into two mono WAVs, so two people can listen to both. Talk while it runs. Defaults for a real session:
#   --raw  the headset's capture node (pw-link -o)   --processed freeseries.mic
# Each is a pw-record stream with node.autoconnect=false linked to the node's capture port, so nothing is rerouted and
# FreeSeries' own routing is not touched. Writes DIR/headset.wav and DIR/freeseries-mic.wav (default ./mic-ab).
# Without --raw/--processed (sandbox demo) it records test.mic twice and checks the two files are sample-identical.
set -euo pipefail
raw=""; proc=""; secs=10; out=./mic-ab
while [ $# -gt 0 ]; do case $1 in --raw) raw=$2; shift 2;; --processed) proc=$2; shift 2;; --seconds) secs=$2; shift 2;; --out) out=$2; shift 2;; *) sed -n 2,9p "${BASH_SOURCE[0]}"; exit 2;; esac; done
demo=0; [ -z "$raw" ] && { raw=test.mic; proc=test.mic; demo=1; }
[ -n "$proc" ] || proc=freeseries.mic
case "${XDG_RUNTIME_DIR:-}" in /run/user/*) [ "${FS_ALLOW_LIVE:-}" = 1 ] || [ $demo = 0 ] || { echo "demo mode is sandbox-only" >&2; exit 1; };; esac
mkdir -p "$out"
tap() { # first output port of node $1 usable as a mic tap
  for s in capture_FL capture_MONO output_FL output_MONO monitor_FL; do pw-link -o | grep -qx "$1:$s" && { echo "$1:$s"; return; }; done; return 1; }
ta=$(tap "$raw") || { echo "no capture port on $raw" >&2; exit 2; }; tb=$(tap "$proc") || { echo "no capture port on $proc" >&2; exit 2; }
n=$((48000 * secs))
rec() { pw-record --format f32 --rate 48000 --channels 1 --latency 1024 -P "{ node.name=$1 node.autoconnect=false }" -n "$n" "$2" & }
rec fsm.mic.raw "$out/headset.wav"; pa=$!; rec fsm.mic.proc "$out/freeseries-mic.wav"; pb=$!
for _ in $(seq 100); do pw-link -i | grep -q '^fsm.mic.raw:input_MONO' && pw-link -i | grep -q '^fsm.mic.proc:input_MONO' && break; sleep 0.05; done
pw-link "$ta" fsm.mic.raw:input_MONO; pw-link "$tb" fsm.mic.proc:input_MONO
echo "recording $secs s: talk now ($ta | $tb)"
wait $pa || true; wait $pb || true   # pw-record exits 1 when -n stops it
echo "headset:            $out/headset.wav"; echo "what Discord hears: $out/freeseries-mic.wav"
if [ $demo = 1 ]; then cmp -s <(tail -c +45 "$out/headset.wav" | head -c $((n*4/2))) <(tail -c +45 "$out/freeseries-mic.wav" | head -c $((n*4/2))) && echo "demo: both files identical (same source twice)" || echo "demo: files differ (start offsets of the two streams)"; fi
ls -l "$out"/*.wav
