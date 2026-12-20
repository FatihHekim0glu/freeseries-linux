#!/usr/bin/env bash
# latency.sh [variant=eq10] [quantum=1024]   (inside tools/pw-sandbox/run.sh)
# Starts the daemon (FS_DAEMON=<binary>) or, without it, the stand-in graph, optionally forces a quantum, measures added latency between the play-to sink's monitor (freeseries.media, tap A) and
# the real output's monitor (test.headphones, tap B) with examples/latency.rs. Replace the stand-in with freeseriesd's graph for WP30:
# it only needs a sink to play into and the real output as tap B (plan section 6; D4: the real sink drives).
# Exit status 1 when the median is above $MAX_QUANTA (default 1.0) quanta, or differs from $EXPECT_MS.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd); . "$here/lib.sh"; fs_require_sandbox
root=$(cd "$here/../.." && pwd)
v=${1:-eq10}; q=${2:-1024}
: "${CARGO_TARGET_DIR:=$root/target}"; bin="$CARGO_TARGET_DIR/release/examples/latency"
[ -x "$bin" ] || { echo "build first: cargo build --release --examples (CARGO_TARGET_DIR=$CARGO_TARGET_DIR)" >&2; exit 2; }
trap 'fs_target_down; fs_force_quantum 0 >/dev/null 2>&1 || true' EXIT
fs_target_up "$v"
fs_force_quantum "$q"
extra=(); [ -n "${EXPECT_MS:-}" ] && extra+=(--expect-ms "$EXPECT_MS")
echo "== variant $v, forced quantum $q (metadata says $(fs_quantum))"
"$bin" --play-to "$PLAY" --ref "$PLAY" --out "$TAP" --clicks "${CLICKS:-12}" --latency "$q" --quantum "$q" --max-quanta "${MAX_QUANTA:-1.0}" "${extra[@]}"
