import type { Preset } from "./api";
import { BUILTIN } from "./builtin.ts";
import type { EarPoint } from "./eartest.ts";
import { DEFAULT_SCREEN } from "./screen.ts";
import type { ScreenSettings } from "./screen.ts";

export interface NamedPreset { name: string; preset: Preset }

/** One of the user's real outputs. The only EQ that belongs to it is the one that fixes the device itself. */
export interface SavedOutput {
  id: string;
  name: string;
  /** Headphone correction (AutoEq). */
  correction?: NamedPreset | null;
  /** Optional rules: a preset name per channel key, loaded whenever this output starts playing. */
  presets?: Record<string, string>;
  /** The last ear test on this output: when, with which correction on, and what it found. */
  earTest?: { date: string; correction: string | null; points: EarPoint[] };
}

/** The microphone path: which mic, whether it runs, and whether its background noise is removed. */
export interface SavedMic {
  device: string | null;
  /** The mic's name when it was last listed, so a re-detected headset (new id, "8-" for "7-") is found again. */
  deviceName?: string;
  on: boolean;
  /** How much background noise is removed, 0 to 1. */
  strength: number;
  /** The mic's volume in dB, -12 to +12. Windows' slider on the virtual mic is held at 100 %. */
  volumeDb: number;
  eq: Preset;
  /** Play the voice back on the output in use. */
  monitor: boolean;
}

/** A channel: its mixer settings and its sound, the curve the editor edits. Volume is the slider position, 0 to 1. */
export interface SavedChannel { volume: number; muted: boolean; presetName: string; preset: Preset }

export const FLAT: Preset = { preampDb: 0, bands: [] };
export const DEFAULT_CHANNEL: SavedChannel = { volume: 1, muted: false, presetName: "Flat", preset: FLAT };

export interface Saved {
  /** Only set when the virtual device couldn't be found by name and the user picked one. */
  source: string | null;
  /** Most preferred first. */
  outputs: SavedOutput[];
  running: boolean;
  /** Move between outputs by itself. Off: only the first output is ever used. */
  autoSwitch: boolean;
  /** An output the user picked to play on now, ahead of the order, until they hand it back. */
  chosen: string | null;
  /** Global keyboard shortcuts for bypass and switching the sound preset. */
  hotkeys: boolean;
  /** Mixer settings by channel key ("main", "chat", ...). */
  channels: Record<string, SavedChannel>;
  /** Balance between the main channel and the second one (Game / Media): -1 all game, 0 both, +1 all of the other. */
  balance: number;
  bypass: boolean;
  /** Play presets at full level, without their headroom cut; the limiter keeps the peaks in. */
  loud: boolean;
  library: NamedPreset[];
  /** Which channel an app belongs on, by app name. Apps on the main channel aren't listed: that is where everything plays anyway. */
  assignments: Record<string, string>;
  /** The headset's ChatMix dial sets the balance between the main channel and the second one. */
  dial: boolean;
  /** Show the balance on the headset's display while the dial turns. */
  display: boolean;
  /** What the headset's display shows the rest of the time, and how it is kept from burning in. */
  screen: ScreenSettings;
  /** The user's choices for a headset's settings, by "model:key". Headsets don't report them, so they are sent again whenever the headset appears. */
  headsetSettings: Record<string, number>;
  /** Let an AI agent in through the local MCP endpoint. The token is made the first time this is switched on. */
  agent: boolean;
  agentToken: string;
  mic: SavedMic;
}

export interface SettingsStore {
  load(): Saved;
  save(saved: Saved): void;
}

/** What a settings file starts from: nothing chosen yet. */
export const EMPTY: Saved = { source: null, outputs: [], running: false, autoSwitch: true, chosen: null, hotkeys: true, channels: {}, balance: 0, bypass: false, loud: false, library: [], assignments: {}, dial: true, display: true, screen: DEFAULT_SCREEN, headsetSettings: {}, agent: false, agentToken: "", mic: { device: null, on: false, strength: 1, volumeDb: 0, eq: FLAT, monitor: false } };

/** 0.1.x stored a single route with one global preset. */
function fromRoute(raw: Record<string, any>): Record<string, any> {
  if (raw.outputs || !raw.route) return raw;
  return { bypass: raw.bypass, library: raw.library, running: true, outputs: [{ id: raw.route.to, name: "", presetName: raw.presetName ?? "Flat", preset: raw.preset }] };
}

/**
 * Until 0.2.0 the sound preset sat on the output, and a channel could name a second one that ran
 * in series with it: two curves and two preamps, 10 dB quieter than anyone meant. The sound now
 * belongs to the channel alone. A channel that had picked its own keeps it; otherwise the main
 * channel inherits what the first output was playing.
 */
