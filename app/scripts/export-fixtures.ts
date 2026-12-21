// Golden fixtures for the Linux daemon's Rust port of the UI policy (plan §15, WP19):
//
//   node scripts/export-fixtures.ts [--scale N] [--seed S] [--out DIR]   writes the fixtures
//   node scripts/export-fixtures.ts --check                              checks policy.ts, App.tsx's owns
//                                                                        guards, and that the committed
//                                                                        fixtures are what this writes
//
// Every expected value is computed by the TypeScript in app/src as it is: policy.ts, store.ts,
// devices.ts, tray.ts, eqmath.ts, eartest.ts, builtin.ts, agent.ts and api.ts are imported and run.
// placement/scenarios.json runs App() itself from App.tsx over many renders (its source cut at
// `export default function App(p: {` .. `  const navButton = `, types stripped, a small hook runtime in
// place of React), because those fixtures are about when App's effects fire, not just what they compute.
//
// Deterministic: the same seed and scale give the same bytes. The default scale (0.1) is the committed one.
// --seed moves every part's main random stream; a few side streams (number ties, random settings, the
// made-up AutoEq index) keep fixed seeds, as in the pre-work, so the files before them keep their values.
// Each part keeps the random stream of the pre-work exporter it comes from (policy-eq-plan,
// policy-settings-tray, mcp-agent, policy-placement-dial), so at --scale 1 its files equal that
// pre-work's output byte for byte, except settings/autoeq-parse and autoeq-search: the pre-work read
// the real AutoEq INDEX.md (third-party data, not committed), these use a made-up index. New here:
// plan/linux-*, agent/linux/ (role-based devices, the Linux copy) and agent/to-preset.jsonl. The
// pre-work's placement/mixer.json (views.tsx's Mixer, UI only) is left out; its random draws are kept.
// Also left out: mcp-agent's node/mathprobe.mjs / math.txt (plan/jsmath.json covers the same functions).
// The manifest's `notes` repeat these for the readers of the fixtures.
//
// Layout of DIR (default linux/freeseriesd/tests/fixtures/policy):
//   plan/       js_numbers, jsmath, eqmath, eartest, builtin, devices, follow, app (WP21); linux-devices, linux-app
//   settings/   numbers, builtin, settings, settings-random, migrate, shortname, tray-menu, tray-pick,
//               hotkeys, tray-click, apo-format, autoeq-index, autoeq-parse, autoeq-search, autoeq-urls (WP20, WP23)
//   agent/      tools_list, instructions, scenarios, transcripts.jsonl, fuzz.jsonl, numbers.jsonl, to-preset.jsonl, and linux/ (WP25)
//   placement/  f32 (input, from the pre-work's `cargo run --example f32_table`), scenarios, place, dial,
//               resend, report, proto, onassign, onsetting, u8, f32js (WP22)
//   manifest.json

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { createHash } from "node:crypto";
import { stripTypeScriptTypes } from "node:module";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const APP = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SRC = path.join(APP, "src");
const REPO = path.resolve(APP, "..");
const FIXTURES = path.join(REPO, "linux/freeseriesd/tests/fixtures/policy");

// api.ts reads location.search when it loads (its mocks); store.ts's load() reads localStorage.
const g = globalThis as any;
g.location ??= { search: "" };

const eq = await import("../src/eqmath.ts");
const ear = await import("../src/eartest.ts");
const { BUILTIN } = await import("../src/builtin.ts");
const dev = await import("../src/devices.ts");
const store = await import("../src/store.ts");
const tray = await import("../src/tray.ts");
const P = await import("../src/policy.ts");
const plat = await import("../src/platform.ts");
const agentTs = await import("../src/agent.ts");
const api = await import("../src/api.ts");

const argv = process.argv.slice(2);
const arg = (name: string, def: string) => {
  const i = argv.indexOf(name);
  return i >= 0 ? argv[i + 1] : def;
};
const CHECK = argv.includes("--check");
const SCALE = Number(arg("--scale", "0.1"));
const SEED = Number(arg("--seed", "20261219"));
const OUT = path.resolve(arg("--out", FIXTURES));
if (!(SCALE > 0) || !Number.isInteger(SEED)) throw new Error("bad --scale or --seed");
const N = (n: number) => Math.max(1, Math.round(n * SCALE));

// ---- output -------------------------------------------------------------------------------------

const files = new Map<string, string>();
const counts: Record<string, unknown> = {};
const put = (name: string, text: string, cases?: unknown) => {
  if (files.has(name)) throw new Error(`written twice: ${name}`);
  files.set(name, text);
  counts[name] = { bytes: Buffer.byteLength(text), ...(cases === undefined ? {} : { cases }) };
};
const caseCount = (value: unknown) => (Array.isArray(value) ? value.length : Object.fromEntries(Object.entries(value as object).filter(([, v]) => Array.isArray(v)).map(([k, v]) => [k, v.length])));
const json = (v: unknown) => JSON.stringify(v);
/** JSON round trip: what the Rust side reads is exactly what TS ran on. */
const rt = (v: any) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v)));
const clone = rt;
const f64 = new Float64Array(1);
const u64 = new BigUint64Array(f64.buffer);
const hex = (x: number) => ((f64[0] = x), u64[0].toString(16).padStart(16, "0"));

/** Seeded generator (mulberry32). */
function rng(seed: number) {
  let a = seed >>> 0;
  const f = () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  return {
    f,
    int: (lo: number, hi: number) => lo + Math.floor(f() * (hi - lo + 1)),
    pick: <T>(arr: readonly T[]): T => arr[Math.floor(f() * arr.length)],
    bool: (p = 0.5) => f() < p,
    range: (lo: number, hi: number) => lo + f() * (hi - lo),
    logRange: (lo: number, hi: number) => lo * (hi / lo) ** f(),
    shuffle: <T>(arr: readonly T[]): T[] => {
      const out = [...arr];
      for (let i = out.length - 1; i > 0; i--) {
        const j = Math.floor(f() * (i + 1));
        [out[i], out[j]] = [out[j], out[i]];
      }
      return out;
    },
    subset: <T>(arr: readonly T[], p = 0.5): T[] => arr.filter(() => f() < p),
    hex: (n: number) => Array.from({ length: n }, () => "0123456789abcdef"[Math.floor(f() * 16)]).join(""),
  };
}
type Rng = ReturnType<typeof rng>;

// ---- App() outside React ------------------------------------------------------------------------
//
// A hook runtime just big enough to run App() over many renders, as React 18 does for function
// components without StrictMode: hooks matched by call order (a change of count throws); useState
// with lazy init, stable setters, functional updaters in call order, and no render for an update
// Object.is-equal to the value; useEffect after a render when it is the first, has no deps, or a
// dep changed by Object.is (cleanups of the changed effects first, in order); useRef one object for
// the life of the root. `settle()` renders what effects, timers and settled promises set, draining
// the microtask queue between renders. Timers are faked by the caller.

let cur: Root | null = null;
const sameDeps = (a: unknown[], b: unknown[]) => a.length === b.length && a.every((x, i) => Object.is(x, b[i]));

class Root {
  Component: (p: any) => unknown;
  props: any;
  names: { states: string[]; refs: string[] };
  states: unknown[] = [];
  refs: { current: unknown }[] = [];
  effects: ({ deps: unknown[] | undefined; cleanup: (() => void) | null } | undefined)[] = [];
  pending: { fn: () => unknown; deps: unknown[] | undefined }[] = [];
  setters: Record<string, (v: unknown) => void> = {};
  setterAt: ((v: unknown) => void)[] = [];
  dirty = false;
  counts: string | null = null;
  si = 0;
  ri = 0;

  constructor(Component: (p: any) => unknown, props: any, names: { states: string[]; refs: string[] }) {
    this.Component = Component;
    this.props = props;
    this.names = names;
  }

  render() {
    this.si = 0;
    this.ri = 0;
    this.pending = [];
    cur = this;
    try {
      this.Component(this.props);
    } finally {
      cur = null;
    }
    const counts = `${this.si}/${this.ri}/${this.pending.length}`;
    if (this.counts !== null && this.counts !== counts) throw new Error(`hook count changed between renders: ${this.counts} -> ${counts}`);
    this.counts = counts;
    this.commit();
  }

  commit() {
    const changed: number[] = [];
    this.pending.forEach((e, i) => {
      const prev = this.effects[i];
      if (!prev || e.deps === undefined || prev.deps === undefined || !sameDeps(prev.deps, e.deps)) changed.push(i);
      else prev.deps = e.deps;
    });
    for (const i of changed) this.effects[i]?.cleanup?.();
    for (const i of changed) {
      const ret = this.pending[i].fn();
      this.effects[i] = { deps: this.pending[i].deps, cleanup: typeof ret === "function" ? (ret as () => void) : null };
    }
  }

  /** Renders until nothing is left to render: state set by effects or by settled promises. */
  async settle(limit = 200) {
    for (let n = 0; ; n++) {
      // Two macrotask turns: every pending promise chain (including `await` in async effects) runs first.
      await new Promise((r) => setImmediate(r));
      await new Promise((r) => setImmediate(r));
      if (!this.dirty) return;
      if (n > limit) throw new Error("render loop does not settle");
      this.dirty = false;
      this.render();
    }
  }

  /** Runs every cleanup, as an unmount does. */
  unmount() {
    for (const e of this.effects) e?.cleanup?.();
    this.effects = [];
  }
}

const root = () => {
  if (!cur) throw new Error("hook called outside a render");
  return cur;
};
g.__fakeReact = {
  useState(init: unknown) {
    const r = root();
    const i = r.si++;
    if (!(i in r.states)) {
      r.states[i] = typeof init === "function" ? (init as () => unknown)() : init;
      const setter = (v: unknown) => {
        const prev = r.states[i];
        const next = typeof v === "function" ? (v as (p: unknown) => unknown)(prev) : v;
        if (Object.is(prev, next)) return;
        r.states[i] = next;
        r.dirty = true;
      };
      r.setters[r.names.states[i] ?? `#${i}`] = setter;
      r.setterAt[i] = setter;
    }
    return [r.states[i], r.setterAt[i]];
  },
  useRef(init: unknown) {
    const r = root();
    const i = r.ri++;
    if (!(i in r.refs)) r.refs[i] = { current: init };
    return r.refs[i];
  },
  useEffect(fn: () => unknown, deps?: unknown[]) {
    root().pending.push({ fn, deps });
  },
};

const moduleUrl = (js: string) => `data:text/javascript;base64,${Buffer.from(js).toString("base64")}`;
const fileUrl = (f: string) => pathToFileURL(f).href;
const REACT = moduleUrl(`const h = globalThis.__fakeReact;
export const useState = (i) => h.useState(i), useRef = (i) => h.useRef(i), useEffect = (f, d) => h.useEffect(f, d), useLayoutEffect = useEffect;
export const useCallback = (f) => f, useMemo = (f) => f();
export default { useState, useRef, useEffect, useLayoutEffect, useCallback, useMemo };`);
// screen.ts's hook drives the OLED (WP24): its arguments are recorded on every render.
const SCREEN = moduleUrl("export function useScreen(args) { globalThis.__screen = args; }");
// App's only value from api.ts: the transport its hello goes through. `globalThis.__hello` answers.
const API = moduleUrl("export const transport = async () => (cmd, args) => globalThis.__hello(cmd, args);");

/** The text of a JSX prop's arrow function: from after `name={` to its matching `}`. */
function jsxProp(text: string, name: string) {
  const at = text.indexOf(`${name}={`);
  if (at < 0 || text.indexOf(`${name}={`, at + 1) >= 0) throw new Error(`App.tsx: prop ${name} not found exactly once`);
  let i = at + name.length + 2;
  const start = i;
  for (let depth = 1; ; i++) {
    if (i >= text.length) throw new Error(`App.tsx: prop ${name} is not closed`);
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return text.slice(start, i);
  }
}

/** Locals of App() handed out after each render (a missing one is a ReferenceError at render time). */
const LOCALS = ["owns", "devices", "status", "balance", "assignments", "dialOn", "displayOn", "headsetSettings", "features", "headset", "channels", "audioOn", "placing", "hasBalance", "model", "chosen", "dialGame", "dialChat", "second", "agentHost"];

async function loadApp() {
  const text = readFileSync(path.join(SRC, "App.tsx"), "utf8");
  const lines = text.split("\n");
  const start = lines.findIndex((l) => l.startsWith("export default function App(p: {"));
  const open = lines.findIndex((l, i) => i > start && l === "}) {");
  const end = lines.findIndex((l, i) => i > open && l.startsWith("  const navButton = "));
  if (start < 0 || open < 0 || end < 0) throw new Error(`App.tsx anchors moved: start ${start}, open ${open}, end ${end}`);
  // The page props the scenarios drive through App's setters directly: check they are exactly that.
  for (const prop of ["onBalance={setBalance}", "onDial={setDialOn}", "onDisplay={setDisplayOn}"]) if (text.split(prop).length !== 2) throw new Error(`App.tsx: ${prop} is not there once`);
  const onAssign = jsxProp(text, "onAssign");
  const onHeadsetSetting = jsxProp(text, "onHeadsetSetting");
  const head = lines.slice(0, start).map((l) => {
    const m = l.match(/^(import (?:type )?\{([^}]*)\} from )"([^"]+)";$/);
    if (!m) return l;
    const [, pre, names, spec] = m;
    if (spec === "./views") {
      const stub = names.split(",").map((n) => n.trim()).filter(Boolean).map((n) => (n === "channelColor" ? "export const channelColor = (key) => `color:${key}`;" : `export const ${n} = () => null;`));
      return `${pre}"${moduleUrl(stub.join("\n"))}";`;
    }
    const to = spec === "react" ? REACT : spec === "./screen" ? SCREEN : spec === "./api" ? API : fileUrl(path.join(SRC, `${spec.replace(/^\.\//, "")}.ts`));
    return `${pre}"${to}";`;
  });
  const body = lines.slice(start, end);
  const expose = `  globalThis.__expose({ ${LOCALS.join(", ")}, onAssign: ${onAssign}, onHeadsetSetting: ${onHeadsetSetting} });`;
  const js = stripTypeScriptTypes([...head, ...body, expose, "  return null;", "}", ""].join("\n"), { mode: "strip" });
  const mod = await import(moduleUrl(js));
  const src = body.join("\n");
  const states = [...src.matchAll(/const \[(\w+)(?:, \w+)?\] = useState\b/g)].map((m) => m[1]);
  const refs = [...src.matchAll(/const (\w+) = useRef\b/g)].map((m) => m[1]);
  return { App: mod.default as (p: any) => unknown, names: { states, refs }, lines: { start: start + 1, open: open + 1, end: end + 1 } };
}
const loaded = await loadApp();
// What App.tsx must still say for the transcriptions below to be what App does (the pre-work kept the same guards).
// Each block is a run of App.tsx lines: the plan area's mount effects (adopt, setMic, followMic, setPlan, follow-output),
// the closures planActions copies (applyPreset .. applyCorrection), onHotkey, the tray menu and onTray, and the agent's setSound/usePreset/savePreset.
{
  const appLines = readFileSync(path.join(SRC, "App.tsx"), "utf8").split("\n");
  const guard = (what: string, ...lines: string[]) => { if (!appLines.join("\n").includes(lines.join("\n"))) throw new Error(`App.tsx changed, the transcription of ${what} is stale (first line: ${lines[0].trim()})`); };
  guard("stillComparing",
    "  useEffect(() => setComparison((c) => stillComparing(c, view, editingKey)), [view, editingKey]);");
  guard("the adopt-outputs effect",
    "  useEffect(() => {",
    "    if (!runs(\"plan\")) return;",
    "    const moved = adoptOutputs(outputs, chosenOutput, devices);",
    "    if (!moved) return;",
    "    setOutputs(moved.outputs);",
    "    if (moved.chosen !== undefined) setChosenOutput(moved.chosen);",
    "  }, [devices, owns]); // eslint-disable-line react-hooks/exhaustive-deps");
  guard("the mic route effect",
    "  const listening = listeningOutput(status, outputs, chosenOutput);",
    "  const monitor = monitorOutput(mic, listening);",
    "  useEffect(() => {",
    "    if (!runs(\"plan\")) return;",
    "    p.mic.setMic(micRoute(mic, cable, monitor)).catch((e) => setMicStatus({ running: false, error: String(e) }));",
    "  }, [p.mic, mic.on, mic.device, cable?.id, monitor, owns]); // eslint-disable-line react-hooks/exhaustive-deps");
  guard("the mic-follow effect",
    "  useEffect(() => {",
    "    if (!runs(\"plan\")) return;",
    "    const change = followMic(mics, mic);",
    "    if (change) setMicSettings((m) => ({ ...m, ...change }));",
    "  }, [mics, owns]); // eslint-disable-line react-hooks/exhaustive-deps");
  guard("the setPlan effect",
    "  useEffect(() => {",
    "    if (!runs(\"plan\")) return;",
    "    const now = latest.current;",
    "    engine.setPlan(shape ? planOf(now.plannedChannels, now.planned) : null);",
    "  }, [engine, shape, owns]); // eslint-disable-line react-hooks/exhaustive-deps");
  guard("applyPreset .. applyCorrection and the follow-output effect",
    "  const applyPreset = (next: Preset, name?: string) => {",
    "    if (!editingChannel) return;",
    "    setMixer({ ...mixer, [editingChannel.key]: withPreset(sound, next, name) });",
    "  };",
    "",
    "  /** An agent's write. A curve tuned by hand that was never saved goes into the presets first, so it can't be lost. */",
    "  const replaceSound = (key: string, name: string, preset: Preset) => {",
    "    const next = replaced(mixer, library, key, name, preset);",
    "    if (next.library) setLibrary(next.library);",
    "    setMixer(next.mixer);",
    "  };",
    "  const viewRef = useRef(view);",
    "  viewRef.current = view;",
    "  const analyserOff = useRef(0);",
    "  const micAnalyserOff = useRef(0);",
    "",
    "  const startComparison = (channel: string, a: NamedPreset, b: NamedPreset) => {",
    "    const next = startedComparison(channel, a, b, Math.random());",
    "    setPickerOpen(false);",
    "    setEditingKey(channel);",
    "    setView(\"channel\");",
    "    setComparison(next);",
    "  };",
    "  /** Ends the test. `keep`: load that one (1 or 2, as the person heard it) into the channel. */",
    "  const endComparison = (keep: 0 | 1 | null) => {",
    "    if (!comparison) return null;",
    "    const result = comparisonResult(comparison, keep);",
    "    if (keep !== null) {",
    "      const named = comparison.presets[keep];",
    "      setMixer((old) => withSound(old, comparison.channel, named));",
    "    }",
    "    setComparison(null);",
    "    return result;",
    "  };",
    "",
    "  /** The preset a channel loads whenever this output starts playing. Null removes the rule. */",
    "  const setRule = (outputId: string, key: string, name: string | null) => setOutputs((old) => withRule(old, outputId, key, name));",
    "",
    "  // Presets that follow the output: when another output starts playing, its rules load their presets.",
    "  // Only on a real change of output, so a reconnect to the same one doesn't undo an edit.",
    "  const followed = useRef<string | undefined>(undefined);",
    "  useEffect(() => {",
    "    if (!runs(\"plan\") || !followsNow(activeId, followed.current)) return;",
    "    followed.current = activeId;",
    "    const result = followActive(mixer, outputs, activeId, sounds);",
    "    if (!result) return;",
    "    setMixer(result.channels);",
    "    if (result.backups.length) setLibrary((old) => mergeBackups(old, result.backups));",
    "  }, [activeId, owns]); // eslint-disable-line react-hooks/exhaustive-deps",
    "",
    "  const applyCorrection = (outputId: string, correction: SavedOutput[\"correction\"]) => {",
    "    setOutputs(withCorrection(outputs, outputId, correction));",
    "    if (outputId === activeId) engine.setPreset(correction?.preset ?? FLAT);",
    "  };");
  guard("onHotkey, the tray menu and onTray",
    "  const onHotkey = useRef<(action: string) => void>(() => {});",
    "  onHotkey.current = (action) => {",
    "    if (action === \"bypass\") {",
    "      setBypass(!bypass);",
    "      engine.setBypass(!bypass);",
    "    } else if (editingChannel) {",
    "      const next = stepSound(sounds, sound, action);",
    "      applyPreset(next.preset, next.name);",
    "    }",
    "  };",
    "  useEffect(() => {",
    "    if (!runs(\"hotkeys\")) return;",
    "    const stop = p.hotkeys.subscribe((action) => onHotkey.current(action));",
    "    return () => void stop.then((unsubscribe) => unsubscribe());",
    "  }, [p.hotkeys, owns]); // eslint-disable-line react-hooks/exhaustive-deps",
    "",
    "  // The tray's right-click menu shows the same state as the pages and acts through the same setters.",
    "  const trayItems = trayMenu(trayState({ outputs, listening, sounds, sound, bypass, running, cable, mic }));",
    "  const trayKey = JSON.stringify(trayItems);",
    "  useEffect(() => void (runs(\"tray\") && p.tray.setMenu(JSON.parse(trayKey)).catch(() => {})), [p.tray, trayKey, owns]); // eslint-disable-line react-hooks/exhaustive-deps",
    "  const onTray = useRef<(id: string) => void>(() => {});",
    "  onTray.current = (id) => {",
    "    const [kind, value] = trayPick(id);",
    "    if (kind === \"output\") setChosenOutput(value);",
    "    else if (kind === \"sound\") {",
    "      const named = findSound(sounds, value);",
    "      if (named) applyPreset(named.preset, named.name);",
    "    } else if (kind === \"bypass\") {",
    "      setBypass(!bypass);",
    "      engine.setBypass(!bypass);",
    "    } else if (kind === \"mic\") setMicSettings((m) => ({ ...m, on: !m.on }));",
    "    else if (kind === \"running\") setRunning(!running);",
    "  };",
    "  useEffect(() => {",
    "    if (!runs(\"tray\")) return;",
    "    const stop = p.tray.subscribe((id) => onTray.current(id));",
    "    return () => void stop.then((unsubscribe) => unsubscribe());",
    "  }, [p.tray, owns]); // eslint-disable-line react-hooks/exhaustive-deps");
  guard("the agent's setSound, usePreset and savePreset",
    "    setSound: (key, name, preset) => replaceSound(key, name, preset),",
    "    usePreset: (key, name) => {",
    "      const named = name === \"Flat\" ? { name, preset: FLAT } : findSound(sounds, name);",
    "      if (named) replaceSound(key, named.name, named.preset);",
    "      return !!named;",
    "    },",
    "    savePreset: (key, name) => {",
    "      const next = savePreset(mixer, library, key, name);",
    "      setLibrary(next.library);",
    "      setMixer(next.mixer);",
    "    },");
  // The Stage 2 window (G3 items 2, 3, 6, 11) is checked by hand against a proxy log in a sandbox (nothing here
  // renders the real hooks): these pin the lines that behaviour stands on, so an edit cannot drop them silently.
  guard("the daemon's changes reach the state without a patch back (item 2)",
    "    const store = settings as Partial<DaemonSettingsStore>;",
    "    return store.onChange?.((c) => {",
    "      if (\"source\" in c) setSource(c.source ?? null);");
  guard("leaving the page ends the daemon's comparison (item 3)",
    "    if (owns?.includes(\"plan\") && comparison && !stillComparing(comparison, view, editingKey)) engine.finishComparison?.(null).catch(() => {});",
    "  }, [view, editingKey]); // eslint-disable-line react-hooks/exhaustive-deps");
  guard("the comparison mirror (item 3)",
    "    if (!daemon(\"plan\") || !engine.comparison) return;",
    "    engine.comparison().then((c) => c && applyComparison(c), () => {});",
    "    const stop = engine.onComparison?.(applyComparison);");
  guard("the launch page (item 6)",
    "    if (!p.info.launchPage) return;",
    "    const go = (page: string | null) => {",
    "      if (page === \"ear\") setView(\"ear\");",
    "      else if (page === \"compare\") engine.comparison?.().then((c) => c && applyComparison(c), () => {});",
    "    };",
    "    p.info.launchPage().then(go, () => {});",
    "    const stop = p.info.onPage?.(go);");
  guard("the relist on devices (item 11)",
    "    if (!daemon(\"plan\") || !engine.onDevices) return;",
    "    const stop = engine.onDevices(() => {",
    "      engine.listOutputs().then(setDevices, () => {});",
    "      p.mic.listMics().then(setMics, () => {});");
}
let exposed: any = null;
g.__expose = (o: unknown) => (exposed = o);

