#!/usr/bin/env bash
# fake-device.sh start|stop|status [name]   (run inside the sandbox; run.sh exports the env)
# Owns a null sink (default: test.headphones, described as "Arctis Nova Pro Wireless")
# in its OWN PipeWire client. `stop` kills that client, which removes the node: it
# simulates unplugging the headset.
set -euo pipefail
: "${SANDBOX_DIR:?run this inside tools/pw-sandbox/run.sh}"
cmd=${1:-status}; name=${2:-test.headphones}
case $name in test.headphones) desc="Arctis Nova Pro Wireless" ;; *) desc="Test device $name" ;; esac
pidf="$SANDBOX_DIR/fake-$name.pids"
fifo="$SANDBOX_DIR/fake-$name.fifo"
alive() { [ -s "$pidf" ] && kill -0 "$(sed -n 1p "$pidf")" 2>/dev/null; }
case $cmd in
  start)
    alive && { echo "already running"; exit 0; }
    rm -f "$fifo"; mkfifo "$fifo"
    # holder keeps the fifo's write side open so pw-cli does not see EOF
    sleep infinity > "$fifo" & holder=$!
    pw-cli < "$fifo" > "$SANDBOX_DIR/fake-$name.log" 2>&1 & cli=$!
    printf '%s\n%s\n' "$cli" "$holder" > "$pidf"
    # priority.driver is high so the device drives the graph, as the real sink does
    echo "create-node adapter { factory.name=support.null-audio-sink node.name=$name node.description=\"$desc\" media.class=Audio/Sink audio.position=[FL FR] priority.driver=10000 priority.session=10000 node.driver=true monitor.channel-volumes=true }" > "$fifo" &
    wait $! 2>/dev/null || true
    for _ in $(seq 50); do pw-dump | jq -e --arg n "$name" '.[]|select(.info.props["node.name"]==$n)' >/dev/null 2>&1 && { echo "started $name"; exit 0; }; sleep 0.1; done
    echo "failed to create $name" >&2; exit 1 ;;
  stop)
    [ -s "$pidf" ] || { echo "not running"; exit 0; }
    while read -r p; do kill "$p" 2>/dev/null || true; done < "$pidf"
    rm -f "$pidf" "$fifo"
    for _ in $(seq 50); do pw-dump | jq -e --arg n "$name" '.[]|select(.info.props["node.name"]==$n)' >/dev/null 2>&1 || { echo "stopped $name"; exit 0; }; sleep 0.1; done
    echo "node $name still present" >&2; exit 1 ;;
  status) if alive; then echo running; else echo stopped; exit 3; fi ;;
  *) echo "usage: $0 start|stop|status [name]" >&2; exit 2 ;;
esac