export function migrate(stored: Record<string, any>): Partial<Saved> {
  const raw = fromRoute(stored);
  const old: Record<string, any>[] = raw.outputs ?? [];
  if (!old.some((o) => "preset" in o) && !Object.values<Record<string, any>>(raw.channels ?? {}).some((c) => !c.preset)) return raw;
  const named = [...BUILTIN, ...(raw.library ?? [])] as NamedPreset[];
  const channels: Record<string, SavedChannel> = {};
  for (const [key, c] of Object.entries<Record<string, any>>({ main: {}, ...raw.channels })) {
    const picked = named.find((n) => n.name === c.presetName);
    const sound =
      c.preset ? { presetName: c.presetName ?? "Flat", preset: c.preset }
      : picked ? { presetName: picked.name, preset: picked.preset }
      : key === "main" && old[0]?.preset ? { presetName: old[0].presetName ?? "Flat", preset: old[0].preset }
      : DEFAULT_CHANNEL;
    channels[key] = { volume: c.volume ?? 1, muted: c.muted ?? false, presetName: sound.presetName, preset: sound.preset };
  }
  return { ...raw, channels, outputs: old.map((o) => ({ id: o.id, name: o.name, correction: o.correction })) };
}

/**
 * The channels after an output with rules starts playing, and the unsaved edits that had to be kept
 * as presets first. Null: nothing changes. A channel already on the rule's preset, edited or not,
 * is left alone, and a rule naming a preset that is gone is skipped.
 */
export function followOutput(channels: Record<string, SavedChannel>, rules: Record<string, string> | undefined, find: (name: string) => Preset | null): { channels: Record<string, SavedChannel>; backups: NamedPreset[] } | null {
  const next = { ...channels };
  const backups: NamedPreset[] = [];
  for (const [key, name] of Object.entries(rules ?? {})) {
    const channel = channels[key] ?? DEFAULT_CHANNEL;
    const preset = name === "Flat" ? FLAT : find(name);
    if (!preset || channel.presetName.replace(/ \(edited\)$/, "") === name) continue;
    if (channel.presetName.endsWith(" (edited)")) backups.push({ name: `${channel.presetName.replace(/ \(edited\)$/, "")} (before switching output)`, preset: channel.preset });
    next[key] = { ...channel, presetName: name, preset };
  }
  return backups.length || Object.keys(next).some((k) => next[k] !== channels[k]) ? { channels: next, backups } : null;
}

export function localSettings(key = "freeseries"): SettingsStore {
  return {
    load() {
      try {
        const raw = migrate(JSON.parse(localStorage.getItem(key) ?? "{}"));
        const mic = { ...EMPTY.mic, ...raw.mic };
        const old = raw.mic as { suppress?: boolean } | undefined;
        if (old && "suppress" in old) mic.strength = old.suppress ? 1 : 0; // 0.3.x had a switch
        return { ...EMPTY, ...raw, mic };
      } catch {
        return EMPTY; // unreadable settings start fresh rather than block the app
      }
    },
    save: (saved) => localStorage.setItem(key, JSON.stringify(saved)),
  };
}

// ---- Linux: the daemon owns settings.json (plan §15, WP20) --------------------------------------

/** How a command reaches the daemon: api.ts's `transport()`. */
export type Rpc = (cmd: string, args?: Record<string, unknown>) => Promise<any>;

/** The top-level keys of `next` whose value differs from `prev`'s, whole (the daemon's patch is a shallow merge). */
export function changedKeys(prev: Record<string, unknown>, next: Record<string, unknown>): Record<string, unknown> {
  const patch: Record<string, unknown> = {};
  for (const key of Object.keys(next)) if (JSON.stringify(next[key]) !== JSON.stringify(prev[key])) patch[key] = next[key];
  return patch;
}

/** What the daemon pushes and reconnects; both optional (tests run without them). */
export interface DaemonHooks {
  /** `settings-changed`: the daemon (or ctl, or the agent) changed whole top-level values. */
  onChanged?(cb: (changed: Record<string, unknown>) => void): void;
  /** The daemon is reachable again (api.ts `onConnection` "connected"): unsent changes go out. */
  onConnected?(cb: () => void): void;
}

