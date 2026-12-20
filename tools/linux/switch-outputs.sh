#!/usr/bin/env bash
# switch-outputs.sh [--switches 100] [--pause 0.6] [--variant eq10] [--warm 30]   (inside run.sh)
# WP30 check "100 output switches with no gap over 1 s". Moves the chain's playback between test.speakers and
# test.headphones with the default-metadata `target.object` key (the routing mechanism of plan D13) while a tone plays,
# records both monitors in ONE stream, and reports the longest time in which neither carried the tone (examples/gap.rs).
# With FS_DAEMON=<freeseriesd binary> the daemon is started here and A/B are test.headphones / test.speakers, switched with
# `ctl set_plan`; without it the stand-in chain is moved between test.speakers (A) and test.headphones (B). --play-to,
# --tapA and --tapB override the names.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd); . "$here/lib.sh"; fs_require_sandbox
root=$(cd "$here/../.." && pwd); : "${CARGO_TARGET_DIR:=$root/target}"; gap="$CARGO_TARGET_DIR/release/examples/gap"
n=100; warm=30; pause=0.6; variant=eq10; play=fsx.media; a=test.headphones; b=test.speakers; mover=fsx.playback
while [ $# -gt 0 ]; do case $1 in --switches) n=$2; shift 2;; --warm) warm=$2; shift 2;; --pause) pause=$2; shift 2;; --variant) variant=$2; shift 2;;
  --play-to) play=$2; shift 2;; --tapA) a=$2; shift 2;; --tapB) b=$2; shift 2;; --mover) mover=$2; shift 2;; *) sed -n 2,16p "${BASH_SOURCE[0]}"; exit 2;; esac; done
# Daemon: the plan names ONE output at a time (fs_set_plan), and a switch is `set_plan` with the other one: the engine closes the
# old session and opens the new one (the same path as a failover, without the unplugging). Stand-in: default-metadata target.object.
trap 'fs_target_down' EXIT
fs_target_up "$variant" "$a" "$b"
if [ "$OWN" = daemon ]; then play=$PLAY; fi
id=""; [ "$OWN" = standin ] && id=$(pw-dump | jq -r --arg n "$mover" '.[]|select(.type=="PipeWire:Interface:Node" and .info.props["node.name"]==$n)|.id' | head -n1)
to() { if [ "$OWN" = daemon ]; then fs_set_plan "$([ "$1" = A ] && echo "$a" || echo "$b")"
       else pw-metadata -n default "$id" target.object "$([ "$1" = A ] && echo "$a" || echo "$b")" Spa:String >/dev/null; fi; }
secs=$(awk -v n="$n" -v p="$pause" 'BEGIN{printf "%d", n*(p+0.15)+6}')
"$gap" --play-to "$play" --tap "$a" --tap2 "$b" --seconds "$secs" > "$SANDBOX_DIR/gap.log" 2>&1 & gp=$!
sleep 3
# the processes whose memory is watched: name=pid
procs=(); [ "$OWN" = daemon ] && procs+=("daemon=$FS_DPID"); [ -n "${SANDBOX_PW_PID:-}" ] && procs+=("pipewire=$SANDBOX_PW_PID"); [ -n "${SANDBOX_WP_PID:-}" ] && procs+=("wireplumber=$SANDBOX_WP_PID")
snap() { local x; for x in "${procs[@]}"; do echo "$1 ${x%%=*} $(fs_mem "${x#*=}")"; done; }
snap base > "$SANDBOX_DIR/mem.txt"
for i in $(seq "$n"); do if [ $((i%2)) = 1 ]; then to B; else to A; fi; sleep "$pause"; [ "$i" = "$warm" ] && snap warm >> "$SANDBOX_DIR/mem.txt"; done
snap end >> "$SANDBOX_DIR/mem.txt"
wait $gp && grc=0 || grc=$?
cat "$SANDBOX_DIR/gap.log"
# memory: per process, Private_Dirty + VmSwap in kB at base / after the warm-up / at the end
lim=${MEM_DRIFT_KB:-1024}
while read -r name; do
  b=$(awk -v n="$name" '$1=="base"&&$2==n{print $3+$4}' "$SANDBOX_DIR/mem.txt"); e=$(awk -v n="$name" '$1=="end"&&$2==n{print $3+$4}' "$SANDBOX_DIR/mem.txt")
  w=$(awk -v n="$name" '$1=="warm"&&$2==n{print $3+$4}' "$SANDBOX_DIR/mem.txt"); w=${w:-$b}
  line="MEM $name private_dirty_plus_swap_kb base=$b warm(${warm})=$w end=$e settle=$((w-b)) drift_after_warm=$((e-w))"
  if [ $((e-w)) -le "$lim" ]; then echo "ok   $line (<= $lim)"; else echo "FAIL $line (> $lim)"; [ "$grc" = 0 ] && grc=1; fi
done < <(awk '$1=="base"{print $2}' "$SANDBOX_DIR/mem.txt")
# gap.rs exits 1 on a gap over 1 s; also fail when the switches did not reach the outputs (a dead switch has no gaps at all)
seen=$(sed -n 's/^GAP switches_seen=\([0-9]*\).*/\1/p' "$SANDBOX_DIR/gap.log"); seen=${seen:-0}
if [ "$seen" -lt "$n" ]; then echo "FAIL only $seen of $n switches were heard"; [ "$grc" = 0 ] && grc=1; else echo "ok   $seen of $n switches heard"; fi
exit "$grc"
