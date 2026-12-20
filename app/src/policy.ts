// The UI's audio policy as pure functions. App.tsx had these inline as closures; they moved here
// unchanged so that Node can run them without React: app/scripts/export-fixtures.ts writes golden
// fixtures from them, and the Linux daemon's Rust port of each area is tested against those (plan §15).
// What App does with a result (which setter, which API call, on which change) stays in App.tsx.
//
// Every runtime import names its .ts file, so Node runs this module as it is.

import type { AudioApp, AutoEqEntry, Device, HeadsetFeatures, HeadsetState, Plan, Preset, Status } from "./api";
import type { Platform } from "./platform";
import type { VirtualChannel } from "./devices";
import type { NamedPreset, SavedChannel, SavedMic, SavedOutput } from "./store";
import type { TrayState } from "./tray";
import { adoptRenamed, findVirtualDevice, isCable, sameDevice, shortName, virtualChannels } from "./devices.ts";
import { levelMatch } from "./eqmath.ts";
import { DEFAULT_CHANNEL, FLAT, followOutput } from "./store.ts";

// ---- Which side runs the policy ---------------------------------------------------------------

/**
 * The areas of the policy (§15). On Linux the daemon's `hello` lists in `owns` the ones it runs
 * itself; the UI skips its own code for those. Windows has no daemon: the UI runs every area.
 */
export const POLICY_AREAS = ["settings", "plan", "placement", "dial", "tray", "hotkeys", "screen", "agent", "autoeq"] as const;
export type PolicyArea = (typeof POLICY_AREAS)[number];

/** The daemon runs none of them: Windows, the browser preview, and Linux Stage 1. */
export const NO_AREAS: readonly PolicyArea[] = Object.freeze([]);

/** What the UI knows when it starts. Null: Linux in the Tauri window, where the daemon's `hello` tells. */
export function ownsAtStart(platform: Platform, inTauri: boolean): readonly PolicyArea[] | null {
  return platform === "linux" && inTauri ? null : NO_AREAS;
}

/** `owns` of a `hello` reply: the known areas it lists, in `POLICY_AREAS` order. Anything else owns none. */
export function ownedAreas(hello: unknown): readonly PolicyArea[] {
  const owns = typeof hello === "object" && hello !== null ? (hello as { owns?: unknown }).owns : undefined;
  if (!Array.isArray(owns)) return NO_AREAS;
  const known = POLICY_AREAS.filter((area) => owns.includes(area));
  return known.length ? known : NO_AREAS;
}

/** Whether the UI runs an area itself: not while it waits for the daemon to say, and not when the daemon does. */
export const uiRuns = (owns: readonly PolicyArea[] | null, area: PolicyArea): boolean => owns !== null && !owns.includes(area);

// ---- Plan: channels, gains, outputs -----------------------------------------------------------

/** A blind A/B on one channel: two presets in a random order, the louder one turned down to match. */
export interface Comparison {
  channel: string;
  presets: [NamedPreset, NamedPreset];
  playing: 0 | 1;
  revealed: boolean;
}

/** The virtual device is found by name (Windows) or role (Linux); `source` only matters when that fails and the user picked one. */
export const virtualId = (devices: Device[], source: string | null): string | null => findVirtualDevice(devices)?.id ?? source;

/** One channel per FreeSeries virtual device. A manually picked cable (no FreeSeries device) is one channel too. */
export function channelsOf(devices: Device[], virtual: string | null): VirtualChannel[] {
  const found = virtualChannels(devices);
  return found.length ? found : virtual ? [{ key: "main", label: "Everything", device: devices.find((d) => d.id === virtual) ?? { id: virtual, name: "", channels: 2, sampleRate: 48000 } }] : [];
}

/**
 * A channel's linear gain. Sliders are positions; gains are their square, which is closer to how
 * loudness is heard. The balance sits between the main channel and the second one, and only ever
 * turns one side down.
 */
export function gainOf(mixer: Record<string, SavedChannel>, channels: VirtualChannel[], balance: number, key: string): number {
  const c = mixer[key] ?? DEFAULT_CHANNEL;
  const pull = key === channels[1]?.key ? Math.min(0, balance) : key === "main" ? Math.min(0, -balance) : 0;
  return c.muted ? 0 : (c.volume * (1 + pull)) ** 2;
}

