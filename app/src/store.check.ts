// WP20: the UI side of the daemon-owned settings. Run: node src/store.check.ts
// (append it to package.json's "check" script: that file is not WP20's).
import { EMPTY, changedKeys, daemonSettings, localSettings } from "./store.ts";
import type { Saved } from "./store.ts";

let failed = 0;
const check = (name: string, ok: boolean, detail?: unknown) => {
  if (!ok) {
    failed++;
    console.error(`FAIL ${name}`, detail ?? "");
  }
};
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

// Whole top-level values, only the changed keys.
check("changedKeys", same(changedKeys({ a: 1, b: { x: 1 } }, { a: 1, b: { x: 2 }, c: 3 }), { b: { x: 2 }, c: 3 }));
check("changedKeys none", Object.keys(changedKeys({ a: [1, 2] }, { a: [1, 2] })).length === 0);

// A fake localStorage and a fake daemon.
const mem = new Map<string, string>();
(globalThis as any).localStorage = { getItem: (k: string) => mem.get(k) ?? null, setItem: (k: string, v: string) => void mem.set(k, v) };
const local = (stored: string | null) => {
  mem.clear();
  if (stored !== null) mem.set("freeseries", stored);
  return { ...localSettings(), has: () => mem.has("freeseries") };
};
function daemon(state: unknown) {
  const calls: { cmd: string; args?: Record<string, unknown> }[] = [];
  const invoke = async (cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args });
    return cmd === "state_get" ? state : null;
  };
  return { invoke, calls };
}

// 1. Empty daemon + Stage-1 localStorage (0.2.x layout, needs migrate): uploaded once, migrated.
{
  const d = daemon({});
  const legacy = JSON.stringify({ outputs: [{ id: "a", name: "A", preset: { preampDb: -3, bands: [] }, presetName: "Quiet" }], running: true, bypass: true });
  const store = await daemonSettings(d.invoke, local(legacy));
  const loaded = store.load();
  check("import: migrated to channels", loaded.channels.main?.presetName === "Quiet" && loaded.bypass === true, loaded.channels);
  check("import: one upload of everything", d.calls.length === 2 && d.calls[1].cmd === "settings_patch" && same(d.calls[1].args, { patch: loaded }), d.calls);
  store.save({ ...loaded });
  check("import: an unchanged save sends nothing", d.calls.length === 2);
  store.save({ ...loaded, balance: 0.5, mic: { ...loaded.mic, on: true } });
  check("save: only the changed keys", d.calls.length === 3 && same(Object.keys(d.calls[2].args!.patch as object), ["balance", "mic"]), d.calls[2]);
  store.save({ ...loaded, balance: 0.5, mic: { ...loaded.mic, on: true } });
  check("save: the same again sends nothing", d.calls.length === 3);
}

// 2. Empty daemon, no localStorage: nothing uploaded, defaults; the first save patches.
{
  const d = daemon({});
  const store = await daemonSettings(d.invoke, local(null));
  check("fresh: defaults, no upload", same(store.load(), EMPTY) && d.calls.length === 1, d.calls);
  store.save({ ...EMPTY, loud: true });
  check("fresh: first save patches", d.calls.length === 2 && same(d.calls[1].args, { patch: { loud: true } }), d.calls);
}

// 3. A daemon with settings wins over localStorage: nothing is imported again.
{
  const d = daemon({ ...EMPTY, balance: -0.5, extraFromNewerUi: 1 });
  const store = await daemonSettings(d.invoke, local(JSON.stringify({ balance: 0.9 })));
  const loaded: Saved = store.load();
  check("daemon wins", loaded.balance === -0.5 && d.calls.length === 1, d.calls);
  check("daemon wins: missing keys come from EMPTY", loaded.hotkeys === true && same(loaded.screen, EMPTY.screen));
}

// 4. A patch that fails (daemon restarting) is not forgotten: the next save and a reconnect resend it.
{
  let down = true;
  const sent: unknown[] = [];
  const invoke = async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "state_get") return {};
    if (down) throw new Error("reconnecting");
    sent.push(args!.patch);
    return null;
  };
  let reconnect = () => {};
  const store = await daemonSettings(invoke, local(null), { onConnected: (cb) => (reconnect = cb) });
  store.save({ ...EMPTY, balance: 0.5 });
  await store.flush().then(() => check("failed patch: flush rejects", false), () => {});
  down = false;
  store.save({ ...EMPTY, balance: 0.5, loud: true });
  await store.flush();
  check("failed patch: resent with the next one", same(sent, [{ balance: 0.5, loud: true }]), sent);
  // Reconnect without a new save.
  down = true;
  store.save({ ...EMPTY, balance: 0.5, loud: true, bypass: true });
  await store.flush().catch(() => {});
  down = false;
  reconnect();
  await new Promise((r) => setTimeout(r, 10));
  check("reconnect: resent", same(sent[1], { bypass: true }) && sent.length === 2, sent);
}

// 5. Changes in flight are sent together afterwards, once; the daemon's own changes reach load() and onChange.
{
  const sent: Record<string, unknown>[] = [];
  let release = () => {};
  const invoke = async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "state_get") return { ...EMPTY };
    sent.push(args!.patch as Record<string, unknown>);
    if (sent.length === 1) await new Promise<void>((r) => (release = r));
    return null;
  };
  let push = (_: Record<string, unknown>) => {};
  const store = await daemonSettings(invoke, local(null), { onChanged: (cb) => (push = cb) });
  store.save({ ...EMPTY, balance: 0.1 });
  store.save({ ...EMPTY, balance: 0.2 });
  store.save({ ...EMPTY, balance: 0.3 });
  await new Promise((r) => setTimeout(r, 5));
  check("in flight: one at a time", sent.length === 1, sent);
  release();
  await store.flush();
  check("in flight: the latest goes next, once", sent.length === 2 && same(sent[1], { balance: 0.3 }), sent);
  const seen: unknown[] = [];
  store.onChange((c) => seen.push(c));
  push({ assignments: { a: "main" } });
  check("daemon change: merged and announced", same(store.load().assignments, { a: "main" }) && same(seen, [{ assignments: { a: "main" } }]));
  store.save({ ...store.load() });
  await store.flush();
  check("daemon change: not echoed back", sent.length === 2, sent);
}

if (failed) throw new Error(`${failed} store checks failed`);
console.log("store checks: ok");
