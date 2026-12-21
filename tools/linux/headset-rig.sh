#!/usr/bin/env bash
# Shows and drives the Headset page of the native window without a headset (test rig).
#   tools/linux/headset-rig.sh <scenario.sh> <outdir>
# Runs the scenario inside tools/linux/slint-sandbox.sh run (private compositor, D-Bus, PipeWire, daemon): the window is
# started on tools/linux/hsproxy.py, which simulates the headset (state, access, features, ASM) from $CTL and forwards
# every other command to the real sandbox daemon. Helpers for the scenario:
#   hs <name> <json>          write $CTL (state/access/features/asm) and let the window repaint
#   click X Y | key CODE | pause MS | shot <name>   fake input (KWin fake_input via $FSINPUT) and a screenshot of the window
#   rpc <cmd> [json]          ask the sandbox daemon directly (not through the proxy)
#   cmds                      the commands the window sent since the start (proxy log)
# Needs: spectacle, python3 with PIL, the fsinput helper (prework/slint/shots/tools/fsinput.c, built by its lib).
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
if [ "${1:-}" != --inner ]; then
  [ $# -eq 2 ] || { sed -n '2,11p' "${BASH_SOURCE[0]}"; exit 2; }
  exec "$here/slint-sandbox.sh" run "${BASH_SOURCE[0]}" --inner "$(readlink -f "$1")" "$(mkdir -p "$2" && readlink -f "$2")"
fi
scenario=$2; OUT=$3
FSINPUT=${FSINPUT:-$HOME/.cache/freeseries-wt/slint-shots-tools/fsinput}
CTL=$W/ctl.json; LOG=$W/proxy.log; : >"$LOG"
echo '{"state":null,"access":"absent","features":null,"asm":null}' >"$CTL"
python3 -I "$here/hsproxy.py" "$CTL" "$LOG" "$W/hs.sock" & ppid=$!
for _ in $(seq 50); do [ -S "$W/hs.sock" ] && break; sleep 0.1; done
kscript() { printf '%s\n' "$1" >"$W/k.js"
  local id; id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss "$W/k.js" "k$RANDOM" | awk '{print $2}')
  busctl --user call org.kde.KWin /Scripting/Script$id org.kde.kwin.Script run >/dev/null 2>&1 || busctl --user call org.kde.KWin /$id org.kde.kwin.Script run >/dev/null 2>&1; sleep 0.4; }
hs() { printf '%s' "$2" >"$CTL.tmp"; mv "$CTL.tmp" "$CTL"; sleep 0.6; }
pause() { sleep "$(awk -v m="$1" 'BEGIN{print m/1000}')"; }
click() { printf '%s\n' "m $1 $2" "w 60" "c" "w 150" | "$FSINPUT" >/dev/null; }
key() { printf '%s\n' "k $1" "w 150" | "$FSINPUT" >/dev/null; }
shot() { spectacle -b -n -f -o "$W/raw.png" >/dev/null 2>&1
  python3 -c "
from PIL import Image
Image.open('$W/raw.png').convert('RGB').save('$OUT/$1.png', optimize=True)"; echo "shot $1"; }
cmds() { cat "$LOG"; }
rpc() { # <cmd> [json-args]: one request straight to the sandbox daemon (a second client, like the window's), prints the reply
  python3 -I - "$XDG_RUNTIME_DIR/freeseries/daemon.sock" "$1" "${2:-null}" <<'PY'
import json, socket, sys
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); f = s.makefile("rw")
def ask(i, cmd, args):
    f.write(json.dumps({"id": i, "cmd": cmd, "args": args}) + "\n"); f.flush()
    while True:
        m = json.loads(f.readline())
        if m.get("id") == i: return m
ask(1, "hello", {"client": "ctl", "protocol": 1})
print(sys.argv[2], json.dumps(ask(2, sys.argv[2], json.loads(sys.argv[3]))))
PY
}
FREESERIES_SOCK=$W/hs.sock "$UI" --page headset >"$W/ui.log" 2>&1 & upid=$!
for _ in $(seq 100); do grep -q . "$LOG" 2>/dev/null && break; sleep 0.1; done
sleep 1.5
kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") { w.frameGeometry = {x:0,y:0,width:1280,height:800}; workspace.activeWindow = w; } });'
. "$scenario"
cp "$LOG" "$OUT/proxy.log"; cp "$W/ui.log" "$OUT/ui.log"
kill $upid $ppid 2>/dev/null; wait $upid $ppid 2>/dev/null