/** dB to turn the two presets of a comparison by so they play equally loud. Null: no comparison. */
export const matchDbOf = (comparison: Comparison | null, loud: boolean): [number, number] | null =>
  comparison ? levelMatch(comparison.presets[0].preset, comparison.presets[1].preset, loud) : null;

/** What every channel plays: its own sound, or on the channel under test the preset playing, level matched. */
export function plannedChannels(channels: VirtualChannel[], mixer: Record<string, SavedChannel>, balance: number, comparison: Comparison | null, matchDb: [number, number] | null): Plan["channels"] {
  return channels.map((c) => {
    const testing = comparison?.channel === c.key ? comparison : null;
    return {
      id: c.key,
      from: c.device.id,
      volume: gainOf(mixer, channels, balance, c.key) * (testing && matchDb ? 10 ** (matchDb[testing.playing] / 20) : 1),
      preset: testing ? testing.presets[testing.playing].preset : (mixer[c.key] ?? DEFAULT_CHANNEL).preset,
    };
  });
}

/** The output picked by hand goes first; the order still stands behind it, so audio has somewhere to go when it switches off. */
export const orderedOutputs = <T extends { id: string }>(outputs: T[], chosen: string | null): T[] => [...outputs.filter((o) => o.id === chosen), ...outputs.filter((o) => o.id !== chosen)];

/** With switching off the engine only ever hears about the first output, so it can't move. */
export const plannedOutputs = <T>(ordered: T[], autoSwitch: boolean): T[] => (autoSwitch ? ordered : ordered.slice(0, 1));

/** The output playing now. */
export const activeOutput = (status: Status): string | undefined => (status.state === "running" ? status.output : undefined);

/**
 * Off the first output, or the mic failing: Windows may have re-detected the device under a new id,
 * which only a fresh list shows. App looks every 5 s while this holds.
 */
export const isSearching = (running: boolean, ordered: { id: string }[], activeNow: string | undefined, micOn: boolean, micError: string | null): boolean =>
  (running && !!ordered[0] && activeNow !== ordered[0].id) || (micOn && !!micError);

/** The corrections of the outputs that are planned but not playing: part of the plan's shape. */
export const idleCorrections = (planned: SavedOutput[], activeNow: string | undefined): (Preset | undefined)[] => planned.filter((o) => o.id !== activeNow).map((o) => o.correction?.preset);

/**
 * The plan as text: a new plan is sent only when this changes, and a plan whose devices are
 * unchanged retunes the running session. Null: nothing to play (stopped, no channel or no output).
 */
export const planShape = (running: boolean, channels: Plan["channels"], planned: SavedOutput[], idle: (Preset | undefined)[]): string | null =>
  running && channels.length && planned.length ? `${JSON.stringify(channels)}|${planned.map((o) => o.id).join("|")}|${JSON.stringify(idle)}` : null;

/** The plan sent to the engine. */
export const planOf = (channels: Plan["channels"], planned: SavedOutput[]): Plan => ({ channels, outputs: planned.map((o) => ({ id: o.id, preset: o.correction?.preset ?? FLAT })) });

/**
 * A saved output whose device came back under a new id (`adoptRenamed`) takes the new id, and the
 * output picked by hand follows it. Null: nothing moved. `chosen` is only there when it changes.
 */
export function adoptOutputs(outputs: SavedOutput[], chosen: string | null, devices: Device[]): { outputs: SavedOutput[]; chosen?: string } | null {
  const moved = adoptRenamed(outputs, devices);
  if (moved === outputs) return null;
  const was = outputs.findIndex((o) => o.id === chosen);
  return was >= 0 && moved[was].id !== chosen ? { outputs: moved, chosen: moved[was].id } : { outputs: moved };
}

// ---- Plan: presets that follow the output -----------------------------------------------------

/** A built-in or saved preset by name. */
export const findSound = (sounds: NamedPreset[], name: string): NamedPreset | undefined => sounds.find((n) => n.name === name);

