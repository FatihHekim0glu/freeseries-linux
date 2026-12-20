#!/usr/bin/env bash
# standin.sh start <eq10|delay5|loopback> | stop | pid        (run INSIDE tools/pw-sandbox/run.sh, which exports the env)
# Stand-in for freeseriesd until it exists: a sink `fsx.media` (own pw-cli client, object.linger=false,
# priority.driver=0 so the real sink test.speakers drives, as in plan D4) plus `pipewire -c <generated conf>`,
# one process whose RSS/threads/wakeups tools/budget.sh can measure. Chain: fsx.media monitor -> filter -> test.speakers.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
: "${SANDBOX_DIR:?run this inside tools/pw-sandbox/run.sh}"
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: live XDG_RUNTIME_DIR" >&2; exit 1;; esac
pidf="$SANDBOX_DIR/standin.pids"
case ${1:-} in
  start)
    v=${2:-eq10}; [ -s "$pidf" ] && { echo "already running" >&2; exit 1; }
    "$here/gen-standin.sh" "$v" "$SANDBOX_DIR/standin-$v.conf"
    fifo="$SANDBOX_DIR/standin.fifo"; rm -f "$fifo"; mkfifo "$fifo"
    sleep infinity > "$fifo" & holder=$!
    pw-cli < "$fifo" > "$SANDBOX_DIR/standin-cli.log" 2>&1 & cli=$!
    echo 'create-node adapter { factory.name=support.null-audio-sink node.name=fsx.media node.description="Standin Media" media.class=Audio/Sink audio.position=[FL FR] object.linger=false monitor.channel-volumes=false priority.driver=0 }' > "$fifo" &
    for _ in $(seq 100); do pw-link -o 2>/dev/null | grep -q '^fsx.media:monitor_FL' && break; sleep 0.1; done
    pw-link -o | grep -q '^fsx.media:monitor_FL' || { echo "fsx.media has no ports" >&2; kill $cli $holder; exit 1; }
    pipewire -c "$SANDBOX_DIR/standin-$v.conf" > "$SANDBOX_DIR/standin.log" 2>&1 & pw=$!
    printf '%s\n%s\n%s\n' "$pw" "$cli" "$holder" > "$pidf"
    for _ in $(seq 100); do pw-link -i 2>/dev/null | grep -q '^fsx.capture:input_FL' && break; sleep 0.1; done
    pw-link -i | grep -q '^fsx.capture:input_FL' || { echo "stand-in chain did not appear" >&2; tail -20 "$SANDBOX_DIR/standin.log" >&2; exit 1; }
    # wait for the links WirePlumber makes (fsx.media -> chain -> test.speakers)
    for _ in $(seq 100); do [ "$(pw-link -l 2>/dev/null | grep -c 'fsx\.')" -ge 6 ] && break; sleep 0.1; done
    echo "standin $v pid=$pw" ;;
  stop) [ -s "$pidf" ] && while read -r p; do kill "$p" 2>/dev/null || true; done < "$pidf"; rm -f "$pidf" ;;
  pid) sed -n 1p "$pidf" ;;
  *) echo "usage: $0 start <variant>|stop|pid" >&2; exit 2 ;;
esac