// =================================================================================================
// plan/: eqmath, eartest, builtin, devices, followOutput, and the plan derivation (pre-work policy-eq-plan)
// =================================================================================================

function planGen(r: Rng) {
  const tenth = (x: number) => Math.round(x * 10) / 10;
  const hundredth = (x: number) => Math.round(x * 100) / 100;
  const band = () => {
    const kind = r.pick(["peak", "peak", "peak", "lowShelf", "highShelf"]);
    const fc = r.pick([() => Math.round(r.logRange(20, 20000)), () => r.logRange(20, 20000), () => r.pick([31, 62, 63, 125, 250, 500, 1000, 1681, 2000, 4000, 4875, 8000, 16000]), () => r.pick([10, 19.99, 23999, 24000 * 0.99])])();
    const gainDb = r.pick([() => tenth(r.range(-12, 12)), () => tenth(r.range(-12, 12)), () => r.range(-15, 15), () => r.pick([0, -0.05, 0.05, 24, -24, 6, -6])])();
    const q = r.pick([() => hundredth(r.range(0.3, 5)), () => hundredth(r.range(0.3, 5)), () => r.range(0.05, 10), () => r.pick([0.71, 1, 1.41, 0.5])])();
    return { kind, fc, gainDb, q };
  };
  const preset = (max = 6) => {
    const n = r.int(0, max);
    const bands = Array.from({ length: n }, () => band());
    const preampDb = r.pick([() => 0, () => tenth(r.range(-12, 2)), () => tenth(r.range(-12, 2)), () => r.range(-20, 6)])();
    return { preampDb, bands };
  };
  const BASE_NAMES = ["Footsteps", "Bass boost", "Voice clarity", "Late night", "PSense Game", "PSense Media", "Mine", "Music", "Gone", "Late night (before switching output)", "Mine (before agent)"];
  const PRESET_NAMES = ["Flat", "Flat (edited)", "Footsteps", "Footsteps (edited)", "Bass boost", "Bass boost (edited)", "Voice clarity", "Late night (edited)", "PSense Game", "PSense Media (edited)", "Mine", "Mine (edited)", "Music (edited)", "Gone", "Gone (edited)", "x (edited) (edited)", " (edited)", "", "Music"];
  const named = () => ({ name: r.pick(BASE_NAMES), preset: preset() });
  const channel = () => ({ volume: r.pick([1, 0, 0.5, r.f(), r.f(), hundredth(r.f())]), muted: r.bool(0.15), presetName: r.pick(PRESET_NAMES), preset: preset() });
  // Windows endpoint names: devices.ts finds ours by name there.
  const VIRT_MAIN = ["FreeSeries (FxSound Audio Enhancer)", "freeseries (FxSound)", "FREESERIES (2- FxSound Audio Enhancer)"];
  const VIRT_EXTRA = ["FreeSeries Media (FxSound Audio Enhancer)", "FreeSeries Chat (FxSound Audio Enhancer)", "FreeSeries Game_2 (FxSound)", "FreeSeries Ünï (FxSound)", "FreeSeries  Chat (FxSound)", "FreeSeries Main (FxSound Audio Enhancer)", "Speakers (FxSound Audio Enhancer)", "FxSound Speakers", "FreeSeries Voice (FxSound) extra", "FreeSeries 2 (FxSound)"];
  const CABLES = ["CABLE Input (VB-Audio Virtual Cable)", "FreeSeries Mic (VB-Audio Virtual Cable)", "CABLE In 16ch (VB-Audio Virtual Cable)", "FreeSeries Mic Feed - do not pick (VB-Audio Virtual Cable)", "cable input (vb-audio virtual cable)"];
  const REAL = ["Headphones (7- Arctis Nova Pro Wireless)", "Headphones (8- Arctis Nova Pro Wireless)", "Speakers (Realtek(R) Audio)", "LG ULTRAGEAR (NVIDIA High Definition Audio)", "DELL U2720Q (2- NVIDIA High Definition Audio)", "DELL U2720Q (3- NVIDIA High Definition Audio)", "Arctis Nova Pro Wireless", "Line\nBreak (Device)", "Weird ()", "(12- )", "Speakers (Realtek(R) Audio) (2)", "HDMI (10- AMD) x", "Kopfhörer (4- Ärctis)"];
  const MICS = ["Microphone (7- Arctis Nova Pro Wireless)", "Microphone (8- Arctis Nova Pro Wireless)", "Microphone (Realtek(R) Audio)", "Headset Microphone (2- USB Audio)", "Headset Microphone (3- USB Audio)", "CABLE Output (VB-Audio Virtual Cable)", "FreeSeries Mic Feed - do not pick (VB-Audio Virtual Cable)", "CABLE Input (VB-Audio Virtual Cable)"];
  /** A counter variant: "(7- X)" <-> "(8- X)", or a name with no counter getting one. */
  const variant = (name: string) => {
    const m = name.match(/\((\d+)- /);
    if (m) return name.replace(/\(\d+- /, `(${Number(m[1]) + r.pick([1, -1, 10])}- `);
    return name.replace(/\(/, `(${r.int(1, 9)}- `);
  };
  let idn = 0;
  const id = (kind = "wasapi") => (kind === "pw" ? `pw:alsa_output.${r.hex(6)}.${idn++}` : `wasapi:{0.0.0.00000000}.{${r.hex(8)}-${idn++}}`);
  const device = (name: string): any => ({ id: id(r.bool(0.2) ? "pw" : "wasapi"), name, channels: r.pick([2, 2, 8]), sampleRate: r.pick([48000, 44100]), ...(r.bool(0.2) ? { spatial: r.bool() } : {}) });
  /** Random strings that stress the device-name regexes. */
  const nameish = () => {
    const parts = ["(", ")", "(", ")", "- ", "7- ", "12- ", "0- ", " ", "freeseries", "FreeSeries ", "fxsound", "FXSOUND", "cable ", "CABLE ", "16ch", "16CH", "vb-audio virtual cable", "VB-Audio Virtual Cable", "Arctis", "é", "\n", "\r", "\u2028", "_", "x", "9", "Main", "a b"];
    const n = r.int(0, 8);
    return Array.from({ length: n }, () => r.pick(parts)).join("");
  };
  return { band, preset, BASE_NAMES, PRESET_NAMES, named, channel, VIRT_MAIN, VIRT_EXTRA, CABLES, REAL, MICS, variant, id, device, nameish };
}

const plain = (v: unknown) => JSON.parse(JSON.stringify(v ?? null, (_, x) => (typeof x === "function" ? undefined : x)));

/**
 * What App computes from one state, what its mount effects send and set, and what its closures do:
 * each step is the policy.ts function App calls at that point, with App's own glue around it.
 */
function planCase(st: any, followed: string | undefined) {
  const virtual = P.virtualId(st.devices, st.source);
  const channels = P.channelsOf(st.devices, virtual);
  const sounds = [...BUILTIN, ...st.library];
  const matchDb = P.matchDbOf(st.comparison, st.loud);
  const plannedChannels = P.plannedChannels(channels, st.mixer, st.balance, st.comparison, matchDb);
  const ordered = P.orderedOutputs(st.outputs, st.chosenOutput);
  const planned = P.plannedOutputs(ordered, st.autoSwitch);
  const activeNow = P.activeOutput(st.status);
  const searching = P.isSearching(st.running, ordered, activeNow, st.mic.on, st.micStatus.error);
  const idle = P.idleCorrections(planned, activeNow);
  const shape = P.planShape(st.running, plannedChannels, planned, idle);
  const listening = P.listeningOutput(st.status, st.outputs, st.chosenOutput);
  const monitor = P.monitorOutput(st.mic, listening);
  const cable = st.devices.find(dev.isCableInput);
  const activeId = activeNow;
  const editing = P.editingOutput(st.outputs, activeId);
  const editingChannel = P.editingChannelOf(channels, st.editingKey);
  const sound = P.soundOf(st.mixer, editingChannel);
  const out: any = {
    virtual: virtual ?? null,
    channels: channels.map((c) => ({ key: c.key, label: c.label, device: c.device })),
    gains: channels.map((c) => P.gainOf(st.mixer, channels, st.balance, c.key)),
    matchDb,
    plannedChannels,
    ordered: ordered.map((o: any) => o.id),
    planned: planned.map((o: any) => o.id),
    activeNow: activeNow ?? null,
    searching,
    idle: idle.map((p) => p ?? null),
    shape,
    listening: listening ?? null,
    monitor,
    cable: cable?.id ?? null,
    editing: editing?.id ?? null,
    editingChannel: editingChannel?.key ?? null,
    sound,
    hasBalance: channels.length > 1,
  };
  // The mount effects: setPlan and setMic once; the state the effects set.
  out.plan = plain(shape ? P.planOf(plannedChannels, planned) : null);
  out.planJson = json(out.plan);
  out.micRoute = plain(P.micRoute(st.mic, cable, monitor));
  const set = (value: unknown) => ({ value, json: json(value) });
  const moved = P.adoptOutputs(st.outputs, st.chosenOutput, st.devices);
  const micChange = P.followMic(st.mics, st.mic);
  let mixer = null;
  let library = null;
  if (P.followsNow(activeId, followed)) {
    const result = P.followActive(st.mixer, st.outputs, activeId, sounds);
    if (result) {
      mixer = set(result.channels);
      if (result.backups.length) library = set(P.mergeBackups(st.library, result.backups));
    }
  }
  out.effects = {
    outputs: moved ? set(moved.outputs) : null,
    chosenOutput: moved?.chosen !== undefined ? set(moved.chosen) : null,
    mic: micChange ? set({ ...st.mic, ...micChange }) : null,
    mixer,
    library,
    comparison: set(P.stillComparing(st.comparison, st.view, st.editingKey)),
  };
  return { out: rt(out), channels, sounds, editingChannel, sound, activeId };
}

/** App's closures on one state: applyPreset, replaceSound, startComparison, endComparison, setRule, applyCorrection, a hotkey. */
function planActions(r: Rng, G: ReturnType<typeof planGen>, st: any, e: ReturnType<typeof planCase>) {
  const out = [];
  const keys = [...e.channels.map((c) => c.key), "main", "nonexistent"];
  const names = [...e.sounds.map((n) => n.name), "Flat", "Gone"];
  const kinds = ["applyPreset", "replaceSound", "startComparison", "endComparison", "setRule", "applyCorrection", "hotkey"];
  for (const kind of r.subset(kinds, 0.45)) {
    const sets: [string, unknown][] = [];
    const calls: unknown[] = [];
    const set = (name: string, value: unknown) => sets.push([name, value]);
    const call = (api: string, fn: string, args: unknown[]) => calls.push({ api, fn, args: plain(args), tag: "act" });
    const applyPreset = (next: any, name?: string) => {
      if (!e.editingChannel) return;
      set("mixer", { ...st.mixer, [e.editingChannel.key]: P.withPreset(e.sound, next, name) });
    };
    let argsv: any;
    let ret: unknown;
    let random = null;
    if (kind === "applyPreset") {
      const next = r.pick([() => ({ preampDb: 0, bands: [] }), () => ({ preampDb: G.preset().preampDb || -1, bands: [] }), () => ({ preampDb: 0, bands: [G.band()] }), () => G.preset()])();
      argsv = rt([next, r.bool() ? undefined : r.pick(names)]);
      applyPreset(argsv[0], argsv[1] ?? undefined);
    } else if (kind === "replaceSound") {
      argsv = rt([r.pick(keys), r.pick(names), G.preset()]);
      const next = P.replaceSound(st.mixer, st.library, argsv[0], argsv[1], argsv[2]);
      if (next.library) set("library", next.library);
      set("mixer", next.mixer);
    } else if (kind === "startComparison") {
      argsv = rt([r.pick(keys), G.named(), G.named()]);
      random = r.f();
      const next = P.startedComparison(argsv[0], argsv[1], argsv[2], random);
      set("pickerOpen", false);
      set("editingKey", argsv[0]);
      set("view", "channel");
      set("comparison", next);
    } else if (kind === "endComparison") {
      argsv = [r.pick([0, 1, null])];
      const c = st.comparison;
      if (!c) ret = null;
      else {
        ret = P.comparisonResult(c, argsv[0]);
        if (argsv[0] !== null) set("mixer", P.withSound(st.mixer, c.channel, c.presets[argsv[0]]));
        set("comparison", null);
      }
    } else if (kind === "setRule") {
      argsv = rt([r.pick([...st.outputs.map((o: any) => o.id), "gone"]), r.pick(keys), r.pick([null, ...names])]);
      set("outputs", P.withRule(st.outputs, argsv[0], argsv[1], argsv[2]));
    } else if (kind === "applyCorrection") {
      argsv = rt([r.pick([...st.outputs.map((o: any) => o.id), st.status.output ?? "x", "gone"]), r.pick([null, G.named()])]);
      set("outputs", P.withCorrection(st.outputs, argsv[0], argsv[1]));
      if (argsv[0] === e.activeId) call("engine", "setPreset", [argsv[1]?.preset ?? store.FLAT]);
    } else {
      argsv = [r.pick(["next-sound", "previous-sound", "bypass"])];
      if (argsv[0] === "bypass") {
        set("bypass", !st.bypass);
        call("engine", "setBypass", [!st.bypass]);
      } else if (e.editingChannel) {
        const next = P.stepSound(e.sounds, e.sound, argsv[0]);
        applyPreset(next.preset, next.name);
      }
    }
    const touched: Record<string, unknown> = {};
    for (const [name, value] of sets) touched[name] = value;
    const setsJson = Object.fromEntries(Object.entries(touched).map(([k, v]) => [k, json(v)]));
    out.push({ kind, args: argsv, random, ret: ret === undefined ? null : rt(ret), sets: rt(touched), setsJson, calls: rt(calls) });
  }
  return out;
}

function planFixtures() {
  const r = rng(SEED);
  const G = planGen(r);
  // JSON has no NaN/Infinity: they are written as strings so a reader can tell NaN, +Infinity and
  // -Infinity apart. Strings inside (the *Json fields) are untouched.
  const write = (name: string, value: unknown) => put(`plan/${name}.json`, JSON.stringify(value, (_, v) => (typeof v === "number" && !Number.isFinite(v) ? String(v) : v)), caseCount(value));

  // JS number semantics the port must reproduce: Number#toString, toFixed, Math.round.
  {
    const xs = [0, 1, -1, 0.5, -0.5, 1.5, -1.5, 2.5, -2.5, 0.25, -0.25, 0.75, 0.125, 0.375, -0.625, 1.005, 1.25, 10.25, 0.05, 0.15, 0.35, 1e21, 9.99e20, -1e21, 1e-7, 1e-6, 123456789012345680000, 5e-324, 1.7976931348623157e308, 0.1 + 0.2, 4.35, 2.675, 1.45, 8.345, 0.49999999999999994, -0.49999999999999994, 4503599627370495.5, -4503599627370495.5, 2 ** 53, 2 ** 52 + 0.5];
    for (let i = 0; i < N(4000); i++) {
      xs.push(r.pick([() => r.range(-1000, 1000), () => r.range(-1, 1) * 10 ** r.int(-30, 30), () => Math.round(r.range(-1e6, 1e6)) / r.pick([2, 4, 8, 16, 10, 100, 1000]), () => r.int(-100000, 100000) + r.pick([0.5, 0.25, 0.75, 0.125, 0.875, 0.05, 0.15]), () => r.range(-1, 1) * 10 ** r.int(-320, 308)])());
    }
    write("js_numbers", xs.map((x) => rt(x)).map((x) => ({ x, str: String(x), fixed0: x.toFixed(0), fixed1: x.toFixed(1), fixed2: x.toFixed(2), round: Math.round(x) })));
  }

  // V8's Math.pow/log/log10/sin/cos, as exact bit patterns.
  {
    const rows: string[][] = [];
    const add = (op: string, x: number, y: number, z: number) => rows.push([op, hex(x), hex(y), hex(z)]);
    const specials = [0, -0, 1, -1, 2, 0.5, -0.5, 10, 1000, Infinity, -Infinity, NaN, 1e-310, 5e-324, 1.7976931348623157e308, Math.PI, Math.PI / 2, -Math.PI, 2 * Math.PI, 1e6, -3, 3];
    for (const x of specials) for (const y of specials) add("pow", x, y, x ** y);
    for (const x of specials) {
      add("log", x, 0, Math.log(x));
      add("log10", x, 0, Math.log10(x));
      add("sin", x, 0, Math.sin(x));
      add("cos", x, 0, Math.cos(x));
    }
    for (let i = 0; i < N(60000); i++) {
      const k = i % 6;
      // The domains eqmath/eartest use, then wide ranges.
      const [x, y] = k === 0 ? [10, r.range(-3, 3)] : k === 1 ? [1000, r.f()] : k === 2 ? [r.range(0, 4), r.range(0.2, 0.6)] : k === 3 ? [r.range(-1e3, 1e3), r.int(-12, 12)] : k === 4 ? [r.range(0, 1e4), r.range(-40, 40)] : [r.range(-1, 1) * 10 ** r.int(-300, 300), r.range(-1, 1) * 10 ** r.int(-5, 3)];
      add("pow", x, y, x ** y);
      const l = r.pick([() => r.range(0, 10), () => r.range(0, 1e-6), () => 10 ** r.range(-300, 300), () => 1 + r.range(-1e-6, 1e-6), () => r.range(0.5, 2)])();
      add("log", l, 0, Math.log(l));
      add("log10", l, 0, Math.log10(l));
      const a = r.pick([() => r.range(0, Math.PI), () => r.range(0, 2 * Math.PI), () => r.range(-10, 10), () => r.range(-1e5, 1e5), () => r.range(0, 0.8)])();
      add("sin", a, 0, Math.sin(a));
      add("cos", a, 0, Math.cos(a));
    }
    write("jsmath", rows);
  }

  // eqmath.ts
  {
    const out: any = { consts: { F_MIN: eq.F_MIN, F_MAX: eq.F_MAX, DB_RANGE: eq.DB_RANGE } };
    out.bandGainDb = Array.from({ length: N(3000) }, () => {
      const b = rt(G.band());
      const f = r.pick([() => r.logRange(10, 24000), () => b.fc, () => r.pick([20, 1000, 20000, 24000])])();
      return { band: b, f, db: eq.bandGainDb(b, f) };
    });
    out.totalGainDb = Array.from({ length: N(800) }, () => {
      const p = rt(G.preset(10));
      const f = r.logRange(15, 22000);
      return { preset: p, f, db: eq.totalGainDb(p, f) };
    });
    out.frequencies = [2, 3, 10, 96, 120, 200, 240, 1, 0].map((n) => ({ n, f: eq.frequencies(n) }));
    out.clamp = Array.from({ length: N(300) }, () => {
      const [v, lo, hi] = [r.range(-30, 30), r.range(-20, 5), r.range(-5, 20)];
      return { v, lo, hi, out: eq.clamp(v, lo, hi) };
    });
    out.formatHz = Array.from({ length: N(3000) }, () => {
      const hz = rt(r.pick([() => r.logRange(1, 30000), () => Math.round(r.logRange(20, 20000)), () => r.pick([999.5, 999.4999, 1000, 9995, 9994.9, 9999.99, 10000, 19950, 20000, 0.5, 1.5, 2.5, 1005, 1015, 1025])])());
      return { hz, s: eq.formatHz(hz) };
    });
    out.formatDb = Array.from({ length: N(3000) }, () => {
      const db = rt(r.pick([() => r.range(-30, 30), () => Math.round(r.range(-300, 300)) / 10, () => r.pick([0.05, -0.05, 0.25, -0.25, 0.04, -0.04, 1e-9, -1e-9, 0])])());
      return { db, s: eq.formatDb(db) };
    });
    out.combine = Array.from({ length: N(500) }, () => {
      const c = r.bool(0.2) ? undefined : rt(G.preset());
      const s = rt(G.preset());
      const res = eq.combine(c, s);
      return { correction: c ?? null, sound: s, json: json(res), same: res === s };
    });
    out.formatPreset = Array.from({ length: N(500) }, () => {
      const p = rt(G.preset(8));
      return { preset: p, text: eq.formatPreset(p) };
    });
    out.loudnessDb = Array.from({ length: N(400) }, () => {
      const p = rt(G.preset());
      const loud = r.bool();
      return { preset: p, loud, db: eq.loudnessDb(p, loud) };
    });
    out.levelMatch = Array.from({ length: N(400) }, () => {
      const [a, b] = [rt(G.preset()), rt(G.preset())];
      const loud = r.bool();
      return { a, b, loud, m: eq.levelMatch(a, b, loud) };
    });
    write("eqmath", out);
  }

  // eartest.ts
  {
    const out: any = { consts: { EAR_BANDS: ear.EAR_BANDS, REFERENCE_DB: ear.REFERENCE_DB, CEILING_DB: ear.CEILING_DB }, start: ear.startEar() };
    out.typicalDb = [20, 25, 31.5, 1000, 12500, 15, 13000, 63, 6300, 10000].concat(Array.from({ length: N(800) }, () => rt(r.logRange(5, 20000)))).map((hz) => ({ hz, db: ear.typicalDb(hz) }));
    out.runs = Array.from({ length: N(400) }, () => {
      // A listener with a hidden truth per band and some noise, or one who answers at random.
      const random = r.bool(0.3);
      const truth = ear.EAR_BANDS.map(() => r.range(-20, 20));
      let s = ear.startEar();
      const answers = [];
      const states = [];
      for (let i = 0; i < 200 && s.band < ear.EAR_BANDS.length; i++) {
        const want = ear.REFERENCE_DB + ear.typicalDb(ear.EAR_BANDS[s.band]) + truth[s.band] + r.range(-2, 2);
        const a: any = random ? r.pick(["louder", "quieter", "same", "louder", "quieter"]) : Math.abs(s.db - want) < r.pick([0.5, 1, 2]) ? "same" : s.db > want ? "louder" : "quieter";
        s = ear.answer(s, a);
        answers.push(a);
        states.push(rt(s));
      }
      return { answers, states };
    });
    out.earPreset = Array.from({ length: N(400) }, () => {
      const points = Array.from({ length: r.int(0, 8) }, (_, i) => ({ hz: r.bool(0.8) ? ear.EAR_BANDS[i % 8] : rt(r.logRange(30, 16000)), deviationDb: rt(r.pick([() => Math.round(r.range(-20, 20) * 2) / 2, () => r.range(-20, 20), () => r.pick([1, -1, 0.5, -0.5, 6, -6, 0])])()), limited: r.bool(0.1) }));
      const p = ear.earPreset(points);
      return { points, json: json(p), preset: p };
    });
    write("eartest", out);
  }

  write("builtin", { json: json(BUILTIN), value: BUILTIN });

  // devices.ts (Windows: by name)
  {
    const all = [...G.VIRT_MAIN, ...G.VIRT_EXTRA, ...G.CABLES, ...G.REAL, ...G.MICS];
    const d = (name: string): any => ({ id: "x", name });
    const strings = [...all, ...Array.from({ length: N(3000) }, () => G.nameish())].map((s) => ({ s, isVirtual: dev.isVirtualDevice(d(s)), isCable: dev.isCable(d(s)), isCableInput: dev.isCableInput(d(s)), isCableUnnamed: dev.isCableUnnamed(d(s)), shortName: dev.shortName(s) }));
    const pairs = Array.from({ length: N(3000) }, () => {
      const a = r.pick([() => r.pick(all), () => G.nameish()])();
      const b = r.pick([() => G.variant(a), () => r.pick(all), () => G.nameish(), () => a])();
      return { a, b, same: dev.sameDevice(a, b) };
    });
    const lists = Array.from({ length: N(1500) }, () => {
      const names = r.shuffle([...r.subset(G.VIRT_MAIN, 0.3), ...r.subset(G.VIRT_EXTRA, 0.25), ...r.subset(G.CABLES, 0.2), ...r.subset(G.REAL, 0.2), ...(r.bool(0.2) ? [G.nameish()] : [])]);
      const devices = rt(names.map((n) => G.device(n)));
      return { devices, findVirtual: dev.findVirtualDevice(devices)?.id ?? null, channels: dev.virtualChannels(devices).map((c) => ({ key: c.key, label: c.label, id: c.device.id })) };
    });
    const adopt = Array.from({ length: N(1500) }, () => {
      const devices = rt(r.shuffle([...r.subset(G.REAL, 0.4), ...r.subset(G.VIRT_EXTRA, 0.1), ...r.subset(G.VIRT_MAIN, 0.2)].map((n) => G.device(n))));
      const pickDevice = () => r.pick(devices.length ? devices : [G.device("Gone (1- X)")]);
      const outputs = rt(
        Array.from({ length: r.int(0, 4) }, () =>
          r.pick([
            () => { const d = pickDevice(); return { id: d.id, name: d.name }; },
            () => { const d = pickDevice(); return { id: G.id(), name: G.variant(d.name) }; },
            () => { const d = pickDevice(); return { id: G.id(), name: d.name }; },
            () => ({ id: G.id(), name: r.pick([...G.REAL, ...G.VIRT_EXTRA]) }),
          ])(),
        ).map((o) => ({ ...o, ...(r.bool(0.3) ? { correction: r.bool() ? null : G.named() } : {}), ...(r.bool(0.2) ? { presets: { main: r.pick(G.PRESET_NAMES) } } : {}) })),
      );
      const res = dev.adoptRenamed(outputs, devices);
      return { outputs, devices, same: res === outputs, json: json(res) };
    });
    write("devices", { strings, pairs, lists, adopt });
  }

  // store.ts followOutput
  {
    // "2", "10" and "007": array-index keys come first in a JS object, "007" is not one.
    const keys = ["main", "media", "chat", "game_2", "wasapi:{x}", "2", "10", "007"];
    const cases = Array.from({ length: N(2000) }, () => {
      const channels = rt(Object.fromEntries(r.subset(r.shuffle(keys), 0.6).map((k) => [k, G.channel()])));
      const rules = r.bool(0.1) ? undefined : rt(Object.fromEntries(r.subset(r.shuffle(keys), 0.6).map((k) => [k, r.pick(["Flat", ...G.BASE_NAMES, "Gone", "Footsteps (edited)"])])));
      // App's find: built-in presets first, then the library (only the library goes in the file).
      const library = rt(Array.from({ length: r.int(0, 4) }, () => G.named()));
      const res = store.followOutput(channels, rules, (name) => P.findSound([...BUILTIN, ...library], name)?.preset ?? null);
      return { channels, rules: rules ?? null, library, json: json(res) };
    });
    write("follow", cases);
  }

  // App.tsx: plan derivation, mic route, follow-output, overrides, closures.
  {
    const cases = Array.from({ length: N(1500) }, () => {
      const sc = planScenario(r, G, windowsPools(G), (d) => !/fxsound|vb-audio/i.test(d.name));
      const e = planCase(sc.input, sc.followed);
      return { input: sc.input, followed: sc.followed ?? null, out: e.out, actions: planActions(r, G, sc.input, e) };
    });
    write("app", cases);
  }

  // Linux (platform.ts "linux"): devices are ours by role alone, whatever their name. A stream of its own.
  plat.setPlatform("linux");
  try {
    const rl = rng(SEED + 1);
    const L = planGen(rl);
    const pools = linuxPools(rl);
    const lists = Array.from({ length: N(1500) }, () => {
      const devices = rt(rl.shuffle([...rl.subset(pools.VIRT_MAIN, 0.4), ...rl.subset(pools.VIRT_EXTRA, 0.3), ...rl.subset(pools.CABLES, 0.3), ...rl.subset(pools.REAL, 0.3)].map((n) => pools.device(n))));
      return {
        devices,
        flags: devices.map((d: any) => ({ isVirtual: dev.isVirtualDevice(d), isCable: dev.isCable(d), isCableInput: dev.isCableInput(d), isCableUnnamed: dev.isCableUnnamed(d) })),
        findVirtual: dev.findVirtualDevice(devices)?.id ?? null,
        channels: dev.virtualChannels(devices).map((c) => ({ key: c.key, label: c.label, id: c.device.id })),
      };
    });
    const adopt = Array.from({ length: N(1500) }, () => {
      const devices = rt(rl.shuffle([...rl.subset(pools.REAL, 0.5), ...rl.subset(pools.VIRT_EXTRA, 0.2), ...rl.subset(pools.VIRT_MAIN, 0.3)].map((n) => pools.device(n))));
      const outputs = rt(
        Array.from({ length: rl.int(0, 4) }, () => {
          const d = rl.pick(devices.length ? devices : [pools.device(rl.pick(pools.REAL))]);
          return rl.pick([() => ({ id: d.id, name: d.name }), () => ({ id: `pw:gone.${rl.hex(4)}`, name: d.name }), () => ({ id: `pw:gone.${rl.hex(4)}`, name: rl.pick(pools.REAL).name })])();
        }),
      );
      const res = dev.adoptRenamed(outputs, devices);
      return { outputs, devices, same: res === outputs, json: json(res) };
    });
    write("linux-devices", { lists, adopt });
    const cases = Array.from({ length: N(500) }, () => {
      const sc = planScenario(rl, L, pools, (d) => d.role === undefined);
      const e = planCase(sc.input, sc.followed);
      return { input: sc.input, followed: sc.followed ?? null, out: e.out, actions: planActions(rl, L, sc.input, e) };
    });
    write("linux-app", cases);
  } finally {
    plat.setPlatform("windows");
  }
}

interface Pools { VIRT_MAIN: any[]; VIRT_EXTRA: any[]; CABLES: any[]; REAL: any[]; MICS: any[]; device(n: any): any; variant(n: string): string; id(): string; gone(): any }
const windowsPools = (G: ReturnType<typeof planGen>): Pools => ({ VIRT_MAIN: G.VIRT_MAIN, VIRT_EXTRA: G.VIRT_EXTRA, CABLES: G.CABLES, REAL: G.REAL, MICS: G.MICS, device: G.device, variant: G.variant, id: () => G.id(), gone: () => G.device("Gone (2- X)") });

/** Linux: our devices carry a role (the daemon sets it) and stable PipeWire ids; names only tell real ones apart. */
function linuxPools(r: Rng): Pools {
  const ours = (key: string, name: string, role: string) => ({ id: `pw:freeseries.${key}`, name, role });
  const real = (key: string, name: string) => ({ id: `pw:${key}`, name });
  const VIRT_MAIN = [ours("main", "FreeSeries", "main")];
  const VIRT_EXTRA = [ours("media", "FreeSeries Media", "media"), ours("chat", "FreeSeries Chat", "chat"), ours("media.b", "FreeSeries Media B", "media"), real("fxsound.legacy", "FreeSeries Voice (FxSound)"), real("freeseries.lookalike", "FreeSeries (FxSound Audio Enhancer)")];
  const CABLES = [ours("mic", "FreeSeries Mic", "mic"), ours("mic.feed", "FreeSeries Mic Feed", "micFeed"), real("vb.cable", "CABLE Input (VB-Audio Virtual Cable)")];
  const REAL = [real("alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo", "Arctis Nova Pro Wireless Analog Stereo"), real("alsa_output.pci-0000_00_1f.3.analog-stereo", "Built-in Audio Analog Stereo"), real("alsa_output.pci-0000_01_00.1.hdmi-stereo", "HDMI / DisplayPort 2 Output"), real("bluez_output.AA_BB_CC_DD_EE_FF.1", "WH-1000XM4"), real("alsa_output.usb-Generic_USB_Audio-00.analog-stereo", "USB Audio (2- Generic)")];
  const MICS = [real("alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.mono-fallback", "Arctis Nova Pro Wireless Mono"), real("alsa_input.pci-0000_00_1f.3.analog-stereo", "Built-in Audio Analog Stereo"), real("alsa_input.usb-Generic_USB_Audio-00.analog-stereo", "USB Audio (2- Generic)"), ours("mic", "FreeSeries Mic", "mic"), ours("mic.feed", "FreeSeries Mic Feed", "micFeed")];
  const device = (n: any) => ({ ...n, channels: r.pick([2, 2, 8]), sampleRate: r.pick([48000, 44100]) });
  const variant = (name: string) => {
    const m = name.match(/\((\d+)- /);
    return m ? name.replace(/\(\d+- /, `(${Number(m[1]) + 1}- `) : `${name} (${r.int(2, 9)}- x)`;
  };
  const id = () => `pw:gone.${r.hex(6)}`;
  return { VIRT_MAIN, VIRT_EXTRA, CABLES, REAL, MICS, device, variant, id, gone: () => device({ id: id(), name: "Gone (2- X)" }) };
}

/** One random App state (pre-work policy-eq-plan's scenario, over the given device pools). */
function planScenario(r: Rng, G: ReturnType<typeof planGen>, W: Pools, isReal: (d: any) => boolean) {
  const devices = r.shuffle([...(r.bool(0.85) ? [r.pick(W.VIRT_MAIN)] : []), ...r.subset(W.VIRT_EXTRA, 0.2), ...r.subset(W.CABLES, 0.3), ...r.subset(W.REAL, 0.35)]).map((n) => W.device(n));
  const real = devices.filter(isReal);
  const gone = () => W.gone();
  const outputs = Array.from({ length: r.int(0, 4) }, () => {
    const base: any = r.pick([
      () => (real.length ? { id: r.pick(real).id, name: "" } : { id: W.id(), name: "Gone (2- X)" }),
      () => { const d = r.pick(real.length ? real : [gone()]); return { id: d.id, name: d.name }; },
      () => { const d = r.pick(real.length ? real : [gone()]); return { id: d.id, name: d.name }; },
      () => { const d = r.pick(real.length ? real : [gone()]); return { id: W.id(), name: W.variant(d.name) }; },
      () => ({ id: W.id(), name: nameOf(r.pick(W.REAL)) }),
    ])();
    if (base.name === "" && real.length) base.name = real.find((d: any) => d.id === base.id).name;
    const o = { ...base };
    if (r.bool(0.6)) o.correction = r.bool(0.2) ? null : G.named();
    if (r.bool(0.7)) o.presets = Object.fromEntries(r.shuffle(r.subset(["main", "media", "chat", "game_2", "2", "voice"], 0.5)).map((k) => [k, r.pick(["Flat", ...G.BASE_NAMES])]));
    return o;
  });
  const ids = outputs.map((o) => o.id);
  const chosenOutput = r.pick([null, null, ...(ids.length ? [r.pick(ids), r.pick(ids)] : []), W.id()]);
  const status = r.pick([
    () => ({ state: "stopped" }),
    () => ({ state: "running", output: ids.length ? r.pick(ids) : W.id() }),
    () => ({ state: "running", output: ids.length ? r.pick(ids) : W.id() }),
    () => ({ state: "running", output: r.pick([...devices.map((d: any) => d.id), "", W.id()]) }),
    () => ({ state: "reconnecting", error: "Device lost" }),
  ])();
  const chKeys = ["main", "media", "chat", "game_2", "voice", "2", ...devices.map((d: any) => d.id).slice(0, 1)];
  const mixer = Object.fromEntries(r.subset(chKeys, 0.6).map((k) => [k, G.channel()]));
  const library = Array.from({ length: r.int(0, 5) }, () => G.named());
  const comparison = r.bool(0.4) ? { channel: r.pick([...chKeys, "nonexistent"]), presets: [G.named(), G.named()], playing: r.pick([0, 1]), revealed: r.bool() } : null;
  const mics = r.subset(W.MICS, 0.5).map((n) => W.device(n));
  const micDevice = r.pick([null, "", ...(mics.length ? [r.pick(mics).id, r.pick(mics).id] : []), W.id()]);
  const listed = mics.find((d: any) => d.id === micDevice);
  const mic: any = { device: micDevice, on: r.bool(0.6), strength: r.pick([1, 0, 0.5]), volumeDb: r.pick([0, -6, 12]), eq: G.preset(3), monitor: r.bool() };
  const nameChoice = r.f();
  if (nameChoice < 0.35 && listed) mic.deviceName = listed.name;
  else if (nameChoice < 0.7) mic.deviceName = W.variant(nameOf(r.pick(W.MICS)));
  else if (nameChoice < 0.8) mic.deviceName = nameOf(r.pick(W.MICS));
  const micStatus = { running: r.bool(), error: r.pick([null, null, "", "Mic failed"]) };
  const view = r.bool(0.85) ? "channel" : r.pick(["mixer", "devices", "mic"]);
  const editingKey = comparison && r.bool(0.9) ? comparison.channel : r.pick(chKeys);
  const input = {
    devices, source: r.pick([null, null, null, W.id(), ...devices.map((d: any) => d.id).slice(0, 2)]), outputs, running: r.bool(0.8), autoSwitch: r.bool(0.8), chosenOutput,
    mic, micStatus, mics, mixer, balance: r.pick([0, 0, 1, -1, 0.5, -0.5, r.range(-1, 1)]), editingKey, view, comparison, bypass: r.bool(0.2), loud: r.bool(), library, status,
  };
  const followed = r.pick([undefined, undefined, (status as any).output, W.id()]);
  return { input: rt(input), followed: rt(followed) };
}
const nameOf = (n: any): string => (typeof n === "string" ? n : n.name);

// =================================================================================================
// settings/: numbers, settings load/migrate, tray, hotkeys, APO text, AutoEq (pre-work policy-settings-tray)
// =================================================================================================

function settingsFixtures() {
  const write = (name: string, value: unknown) => put(`settings/${name}`, JSON.stringify(value, null, 1) + "\n", caseCount(value));
  let mem = new Map<string, string>();
  g.localStorage = { getItem: (k: string) => (mem.has(k) ? mem.get(k) : null), setItem: (k: string, v: unknown) => mem.set(k, String(v)) };
  const { localSettings, migrate, FLAT } = store;
  const mulberry = (seed: number) => rng(seed).f;
  const rnd = mulberry(SEED);
  const pick = <T>(a: readonly T[]): T => a[Math.floor(rnd() * a.length)];

  // numbers
  const edge = [0, -0, 1, -1, 0.1, 0.2, 0.1 + 0.2, 0.5, 1.5, 2.5, -2.5, 0.25, 0.35, 2.675, 1.005, 1e21, 1e-7, 1.5e-7, 123456789012345680000, 1e20, 999999999999999900000, 1e300, 5e-324, Number.MAX_VALUE, 1.7976931348623157e308, 100, 1e6, 0.000001, 0.0000001, 4.35, -0.04, -0.05, 0.05, 0.045, 105.5, 2500, 31, 16000, 1.41, 0.71, -4.7, -6.1, 0.30000000000000004, NaN, Infinity, -Infinity, 9007199254740993, 4.5, -4.5, 0.5, -0.5, 1e-6, 12345.6789, 0.999, 0.9999999, 123e-20];
  const numberCases: number[] = [...edge];
  for (let i = 0; i < N(6000); i++) {
    // random bit patterns over the whole exponent range
    u64[0] = (BigInt(Math.floor(rnd() * 2 ** 32)) << 32n) | BigInt(Math.floor(rnd() * 2 ** 32));
    numberCases.push(f64[0]);
  }
  for (let i = 0; i < N(6000); i++) numberCases.push(Math.round((rnd() * 40 - 20) * 10 ** Math.floor(rnd() * 4)) / 10 ** Math.floor(rnd() * 4)); // typical dB/Hz/Q values
  for (let i = 0; i < N(3000); i++) numberCases.push((Math.floor(rnd() * 4000) - 2000) / 20); // many exact ties for toFixed(1)
  for (let i = 0; i < N(3000); i++) numberCases.push((Math.floor(rnd() * 40000) - 20000) / 200); // ties for toFixed(2)
  // Exact halfway cases of Number::toString (two shortest digit strings equally close: JS takes the even one).
  // Found with exact BigInt arithmetic; their own generator, so the fixtures after this one keep their values.
  {
    const r2 = mulberry(424242);
    let found = 0;
    while (found < N(300)) {
      // the generator gives 32 bits per draw: two draws fill the 52-bit mantissa down to its last bit
      const m = 2 ** 52 + Math.floor(r2() * 2 ** 26) * 2 ** 26 + Math.floor(r2() * 2 ** 26);
      const j = 1 + Math.floor(r2() * 3);
      const x = ((r2() < 0.5 ? -1 : 1) * m) / 2 ** j;
      const exact = (BigInt(m) * 5n ** BigInt(j)).toString().replace(/0+$/, ""); // significant digits of |x|
      const shortest = String(Math.abs(x)).replace(".", "").replace(/^0+/, "").replace(/0+$/, "");
      if (exact.length === shortest.length + 1 && exact.endsWith("5")) {
        numberCases.push(x);
        found++;
      }
    }
  }
  const fixed = (x: number, d: number) => (Number.isFinite(x) && Math.abs(x) < 1e21 ? x.toFixed(d) : null);
  write("numbers.json", numberCases.map((x) => ({ bits: hex(x), str: String(x), fixed0: fixed(x, 0), fixed1: fixed(x, 1), fixed2: fixed(x, 2), round: Math.round(x) === 0 && Object.is(Math.round(x), -0) ? "0" : String(Math.round(x)) })));

  write("builtin.json", { json: JSON.stringify(BUILTIN) });

  // settings: what localSettings().load() makes of what is stored, and what save() writes back
  const named = (name: string, preampDb: number, bands: any[]) => ({ name, preset: { preampDb, bands } });
  const pk = (fc: number, gainDb: number, q = 1.41) => ({ kind: "peak", fc, gainDb, q });
  const full = {
    source: "wasapi:{0.0.1.00000000}.{abc}",
    outputs: [
      { id: "pw:alsa_output.usb-SteelSeries_Arctis_Nova_Pro", name: "Headphones (8- Arctis Nova Pro Wireless)", correction: named("Sennheiser HD 650", -6.2, [pk(105, 6.5, 0.7), pk(2500, -2.5)]), presets: { main: "Footsteps", chat: "Voice clarity" }, earTest: { date: "2026-12-01T10:00:00.000Z", correction: "Sennheiser HD 650", points: [{ hz: 63, deviationDb: -1.5, limited: false }, { hz: 125, deviationDb: 0.30000000000000004, limited: true }] } },
      { id: "pw:alsa_output.pci-0000_00_1f.3.analog-stereo", name: "Speakers", correction: null },
      { id: "pw:bluez_output.AA", name: "Plain" },
    ],
    running: true, autoSwitch: false, chosen: "pw:bluez_output.AA", hotkeys: false,
    channels: { main: { volume: 0.8, muted: false, presetName: "Footsteps (edited)", preset: { preampDb: -4.7, bands: [pk(250, -2, 1)] } }, media: { volume: 1, muted: true, presetName: "Flat", preset: FLAT }, chat: { volume: 0.55, muted: false, presetName: "Voice clarity", preset: BUILTIN[2].preset } },
    balance: -0.25, bypass: true, loud: true,
    library: [named("My curve", -3, [pk(1000, 3, 1)]), named("Footsteps (before switching output)", -4.7, [])],
    assignments: { Discord: "chat", spotify: "media", firefox: "media", "10": "chat" },
    dial: false, display: false, screen: { mode: "ours", shift: false, idleMinutes: 0 },
    headsetSettings: { "arctis-nova-pro:sidetone": 2, "arctis-nova-pro:brightness": 5 },
    agent: true, agentToken: "tok_0123456789abcdef", mic: { device: "pw:alsa_input.usb-X", on: true, strength: 0.65, volumeDb: -3.5, eq: { preampDb: -1, bands: [pk(120, -3, 0.9)] }, monitor: true, deviceName: "Microphone (8- Arctis Nova Pro Wireless)" },
  };
  const strs = (o: unknown) => JSON.stringify(o);
  const cases: [string, string | null][] = [
    ["absent", null],
    ["empty-object", "{}"],
    ["invalid-json", "{nope"],
    ["empty-string", ""],
    ["json-null", "null"],
    ["json-number", "5"],
    ["json-string", "\"x\""],
    ["full", strs(full)],
    ["numbers-js-format", strs({ ...full, balance: 1e-7, bypass: false }).replace('"balance":1e-7', '"balance":1E-7').replace('"volume":0.8', '"volume":8e-1')],
    ["numbers-ints-as-floats", '{"balance":0.0,"mic":{"strength":1.0,"volumeDb":-0.0,"eq":{"preampDb":-6.20,"bands":[{"kind":"peak","fc":1000.0,"gainDb":3.0,"q":1.0}]}}}'],
    ["legacy-0.1-route-full", strs({ route: { to: "wasapi:{out}" }, presetName: "Bass boost", preset: BUILTIN[1].preset, bypass: true, library: [named("Mine", -1, [pk(100, 1)])] })],
    ["legacy-0.1-route-flat", strs({ route: { to: "wasapi:{out}" } })],
    ["legacy-0.1-route-name-only", strs({ route: { to: "x" }, presetName: "PSense Game" })],
    ["legacy-0.1-route-with-outputs", strs({ route: { to: "x" }, outputs: [{ id: "a", name: "A" }], bypass: true })],
    ["legacy-0.2-output-presets", strs({ outputs: [{ id: "a", name: "A", presetName: "Late night", preset: BUILTIN[3].preset, correction: null }, { id: "b", name: "B", presetName: "Mine", preset: { preampDb: -2, bands: [pk(500, 2)] } }], channels: { main: { volume: 0.5, muted: true }, chat: { presetName: "Voice clarity" }, media: { presetName: "Nonexistent" } }, library: [named("Mine", -2, [pk(500, 2)])] })],
    ["legacy-0.2-output-presets-no-channels", strs({ outputs: [{ id: "a", name: "A", presetName: "Bass boost", preset: BUILTIN[1].preset }] })],
    ["legacy-0.2-output-presets-noname", strs({ outputs: [{ id: "a", name: "A", preset: BUILTIN[1].preset }] })],
    ["legacy-0.2-channel-without-preset-only", strs({ outputs: [{ id: "a", name: "A" }], channels: { main: { volume: 0.9, muted: false, presetName: "PSense Media" }, game: { volume: 0.4 } } })],
    ["legacy-0.2-channel-with-preset-keeps", strs({ outputs: [{ id: "a", name: "A", presetName: "Bass boost", preset: BUILTIN[1].preset }], channels: { main: { volume: 0.9, muted: false, presetName: "Custom", preset: { preampDb: -1, bands: [] } } } })],
    ["legacy-0.2-library-shadows-builtin", strs({ outputs: [{ id: "a", name: "A", preset: FLAT }], channels: { main: { presetName: "Footsteps" } }, library: [named("Footsteps", -1, [pk(1, 1)])] })],
    ["legacy-0.3-mic-suppress-true", strs({ mic: { device: "d", on: true, suppress: true, volumeDb: 2, eq: FLAT, monitor: false } })],
    ["legacy-0.3-mic-suppress-false", strs({ mic: { device: "d", on: true, suppress: false } })],
    ["legacy-0.3-mic-suppress-and-strength", strs({ mic: { suppress: false, strength: 0.4 } })],
    ["mic-null", '{"mic":null,"balance":0.5}'],
    ["partial-mic", '{"mic":{"on":true}}'],
    ["partial-screen-is-not-merged-in-ts", '{"screen":{"mode":"off"}}'],
    ["unknown-top-level-keys", '{"zeta":{"a":[1,2,{"b":null}]},"alpha":"x","balance":0.5}'],
    ["unknown-keys-in-nested", strs({ outputs: [{ id: "a", name: "A", future: { x: 1 } }], channels: { main: { volume: 1, muted: false, presetName: "Flat", preset: FLAT, future: 7 } } })],
    ["agent-token-only", '{"agent":true,"agentToken":"abc"}'],
    ["chosen-null-explicit", '{"chosen":null,"source":null}'],
    ["channel-key-order", strs({ channels: { chat: { volume: 1, muted: false, presetName: "Flat", preset: FLAT }, "2": { volume: 1, muted: false, presetName: "Flat", preset: FLAT }, main: { volume: 1, muted: false, presetName: "Flat", preset: FLAT } } })],
    ["unicode-strings", strs({ assignments: { "Café ♪": "main", "日本語": "chat", "q\"uote\\": "media" }, agentToken: "tab\there\u0001\u007f\u2028" })],
    ["duplicate-keys", '{"balance":0.1,"balance":0.9}'],
  ];
  const settingsOut = [];
  for (const [name, stored] of cases) {
    mem = new Map();
    if (stored !== null) mem.set("freeseries", stored);
    const loaded = localSettings().load();
    const loadedJson = JSON.stringify(loaded);
    const s2 = localSettings();
    mem.set("freeseries", loadedJson);
    const again = JSON.stringify(s2.load());
    s2.save(loaded); // what the UI's save() writes for the loaded value
    settingsOut.push({ name, stored, loaded: loadedJson, idempotent: again === loadedJson, written: mem.get("freeseries") });
  }
  write("settings.json", settingsOut);

  // Random valid settings in the shapes App.tsx writes, through the real load(): float parsing,
  // escapes, Record key order.
  {
    const r = mulberry(31337);
    const int = (a: number, b: number) => a + Math.floor(r() * (b - a + 1));
    const one = <T>(a: readonly T[]): T => a[Math.floor(r() * a.length)];
    const chars = ["a", "Z", "0", "7", " ", "-", "(", ")", ":", "\"", "\\", "\n", "\t", "\u0001", "\u007f", "é", "日", "♪", "\u2028", "😀", "{", "}"];
    const str = () => Array.from({ length: int(0, 8) }, () => one(chars)).join("");
    const key = () => one([str, () => String(int(0, 30)), () => one(["main", "chat", "media", "game", "01", "4294967295", "4294967294", "-1", "1.5"])])();
    const num = () => one([() => r(), () => Math.round((r() * 40 - 20) * 10) / 10, () => (2 ** 50 + int(0, 2 ** 26) * 2 ** 24 + int(0, 2 ** 24)) / 4, () => r() * 1e-8, () => r() * 1e22, () => int(-5, 5), () => -0])();
    const band = () => ({ kind: one(["peak", "lowShelf", "highShelf"]), fc: num(), gainDb: num(), q: num() });
    const preset = () => ({ preampDb: num(), bands: Array.from({ length: int(0, 4) }, band) });
    const np = () => ({ name: str(), preset: preset() });
    const rec = (v: () => unknown) => {
      const o: Record<string, unknown> = {};
      for (let i = int(0, 5); i > 0; i--) o[key()] = v();
      return o;
    };
    const output = () => {
      const o: any = { id: str(), name: str() };
      if (r() < 0.6) o.correction = r() < 0.3 ? null : np();
      if (r() < 0.5) o.presets = rec(str);
      if (r() < 0.3) o.earTest = { date: str(), correction: r() < 0.5 ? null : str(), points: Array.from({ length: int(0, 3) }, () => ({ hz: num(), deviationDb: num(), limited: r() < 0.5 })) };
      return o;
    };
    const chan = () => ({ volume: num(), muted: r() < 0.5, presetName: str(), preset: preset() });
    const micS = () => {
      const m: any = { device: r() < 0.3 ? null : str(), on: r() < 0.5, strength: num(), volumeDb: num(), eq: preset(), monitor: r() < 0.5 };
      if (r() < 0.5) m.deviceName = str();
      return m;
    };
    const randomOut = [];
    for (let i = 0; i < N(200); i++) {
      const v: any = { source: r() < 0.7 ? null : str(), outputs: Array.from({ length: int(0, 3) }, output), running: r() < 0.5, autoSwitch: r() < 0.5, chosen: r() < 0.5 ? null : str(), hotkeys: r() < 0.5, channels: rec(chan), balance: num(), bypass: r() < 0.5, loud: r() < 0.5, library: Array.from({ length: int(0, 3) }, np), assignments: rec(str), dial: r() < 0.5, display: r() < 0.5, screen: { mode: one(["stock", "ours", "off"]), shift: r() < 0.5, idleMinutes: num() }, headsetSettings: rec(num), agent: r() < 0.5, agentToken: str(), mic: micS() };
      if (r() < 0.2) v["zz" + str()] = rec(num); // an unknown top-level key (not integer-like)
      const text = JSON.stringify(v);
      mem = new Map([["freeseries", text]]);
      randomOut.push({ stored: text, loaded: JSON.stringify(localSettings().load()) });
    }
    write("settings-random.json", randomOut);
  }

  // migrate() directly, with objects (for the Value -> Value port)
  const migrateIn = cases.filter(([, s]) => s && s.startsWith("{") && !s.startsWith("{nope")).map(([name, s]) => ({ name, input: s as string }));
  write("migrate.json", migrateIn.map(({ name, input }) => ({ name, input, output: JSON.stringify(migrate(JSON.parse(input))) })));

  // shortName (devices.ts), used by the tray
  const names = ["Headphones (8- Arctis Nova Pro Wireless)", "Speakers (Realtek(R) Audio)", "Plain", "Arctis (7- X) (Y)", "pw:thing (z)", "()", "A (12- )", "Line (3-)", "Multi\nline (x)", "Name (a\nb)"];
  write("shortname.json", names.map((n) => ({ name: n, short: dev.shortName(n) })));

  // tray.ts
  const states: any[] = [];
  const outs = [{ id: "pw:a", name: "Arctis Nova Pro Wireless" }, { id: "wasapi:{x}:{y}", name: "Speakers" }, { id: "a:b:c", name: "Colon" }];
  for (const outputs of [[], outs.slice(0, 1), outs]) for (const sounds of [[], ["Flat", "Footsteps", "My (edited)"], BUILTIN.map((b) => b.name)]) for (const sound of ["Flat", "Footsteps", "Footsteps (edited)", "Footsteps (edited) (edited)", "Odd (edited) x", " (edited)", ""]) for (const bypass of [false, true]) for (const running of [false, true]) for (const micOn of [null, false, true]) for (const listening of [undefined, "pw:a", "a:b:c", "nothing"]) {
    if (rnd() > 0.06) continue;
    const s: any = { outputs, sounds, sound, bypass, running, micOn };
    if (listening !== undefined) s.listening = listening;
    states.push({ state: s, menu: JSON.stringify(tray.trayMenu(s)) });
  }
  const odd: any = { outputs: [{ id: "x", name: "Quote \" back\\ nl\n tab\t ctl\u0001 del\u007f é 日本 \u2028 😀" }], sounds: ["S\u0002"], sound: "S", bypass: false, running: true, micOn: null, listening: "x" };
  states.push({ state: odd, menu: JSON.stringify(tray.trayMenu(odd)) });
  write("tray-menu.json", states);
  const ids = ["bypass", "mic", "running", "output:pw:a", "output:wasapi:{x}:{y}", "sound:Footsteps", "sound:", "output:", "output", "", ":", ":x", "a:b:c:d", "sound:Foo (edited)", "sound:日本:語"];
  write("tray-pick.json", ids.map((id) => ({ id, pick: tray.trayPick(id) })));

  // Hotkeys and tray clicks: what App's onHotkey and onTray do, through the same policy.ts calls.
  // `hasChannel`: there is a channel being edited (applyPreset needs one).
  const hotkey = (action: string, st: any) => {
    if (action === "bypass") return { bypass: !st.bypass };
    if (!st.hasChannel) return {};
    const next = P.stepSound(st.sounds, st.sound, action);
    return { channel: P.withPreset(st.sound, next.preset, next.name) };
  };
  const trayClick = (id: string, st: any) => {
    const [kind, value] = tray.trayPick(id);
    if (kind === "output") return { chosen: value };
    if (kind === "sound") {
      const found = P.findSound(st.sounds, value);
      return found && st.hasChannel ? { channel: P.withPreset(st.sound, found.preset, found.name) } : {};
    }
    if (kind === "bypass") return { bypass: !st.bypass };
    if (kind === "mic") return { micOn: !st.mic };
    if (kind === "running") return { running: !st.running };
    return {};
  };
  const lib = [named("Mine", -2, [pk(500, 2)]), named("Empty", 0, []), named("Pre only", -3, [])];
  const dups = [named("Footsteps", -1, [pk(1, 1)]), named("Mine", -2, [pk(500, 2)]), named("Mine", -9, [pk(9, 9)]), named("Flat", -1, [])];
  const soundSets = [BUILTIN, [...BUILTIN, ...lib], [...BUILTIN, ...dups]];
  const libs = [[], lib, dups];
  const chans = [
    { volume: 1, muted: false, presetName: "Flat", preset: FLAT },
    { volume: 0.5, muted: true, presetName: "Footsteps", preset: BUILTIN[0].preset },
    { volume: 1, muted: false, presetName: "Footsteps (edited)", preset: { preampDb: -1, bands: [pk(100, 1)] } },
    { volume: 1, muted: false, presetName: "Gone", preset: FLAT },
    { volume: 1, muted: false, presetName: "Mine (edited) (edited)", preset: lib[0].preset },
    { volume: 1, muted: false, presetName: "PSense Media", preset: BUILTIN[5].preset },
    { volume: 1, muted: false, presetName: "Empty", preset: lib[1].preset },
    { volume: 1, muted: false, presetName: "Mine", preset: dups[2].preset },
  ];
  const hk = [];
  const tc = [];
  for (let si = 0; si < soundSets.length; si++) for (const sound of chans) for (const bypass of [false, true]) for (const hasChannel of [false, true]) for (const action of ["previous-sound", "next-sound", "bypass"]) {
    hk.push({ set: si, action, bypass, hasChannel, sound, effect: hotkey(action, { bypass, hasChannel, sound, sounds: soundSets[si] }) });
  }
  for (let si = 0; si < soundSets.length; si++) for (const sound of chans.slice(0, 4)) for (const id of ["output:pw:a", "output:", "sound:Footsteps", "sound:Mine", "sound:Empty", "sound:Pre only", "sound:Nope", "sound:A", "bypass", "mic", "running", "bogus", "x:y"]) for (const flag of [false, true]) for (const hasChannel of [true, false]) {
    tc.push({ set: si, id, flag, hasChannel, sound, effect: trayClick(id, { bypass: flag, running: flag, mic: flag, hasChannel, sound, sounds: soundSets[si] }) });
  }
  write("hotkeys.json", { libraries: libs, cases: hk });
  write("tray-click.json", { libraries: libs, cases: tc });

  // Equalizer APO text (eqmath.ts formatPreset)
  const presets: any[] = [{ preampDb: 0, bands: [] }, { preampDb: -4.7, bands: [] }, ...BUILTIN.map((b) => b.preset), { preampDb: -0.04, bands: [{ kind: "peak", fc: 105.5, gainDb: -0.05, q: 0.705 }, { kind: "lowShelf", fc: 31.4999, gainDb: 0.25, q: 0.355 }, { kind: "highShelf", fc: 0.5, gainDb: 2.675, q: 1.005 }] }];
  for (let i = 0; i < N(400); i++) presets.push({ preampDb: Math.round((rnd() * 20 - 14) * 10) / 10, bands: Array.from({ length: Math.floor(rnd() * 12) }, () => ({ kind: pick(["peak", "lowShelf", "highShelf"]), fc: pick([Math.round(rnd() * 20000), Math.round(rnd() * 20000) + 0.5, 20 + rnd() * 20000]), gainDb: pick([Math.round((rnd() * 24 - 12) * 10) / 10, (Math.floor(rnd() * 480) - 240) / 20, rnd() * 24 - 12]), q: pick([0.71, 1.41, Math.round(rnd() * 500) / 100, Math.floor(rnd() * 800) / 200, rnd() * 5]) })) });
  write("apo-format.json", presets.map((p) => ({ preset: p, text: eq.formatPreset(p) })));

  // AutoEq: api.ts parseAutoEqIndex, policy.ts matchHeadphones, githubAutoEq's URLs. The index is
  // made up here (the real INDEX.md is third-party data; the pre-work checked against it).
  const idx = autoEqIndex(mulberry(4711), N(2000));
  write("autoeq-index.json", { text: idx, entriesJson: JSON.stringify(api.parseAutoEqIndex(idx)) });
  const sampleLines = [
    "# Index", "", "- [1Custom SA02](./crinacle/711%20in-ear/1Custom%20SA02) by crinacle on 711",
    "- [Sennheiser HD 650 (2020)](./oratory1990/over-ear/Sennheiser%20HD%20650%20(2020)) by oratory1990 on GRAS 43AG-7",
    "- [Foo](./a/b) by x", "- [Foo](./a/b)  by   x y  ", "- [Foo ](./a/b)by x", "- [A]( ./a) by x", "- [A](./a b) by x", "- [A](./) by x", "- [](./a) by x",
    "- [A [B]](./a/[B]) by me", "- [A](./a](./b) by me", "- [A](./a) by x) by y", "- [A](./a)) by x", "-  [A](./a) by x", " - [A](./a) by x", "- [A](./a) by", "- [A](./a) by ", "- [日本 ♪](./源/列) by 源 on X\r", "- [CR](./a/b) by y\r\n- [after](./a/c) by z", "- [Trailing space](./a/b) by x \t",
    "- [Dup](./x/Dup) by a", "- [Dup](./y/Dup) by b", "- [Parens (x)](./p/Parens%20(x)) by q", "- [By](./p) by by by",
  ];
  const tricky = sampleLines.join("\n") + "\n";
  const lineSets = [tricky, tricky.replace(/\n/g, "\r\n"), "", "\n\n", "- [A](./a) by x", "- [A](./a) by x\n", idx.split("\n").slice(0, 40).join("\n")];
  // entriesPerLine: the same function on each line alone. JS's \s+ may cross a line break ("by" at a
  // line end takes the next line as the source); a streaming reader does not.
  const perLine = (t: string) => t.split(/[\n\r\u2028\u2029]/).flatMap((l) => api.parseAutoEqIndex(l));
  write("autoeq-parse.json", lineSets.map((t) => ({ text: t, entries: JSON.stringify(api.parseAutoEqIndex(t)), entriesPerLine: JSON.stringify(perLine(t)) })));
  const index = api.parseAutoEqIndex(idx);
  const queries = ["", " ", "arctis", "Arctis Nova Pro", "nova  pro\tarctis", "  HD 650 ", "airpods pro", "AIRPODS", "sennheiser hd", "zzzzzz", "i", "KÖRBER", "ß", "\u00a0hd\u00a0650", "\ufeffhd", "hd\u2003650", "(2020)", "iem", "ÀÉ", "İ", "ǅ", "Σ", "ΑΣ"];
  write("autoeq-search.json", queries.map((q) => ({ query: q, limit20: P.matchHeadphones(index, q, 20), limit40: P.matchHeadphones(index, q, 40), small: P.matchHeadphones(api.parseAutoEqIndex(tricky), q, 20) })));
  delete g.localStorage;
}

/** A made-up AutoEq INDEX.md: `- [Name](./source/form/Name%20escaped) by source on rig` lines, with the odd ones a real index has. */
function autoEqIndex(r: () => number, n: number) {
  const one = <T>(a: readonly T[]): T => a[Math.floor(r() * a.length)];
  const brands = ["Sennheiser", "SteelSeries", "Sony", "Apple", "Beyerdynamic", "AKG", "HiFiMAN", "Audio-Technica", "Moondrop", "KZ", "Körber", "Ω Acoustics", "Dan Clark Audio", "1MORE", "Final", "Shure"];
  const models = ["HD 600", "HD 650", "HD 6XX", "Arctis Nova Pro Wireless", "Arctis Nova 7", "Arctis 7+", "WH-1000XM4", "WF-1000XM5", "AirPods Pro", "AirPods Pro 2", "DT 770 PRO 80 Ohm", "DT 990 PRO", "K371", "Sundara", "ATH-M50x", "Aria", "Blessing 2", "ZSN Pro X", "E3000", "SE215", "Stealth", "Ether 2"];
  const extras = ["", "", "", " (2020)", " (sample 2)", " (ANC on)", " [bass]", " ß", " İ", " Σ"];
  const sources = [["oratory1990", "over-ear", "GRAS 43AG-7"], ["crinacle", "in-ear", "711"], ["Rtings", "over-ear", "HMS II.3"], ["Innerfidelity", "on-ear", ""], ["Headphone.com Legacy", "earbud", ""]];
  const lines = ["# Index", "", "This is a list of all headphones with results.", ""];
  for (let i = 0; i < n; i++) {
    const name = `${one(brands)} ${one(models)}${one(extras)}`;
    const [source, form, rig] = one(sources);
    lines.push(`- [${name}](./${encodeURIComponent(source)}/${form}/${encodeURIComponent(name)}) by ${source}${rig ? ` on ${rig}` : ""}`);
  }
  return lines.join("\n") + "\n";
}

/** The URLs githubAutoEq fetches (api.ts), with a recording fetch. */
async function autoEqUrls() {
  const urls: string[] = [];
  const fetch = g.fetch;
  g.fetch = async (u: unknown) => (urls.push(String(u)), { ok: true, status: 200, text: async () => "# idx\n" });
  try {
    const source = api.githubAutoEq();
    await source.index();
    const urlCases = [{ name: "Sennheiser HD 650", path: "oratory1990/over-ear", source: "x" }, { name: "Foo (2020) [x]!~*'", path: "a/b", source: "x" }, { name: "日本 Ω #1 ?q 100% a&b=c+d/e", path: "p%20q/r", source: "x" }, { name: "Sp ace", path: "crinacle/711%20in-ear", source: "s" }, { name: "A\"B<C>D`E{F}|G^H\\I", path: "z", source: "s" }, { name: "😀", path: "e", source: "s" }];
    for (const e of urlCases) await source.fetchPreset(e);
    put("settings/autoeq-urls.json", JSON.stringify({ index: urls[0], presets: urlCases.map((e, i) => ({ entry: e, url: urls[i + 1] })) }, null, 1) + "\n");
  } finally {
    g.fetch = fetch;
  }
}

// =================================================================================================
// agent/: the MCP endpoint (agent.ts) against a fake host (pre-work mcp-agent)
// =================================================================================================

const peakB = (fc: number, gainDb: number, q = 1.41) => ({ kind: "peak", fc, gainDb, q });
const lowB = (fc: number, gainDb: number, q = 0.71) => ({ kind: "lowShelf", fc, gainDb, q });
const highB = (fc: number, gainDb: number, q = 0.71) => ({ kind: "highShelf", fc, gainDb, q });
const presetOf = (preampDb: number, bands: unknown[]) => ({ preampDb, bands });

/** The fake hosts' data. Key order is the order JS writes them in; the Rust fake host rebuilds the same host from scenarios.json. */
function agentScenarios() {
  const library = {
    Footsteps: presetOf(-3.5, [peakB(3000, 3.5), lowB(105, -2)]),
    Music: presetOf(-2, [lowB(80, 2), highB(9000, 1.5, 0.71), peakB(300, -1.25, 0.9)]),
    "Footsteps (before agent)": presetOf(-1, [peakB(2500, 1)]),
    "Bass ∞ ünïcode": presetOf(-6.1, [lowB(60, 6.1, 0.5)]),
    Odd: presetOf(0.3, [peakB(19999.5, 0.05, 9.99), peakB(20, -18, 0.1)]),
  };
  const correction = presetOf(-6.4, [lowB(105, 6.2, 0.7), peakB(1980, -3.1, 1.9), peakB(5600, 4.4, 3.2), highB(10000, -2.6, 0.7)]);
  const full: any = {
    state: {
      running: true,
      bypass: false,
      channels: [
        { key: "main", label: "Game", presetName: "Footsteps (edited)", preset: presetOf(-3.5, [peakB(3000, 3.5), lowB(105, -2)]), volume: 0.8, muted: false },
        { key: "media", label: "Media", presetName: "Music", preset: library.Music, volume: 0.5, muted: false },
        { key: "chat", label: "Chat", presetName: "Flat", preset: presetOf(0, []), volume: 0, muted: false },
      ],
      output: {
        name: "Arctis Nova Pro Wireless",
        correction: { name: "SteelSeries Arctis Nova Pro Wireless", preset: correction },
        spatial: false,
        presets: { media: "Footsteps", main: "Music", "10": "Odd", "2": "Flat" },
        earTest: { date: "2026-12-18T21:04:00.000Z", correction: "SteelSeries Arctis Nova Pro Wireless", points: [{ hz: 63, deviationDb: 4.5, limited: false }, { hz: 1000, deviationDb: 0, limited: false }, { hz: 8000, deviationDb: -12.25, limited: true }] },
      },
      device: { name: "FreeSeries", spatial: null },
      headset: { model: "Arctis Nova Pro Wireless", settings: { "Noise cancelling": "On", Sidetone: "Low", "3": "x" } },
      presets: Object.keys(library),
      comparison: null,
    },
    library,
    mic: { cable: true, on: true, running: true, error: null, device: "Arctis Nova Pro Wireless", devices: ["Arctis Nova Pro Wireless", "C920 \"Webcam\"\n"], strength: 0.8, eq: presetOf(-2.2, [lowB(80, -6, 0.71), peakB(3000, 2.2, 1)]) },
    spectrum: "music",
    micSpectrum: "voice",
    autoeq: ["SteelSeries Arctis Nova Pro Wireless", "SteelSeries Arctis Nova 7", "Sennheiser HD 600", "Sennheiser HD 650", "Beyerdynamic DT 770 PRO 80 Ohm", "Ünïcode Phones Ω"],
    comparison: null,
    fail: [],
  };
  const stopped = { ...full, state: { ...full.state, running: false, bypass: false, output: null, device: null, headset: null, channels: [full.state.channels[0]], comparison: null }, mic: { cable: true, on: false, running: false, error: null, device: null, devices: [], strength: 0, eq: presetOf(0, []) }, spectrum: "silent", micSpectrum: "silent" };
  const comparing = {
    ...full,
    state: { ...full.state, bypass: true, output: { ...full.state.output, correction: null, spatial: true, presets: {}, earTest: null }, device: { name: "FreeSeries", spatial: true }, comparison: { channel: "media", playing: 2, revealed: false } },
    mic: { ...full.mic, running: false, error: "the microphone was unplugged" },
    comparison: { one: "Music", two: "Footsteps" },
  };
  const nocable = { ...full, state: { ...full.state, output: { ...full.state.output, correction: null, spatial: null, earTest: null }, device: null }, mic: { cable: false, on: false, running: false, error: null, device: null, devices: [], strength: 1, eq: presetOf(0, []) } };
  const starting = { ...full, mic: { ...full.mic, running: false, error: null } };
  const failing = { ...full, spectrum: "fail", micSpectrum: "fail", fail: ["searchHeadphones", "useCorrection"] };
  const silent = { ...full, spectrum: "silent", micSpectrum: "silent" };
  return { full, stopped, comparing, nocable, starting, failing, silent } as Record<string, any>;
}

/** The spectrum a fake engine reports on its n-th call. */
function fakeSpectrum(mode: string, n: number, bands: number, channel?: { afterEq: boolean }) {
  if (mode === "silent") return null;
  if (mode === "fail") throw new Error("the engine is not running");
  if (n % 5 === 4) return null; // a quiet frame now and then
  const shift = channel ? (channel.afterEq ? 2 : -3) : 0;
  return Array.from({ length: bands }, (_, i) => {
    if (i === bands - 1) return -Infinity; // nothing above 18 kHz: averages to -Infinity, JSON null
    if (mode === "voice") return i === 10 || i === 11 ? -20 - (n % 3) : -80 + i * 0.25;
    return -20 - 0.37 * i - (n % 3) * 1.5 + shift;
  });
}

/** A host that answers from `s` and records every call except state(). */
function makeHost(s: any, calls: unknown[][]): any {
  let spectra = 0;
  let micSpectra = 0;
  const log = (...args: unknown[]) => calls.push(args);
  return {
    state: () => s.state,
    openEarTest: () => void log("openEarTest"),
    startComparison: (channel: string, a: unknown, b: unknown) => void log("startComparison", channel, a, b),
    endComparison: (keep: number | null) => {
      log("endComparison", keep);
      return s.comparison ? { one: s.comparison.one, two: s.comparison.two, kept: keep === null ? null : keep === 1 ? s.comparison.one : s.comparison.two } : null;
    },
    preset: (name: string) => {
      log("preset", name);
      return Object.hasOwn(s.library, name) ? s.library[name] : null;
    },
    saveCurve: (name: string, p: unknown) => void log("saveCurve", name, p),
    setDevicePreset: (channel: string, name: string | null) => void log("setDevicePreset", channel, name),
    setSound: (channel: string, name: string, p: unknown) => void log("setSound", channel, name, p),
    usePreset: (channel: string, name: string) => {
      log("usePreset", channel, name);
      return name === "Flat" || Object.hasOwn(s.library, name);
    },
    savePreset: (channel: string, name: string) => void log("savePreset", channel, name),
    spectrum: async (bands: number, channel?: { afterEq: boolean }) => {
      log("spectrum", bands, channel ?? null);
      return fakeSpectrum(s.spectrum, spectra++, bands, channel);
    },
    searchHeadphones: async (query: string) => {
      log("searchHeadphones", query);
      if (s.fail.includes("searchHeadphones")) throw new Error("couldn't reach GitHub");
      const words = query.toLowerCase().split(/\s+/).filter(Boolean);
      return s.autoeq.filter((name: string) => words.every((w) => name.toLowerCase().includes(w))).slice(0, 20);
    },
    useCorrection: async (name: string | null) => {
      log("useCorrection", name);
      if (s.fail.includes("useCorrection")) throw new Error("couldn't reach GitHub");
      return name === null ? s.state.output !== null : s.autoeq.includes(name);
    },
    mic: async () => {
      log("mic");
      return s.mic;
    },
    setMic: (change: unknown) => void log("setMic", change),
    micSpectrum: async (bands: number) => {
      log("micSpectrum", bands);
      return fakeSpectrum(s.micSpectrum, micSpectra++, bands);
    },
  };
}

/** The hand-written requests: every method, every tool, every error branch. [scenario, request text]. */
function agentCases(SCENARIOS: Record<string, unknown>) {
  const rpc = (id: unknown, method: string, params?: unknown) => JSON.stringify({ jsonrpc: "2.0", ...(id !== undefined && { id }), method, ...(params !== undefined && { params }) });
  const call = (name: string, args?: unknown, id = 7) => rpc(id, "tools/call", args === undefined ? { name } : { name, arguments: args });
  const cases: [string, string][] = [];
  const add = (scenario: string, request: string) => cases.push([scenario, request]);
  const B = (type: string, fc: unknown, gain_db: unknown, q?: unknown) => ({ type, fc, gain_db, ...(q !== undefined && { q }) });

  // JSON-RPC and MCP envelope
  for (const raw of ["", "{", "[]", "[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}]", "null", "5", "\"x\"", "{}", "{\"id\":1}", "{\"id\":1,\"method\":5}", " {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"} \n", "{\"id\":1,\"method\":\"ping\",}", "\ufeff{}", "{\"id\":01,\"method\":\"ping\"}", "{\"id\":1e400,\"method\":\"ping\"}", "{\"id\":-0,\"method\":\"ping\"}", "{\"id\":1.0,\"method\":\"ping\"}", "{\"id\":1E21,\"method\":\"ping\"}", "{\"id\":123456789012345678901234567890,\"method\":\"ping\"}", "{\"id\":0.000001,\"method\":\"ping\"}", "{\"id\":1e-7,\"method\":\"ping\"}", "{\"id\":\"a\\u0000\\u001f\\\"\\\\/\\u2028\\ud83d\\ude00é\",\"method\":\"ping\"}", "{\"id\":{\"b\":1,\"a\":[true,false,null],\"2\":0,\"1\":{}},\"method\":\"ping\"}", "{\"id\":[1,\"2\"],\"method\":\"ping\"}", "{\"id\":true,\"method\":\"ping\"}", "{\"id\":null,\"method\":\"ping\"}", "{\"method\":\"notifications/initialized\"}", "{\"id\":1,\"id\":2,\"method\":\"ping\"}", "{\"id\":3,\"method\":\"ping\",\"method\":\"nope\"}", "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\",\"params\":null}", "{\"id\":1,\"method\":\"tools/list\",\"extra\":[1,2,{\"deep\":[[[[]]]]}]}", "{\"id\":1,\"method\":\"ping\"}   x"]) add("full", raw);
  for (const v of ["2025-11-25", "2025-06-18", "2025-03-26", "1999-01-01", 5, null]) add("full", rpc(1, "initialize", { protocolVersion: v, capabilities: {}, clientInfo: { name: "c", version: "1" } }));
  add("full", rpc(2, "initialize"));
  add("full", rpc(2, "initialize", "x"));
  add("full", rpc("s-1", "ping"));
  add("full", rpc(3, "tools/list"));
  add("full", rpc(3, "tools/list", { cursor: "x" }));
  add("full", rpc(4, "resources/list"));
  add("full", rpc(undefined, "notifications/cancelled", { requestId: 1 }));
  add("full", rpc(5, "tools/call"));
  add("full", rpc(5, "tools/call", { name: "nope" }));
  add("full", rpc(5, "tools/call", { name: 5 }));
  add("full", rpc(5, "tools/call", { name: null }));
  add("full", rpc(5, "tools/call", { name: ["get_state"] }));
  add("full", rpc(5, "tools/call", { name: { a: 1 } }));
  add("full", rpc(5, "tools/call", { name: 1.5e-7 }));
  add("full", rpc(5, "tools/call", "get_state"));
  add("full", rpc(5, "tools/call", { name: "get_state", arguments: null }));
  add("full", rpc(5, "tools/call", { name: "get_state", arguments: 5 }));
  add("full", rpc(5, "tools/call", { name: "use_preset", arguments: ["main", "Music"] }));

  // get_state in every scenario
  for (const s of Object.keys(SCENARIOS)) add(s, call("get_state", {}));
  add("full", call("get_state"));

  // listen
  for (const s of ["full", "stopped", "silent", "failing"]) add(s, call("listen", {}));
  for (const args of [{ seconds: 1 }, { seconds: 1.55 }, { seconds: 0 }, { seconds: 99 }, { seconds: "3" }, { seconds: null }, { seconds: 2, channel: "Game" }, { seconds: 1, channel: "media", stage: "before_eq" }, { seconds: 1, channel: "MEDIA", stage: "after_eq" }, { stage: "after_eq" }, { channel: "main", stage: "raw" }, { channel: "main", stage: null }, { channel: "nope" }, { channel: null }, { channel: 5 }, { channel: ["main"] }, { channel: ["a", null, ["b"]] }, { channel: {} }, { channel: true }, { channel: 1e21 }]) add("full", call("listen", args));
  add("silent", call("listen", { seconds: 1, channel: "Game" }));
  add("stopped", call("listen", { channel: "nope" }));

  // set_eq: clamps, defaults, automatic preamp, warnings, errors in order
  const setEq: any[] = [
    { channel: "game", name: "Test", bands: [B("peak", 3000, 4), B("peak", 5, -40, 99), B("high_shelf", 9000, -2)] },
    { channel: "main", bands: [] },
    { channel: "main", bands: [B("low_shelf", 60, 6, 0.5)], preamp_db: 3 },
    { channel: "main", bands: [B("low_shelf", 60, 6, 0.5)], preamp_db: 99 },
    { channel: "main", bands: [B("peak", 1000.5, 1.005, 0.125), B("peak", 2000.49, 2.675, 0.375), B("peak", 999.5, -0.005, 0.625)] },
    { channel: "media", bands: [B("peak", 1000, 6)], preamp_db: 0 },
    { channel: "main", name: "  Spaced name \u00a0\ufeff", bands: [B("low_shelf", 100, 3)] },
    { channel: "main", name: "x".repeat(100), bands: [] },
    { channel: "main", name: "é".repeat(90), bands: [] },
    { channel: "main", name: "   ", bands: [] },
    { channel: "main", name: 5, bands: [] },
    { channel: "main", name: null, bands: [] },
    { channel: "nope", bands: [] },
    { channel: "nope", bands: "x" },
    { channel: "main" },
    { channel: "main", bands: [B("notch", 1000, 1)] },
    { channel: "main", bands: [{ fc: 1000, gain_db: 1 }] },
    { channel: "main", bands: [B("peak", "1k", 1)] },
    { channel: "main", bands: [B("peak", 1000, null)] },
    { channel: "main", bands: [{ type: "peak", fc: 1000 }] },
    { channel: "main", bands: [B("peak", 1000, 1, "wide")] },
    { channel: "main", bands: [B("peak", 1000, 1, null)] },
    { channel: "main", bands: [null] },
    { channel: "main", bands: [5] },
    { channel: "main", bands: [B("peak", 1000, 1)], preamp_db: "x" },
    { channel: "main", bands: [B("peak", 1000, 1)], preamp_db: null },
    { channel: "main", bands: new Array(21).fill(B("peak", 1000, 1)) },
    { channel: "main", bands: new Array(20).fill(B("peak", 1000, 1)) },
    { channel: "main", bands: [B("peak", 1e400, 1)] },
    { channel: "main", bands: [B("peak", -1e-320, 1e-320, 1e-320)] },
  ];
  for (const args of setEq) add("full", call("set_eq", args));
  add("full", call("set_eq", setEq[0]).replace('"fc":5', '"fc":5e400'));
  add("comparing", call("set_eq", { channel: "main", bands: [B("peak", 3000, 6)], preamp_db: 0 }));

  // preview_eq, get_preset, use_preset, save_preset
  for (const args of [{ bands: [B("peak", 1000, 6, 1)] }, { bands: [B("peak", 1000, 6, 1)], channel: "Game" }, { bands: [B("peak", 1000, 6, 1)], channel: "nope" }, { bands: [], channel: null }, { channel: "main" }, { bands: [B("high_shelf", 12000, 18, 10)], preamp_db: -1.25 }]) add("full", call("preview_eq", args));
  add("nocable", call("preview_eq", { bands: [B("peak", 1000, 6, 1)], channel: "main" }));
  for (const name of ["Footsteps", "Flat", "Music", "Bass ∞ ünïcode", "Odd", "Nope", "  Footsteps  ", "", 5, null]) add("full", call("get_preset", { name }));
  add("full", call("get_preset", {}));
  for (const args of [{ channel: "main", name: "Music" }, { channel: "Game", name: "Flat" }, { channel: "main", name: "  Nope  " }, { channel: "main", name: "" }, { channel: "nope", name: "Music" }, { channel: "main" }]) add("full", call("use_preset", args));
  for (const args of [{ name: "Silent", bands: [B("low_shelf", 100, -3)] }, { name: "Silent", bands: [B("low_shelf", 100, -3)], channel: "nope" }, { name: "", bands: [] }, { name: "Mine", channel: "media" }, { name: "Mine" }, { channel: "main" }, { name: "x", bands: [B("bad", 1, 1)] }, { name: "With preamp", bands: [B("peak", 200, -2)], preamp_db: -0.04 }]) add("full", call("save_preset", args));

  // ear_test
  for (const s of ["full", "comparing", "stopped"]) {
    add(s, call("ear_test", {}));
    add(s, call("ear_test", { open: true }));
  }
  add("full", call("ear_test", { open: "true" }));
  add("full", call("ear_test", { open: 1 }));
  add("full", call("ear_test", { open: false }));

  // compare_presets, end_comparison
  for (const args of [{ channel: "Game", a: "Flat", b: "Footsteps" }, { channel: "main", a: "Flat", b: "Flat" }, { channel: "main", a: "Flat", b: "Nope" }, { channel: "main", a: "Nope", b: "Flat" }, { channel: "main", a: "Music", b: " Music " }, { channel: "main", a: "", b: "Flat" }, { channel: "nope", a: "Flat", b: "Music" }, { channel: "main", a: "Flat" }]) for (const s of ["full", "stopped"]) add(s, call("compare_presets", args));
  for (const keep of [1, 2, null, 3, "1", 1.0, 0, undefined]) for (const s of ["full", "comparing"]) add(s, call("end_comparison", keep === undefined ? {} : { keep }));

  // set_device_preset
  for (const args of [{ channel: "Game", name: "Footsteps" }, { channel: "main", name: null }, { channel: "main", name: "Flat" }, { channel: "main", name: "Nope" }, { channel: "main" }, { channel: "nope", name: "Flat" }, { channel: "main", name: "  " }]) for (const s of ["full", "stopped"]) add(s, call("set_device_preset", args));

  // headphone corrections
  for (const args of [{ query: "arctis nova" }, { query: "  HD   6  " }, { query: "Ω" }, { query: "nothing like it" }, { query: "" }, {}]) for (const s of ["full", "failing"]) add(s, call("search_headphones", args));
  for (const args of [{ name: "Sennheiser HD 600" }, { name: "Nope" }, {}, { name: null }, { name: "" }]) for (const s of ["full", "stopped", "failing"]) add(s, call("use_headphone_correction", args));

  // mic
  for (const s of ["full", "stopped", "comparing", "nocable", "starting"]) add(s, call("get_mic", {}));
  for (const s of ["full", "stopped", "nocable", "silent", "failing", "starting"]) add(s, call("listen_mic", { seconds: 1.2 }));
  add("full", call("listen_mic", {}));
  for (const args of [{ strength: 0.6, bands: [B("high_shelf", 3000, 3)] }, { strength: 0.6 }, { bands: [] }, { strength: 2 }, { strength: -1, preamp_db: 4, bands: [B("peak", 200, -3)] }, {}, { strength: "loud" }, { strength: null }, { preamp_db: 3 }, { bands: [B("x", 1, 1)] }, { strength: 0.123456 }]) add("full", call("set_mic", args));
  add("nocable", call("set_mic", { strength: 0.5 }));
  return { cases, call };
}

async function agentFixtures() {
  // Date.now and setTimeout are faked so `listen` is instant and deterministic: samples at t, t+100,
  // ... while t < until, exactly like the real loop.
  let clock = 1_000_000;
  const saved = [Date.now, g.setTimeout];
  Date.now = () => clock;
  g.setTimeout = (fn: () => void, ms = 0) => {
    clock += ms;
    setImmediate(fn);
    return 0;
  };
  try {
    const VERSION = "0.3.0";
    const SCENARIOS = agentScenarios();
    const exchange = async (scenario: string, request: string) => {
      const calls: unknown[][] = [];
      clock = 1_000_000;
      const agent = agentTs.createAgent(makeHost(SCENARIOS[scenario], calls), VERSION);
      const response = await agent(request);
      return JSON.stringify({ scenario, request, response, calls });
    };
    const { cases, call } = agentCases(SCENARIOS);
    put("agent/scenarios.json", JSON.stringify(SCENARIOS));
    for (const platform of ["windows", "linux"] as const) {
      plat.setPlatform(platform);
      const dir = platform === "windows" ? "agent" : "agent/linux";
      put(`${dir}/tools_list.json`, JSON.stringify(agentTs.TOOLS));
      const hello = JSON.parse((await agentTs.createAgent(makeHost(SCENARIOS.full, []), VERSION)(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }))) as string);
      put(`${dir}/instructions.json`, JSON.stringify(hello.result.instructions));
      const lines = [];
      for (const [s, req] of cases) lines.push(await exchange(s, req));
      put(`${dir}/transcripts.jsonl`, lines.join("\n") + "\n", lines.length);

      // A seeded random corpus: many curves through the float paths.
      let seed = platform === "windows" ? SEED : SEED + 1;
      const rnd = () => (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 4294967296;
      const pick = <T>(xs: readonly T[]): T => xs[Math.floor(rnd() * xs.length)];
      const num = () => {
        const r = rnd();
        if (r < 0.15) return Math.round((rnd() - 0.5) * 80) / 2; // halves: ties for round()
        if (r < 0.3) return Math.round((rnd() - 0.5) * 8000) / 8; // eighths: ties for toFixed(2)
        if (r < 0.4) return Math.round((rnd() - 0.5) * 400) / 100; // two decimals
        if (r < 0.45) return pick([0, -0, 1e-7, -1e-7, 1e21, 123456.789, 0.1, 0.2, 0.3]);
        return (rnd() - 0.5) * 60;
      };
      const randomBand = () => {
        const b: any = { type: pick(["peak", "peak", "low_shelf", "high_shelf"]), fc: rnd() < 0.8 ? 20 * 1000 ** rnd() : num() * 1000, gain_db: num() };
        if (rnd() < 0.6) b.q = rnd() < 0.5 ? 0.1 + rnd() * 5 : num();
        return b;
      };
      const fuzz = [];
      for (let i = 0; i < N(3000); i++) {
        const bands = Array.from({ length: Math.floor(rnd() * 8) }, randomBand);
        const args: any = { bands };
        if (rnd() < 0.3) args.preamp_db = num();
        const tool = pick(["set_eq", "preview_eq", "preview_eq", "save_preset", "set_mic"]);
        if (tool !== "save_preset" && tool !== "set_mic" && (tool === "set_eq" || rnd() < 0.5)) args.channel = pick(["main", "media", "Chat"]);
        if (tool === "save_preset") args.name = `fuzz ${i}`;
        if (tool === "set_mic" && rnd() < 0.5) args.strength = rnd() * 1.4 - 0.2;
        fuzz.push(await exchange(pick(["full", "full", "nocable", "comparing"]), call(tool, args, i)));
      }
      put(`${dir}/fuzz.jsonl`, fuzz.join("\n") + "\n", fuzz.length);
      if (platform === "linux") break; // the numbers do not depend on the platform

      // JS formatting and rounding, bit for bit: [bits, String(x), toFixed(2) bits, Math.round bits, agent.ts round() bits].
      const jsRound = (v: number, step = 0.1) => Math.round(v / step) * step;
      const bitsRandom = () => {
        const v = new DataView(new ArrayBuffer(8));
        v.setUint32(0, Math.floor(rnd() * 4294967296));
        v.setUint32(4, Math.floor(rnd() * 4294967296));
        return v.getFloat64(0);
      };
      const specials = [0, -0, 1, -1, 0.1, 0.5, -0.5, 1.5, 2.5, -2.5, 0.125, 0.375, -0.125, 1.005, 2.675, 1e21, 1e-7, 1e-6, 123e-20, 5e-324, 1.7976931348623157e308, 4.35, 0.045, -0.045, 1.45, 0.49999999999999994, -0.49999999999999994, 4503599627370495.5, 2 ** 53, 2 ** 53 + 2, 999999999999999900000, 1e20, 1e300, -1e-300, 1 / 3, 2 / 3, 100, 1234.5678];
      const numbers = [];
      for (let i = 0; i < N(60000); i++) {
        const r = rnd();
        let x;
        if (i < specials.length) x = specials[i];
        else if (r < 0.25) x = bitsRandom();
        else if (r < 0.5) x = (rnd() - 0.5) * 10 ** Math.floor(rnd() * 30 - 12);
        else if (r < 0.7) x = Math.round((rnd() - 0.5) * 100000) / 8;
        else if (r < 0.85) x = Math.round((rnd() - 0.5) * 2000) / 20;
        else x = (rnd() - 0.5) * 100;
        if (!Number.isFinite(x)) continue;
        numbers.push(JSON.stringify([hex(x), String(x), hex(Number(x.toFixed(2))), hex(Math.round(x)), hex(jsRound(x))]));
      }
      put("agent/numbers.jsonl", numbers.join("\n") + "\n", numbers.length);
    }

    // toPreset (agent.ts) alone: the tools' bands checked, clamped and given a preamp. A stream of its own.
    let seed = SEED + 2;
    const rnd = () => (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 4294967296;
    const pick = <T>(xs: readonly T[]): T => xs[Math.floor(rnd() * xs.length)];
    // Mostly valid, so most cases reach the clamps and the preamp; now and then one bad value.
    const value = () => (rnd() < 0.02 ? pick(["1", null, true, [], {}, undefined]) : pick([() => (rnd() - 0.5) * 60, () => 20 * 1000 ** rnd(), () => Math.round((rnd() - 0.5) * 8000) / 8, () => pick([0, -0, 0.005, 0.015, -0.005, 0.125, 2.675, 1.005, 19.5, 20, 24000, 1e21, -1e21, 1e-7])])());
    const band = () => {
      const b: Record<string, unknown> = { type: rnd() < 0.03 ? pick(["notch", "Peak", 5, null]) : pick(["peak", "peak", "low_shelf", "high_shelf"]), fc: value(), gain_db: value() };
      if (rnd() < 0.6) b.q = value();
      if (rnd() < 0.01) delete b[pick(["type", "fc", "gain_db"])];
      return rnd() < 0.005 ? pick([null, 5, "peak", []]) : b;
    };
    const special: Record<string, unknown>[] = [{}, { bands: null }, { bands: "x" }, { bands: {} }, { bands: [] }, { bands: [], preamp_db: 3 }, { bands: [], preamp_db: "3" }, { bands: [], preamp_db: null }, { bands: [], preamp_db: 99 }, { bands: [], preamp_db: -0.05 }, { bands: [], preamp_db: 0.05 }, { bands: new Array(20).fill({ type: "peak", fc: 1000, gain_db: 1 }) }, { bands: new Array(21).fill({ type: "peak", fc: 1000, gain_db: 1 }) }];
    const presetCases = [...special];
    for (let i = 0; i < N(4000); i++) {
      const args: Record<string, unknown> = { bands: Array.from({ length: Math.floor(rnd() * 8) }, band) };
      if (rnd() < 0.3) args.preamp_db = value();
      presetCases.push(args);
    }
    const out = presetCases.map((args) => {
      // `args` as the tools receive them: through JSON.
      const parsed = JSON.parse(JSON.stringify(args));
      try {
        return JSON.stringify({ args: parsed, preset: agentTs.toPreset(parsed) });
      } catch (e) {
        return JSON.stringify({ args: parsed, error: (e as Error).message });
      }
    });
    put("agent/to-preset.jsonl", out.join("\n") + "\n", out.length);
  } finally {
    plat.setPlatform("windows");
    [Date.now, g.setTimeout] = saved;
  }
}

// =================================================================================================
// placement/: placement rounds, dial -> balance, headset settings resend (pre-work policy-placement-dial)
// =================================================================================================

const f32Path = existsSync(path.join(OUT, "placement/f32.json")) ? path.join(OUT, "placement/f32.json") : path.join(FIXTURES, "placement/f32.json");
const F32: { bits: string; json: string; percent: number | null }[] = JSON.parse(readFileSync(f32Path, "utf8"));

async function placementFixtures() {
  const n = N;
  const write = (name: string, value: unknown) => put(`placement/${name}.json`, JSON.stringify(value) + "\n", caseCount(value));
  put("placement/f32.json", readFileSync(f32Path, "utf8"), F32.length); // the input travels with its outputs
  const PERCENT = F32.filter((row) => row.percent !== null);
  const NAN = F32.find((row) => row.json === "null")!;
  if (PERCENT.length !== 101 || !NAN) throw new Error("placement/f32.json: run the pre-work's `cargo run --release --example f32_table`");

  const NAMES = ["Discord", "chrome", "Google Chrome", "Spotify", "firefox", "Firefox", "VALORANT-Win64-Shipping", "steam", "obs64", "0", "1", "2", "10", "007", "42", "4294967294", "4294967295", "-1", "1.5", "", " ", "Ünïcödé 名前 🎧", "tab\there", 'quote"back\\slash', "main", "media", "chat", "Discord PTB"];
  const MAIN_DEVICES = [{ id: "{0.0.0.00000000}.{6b1c8d0a-91e2-4c55-9b0e-000000000001}", name: "FreeSeries (FxSound Audio Enhancer)" }, { id: "pw:freeseries.main", name: "FreeSeries (FxSound Linux)" }];
  const EXTRA_DEVICES = [
    { id: "{0.0.0.00000000}.{6b1c8d0a-91e2-4c55-9b0e-000000000002}", name: "FreeSeries Media (FxSound Audio Enhancer)" },
    { id: "pw:freeseries.chat", name: "FreeSeries Chat (FxSound Linux)" },
    { id: "pw:freeseries.voice", name: "freeseries Voice (FxSound)" },
    { id: "{0.0.0.00000000}.{6b1c8d0a-91e2-4c55-9b0e-000000000005}", name: "FxSound Speakers" },
    { id: "pw:freeseries.2", name: "FreeSeries 2 (FxSound)" },
    { id: "pw:freeseries.media-2", name: "FreeSeries Media (FxSound Second)" }, // a second "media" key: `find` takes the first
  ];
  const REAL_DEVICES = [{ id: "{0.0.0.00000000}.{aaaaaaaa-0000-0000-0000-000000000001}", name: "Headphones (Arctis Nova Pro Wireless)" }, { id: "pw:alsa_output.pci-0000_00_1f.3.analog-stereo", name: "Speakers (Realtek(R) Audio)" }];
  const WINDOWS = { main: MAIN_DEVICES, extra: EXTRA_DEVICES, real: REAL_DEVICES };
  // Linux (platform.ts "linux"): the daemon tags our devices with a role; names are never looked at.
  const LINUX = {
    main: [{ id: "pw:freeseries.main", name: "FreeSeries", role: "main" }],
    extra: [
      { id: "pw:freeseries.media", name: "FreeSeries Media", role: "media" },
      { id: "pw:freeseries.chat", name: "FreeSeries Chat", role: "chat" },
      { id: "pw:freeseries.mic", name: "FreeSeries Mic", role: "mic" },
      { id: "pw:freeseries.mic_feed", name: "FreeSeries Mic Feed", role: "micFeed" },
      { id: "pw:freeseries.media.b", name: "FreeSeries Media B", role: "media" }, // a second "media": `find` takes the first
      { id: "pw:fxsound.legacy", name: "FreeSeries Voice (FxSound)" }, // no role: not ours on Linux, whatever its name
    ],
    real: [{ id: "pw:alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless-00.analog-stereo", name: "Arctis Nova Pro Wireless Analog Stereo" }, { id: "pw:alsa_output.pci-0000_00_1f.3.analog-stereo", name: "Built-in Audio Analog Stereo" }],
  };
  let Pl: typeof WINDOWS = WINDOWS; // the pools scenario() draws from
  const SOURCE = "{0.0.0.00000000}.{cccccccc-0000-0000-0000-000000000009}";
  const UNKNOWN = "{0.0.0.00000000}.{dead0000-0000-0000-0000-000000000000}";
  const KEYS = ["sidetone", "anc", "eq", "mic", "0", "1", "light"];
  const LABELS = ["Sidetone (hear your own voice)", "Noise cancelling", "Equalizer", "Mic gain", "1", "0", "Noise cancelling", "Lights"];
  const NOVA = { model: "Arctis Nova Pro Wireless", dial: true, settings: [{ key: "sidetone", label: "Sidetone (hear your own voice)", min: 0, max: 3, names: ["Off", "Low", "Medium", "High"] }, { key: "anc", label: "Noise cancelling", min: 0, max: 2, names: ["Off", "Transparent", "On"] }], display: [128, 64] };
  const MODELS = ["Arctis Nova Pro Wireless", "Toy Headset", "Unknown Thing", ""];
  const VALUES = [0, 1, 2, 3, 0, 1, 2, 3, 4, 7, 255, 256, -1, 2.5, 1e21, 0.30000000000000004, 3.0000000000000004, 1e-7, 99];

  const features = (r: Rng, model: string): any => {
    if (model === "Arctis Nova Pro Wireless" && r.bool(0.7)) return clone(NOVA);
    if (model === "Unknown Thing") return null;
    const settings = Array.from({ length: r.int(0, 4) }, () => {
      const min = r.int(0, 3);
      return { key: r.pick(KEYS), label: r.pick(LABELS), min, max: min + r.int(0, 4), names: Array.from({ length: r.int(0, 5) }, (_, i) => r.pick(["Off", "Low", "High", "On", ""]) + i) };
    });
    return { model: r.bool(0.85) ? model : `${model} v2`, dial: r.bool(), settings, display: r.bool() ? [128, 64] : null };
  };
  const chosenSettings = (r: Rng) => {
    const out: Record<string, number> = {};
    for (let i = r.int(0, 6); i > 0; i--) {
      const model = r.pick([...MODELS, "Arctis Nova Pro Wireless", "Toy Headset v2"]);
      out[`${model}:${r.pick(KEYS)}`] = r.pick(VALUES);
    }
    if (r.bool(0.2)) out[r.pick(["junk", "Arctis Nova Pro Wireless", "sidetone", "3"])] = r.pick(VALUES);
    return out;
  };
  const deviceList = (r: Rng) => {
    const devices: any[] = [];
    const shape = r.pick(["none", "main", "main", "main+", "main+", "main+", "source"]);
    if (shape === "main" || shape === "main+") devices.push(r.pick(Pl.main));
    if (shape === "main+") devices.push(...r.shuffle(r.subset(Pl.extra, 0.45)).slice(0, r.int(1, 4)));
    devices.push(...r.subset(Pl.real, 0.6));
    if (shape === "source" && r.bool()) devices.push({ id: SOURCE, name: "My own cable" });
    return r.shuffle(devices).map((d) => ({ ...d, channels: 2, sampleRate: 48000 }));
  };
  const deviceIdPool = (devices: { id: string }[]) => [...devices.map((d) => d.id), ...Pl.main.map((d) => d.id), ...Pl.extra.map((d) => d.id), UNKNOWN, SOURCE];
  let nextPid = 1000;
  const pinOf = (r: Rng, ids: string[]) => (r.bool(0.45) ? null : r.bool(0.08) ? "" : r.pick(ids));
  const appList = (r: Rng, devices: { id: string }[], keep: any[] = []) => {
    const ids = deviceIdPool(devices);
    const apps = r.subset(keep, 0.8).map((a) => ({ ...a, device: r.bool(0.85) ? a.device : pinOf(r, ids) }));
    for (let i = r.int(0, 6); i > 0; i--) {
      const name = r.pick(NAMES);
      for (let k = r.int(1, 3); k > 0; k--) apps.push({ pid: (nextPid = (nextPid * 7 + 13) % 4000000) + 1, name, path: `C:\\Apps\\${name}.exe`, device: pinOf(r, ids) });
    }
    return r.shuffle(apps);
  };
  const assignmentsMap = (r: Rng, keysPool: string[]) => {
    const out: Record<string, string> = {};
    for (let i = r.int(0, 6); i > 0; i--) out[r.pick(NAMES)] = r.pick([...keysPool, "main", "", "gone", "media", "chat"]);
    return out;
  };
  const dialValue = (r: Rng, last: any) => {
    if (last && r.bool(0.15)) return last; // the same position again
    const side = () => (r.bool(0.75) ? r.pick(PERCENT) : r.bool(0.97) ? r.pick(F32) : NAN);
    if (r.bool(0.1)) return null;
    // Mostly one side full, as the Nova Pro reports it, sometimes both anywhere.
    const full = PERCENT[100];
    const roll = r.f();
    return roll < 0.4 ? [full, side()] : roll < 0.8 ? [side(), full] : [side(), side()];
  };
  /** The JSON text Tauri emits for a headset::State (field order and f32 texts as serde_json writes them). */
  const stateText = (r: Rng, model: string | null, dial: any) => {
    const f32 = (row: any) => row.json;
    const opt = (v: string | null) => (v === null ? "null" : v);
    const battery = r.bool(0.7) ? f32(r.pick(F32)) : "null";
    const volume = r.bool(0.5) ? f32(r.pick(F32)) : "null";
    const online = r.pick(["true", "false", "null", "true"]);
    const mic = r.pick(["true", "false", "null"]);
    const d = dial ? `[${f32(dial[0])},${f32(dial[1])}]` : "null";
    return `{"model":${model === null ? "null" : JSON.stringify(model)},"online":${online},"battery":${opt(battery)},"micMuted":${mic},"volume":${opt(volume)},"dial":${d},"activity":${r.int(0, 3)}}`;
  };
  const scenario = (r: Rng) => {
    const platform = r.bool(0.25) ? "linux" : "windows";
    Pl = platform === "linux" ? (LINUX as any) : WINDOWS;
    const devices0 = deviceList(r);
    const keysPool = ["media", "chat", "voice", "2", ...Pl.extra.map((d) => d.id)];
    const stored = { balance: r.pick([0, 0, -1, 1, 0.37, -0.25, r.f() * 2 - 1]), assignments: assignmentsMap(r, keysPool), dial: r.bool(0.75), display: r.bool(0.75), headsetSettings: chosenSettings(r), ...(r.bool(0.15) ? { source: SOURCE } : {}) };
    const featuresByModel = Object.fromEntries(MODELS.filter(Boolean).map((m) => [m, features(r, m)]));
    let model = r.pick([null, "Arctis Nova Pro Wireless", "Arctis Nova Pro Wireless", "Toy Headset"]);
    let dial = model ? dialValue(r, null) : null;
    const headset0 = stateText(r, model, dial);
    const headset0Dial = dial && dial.map((row: any) => row.bits);
    const steps: any[] = [];
    let devices = devices0;
    let apps = appList(r, devices);
    const apps0 = apps;
    if (r.bool(0.6)) steps.push({ t: "status", running: true, output: Pl.real[0].id }); // audio runs from the start
    for (let i = r.int(4, 30); i > 0; i--) {
      const kind = r.pick(["status", "status", "tick", "tick", "tick", "apps", "apps", "listFail", "devices", "assignUI", "assignUI", "headset", "headset", "headset", "headset", "dialOn", "displayOn", "balanceUI", "setting", "setting", "restart"]);
      if (kind === "status") steps.push({ t: "status", running: r.bool(0.75), output: r.pick(Pl.real).id });
      else if (kind === "tick") steps.push({ t: "tick" });
      else if (kind === "apps") steps.push({ t: "apps", apps: (apps = appList(r, devices, apps)) });
      else if (kind === "listFail") steps.push({ t: "listFail" });
      else if (kind === "devices") steps.push({ t: "devices", devices: (devices = r.bool(0.3) ? devices0 : deviceList(r)) });
      else if (kind === "assignUI") steps.push({ t: "assignUI", name: r.bool(0.7) && apps.length ? r.pick(apps).name : r.pick(NAMES), key: r.pick(["main", "main", "media", "chat", "voice", "2", ...keysPool]) });
      else if (kind === "headset") {
        if (r.bool(0.25)) model = r.pick([null, ...MODELS]);
        dial = model !== null ? dialValue(r, dial) : null;
        steps.push({ t: "headset", text: stateText(r, model, dial), dial: dial && dial.map((row: any) => row.bits) });
      } else if (kind === "dialOn") steps.push({ t: "dialOn", on: r.bool() });
      else if (kind === "displayOn") steps.push({ t: "displayOn", on: r.bool() });
      else if (kind === "balanceUI") steps.push({ t: "balanceUI", value: r.pick([0, 0.5, -0.5, 1, -1, Math.round((r.f() * 2 - 1) * 100) / 100, r.f() * 2 - 1]) });
      else if (kind === "setting") steps.push({ t: "setting", key: r.pick([...KEYS, "sidetone", "anc"]), value: r.pick(VALUES) });
      else if (kind === "restart") steps.push({ t: "restart", crash: r.bool(0.3) });
    }
    return { platform, stored, featuresByModel, headset0, headset0Dial, devices0, apps0, steps, assignFails: Array.from({ length: 64 }, () => r.bool(0.1)) };
  };

  // ---- App() itself, over and over ----
  let env: any = null; // the scenario that is running: timers and API answers go there
  const timers: any[] = [];
  const savedTimers = [g.setInterval, g.setTimeout, g.clearInterval, g.clearTimeout];
  g.setInterval = (fn: () => void, ms: number) => (timers.push({ fn, ms, active: true, env }), timers.length);
  g.setTimeout = (fn: () => void, ms: number) => (timers.push({ fn, ms, active: true, env, once: true }), timers.length);
  g.clearInterval = g.clearTimeout = (id: number) => {
    if (timers[id - 1]) timers[id - 1].active = false;
  };
  const pending = () => new Promise(() => {});
  const fakeApi = (impl: Record<string, unknown>) => new Proxy({}, { get: (_, key) => (key === "then" || typeof key === "symbol" ? undefined : (impl[key as string] ?? (() => pending()))) });
  const props = (e: any) => {
    const p: any = { autoStart: true };
    for (const k of ["engine", "win", "log", "startup", "setup", "info", "hotkeys", "agent", "mic", "tray", "autoEq"]) p[k] = fakeApi({});
    p.settings = {
      load: () => {
        g.localStorage = { getItem: () => e.storedText, setItem: () => {} };
        return store.localSettings("freeseries").load();
      },
      save: (s: unknown) => (e.savedText = JSON.stringify(s)),
    };
    p.apps = fakeApi({
      list: () => {
        e.calls.list++;
        if (e.listFail) {
          e.listFail = false;
          e.resp.lists.push(null);
          return Promise.reject(new Error("listing failed"));
        }
        e.resp.lists.push(clone(e.apps));
        return Promise.resolve(clone(e.apps));
      },
      assign: (pid: number, device: string) => {
        e.calls.assign.push([pid, device]);
        if (e.assignFails[e.assignCount++ % e.assignFails.length]) return Promise.reject(new Error("not ready yet"));
        const app = e.apps.find((a: any) => a.pid === pid);
        if (app) app.device = device;
        return Promise.resolve();
      },
    });
    p.headset = fakeApi({
      state: () => Promise.resolve(JSON.parse(e.headsetText)),
      subscribe: (cb: unknown) => ((e.onHeadset = cb), Promise.resolve(() => {})),
      features: () => {
        e.calls.features++;
        const model = JSON.parse(e.headsetText).model;
        const f = model ? (e.featuresByModel[model] ?? null) : null;
        e.resp.features.push(clone(f));
        return Promise.resolve(clone(f));
      },
      set: (key: string, value: number) => (e.calls.set.push([key, value]), Promise.resolve()),
      setDial: (on: boolean) => (e.calls.setDial.push(on), Promise.resolve()),
    });
    return p;
  };
  const fresh = () => ({ calls: { list: 0, assign: [], features: 0, set: [], setDial: [] }, resp: { lists: [], features: [] } });
  const mount = async (e: any) => {
    e.root = new Root(loaded.App, props(e), loaded.names);
    e.root.render();
    await e.root.settle();
  };
  const observe = (e: any, event: unknown) => {
    const x = exposed;
    const num = (v: number) => ({ v, s: String(v) });
    const out = {
      event,
      answers: { lists: e.resp.lists, features: e.resp.features },
      calls: { list: e.calls.list, assign: e.calls.assign, features: e.calls.features, set: e.calls.set.map(([k, v]: [string, number]) => [k, num(v)]), setDial: e.calls.setDial },
      channels: x.channels.map((c: any) => ({ key: c.key, label: c.label, id: c.device.id })),
      audioOn: x.audioOn,
      hasBalance: x.hasBalance,
      adopted: x.placing.current.adopted,
      balance: num(x.balance),
      dialOn: x.dialOn,
      displayOn: x.displayOn,
      assignments: JSON.stringify(x.assignments),
      headsetSettings: JSON.stringify(x.headsetSettings),
      featuresState: JSON.stringify(x.features),
      overlay: JSON.stringify(g.__screen.balance),
      report: JSON.stringify(x.agentHost.current.state().headset),
    };
    Object.assign(e, fresh());
    return out;
  };
  const runScenario = async (sc: any) => {
    plat.setPlatform(sc.platform ?? "windows");
    const e = (env = { ...fresh(), storedText: JSON.stringify(sc.stored), featuresByModel: sc.featuresByModel, headsetText: sc.headset0, apps: clone(sc.apps0), listFail: false, assignFails: sc.assignFails, assignCount: 0 } as any);
    await mount(e);
    const saved = JSON.parse(e.savedText);
    const setters = () => e.root.setters;
    // Mount: the first render, then the headset's state() answered. The devices App asks the engine
    // for at mount are left unanswered there and set by the next step, so every step changes one thing.
    const out = [observe(e, { t: "mount", headset: sc.headset0, dial: sc.headset0Dial })];
    const steps: any[] = [{ t: "devices", devices: sc.devices0 }];
    for (const step of sc.steps) {
      steps.push(step);
      if (step.t === "restart") steps.push({ t: "devices", devices: null }); // the same devices, listed again after the restart
    }
    let lastDevices = sc.devices0;
    for (const step of steps) {
      if (step.t === "status") setters().status(step.running ? { state: "running", output: step.output } : { state: "stopped" });
      else if (step.t === "tick") timers.filter((t) => t.active && t.env === e && t.fn.name === "place").forEach((t) => t.fn());
      else if (step.t === "apps") e.apps = clone(step.apps);
      else if (step.t === "listFail") e.listFail = true;
      else if (step.t === "devices") {
        if (step.devices === null) step.devices = lastDevices;
        lastDevices = step.devices;
        setters().devices(clone(step.devices));
      } else if (step.t === "assignUI") exposed.onAssign(step.name, step.key);
      else if (step.t === "headset") {
        e.headsetText = step.text;
        e.onHeadset(JSON.parse(step.text));
      } else if (step.t === "dialOn") setters().dialOn(step.on);
      else if (step.t === "displayOn") setters().displayOn(step.on);
      else if (step.t === "balanceUI") setters().balance(step.value);
      else if (step.t === "setting") exposed.onHeadsetSetting(step.key, step.value);
      else if (step.t === "restart") {
        // Stop/quit hands the apps on our devices back (root crate routing::release); a crash does not.
        const ours = new Set(exposed.channels.map((c: any) => c.device.id));
        if (!step.crash) for (const a of e.apps) if (a.device !== null && ours.has(a.device)) a.device = null;
        e.root.unmount();
        e.storedText = e.savedText;
        await mount(e);
      }
      await e.root.settle();
      out.push(observe(e, step));
    }
    e.root.unmount();
    for (const t of timers) if (t.env === e) t.active = false;
    // Objects whose key order matters travel as JSON text (a serde_json::Value would sort them).
    const settings = { balance: saved.balance, assignments: JSON.stringify(saved.assignments), dial: saved.dial, display: saved.display, headsetSettings: JSON.stringify(saved.headsetSettings), source: saved.source };
    return { platform: sc.platform ?? "windows", saved: settings, featuresByModel: sc.featuresByModel, steps: out };
  };
  /** Hand-made sequences for what random ones rarely hit. */
  const crafted = () => {
    const full = PERCENT[100];
    const zero = PERCENT[0];
    const negZero = F32.find((row) => row.bits === "80000000")!;
    const text = (d: any[]) => `{"model":"Arctis Nova Pro Wireless","online":true,"battery":null,"micMuted":null,"volume":null,"dial":[${d[0].json},${d[1].json}],"activity":0}`;
    const devOf = (d: any) => ({ ...d, channels: 2, sampleRate: 48000 });
    const noDial = `{"model":"Arctis Nova Pro Wireless","online":true,"battery":null,"micMuted":null,"volume":null,"dial":null,"activity":0}`;
    const base = { featuresByModel: { "Arctis Nova Pro Wireless": NOVA }, apps0: [], assignFails: [false] };
    return [
      // The dial reports -0 where it said 0: Object.is tells them apart, so the effect fires again and
      // takes back a balance set by hand in between (a headset cannot report -0; covered anyway).
      { ...base, stored: { balance: 0, assignments: {}, dial: true, display: true, headsetSettings: { "Arctis Nova Pro Wireless:anc": 2 } }, headset0: text([full, zero]), headset0Dial: [full.bits, zero.bits], devices0: [devOf(MAIN_DEVICES[0]), devOf(EXTRA_DEVICES[0])], steps: [{ t: "balanceUI", value: 0.5 }, { t: "headset", text: text([full, negZero]), dial: [full.bits, negZero.bits] }, { t: "balanceUI", value: 0.25 }, { t: "headset", text: text([full, negZero]), dial: [full.bits, negZero.bits] }, { t: "dialOn", on: false }, { t: "dialOn", on: true }] },
      // (Added by the pre-work's verifier.) The dial is released and reports the same position again: headset.rs
      // sets `dial = None` when the dial is let go (here: a channel disappears, setDial(false)), and a
      // balance set by hand in between is taken back when the same position is reported (null -> value
      // changes the effect's deps). Random sequences never produced this.
      { ...base, stored: { balance: 0, assignments: {}, dial: true, display: true, headsetSettings: {} }, headset0: text([full, PERCENT[50]]), headset0Dial: [full.bits, PERCENT[50].bits], devices0: [devOf(MAIN_DEVICES[0]), devOf(EXTRA_DEVICES[0])], steps: [{ t: "devices", devices: [devOf(MAIN_DEVICES[0])] }, { t: "headset", text: noDial, dial: null }, { t: "balanceUI", value: 0.25 }, { t: "devices", devices: [devOf(MAIN_DEVICES[0]), devOf(EXTRA_DEVICES[0])] }, { t: "headset", text: text([full, PERCENT[50]]), dial: [full.bits, PERCENT[50].bits] }] },
      // Two devices give the key "media": an assignment pins to the first.
      { ...base, stored: { balance: 0, assignments: { Discord: "media" }, dial: true, display: true, headsetSettings: {} }, headset0: text([full, full]), headset0Dial: [full.bits, full.bits], devices0: [devOf(MAIN_DEVICES[1]), devOf(EXTRA_DEVICES[0]), devOf(EXTRA_DEVICES[5])], apps0: [{ pid: 7, name: "Discord", path: "", device: null }, { pid: 8, name: "Discord", path: "", device: EXTRA_DEVICES[5].id }], steps: [{ t: "status", running: true, output: REAL_DEVICES[0].id }, { t: "tick" }, { t: "devices", devices: [devOf(MAIN_DEVICES[1]), devOf(EXTRA_DEVICES[5]), devOf(EXTRA_DEVICES[0])] }, { t: "tick" }] },
    ];
  };

  const r = rng(SEED);
  const scenarios = [];
  try {
    for (let i = 0; i < n(1500); i++) scenarios.push(await runScenario(scenario(r)));
    for (const sc of crafted()) scenarios.push(await runScenario(sc));
  } finally {
    plat.setPlatform("windows");
    [g.setInterval, g.setTimeout, g.clearInterval, g.clearTimeout] = savedTimers;
    delete g.localStorage;
  }
  Pl = WINDOWS;
  write("scenarios", scenarios);

  // ---- the pure parts over broad random inputs ----
  const channelsOf = (r2: Rng) => {
    const list: any[] = [];
    const devices = deviceList(r2);
    const main = devices.find((d) => /^freeseries \(/i.test(d.name));
    if (main) list.push({ key: "main", label: "Game", device: { id: main.id, name: main.name } });
    else if (r2.bool(0.3)) list.push({ key: "main", label: "Everything", device: { id: SOURCE, name: "" } });
    for (const d of devices.filter((d) => /fxsound/i.test(d.name) && d !== main)) {
      const label = d.name.match(/^freeseries (\w+) \(/i)?.[1];
      list.push({ key: label?.toLowerCase() ?? d.id, label: label ?? d.name, device: { id: d.id, name: d.name } });
    }
    if (r2.bool(0.05) && list.length > 1) list.push({ ...list[1] }); // a repeated channel
    if (r2.bool(0.05) && list.length > 1) list.push({ ...list[1], device: { id: `${list[1].device.id}#2`, name: "" } }); // a repeated key, another device
    return list;
  };

  // One placement round (policy.ts placeRound, with App's glue: the pins taken over merge under the assignments).
  const place = [];
  for (let i = 0; i < n(20000); i++) {
    const channels = channelsOf(r);
    const found = r.bool(0.05) ? [] : appList(r, channels.map((c) => ({ id: c.device.id })));
    const assignments = assignmentsMap(r, channels.map((c) => c.key));
    const adopted = r.bool(0.3);
    const round = P.placeRound(clone(found), clone(assignments), clone(channels), adopted);
    place.push({ found, channels, assignments: JSON.stringify(assignments), adopted, out: { assign: round.assign, set: round.take ? [JSON.stringify(P.withAdopted(assignments, round.take))] : [], adopted: round.adopted } });
  }
  write("place", place);

  // The dial effect, once per input (a fresh effect: the first run always fires).
  const dial = [];
  const pairs: any[][] = [];
  for (const gm of PERCENT) for (const c of PERCENT) pairs.push([gm, c]);
  for (let i = 0; i < n(30000); i++) pairs.push([r.bool(0.02) ? NAN : r.pick(F32), r.bool(0.02) ? NAN : r.pick(F32)]);
  for (const [gm, c] of pairs) {
    for (const on of r.bool(0.9) ? [true] : [false, true]) {
      const headset = r.bool(0.01) ? undefined : JSON.parse(`{"model":"M","dial":[${gm.json},${c.json}]}`);
      const [game, chat] = headset?.dial ?? [null, null];
      const set = P.dialBalance(game, chat, on);
      dial.push({ dial: headset ? [gm.bits, c.bits] : null, on, balance: set === null ? null : { v: set, s: String(set) } });
    }
  }
  write("dial", dial);

  // The resend once features() answered.
  const resend = [];
  for (let i = 0; i < n(6000); i++) {
    const model = r.pick(MODELS.filter(Boolean));
    const f = r.bool(0.05) ? null : features(r, model);
    const chosen = chosenSettings(r);
    if (f && r.bool(0.5)) for (const s of f.settings) if (r.bool(0.6)) chosen[`${f.model}:${s.key}`] = r.pick(VALUES);
    const set = P.resendSettings(clone(f), chosen).map(([k, v]) => [k, { v, s: String(v) }]);
    resend.push({ features: f, chosen: JSON.stringify(chosen), set, featuresSet: JSON.stringify(clone(f)) });
  }
  write("resend", resend);

  // The agent's headset report.
  const report = [];
  for (let i = 0; i < n(6000); i++) {
    const model = r.pick(MODELS.filter(Boolean));
    const f = r.bool(0.1) ? null : features(r, model);
    const chosen = chosenSettings(r);
    if (f && r.bool(0.7)) for (const s of f.settings) if (r.bool(0.7)) chosen[`${f.model}:${s.key}`] = r.pick([...VALUES, s.min, s.min + 1, s.max, s.min - 1]);
    const online = r.pick([true, true, false, null]);
    report.push({ features: f, online, chosen: JSON.stringify(chosen), report: JSON.stringify(P.headsetReport(f, { online }, chosen)) });
  }
  write("report", report);

  // Documented divergence: app names that are Object.prototype properties. JS reads
  // `assignments["constructor"]` as a function (truthy), so such an app is never adopted; the Rust
  // map has no such keys. Recorded so the Rust test can show the difference is exactly that.
  const proto = [];
  for (const name of ["constructor", "toString", "valueOf", "hasOwnProperty", "__proto__", "isPrototypeOf", "toLocaleString"]) {
    const channels = [{ key: "main", label: "Game", device: { id: "m", name: "" } }, { key: "chat", label: "Chat", device: { id: "c", name: "" } }];
    const found = [{ pid: 1, name, path: "", device: "c" }, { pid: 2, name: "Discord", path: "", device: "c" }, { pid: 3, name, path: "", device: null }];
    const round = P.placeRound(clone(found), {}, channels as any, false);
    proto.push({ name, found, channels, out: { assign: round.assign, set: round.take ? [JSON.stringify(P.withAdopted({}, round.take))] : [] } });
  }
  write("proto", proto);

  // The pre-work also wrote a fixture of views.tsx's Mixer here (UI only, not App policy). Its random
  // draws are kept, so the files after it stay byte-equal to the pre-work's.
  for (let i = 0; i < n(6000); i++) {
    const channels = channelsOf(r);
    if (!channels.length) continue;
    const apps = appList(r, channels.map((c) => ({ id: c.device.id })));
    void (apps.length && r.bool(0.9) ? r.pick(apps).name : r.pick(NAMES));
    r.int(0, channels.length - 1);
  }

  // App's JSX props onAssign (Mixer) and onHeadsetSetting (Plugins): policy.ts assignApp, chooseSetting.
  const onassign = [];
  for (let i = 0; i < n(6000); i++) {
    const before = assignmentsMap(r, ["media", "chat", "voice", "2", "10"]);
    const name = r.bool(0.5) && Object.keys(before).length ? r.pick(Object.keys(before)) : r.pick(NAMES);
    const key = r.pick(["main", "media", "chat", "voice", "2", "", "Main"]);
    onassign.push({ before: JSON.stringify(before), name, key, after: JSON.stringify(P.assignApp(before, name, key)) });
  }
  write("onassign", onassign);

  const onsetting = [];
  for (let i = 0; i < n(6000); i++) {
    const f = r.bool(0.1) ? null : features(r, r.pick(MODELS.filter(Boolean)));
    const before = chosenSettings(r);
    const key = r.pick(KEYS);
    const value = r.pick(VALUES);
    const next = P.chooseSetting(before, f, key, value);
    onsetting.push({ features: f, before: JSON.stringify(before), key, value, after: JSON.stringify(next ?? before), set: next ? [[key, { v: value, s: String(value) }]] : [] });
  }
  write("onsetting", onsetting);

  // What JSON.stringify writes for a setting's value (the u8 acceptance rule is checked in Rust with serde).
  const u8vals = [...VALUES, -0, 0.1, 254.99999999999997, 255.00000000000003, 1e20, 2 ** 53, -255, 5e-324, NaN, Infinity, -Infinity];
  for (let i = 0; i < n(2000); i++) u8vals.push(r.pick([() => r.int(-300, 600), () => r.int(-300, 600) / r.int(1, 8), () => r.f() * 512 - 128])());
  write("u8", u8vals.map((v) => ({ bits: hex(v), json: JSON.stringify(v) })));

  // What the WebView makes of each f32 text Tauri sends: the double JSON.parse gives.
  write("f32js", F32.map((row) => {
    const v = JSON.parse(row.json);
    return { bits: row.bits, json: row.json, js: v === null ? null : { bits: hex(v), s: String(v) } };
  }));
}

// =================================================================================================
// --check: policy.ts, App.tsx's owns guards, and the committed fixtures
// =================================================================================================

function assert(cond: unknown, what: string) {
  if (!cond) throw new Error(`policy check failed: ${what}`);
}
const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);

function policyChecks() {
  // owns: Windows and the browser preview run every area; Linux in Tauri waits for the daemon's hello.
  assert(P.ownsAtStart("windows", true) === P.NO_AREAS && P.ownsAtStart("windows", false) === P.NO_AREAS, "owns is empty on Windows");
  assert(P.NO_AREAS.length === 0 && Object.isFrozen(P.NO_AREAS), "NO_AREAS is an empty frozen list");
  assert(P.ownsAtStart("linux", false) === P.NO_AREAS && P.ownsAtStart("linux", true) === null, "owns at start on Linux");
  assert(P.POLICY_AREAS.every((a) => P.uiRuns(P.NO_AREAS, a) && !P.uiRuns(null, a) && !P.uiRuns(P.POLICY_AREAS, a)), "uiRuns");
  assert(same(P.ownedAreas({ owns: ["dial", "plan", "bogus", "plan", 5] }), ["plan", "dial"]) && P.ownedAreas({ owns: "plan" }) === P.NO_AREAS && P.ownedAreas(null) === P.NO_AREAS && P.ownedAreas({}) === P.NO_AREAS && P.ownedAreas({ owns: [] }) === P.NO_AREAS, "ownedAreas");
  assert(same(P.POLICY_AREAS, ["settings", "plan", "placement", "dial", "tray", "hotkeys", "screen", "agent", "autoeq"]), "the areas of plan §15");

  // Plan
  const d = (id: string, name: string, role?: string): any => ({ id, name, channels: 2, sampleRate: 48000, ...(role ? { role } : {}) });
  const ch = (volume: number, muted = false, presetName = "Flat", preset = store.FLAT) => ({ volume, muted, presetName, preset });
  const devices = [d("m", "FreeSeries (FxSound)"), d("x", "FreeSeries Media (FxSound)"), d("h", "Headphones (7- Arctis)")];
  const channels = P.channelsOf(devices, P.virtualId(devices, null));
  assert(same(channels.map((c) => [c.key, c.label, c.device.id]), [["main", "Game", "m"], ["media", "Media", "x"]]), "channelsOf");
  assert(same(P.channelsOf([d("h", "Speakers")], P.virtualId([d("h", "Speakers")], "cable")), [{ key: "main", label: "Everything", device: { id: "cable", name: "", channels: 2, sampleRate: 48000 } }]), "a picked cable is one channel");
  assert(P.channelsOf([], null).length === 0, "no channel without a device");
  const mixer = { main: ch(0.5), media: ch(1, true) };
  assert(P.gainOf(mixer, channels, 0, "main") === 0.25 && P.gainOf(mixer, channels, 0, "media") === 0, "gain is the slider squared, muted is 0");
  assert(P.gainOf(mixer, channels, 0.5, "main") === 0.0625 && P.gainOf({}, channels, -0.5, "media") === 0.25 && P.gainOf({}, channels, -0.5, "main") === 1, "the balance turns one side down");
  const a = { name: "A", preset: { preampDb: 0, bands: [{ kind: "peak" as const, fc: 1000, gainDb: 6, q: 1 }] } };
  const b = { name: "B", preset: store.FLAT };
  const cmp = P.startedComparison("main", a, b, 0.7);
  assert(same(cmp.presets.map((p) => p.name), ["B", "A"]) && P.startedComparison("main", a, b, 0.2).presets[0] === a, "comparison order follows the coin");
  const m = P.matchDbOf(cmp, false)!;
  assert(m[1] < 0 && m[0] === 0, "the louder preset comes down");
  const planned = P.plannedChannels(channels, mixer, 0, { ...cmp, playing: 1 }, m);
  assert(planned[0].preset === a.preset && Math.abs(planned[0].volume - 0.25 * 10 ** (m[1] / 20)) < 1e-15 && planned[1].preset === store.FLAT, "the channel under test plays the preset, level matched");
  const outs = [{ id: "a", name: "A" }, { id: "b", name: "B", correction: { name: "C", preset: a.preset } }];
  assert(same(P.orderedOutputs(outs, "b").map((o) => o.id), ["b", "a"]) && same(P.plannedOutputs(P.orderedOutputs(outs, "b"), false).map((o) => o.id), ["b"]), "the picked output goes first; switching off plans one");
  assert(same(P.planOf([], outs), { channels: [], outputs: [{ id: "a", preset: store.FLAT }, { id: "b", preset: a.preset }] }), "planOf");
  assert(P.planShape(false, planned, outs, []) === null && P.planShape(true, [], outs, []) === null && P.planShape(true, planned, [], []) === null && typeof P.planShape(true, planned, outs, []) === "string", "planShape");
  assert(P.isSearching(true, outs, "b", false, null) && !P.isSearching(true, outs, "a", false, null) && P.isSearching(false, [], undefined, true, "x") && !P.isSearching(false, outs, undefined, true, ""), "isSearching");
  const mic = { device: "mic1", on: true, strength: 1, volumeDb: 0, eq: store.FLAT, monitor: true };
  assert(same(P.micRoute(mic, d("c", "cable"), "a"), { from: "mic1", into: "c", monitor: "a" }) && P.micRoute({ ...mic, on: false }, d("c", "cable"), null) === null && P.micRoute(mic, undefined, null) === null, "micRoute");
  assert(P.listeningOutput({ state: "stopped" }, outs, "b") === "b" && P.listeningOutput({ state: "running", output: "z" }, outs, "b") === "z" && P.monitorOutput({ ...mic, monitor: false }, "a") === null, "listening and monitor");
  assert(same(P.followMic([d("n", "Microphone (8- Arctis)")], { ...mic, deviceName: "Microphone (7- Arctis)" }), { device: "n", deviceName: "Microphone (8- Arctis)" }) && P.followMic([d("mic1", "M")], { ...mic, deviceName: "M" }) === null, "followMic");
  assert(same(P.adoptOutputs([{ id: "old", name: "Headphones (7- Arctis)" }], "old", devices), { outputs: [{ id: "h", name: "Headphones (7- Arctis)" }], chosen: "h" }) && P.adoptOutputs(outs, null, [d("a", "A"), d("b", "B")]) === null, "adoptOutputs");
  assert(P.followsNow("a", undefined) && !P.followsNow("a", "a") && !P.followsNow(undefined, "a"), "follow only on a real change");
  assert(same(P.mergeBackups([a, b], [{ name: "A", preset: store.FLAT }]), [b, { name: "A", preset: store.FLAT }]), "mergeBackups");
  assert(P.withPreset(ch(1, false, "Footsteps"), a.preset).presetName === "Footsteps (edited)" && P.withPreset(ch(1, false, "Footsteps"), store.FLAT, "X").presetName === "Flat" && P.withPreset(ch(1), a.preset).presetName === "Flat", "withPreset names");
  assert(P.stepSound(BUILTIN, ch(1, false, "Footsteps (edited)"), "next-sound") === BUILTIN[1] && P.stepSound(BUILTIN, ch(1, false, "Gone"), "previous-sound") === BUILTIN[BUILTIN.length - 2], "stepSound");
  const replaced = P.replaceSound({ main: ch(1, false, "Footsteps (edited)", a.preset) }, [], "main", "B", store.FLAT);
  assert(same(replaced.library, [{ name: "Footsteps (before agent)", preset: a.preset }]) && replaced.mixer.main.presetName === "B" && P.replaceSound({}, [], "main", "B", store.FLAT).library === null, "replaceSound keeps an unsaved edit");
  assert(same(P.withRule([{ id: "a", name: "A", presets: { main: "X", chat: "Y" } }], "a", "main", null), [{ id: "a", name: "A", presets: { chat: "Y" } }]), "withRule removes");
  assert(P.stillComparing(cmp, "mixer", "main") === null && P.stillComparing(cmp, "channel", "main") === cmp && P.stillComparing(cmp, "channel", "media") === null, "stillComparing");
  assert(same(P.comparisonResult(cmp, 1), { one: "B", two: "A", kept: "A" }), "comparisonResult");

  // Placement, dial, headset settings
  const pch: any = [{ key: "main", label: "Game", device: { id: "m" } }, { key: "chat", label: "Chat", device: { id: "c" } }];
  const app = (pid: number, name: string, device: string | null) => ({ pid, name, path: "", device });
  const round = P.placeRound([app(1, "Discord", "c"), app(2, "Spotify", null), app(3, "Game", "c")], { Spotify: "chat", Game: "main" }, pch, false);
  assert(round.adopted && same(round.take, { Discord: "chat" }) && same(round.assign, [[2, "c"]]), "placeRound takes over pins once and places by assignment");
  assert(same(P.placeRound([app(1, "Discord", "c")], {}, pch, true), { adopted: true, take: null, assign: [] }) && P.placeRound([], {}, pch, false).adopted === false, "placeRound: once, and not before any app is listed");
  assert(same(P.withAdopted({ Discord: "main" }, { Discord: "chat", X: "chat" }), { Discord: "main", X: "chat" }), "a choice already made wins");
  assert(same(P.assignApp({ A: "chat" }, "A", "main"), {}) && same(P.assignApp({}, "A", "chat"), { A: "chat" }), "assignApp");
  assert(P.dialBalance(1, 1, true) === 0 && P.dialBalance(1, 0.98, true) === 0 && P.dialBalance(1, 0.5, true) === -0.5 && P.dialBalance(1, 0.5, false) === null && P.dialBalance(null, 1, true) === null, "dialBalance");
  const nova = { model: "N", dial: true, settings: [{ key: "anc", label: "ANC", min: 0, max: 2, names: ["Off", "Transparent", "On"] }, { key: "side", label: "Sidetone", min: 1, max: 3, names: [] }], display: null };
  assert(same(P.resendSettings(nova, { "N:side": 3, "N:anc": 2, "M:anc": 1 }), [["anc", 2], ["side", 3]]) && P.resendSettings(null, { "N:anc": 1 }).length === 0, "resendSettings in the headset's order");
  assert(same(P.headsetReport(nova, { online: true }, { "N:anc": 2, "N:side": 7 }), { model: "N", settings: { ANC: "On", Sidetone: "7" } }) && P.headsetReport(nova, { online: false }, {}) === null, "headsetReport");
  assert(same(P.chooseSetting({}, nova, "anc", 1), { "N:anc": 1 }) && P.chooseSetting({}, null, "anc", 1) === null, "chooseSetting");

  // Tray and AutoEq
  const ts = P.trayState({ outputs: [{ id: "o", name: "Headphones (8- Arctis)" }], listening: "o", sounds: BUILTIN, sound: ch(1, false, "Footsteps (edited)"), bypass: false, running: true, cable: undefined, mic });
  assert(ts.outputs[0].name === "Arctis" && ts.micOn === null && ts.sound === "Footsteps (edited)" && tray.trayMenu(ts).find((i) => i.id === "sounds")!.items![0].checked === true, "trayState");
  assert(same(P.matchHeadphones([{ name: "Sennheiser HD 650", path: "", source: "" }, { name: "HD 6XX", path: "", source: "" }], " hd  6 ", 1), ["Sennheiser HD 650"]), "matchHeadphones");
}

/** App.tsx's owns guards, on App() itself: every area runs when the UI owns it, and none when the daemon does. */
async function ownsChecks() {
  const savedTimers = [g.setInterval, g.setTimeout, g.clearInterval, g.clearTimeout];
  let intervals: { fn: () => void; ms: number }[] = [];
  g.setInterval = (fn: () => void, ms: number) => (intervals.push({ fn, ms }), 0);
  g.setTimeout = () => 0;
  g.clearInterval = g.clearTimeout = () => {};
  // Saved: a rule that loads Footsteps on "out", a monitor "old" that came back as "spk", a mic
  // "mic1" that came back as "mic2" (its snapshot reports the error that makes App list the mics again).
  const stored = { outputs: [{ id: "out", name: "Headphones", presets: { main: "Footsteps" } }, { id: "old", name: "Speakers (7- Realtek)" }], running: true, hotkeys: true, agent: true, agentToken: "t", dial: true, headsetSettings: { "N:anc": 2 }, assignments: { Discord: "media" }, mic: { device: "mic1", deviceName: "Microphone (7- Arctis)", on: true } };
  // The same, with nothing left for the plan area to change (the monitor and the mic already under their new ids, no rule to follow):
  // after a late hello only `owns` changes, so an effect that lost it from its dependencies has nothing else to wake it.
  const settled = { ...stored, outputs: [{ id: "out", name: "Headphones" }, { id: "spk", name: "Speakers (8- Realtek)" }], mic: { device: "mic2", deviceName: "Microphone (8- Arctis)", on: true } };
  let quietNow = false;
  g.localStorage = { getItem: () => JSON.stringify(quietNow ? settled : stored), setItem: () => {} };
  const run = async (platform: "windows" | "linux", tauri: boolean, hello: (cmd: string, args: unknown) => Promise<unknown>, gate?: { release: () => void }, quiet = false) => {
    const calls: string[] = [];
    intervals = [];
    let saved: any = null;
    const device = (id: string, name: string, role?: string) => ({ id, name, channels: 2, sampleRate: 48000, ...(role ? { role } : {}) });
    const answers: Record<string, unknown> = {
      "engine.listOutputs": [device("m", "FreeSeries (FxSound)", "main"), device("x", "FreeSeries Media (FxSound)", "media"), device("c", "FreeSeries Mic Feed (VB-Audio Virtual Cable)", "micFeed"), device("out", "Headphones"), device("spk", "Speakers (8- Realtek)")],
      "engine.snapshot": { status: { state: "running", output: "out" }, bypass: false },
      "headset.state": { model: "N", online: true, battery: 1, micMuted: false, volume: null, dial: quiet ? null : [1, 0.5], activity: 0 }, // the dial moves the balance, which changes the plan
      "headset.features": { model: "N", dial: true, settings: [{ key: "anc", label: "ANC", min: 0, max: 2, names: [] }], display: [128, 64] },
      "apps.list": [{ pid: 1, name: "Discord", path: "", device: null }],
      "info.about": { version: "0" },
      "mic.snapshot": { running: false, error: "the microphone was unplugged" },
      "mic.listMics": [device("mic2", "Microphone (8- Arctis)")],
    };
    const fake = (name: string) => new Proxy({}, { get: (_, key) => (key === "then" || typeof key === "symbol" ? undefined : () => {
      calls.push(`${name}.${String(key)}`);
      if (key === "subscribe") return Promise.resolve(() => {});
      return Promise.resolve(answers[`${name}.${String(key)}`] ?? null);
    }) });
    const p: any = { autoStart: true, settings: { load: () => store.localSettings().load(), save: (s: unknown) => (saved = clone(s)) } };
    for (const k of ["engine", "win", "log", "startup", "setup", "info", "hotkeys", "apps", "agent", "headset", "mic", "tray", "autoEq"]) p[k] = fake(k);
    plat.setPlatform(platform);
    if (tauri) g.__TAURI_INTERNALS__ = {};
    g.__hello = hello;
    quietNow = quiet;
    const rootApp = new Root(loaded.App, p, loaded.names);
    try {
      rootApp.render();
      await rootApp.settle();
      rootApp.setters.status({ state: "running", output: "out" }); // audio on: placement runs
      await rootApp.settle();
      if (gate) {
        gate.release(); // the hello reply lands only now: devices, mics and the status are all known, owns goes null -> known
        await rootApp.settle();
      }
      // What the plan area's effects did to the saved settings, and whether App looked for a lost output every 5 s.
      const plan = { adopted: saved.outputs[1].id === "spk", micFollowed: saved.mic.device === "mic2", followed: saved.channels.main?.presetName === "Footsteps", searched: intervals.some((t) => t.ms === 5000 && t.fn.name !== "place") };
      return { calls, owns: exposed.owns, balance: exposed.balance, screen: g.__screen.features, plan };
    } finally {
      rootApp.unmount();
      delete g.__TAURI_INTERNALS__;
      plat.setPlatform("windows");
    }
  };
  // Every guarded call App makes, by area. features() stays: the Plugins page shows it.
  const GUARDED: Record<string, string[]> = {
    plan: ["engine.setBypass", "engine.setLoud", "engine.setPlan", "mic.setMic", "mic.setStrength", "mic.setVolume", "mic.setEq"],
    placement: ["apps.list"],
    dial: ["headset.setDial", "headset.set"],
    tray: ["tray.setMenu", "tray.subscribe"],
    hotkeys: ["hotkeys.setEnabled", "hotkeys.subscribe"],
    agent: ["agent.subscribe", "agent.setEnabled"],
  };
  const all = Object.values(GUARDED).flat();
  try {
    let helloCalls = 0;
    const windows = await run("windows", true, async () => (helloCalls++, { owns: P.POLICY_AREAS }));
    assert(windows.owns === P.NO_AREAS && helloCalls === 0, "owns is empty on Windows, without asking anyone");
    for (const c of all) assert(windows.calls.includes(c), `Windows: App calls ${c}`);
    for (const [what, done] of Object.entries(windows.plan)) assert(done, `Windows: the plan area ${what}`);
    assert(windows.balance === -0.5 && windows.screen !== null, "Windows: the dial sets the balance and the screen is drawn");
    const preview = await run("linux", false, async () => (helloCalls++, { owns: P.POLICY_AREAS }));
    const guarded = (calls: string[]) => [...new Set(calls.filter((c) => all.includes(c)))].sort();
    assert(preview.owns === P.NO_AREAS && helloCalls === 0 && same(guarded(preview.calls), guarded(windows.calls)) && same(preview.plan, windows.plan), "the Linux browser preview runs every area");
    const stage1 = await run("linux", true, async (cmd, args) => (assert(cmd === "hello" && same(args, { client: "ui" }), "hello as the ui"), { protocol: 1, owns: [] }));
    assert(same(stage1.owns, []) && same(guarded(stage1.calls), guarded(windows.calls)) && same(stage1.plan, windows.plan), "Linux Stage 1 (owns nothing) runs every area");
    // The daemon's hello answers after the lists and the status: every plan-area effect depends on owns and must start then.
    const gate = { release: () => {} };
    const late = await run("linux", true, () => new Promise((resolve) => (gate.release = () => resolve({ protocol: 1, owns: [] }))), gate);
    assert(same(late.owns, []) && same(guarded(late.calls), guarded(windows.calls)) && same(late.plan, windows.plan), "a hello that answers after the devices, mics and status still starts every area");
    const quietGate = { release: () => {} };
    const lateQuiet = await run("linux", true, () => new Promise((resolve) => (quietGate.release = () => resolve({ protocol: 1, owns: [] }))), quietGate, true);
    for (const c of all) assert(lateQuiet.calls.includes(c), `a late hello with nothing else to change: App calls ${c}`);
    const failed = await run("linux", true, async () => Promise.reject(new Error("daemon away")));
    assert(failed.owns === null && guarded(failed.calls).length === 0, "a failed hello leaves no area running (the page waits and reloads on the connection)");
    for (const [what, done] of Object.entries(failed.plan)) assert(!done, `a failed hello: the plan area does not run (${what})`);
    const stage2 = await run("linux", true, async () => ({ owns: P.POLICY_AREAS }));
    assert(same(stage2.owns, P.POLICY_AREAS), "Stage 2 owns every area");
    for (const c of all) assert(!stage2.calls.includes(c), `Stage 2: App leaves ${c} to the daemon`);
    for (const [what, done] of Object.entries(stage2.plan)) assert(!done, `Stage 2: the plan area is the daemon's (${what})`);
    assert(stage2.calls.includes("headset.features") && stage2.calls.includes("engine.listOutputs") && stage2.balance === 0 && stage2.screen === null, "Stage 2: the pages still list, the dial and the screen are the daemon's");
    for (const [area, owned] of Object.entries(GUARDED)) {
      const one = await run("linux", true, async () => ({ owns: [area] }));
      for (const c of all) assert(one.calls.includes(c) === !owned.includes(c), `owns [${area}]: ${c} ${owned.includes(c) ? "left to the daemon" : "still run by the UI"}`);
      for (const [what, done] of Object.entries(one.plan)) assert(done === (area !== "plan"), `owns [${area}]: the plan area ${what}`);
    }
  } finally {
    [g.setInterval, g.setTimeout, g.clearInterval, g.clearTimeout] = savedTimers;
    delete g.localStorage;
    delete g.__hello;
  }
}

// =================================================================================================

const sha256 = (f: string) => createHash("sha256").update(readFileSync(f)).digest("hex");

if (CHECK) {
  policyChecks();
  await ownsChecks();
  console.log("policy ok");
  console.log("owns ok");
}
planFixtures();
settingsFixtures();
await autoEqUrls();
await agentFixtures();
await placementFixtures();
const sources = ["App.tsx", "policy.ts", "store.ts", "devices.ts", "tray.ts", "eqmath.ts", "eartest.ts", "builtin.ts", "agent.ts", "api.ts", "platform.ts", "screen.ts"];
const notes = [
  "files[name] is the number of cases in that file (the pre-work's placement/manifest.json `counts` is replaced by this one top-level manifest).",
  "The default scale is 0.1: counts are about a tenth of the pre-work's (--scale 1 gives the pre-work's), so a test that asserts a pre-work count (mcp-agent fuzz n >= 3000, ...) has to read the count from here or use --scale 1 locally.",
  "placement/mixer.json (views.tsx's Mixer, UI only) is NOT exported: the pre-work test mixer_matches_ts has no fixture; Stage-1 move_app is covered by placement/onassign.json and place.json.",
  "agent/ has no math.txt (node/mathprobe.mjs is not ported): plan/jsmath.json holds the same V8 pow/log/log10/sin/cos bit patterns, so fdlibm.rs reads that.",
];
put("manifest.json", JSON.stringify({ notes, node: process.version, v8: process.versions.v8, seed: SEED, scale: SCALE, appLines: loaded.lines, sources: Object.fromEntries(sources.map((f) => [`app/src/${f}`, sha256(path.join(SRC, f))])), files: Object.fromEntries([...files.keys()].sort().map((k) => [k, counts[k]])) }, null, 1) + "\n");

if (CHECK) {
  // The committed fixtures are what the TypeScript writes now. The manifest's Node version, source
  // hashes and App.tsx line numbers are a record, not a check: an edit that changes no fixture passes.
  const record = (text: string) => JSON.stringify({ ...JSON.parse(text), node: null, v8: null, sources: null, appLines: null });
  const stale = [...files].filter(([name, text]) => {
    const file = path.join(OUT, name);
    if (!existsSync(file)) return true;
    const old = readFileSync(file, "utf8");
    return name === "manifest.json" ? record(old) !== record(text) : old !== text;
  }).map(([name]) => name);
  if (stale.length) {
    console.error(`fixtures out of date (run: node scripts/export-fixtures.ts): ${stale.join(", ")}`);
    process.exit(1);
  }
  console.log(`fixtures ok (${files.size} files)`);
} else {
  for (const [name, text] of files) {
    mkdirSync(path.dirname(path.join(OUT, name)), { recursive: true });
    writeFileSync(path.join(OUT, name), text);
  }
  console.log(JSON.stringify({ out: OUT, seed: SEED, scale: SCALE, files: files.size, bytes: [...files.values()].reduce((n, t) => n + Buffer.byteLength(t), 0) }));
}