/** Only a real change of output loads its rules, so a reconnect to the same one doesn't undo an edit. */
export const followsNow = (activeId: string | undefined, followed: string | undefined): activeId is string => !!activeId && activeId !== followed;

/** The channels after `activeId` started playing, with the unsaved edits kept as presets (`followOutput`). Null: nothing changes. */
export const followActive = (mixer: Record<string, SavedChannel>, outputs: SavedOutput[], activeId: string, sounds: NamedPreset[]) =>
  followOutput(mixer, outputs.find((o) => o.id === activeId)?.presets, (name) => findSound(sounds, name)?.preset ?? null);

/** The library with `backups` in it, each replacing a preset of the same name. */
export const mergeBackups = (library: NamedPreset[], backups: NamedPreset[]): NamedPreset[] => [...library.filter((n) => !backups.some((b) => b.name === n.name)), ...backups];

// ---- Plan: the mic path -----------------------------------------------------------------------

/** "Hear yourself" plays on the output in use, or the first one when the engine is not running. */
export const listeningOutput = (status: Status, outputs: SavedOutput[], chosen: string | null): string | undefined =>
  status.state === "running" ? status.output : (outputs.find((o) => o.id === chosen) ?? outputs[0])?.id;

export const monitorOutput = (mic: SavedMic, listening: string | undefined): string | null => (mic.monitor ? (listening ?? null) : null);

/** The mic path: from the picked mic into the cable's input end. Null: off, no mic picked, or no cable. */
export const micRoute = (mic: SavedMic, cable: Device | undefined, monitor: string | null): { from: string; into: string; monitor: string | null } | null =>
  mic.on && mic.device && cable ? { from: mic.device, into: cable.id, monitor } : null;

/**
 * The mic as listed now. A headset re-detected over USB comes back as a new mic ("8-" for "7-");
 * the old id stays listed as unplugged and fails to open for ever, so the mic is followed by name.
 * Returns the fields that change; null: none.
 */
export function followMic(mics: Device[], mic: SavedMic): Pick<SavedMic, "deviceName"> | Pick<SavedMic, "device" | "deviceName"> | null {
  const listed = mics.find((d) => d.id === mic.device);
  if (listed) return listed.name !== mic.deviceName ? { deviceName: listed.name } : null;
  const was = mic.deviceName;
  const same = mic.device && was ? mics.find((d) => !isCable(d) && sameDevice(d.name, was)) : undefined;
  return same ? { device: same.id, deviceName: same.name } : null;
}

// ---- Plan: the channel being edited, and what changes its sound -------------------------------

/** The output whose correction is shown and changed: the one that is playing, or the preferred one while stopped. */
export const editingOutput = (outputs: SavedOutput[], activeId: string | undefined): SavedOutput | undefined => outputs.find((o) => o.id === activeId) ?? outputs[0];

/** The channel whose page is open, and what the hotkeys and the tray switch. */
export const editingChannelOf = (channels: VirtualChannel[], editingKey: string): VirtualChannel | undefined => channels.find((c) => c.key === editingKey) ?? channels[0];

export const soundOf = (mixer: Record<string, SavedChannel>, channel: VirtualChannel | undefined): SavedChannel => (channel && mixer[channel.key]) ?? DEFAULT_CHANNEL;

/** A channel with a new curve. Its name: "Flat" when there is nothing to it, the given name, or the old name marked "(edited)". */
export function withPreset(sound: SavedChannel, next: Preset, name?: string): SavedChannel {
  const was = sound.presetName;
  const presetName = !next.bands.length && !next.preampDb ? "Flat" : (name ?? (was.endsWith(" (edited)") || was === "Flat" ? was : `${was} (edited)`));
  return { ...sound, preset: next, presetName };
}

/** The preset after (`next-sound`) or before (`previous-sound`) the channel's own, round the list. */
export function stepSound(sounds: NamedPreset[], sound: SavedChannel, action: string): NamedPreset {
  const at = sounds.findIndex((n) => n.name === sound.presetName.replace(/ \(edited\)$/, ""));
  return sounds[(at + (action === "next-sound" ? 1 : sounds.length - 1)) % sounds.length];
}

