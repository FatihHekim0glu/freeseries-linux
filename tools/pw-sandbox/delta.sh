#!/usr/bin/env bash
# delta.sh: server-side cost of N null sinks (default 4: 3 channel sinks + 1 virtual mic,
# the FreeSeries graph) in the SANDBOX's pipewire / wireplumber / pipewire-pulse.
# Usage: SANDBOX_PULSE=1 tools/pw-sandbox/run.sh tools/pw-sandbox/delta.sh [N]
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${SANDBOX_DIR:?run via run.sh}"; : "${SANDBOX_PULSE_PID:?set SANDBOX_PULSE=1}"
n=${1:-4}
rd() { awk -v k="$2:" '$1==k{print $2}' /proc/$1/smaps_rollup; }
snap() { for p in pipewire:$SANDBOX_PW_PID wireplumber:$SANDBOX_WP_PID pipewire-pulse:$SANDBOX_PULSE_PID; do
  echo "$1 ${p%%:*} $(rd ${p##*:} Rss) $(rd ${p##*:} Pss)"; done; }
sleep 2; before=$(snap before)
fifo="$SANDBOX_DIR/delta.fifo"; mkfifo "$fifo"
sleep infinity > "$fifo" & h=$!
pw-cli < "$fifo" > "$SANDBOX_DIR/delta.log" 2>&1 & c=$!
trap 'kill $c $h 2>/dev/null || true' EXIT
{
  for i in $(seq "$n"); do
    cls=Audio/Sink; pos="[FL FR]"; [ "$i" = "$n" ] && { cls=Audio/Source/Virtual; pos="[MONO]"; }
    echo "create-node adapter { factory.name=support.null-audio-sink node.name=delta.$i node.description=\"Delta $i\" media.class=$cls audio.position=$pos object.linger=false monitor.channel-volumes=false priority.driver=0 }"
  done
} > "$fifo" &
for _ in $(seq 50); do [ "$(pw-dump | jq '[.[]|select(.info.props["node.name"]//""|startswith("delta."))]|length')" = "$n" ] && break; sleep 0.1; done
for _ in $(seq 50); do
  [ "$(pw-dump 2>/dev/null | jq '[.[]|select((.info.props["node.name"]//"")|startswith("delta."))|select(.info["n-input-ports"]+.info["n-output-ports"]>0)]|length')" = "$n" ] && break; sleep 0.1; done
unported=$(pw-dump 2>/dev/null | jq -r '[.[]|select((.info.props["node.name"]//"")|startswith("delta."))|select(.info["n-input-ports"]+.info["n-output-ports"]==0)|.info.props["node.name"]]|join(" ")')
[ -z "$unported" ] || { echo "FAIL: delta nodes without ports (WirePlumber not configuring them): $unported" >&2; exit 1; }
sleep 3; after=$(snap after)
echo "nodes present: $(pw-dump | jq "[.[]|select((.info.props[\"node.name\"]//\"\")|startswith(\"delta.\"))]|length")"
printf 'N=%s null nodes\n%-16s %10s %10s %10s %10s\n' "$n" process "Rss before" "Rss after" "Pss before" "Pss after"
for name in pipewire wireplumber pipewire-pulse; do
  b=$(grep "^before $name " <<<"$before"); a=$(grep "^after $name " <<<"$after")
  set -- $b; br=$3; bp=$4; set -- $a; ar=$3; ap=$4
  printf '%-16s %8s kB %8s kB %8s kB %8s kB   delta Rss %+d kB, Pss %+d kB\n' "$name" "$br" "$ar" "$bp" "$ap" $((ar-br)) $((ap-bp))
  echo "DELTA $name rss_kb=$((ar-br)) pss_kb=$((ap-bp))"
done
