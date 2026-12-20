#!/usr/bin/env bash
# WP17 acceptance: `freeseries --selftest` against the sandbox daemon, and reconnect after a daemon restart.
# Run:  tools/pw-sandbox/run.sh app/src-tauri/tests/selftest-sandbox.sh
# Needs target/release/{freeseries-app,freeseriesd} built (CARGO_TARGET_DIR, default <repo>/target).
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../../.." && pwd)
T=${CARGO_TARGET_DIR:-$repo/target}/release
UI=$T/freeseries-app; D=$T/freeseriesd
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: live XDG_RUNTIME_DIR" >&2; exit 1;; esac
export FREESERIES_START_CMD=/bin/true   # never ask the live systemd for anything
fail=0
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1 (got $2, want $3)"; fail=1; fi; }
dpid=
start() { "$D" >"$SANDBOX_DIR/daemon.log" 2>&1 & dpid=$!; for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] && return 0; sleep 0.1; done; echo "daemon socket never appeared"; tail "$SANDBOX_DIR/daemon.log"; return 1; }
stop() { kill "$dpid" 2>/dev/null; wait "$dpid" 2>/dev/null; rm -f "$XDG_RUNTIME_DIR/freeseries/daemon.sock"; }
trap 'stop' EXIT
start || exit 1
"$UI" --selftest; check "selftest against the daemon" $? 0
for i in 1 2 3; do stop; start || exit 1; "$UI" --selftest >/dev/null; check "selftest after daemon restart $i (fresh process; reconnect is covered by gui-sandbox.sh)" $? 0; done
stop
# Negative case: a daemon that answers hello ok and every other command with an error must fail the selftest.
mock="$XDG_RUNTIME_DIR/freeseries/daemon.sock"
python3 - "$mock" <<'PY' &
import socket, sys, json, os
p = sys.argv[1]
s = socket.socket(socket.AF_UNIX); s.bind(p); s.listen(4)
for _ in range(2):
    c, _ = s.accept(); f = c.makefile("rw")
    for line in f:
        m = json.loads(line)
        r = {"id": m["id"], "ok": {"protocol": 1, "owns": []}} if m["cmd"] == "hello" else {"id": m["id"], "err": "unknown command: " + m["cmd"]}
        f.write(json.dumps(r) + "\n"); f.flush()
PY
mpid=$!
for _ in $(seq 50); do [ -S "$mock" ] && break; sleep 0.1; done
"$UI" --selftest >/dev/null 2>&1; check "selftest against an err-only daemon exits 1" $? 1
kill "$mpid" 2>/dev/null; wait "$mpid" 2>/dev/null; rm -f "$mock"
t0=$(date +%s); "$UI" --selftest 2>/dev/null; rc=$?; t1=$(date +%s)
check "selftest without a daemon exits 1" $rc 1
echo "(no-daemon selftest took $((t1-t0)) s)"
exit $fail