/** An agent's write. A curve tuned by hand that was never saved goes into the presets first, so it can't be lost. `library`: null when unchanged. */
export function replaceSound(mixer: Record<string, SavedChannel>, library: NamedPreset[], key: string, name: string, preset: Preset): { library: NamedPreset[] | null; mixer: Record<string, SavedChannel> } {
  const channel = mixer[key] ?? DEFAULT_CHANNEL;
  let kept: NamedPreset[] | null = null;
  if (channel.presetName.endsWith(" (edited)")) {
    const backup = `${channel.presetName.replace(/ \(edited\)$/, "")} (before agent)`;
    kept = [...library.filter((n) => n.name !== backup), { name: backup, preset: channel.preset }];
  }
  return { library: kept, mixer: { ...mixer, [key]: { ...channel, presetName: name, preset } } };
}

/** Keeps a channel's sound in the library under `name`, and the channel takes that name. */
export function savePreset(mixer: Record<string, SavedChannel>, library: NamedPreset[], key: string, name: string): { library: NamedPreset[]; mixer: Record<string, SavedChannel> } {
  const channel = mixer[key] ?? DEFAULT_CHANNEL;
  return { library: [...library.filter((n) => n.name !== name), { name, preset: channel.preset }], mixer: { ...mixer, [key]: { ...channel, presetName: name } } };
}

/** The library with a curve kept under `name`, replacing one of the same name. */
export const saveCurve = (library: NamedPreset[], name: string, preset: Preset): NamedPreset[] => [...library.filter((n) => n.name !== name), { name, preset }];

/** A new comparison. `random` is Math.random(): below 0.5 `a` is 1. */
export function startedComparison(channel: string, a: NamedPreset, b: NamedPreset, random: number): Comparison {
  const presets: [NamedPreset, NamedPreset] = random < 0.5 ? [a, b] : [b, a];
  return { channel, presets, playing: 0, revealed: false };
}

/** What ending a comparison reports. `keep`: 0 or 1, the one loaded into the channel. */
export const comparisonResult = (comparison: Comparison, keep: 0 | 1 | null): { one: string; two: string; kept: string | null } => ({
  one: comparison.presets[0].name,
  two: comparison.presets[1].name,
  kept: keep === null ? null : comparison.presets[keep].name,
});

/** The mixer with a named preset loaded into one channel. */
export const withSound = (mixer: Record<string, SavedChannel>, key: string, named: NamedPreset): Record<string, SavedChannel> => ({ ...mixer, [key]: { ...(mixer[key] ?? DEFAULT_CHANNEL), presetName: named.name, preset: named.preset } });

/** Leaving the channel ends its test: a way in has a way out, and nothing keeps playing a preset nobody sees. */
export const stillComparing = (comparison: Comparison | null, view: string, editingKey: string): Comparison | null =>
  comparison && (view !== "channel" || comparison.channel !== editingKey) ? null : comparison;

/** The preset a channel loads whenever this output starts playing. Null removes the rule. */
export const withRule = (outputs: SavedOutput[], outputId: string, key: string, name: string | null): SavedOutput[] =>
  outputs.map((o) => {
    if (o.id !== outputId) return o;
    const { [key]: _, ...rest } = o.presets ?? {};
    return { ...o, presets: name === null ? rest : { ...rest, [key]: name } };
  });

export const withCorrection = (outputs: SavedOutput[], outputId: string, correction: SavedOutput["correction"]): SavedOutput[] => outputs.map((o) => (o.id === outputId ? { ...o, correction } : o));

// ---- Tray -------------------------------------------------------------------------------------

/** What the tray's menu shows: the same state as the pages. */
export const trayState = (s: { outputs: SavedOutput[]; listening: string | undefined; sounds: NamedPreset[]; sound: SavedChannel; bypass: boolean; running: boolean; cable: Device | undefined; mic: SavedMic }): TrayState => ({
  outputs: s.outputs.map((o) => ({ id: o.id, name: shortName(o.name) })),
  listening: s.listening,
  sounds: s.sounds.map((n) => n.name),
  sound: s.sound.presetName,
  bypass: s.bypass,
  running: s.running,
  micOn: s.cable && s.mic.device ? s.mic.on : null,
});

