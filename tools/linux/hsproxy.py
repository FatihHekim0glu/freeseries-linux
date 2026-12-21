#!/usr/bin/env python3
"""Test rig only: a simulated headset between the Slint window and the daemon (there is no headset in the sandbox).

    hsproxy.py <control.json> <log> [listen-socket]

Sits on the daemon's UI socket (window: FREESERIES_SOCK=<listen-socket>), forwards everything, and answers ONLY
headset_state, headset_features, headset_access (and, with "asm": {...} in the control file, asm_status, asm_takeover,
asm_giveback) from the control file. When the file changes the matching `headset` / `headset-access` events are pushed
to the window, as the daemon would. Every command (name and args) and the reply to headset_setting / asm_* goes to <log>.

control.json: {"state": {..HeadsetState..}|null, "access": "owner|readOnly|noPermission|monitor|absent",
               "features": {..HeadsetFeatures..}|null, "asm": {"takenOver": false, "delay": 0.3, "err": null} | null}
"""
import json, os, socket, sys, threading, time

ctl, logf = sys.argv[1], open(sys.argv[2], "a", buffering=1)
run = os.environ["XDG_RUNTIME_DIR"]
up = os.environ.get("FREESERIES_REAL_SOCK", run + "/freeseries/daemon.sock")
me = sys.argv[3] if len(sys.argv) > 3 else run + "/proxy.sock"
lock = threading.Lock(); clients = []; cur = {}; watched = {}; chosen = {}

def load():
    for _ in range(5):
        try:
            return json.load(open(ctl))
        except Exception:
            time.sleep(0.05)
    return cur

def send(sock, obj):
    with lock:
        try: sock.sendall((json.dumps(obj) + "\n").encode())
        except OSError: pass

def asm_fake(cmd):
    a = cur.get("asm")
    if a is None: return None
    if cmd == "asm_status": return {"ok": {"present": True, "running": not a.get("takenOver"), "processes": [], "units": [], "takenOver": bool(a.get("takenOver")), "record": None}}
    if cmd in ("asm_takeover", "asm_giveback"):
        time.sleep(a.get("delay", 0.3))
        if a.get("err"): return {"err": a["err"]}
        a["takenOver"] = cmd == "asm_takeover"
        cur["access"] = "owner" if a["takenOver"] else "readOnly"
        json.dump(cur, open(ctl, "w"))
        watched["m"] = os.stat(ctl).st_mtime_ns
        for c in clients: send(c, {"event": "headset-access", "data": {"access": cur["access"]}})
        return {"ok": None}
    return None

def fake(cmd):
    if cmd == "headset_state": return {"ok": cur.get("state")}
    if cmd == "headset_features": return {"ok": cur.get("features")}
    if cmd == "headset_access": return {"ok": {"access": cur.get("access", "absent")}}
    if cmd.startswith("asm_"): return asm_fake(cmd)
    return None

def watch():
    while True:
        time.sleep(0.1)
        try: m = os.stat(ctl).st_mtime_ns
        except OSError: continue
        if m == watched.get("m"): continue
        watched["m"] = m
        old = dict(cur); cur.clear(); cur.update(load())
        for c in list(clients):
            if cur.get("state") != old.get("state"): send(c, {"event": "headset", "data": cur.get("state")})
            if cur.get("access") != old.get("access"): send(c, {"event": "headset-access", "data": {"access": cur.get("access", "absent")}})

def pump_up(client, d, watchlog):
    buf = b""
    try:
        while True:
            x = d.recv(65536)
            if not x: break
            buf += x
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                try: m = json.loads(line)
                except Exception: m = {}
                if m.get("id") in watchlog: logf.write("reply %s -> %s\n" % (watchlog.pop(m["id"]), line.decode()))
                with lock: client.sendall(line + b"\n")
    except OSError: pass
    try: client.shutdown(socket.SHUT_RDWR)
    except OSError: pass

def pump_down(client, d, watchlog):
    buf = b""
    try:
        while True:
            x = client.recv(65536)
            if not x: break
            buf += x
            while b"\n" in buf:
                line, buf = buf.split(b"\n", 1)
                try: m = json.loads(line)
                except Exception: m = {}
                c = m.get("cmd")
                if c:
                    logf.write("cmd %s %s\n" % (c, json.dumps(m.get("args"))))
                    f = fake(c)
                    if f is not None:
                        f["id"] = m.get("id")
                        threading.Thread(target=lambda f=f, c=c: (logf.write("reply %s -> %s\n" % (c, json.dumps(f))) if c.startswith("asm_") else None, send(client, f)), daemon=True).start()
                        continue
                    if c in ("headset_setting", "asm_giveback", "asm_takeover", "asm_status"): watchlog[m.get("id")] = c
                    if c == "headset_setting":
                        # With a headset the daemon stores "<model>:<key>" and announces it; without one it does nothing,
                        # so the rig announces what the daemon would, to show the page's reaction.
                        a = m.get("args") or {}
                        model = (cur.get("features") or {}).get("model", "")
                        chosen[model + ":" + str(a.get("key"))] = a.get("value")
                        threading.Timer(0.15, lambda: [send(x, {"event": "settings-changed", "data": {"headsetSettings": dict(chosen)}}) for x in list(clients)]).start()
                with lock: d.sendall(line + b"\n")
    except OSError: pass
    for s in (client, d):
        try: s.shutdown(socket.SHUT_RDWR)
        except OSError: pass
    if client in clients: clients.remove(client)

cur.update(load()); watched["m"] = os.stat(ctl).st_mtime_ns
threading.Thread(target=watch, daemon=True).start()
srv = socket.socket(socket.AF_UNIX)
try: os.unlink(me)
except OSError: pass
srv.bind(me); srv.listen(8)
while True:
    client, _ = srv.accept()
    d = socket.socket(socket.AF_UNIX); d.connect(up)
    clients.append(client); wl = {}
    threading.Thread(target=pump_down, args=(client, d, wl), daemon=True).start()
    threading.Thread(target=pump_up, args=(client, d, wl), daemon=True).start()