/** A settings store the daemon backs. */
export interface DaemonSettingsStore extends SettingsStore {
  /**
   * Subscribes to changes that came from the daemon (`settings-changed`), after they were merged into
   * `load()`. The owner of the React state (App.tsx) applies them there; until it does, its next change
   * to such a key sends its stale whole value back (the daemon's merge is shallow).
   */
  onChange(cb: (changed: Partial<Saved>) => void): () => void;
  /** Resolves when everything saved so far was acknowledged, or rejects when the daemon cannot be reached. */
  flush(): Promise<void>;
}

/**
 * Settings kept by the daemon (hello.owns has "settings"). `state_get` answers once, here; after that
 * `load()` is synchronous like localStorage's, and `save()` sends the top-level keys that changed as
 * `settings_patch` (the daemon merges, debounces and writes). A daemon with no settings file yet answers
 * `{}`: the Stage-1 localStorage, if there is any, is migrated by `local.load()` and uploaded once.
 *
 * Only what the daemon acknowledged counts as sent: a patch that failed (the daemon restarting) is
 * diffed again, and resent, at the next `save()` or when the daemon is reachable again. One patch is in
 * flight at a time; changes made meanwhile go out together after it.
 */
export async function daemonSettings(invoke: Rpc, local: SettingsStore & { has(): boolean } = localSettingsWithHas(), hooks: DaemonHooks = {}): Promise<DaemonSettingsStore> {
  const state = await invoke("state_get");
  let acked: Saved; // what the daemon is known to hold
  if (state && typeof state === "object" && Object.keys(state).length) acked = { ...EMPTY, ...state };
  else if (local.has()) {
    acked = local.load();
    await invoke("settings_patch", { patch: acked });
  } else acked = EMPTY;
  let current: Saved = acked;
  let inflight: Promise<void> | null = null;
  const listeners = new Set<(changed: Partial<Saved>) => void>();

  const send = (): Promise<void> => {
    if (inflight) return inflight;
    const patch = changedKeys({ ...acked }, { ...current });
    if (!Object.keys(patch).length) return Promise.resolve();
    const run = invoke("settings_patch", { patch }).then(() => {
      acked = { ...acked, ...patch } as Saved;
    });
    inflight = run.then(
      () => {
        inflight = null;
        return send(); // what changed while it was in flight
      },
      (e) => {
        inflight = null;
        throw e;
      },
    );
    return inflight;
  };

  hooks.onChanged?.((changed) => {
    acked = { ...acked, ...changed } as Saved;
    current = { ...current, ...changed } as Saved;
    listeners.forEach((cb) => cb(changed as Partial<Saved>));
  });
  hooks.onConnected?.(() => void send().catch(() => {}));
  return {
    load: () => current,
    save(saved) {
      current = saved;
      send().catch(() => {}); // unacknowledged keys are diffed again next time
    },
    onChange(cb) {
      listeners.add(cb);
      return () => void listeners.delete(cb);
    },
    flush: () => send(),
  };
}

function localSettingsWithHas(key = "freeseries"): SettingsStore & { has(): boolean } {
  return { ...localSettings(key), has: () => localStorage.getItem(key) !== null };
}

async function tauriHooks(): Promise<DaemonHooks> {
  const { listen } = await import("@tauri-apps/api/event");
  const { onConnection } = await import("./api.ts");
  return {
    onChanged: (cb) => void listen<Record<string, unknown>>("settings-changed", (e) => cb(e.payload)),
    onConnected: (cb) => void onConnection((state) => state === "connected" && cb()),
  };
}

/** True when `chooseSettings` found no daemon (Linux, in the app): the page reloads once it is there. */
export let daemonDown = false;

/** The settings store for this run: the daemon's on Linux when it owns the area, else localStorage. */
export async function chooseSettings(): Promise<SettingsStore> {
  const { platform } = await import("./platform.ts");
  if (platform !== "linux" || !("__TAURI_INTERNALS__" in globalThis)) return localSettings();
  const { transport } = await import("./api.ts");
  const invoke = await transport();
  let owns = false;
  try {
    const hello = await invoke("hello", { client: "ui" });
    owns = Array.isArray(hello?.owns) && hello.owns.includes("settings");
  } catch {
    // No daemon yet (a window started while it restarts): this page is a placeholder. main.tsx reloads it
    // when the client connects; App waits (owns stays unknown), so nothing here reaches the daemon.
    daemonDown = true;
  }
  // The daemon owns settings: a failing state_get or upload is an error, not a quiet switch to localStorage
  // (which the daemon would never see).
  if (owns) return await daemonSettings(invoke, undefined, await tauriHooks());
  // A placeholder page (no daemon yet) must not write localStorage: the reload would upload it as a Stage 1 migration.
  if (daemonDown) { const mem = localSettings(); return { load: () => mem.load(), save() {} }; }
  return localSettings();
}