// ---- AutoEq -----------------------------------------------------------------------------------

/** Headphones whose name holds every word of the query, in index order, at most `limit`. */
export function matchHeadphones(index: AutoEqEntry[], query: string, limit: number): string[] {
  const words = query.toLowerCase().split(/\s+/).filter(Boolean);
  return index.filter((e) => words.every((w) => e.name.toLowerCase().includes(w))).slice(0, limit).map((e) => e.name);
}

// ---- Placement --------------------------------------------------------------------------------

/**
 * One placement round over the apps listed now. Pins from before FreeSeries kept track (or made in
 * Windows' own volume mixer) are taken over once, the first time any app is listed (`adopted` turns
 * true): each app on another channel's device with no assignment yet. `take`: those, app name to
 * channel key, null when there are none. `assign`: [pid, device id] in list order, each assigned app
 * not on its channel's device yet (by the assignments as they were, not with `take`).
 */
export function placeRound(found: AudioApp[], assignments: Record<string, string>, channels: VirtualChannel[], adopted: boolean): { adopted: boolean; take: Record<string, string> | null; assign: [number, string][] } {
  const extra = channels.slice(1);
  let take: Record<string, string> | null = null;
  if (!adopted && found.length) {
    adopted = true;
    const pins = Object.fromEntries(found.flatMap((a) => (extra.find((c) => c.device.id === a.device) && !assignments[a.name] ? [[a.name, extra.find((c) => c.device.id === a.device)!.key]] : [])));
    if (Object.keys(pins).length) take = pins;
  }
  const assign: [number, string][] = [];
  for (const app of found) {
    const target = extra.find((c) => c.key === assignments[app.name])?.device.id;
    if (target && app.device !== target) assign.push([app.pid, target]);
  }
  return { adopted, take, assign };
}

/** The assignments with the pins taken over under them: a choice already made wins. */
export const withAdopted = (assignments: Record<string, string>, take: Record<string, string>): Record<string, string> => ({ ...take, ...assignments });

/** An app moved to a channel by hand (Mixer). The main channel is where everything plays anyway, so it isn't listed. */
export function assignApp(assignments: Record<string, string>, name: string, key: string): Record<string, string> {
  const { [name]: _, ...rest } = assignments;
  return key === "main" ? rest : { ...rest, [name]: key };
}

// ---- Dial and headset settings ----------------------------------------------------------------

/** The headset's ChatMix dial as the balance: both sides full in the middle, turning it takes one side down. Null: no change. */
export function dialBalance(game: number | null, chat: number | null, dialOn: boolean): number | null {
  if (game === null || chat === null || !dialOn) return null;
  const turned = chat - game;
  return Math.abs(turned) < 0.03 ? 0 : turned;
}

/** The user's choices to send a headset again when it appears, since it doesn't report them. [key, value], in its settings' order. */
export function resendSettings(found: HeadsetFeatures | null, chosen: Record<string, number>): [string, number][] {
  const out: [string, number][] = [];
  for (const s of found?.settings ?? []) {
    const value = chosen[`${found!.model}:${s.key}`];
    if (value !== undefined) out.push([s.key, value]);
  }
  return out;
}

/** A setting picked on the Plugins page, kept by "model:key". Null: no headset to set it on. */
export const chooseSetting = (chosen: Record<string, number>, features: HeadsetFeatures | null, key: string, value: number): Record<string, number> | null =>
  features ? { ...chosen, [`${features.model}:${key}`]: value } : null;

/** The headset as the agent sees it: its model and what FreeSeries set on it, by label. Null while none is online. */
export function headsetReport(features: HeadsetFeatures | null, headset: Pick<HeadsetState, "online"> | undefined, chosen: Record<string, number>): { model: string; settings: Record<string, string> } | null {
  return features && headset?.online
    ? {
        model: features.model,
        settings: Object.fromEntries(
          features.settings.flatMap((s) => {
            const value = chosen[`${features.model}:${s.key}`];
            return value === undefined ? [] : [[s.label, s.names[value - s.min] ?? String(value)]];
          }),
        ),
      }
    : null;
}
