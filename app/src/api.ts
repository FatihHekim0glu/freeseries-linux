import type { TrayItem } from "./tray";
import type { NamedPreset } from "./store";
import { platform } from "./platform.ts";
export type { TrayItem } from "./tray";
// Everything the UI needs from outside the webview goes through these interfaces. The Tauri
// implementations are built in main.tsx; a browser preview (plain `npm run dev`) gets the mocks.

export type Kind = "peak" | "lowShelf" | "highShelf";
export interface Band { kind: Kind; fc: number; gainDb: number; q: number }
export interface Preset { preampDb: number; bands: Band[] }
/** `spatial`: spatial sound (Atmos, DTS, Sonic) is switched on for it in Windows. */
export interface Device { id: string; name: string; channels: number; sampleRate: number; spatial?: boolean; role?: DeviceRole }
/** What one of our own devices is for (Linux only; the daemon sends it). Everything else has no role. */
export type DeviceRole = "main" | "media" | "chat" | "mic" | "micFeed";
/** The virtual device apps play into, and the real outputs in order of preference, each with its own EQ. */
export interface Plan {
  /** One per virtual device apps play into, each with its own volume (0 to 1, linear) and EQ. Mixed together. */
  channels: { id: string; from: string; volume: number; preset: Preset }[];
  outputs: { id: string; preset: Preset }[];
}
export type Status = { state: "stopped" } | { state: "running"; output: string } | { state: "reconnecting"; error: string };
export interface Snapshot { status: Status; bypass: boolean }

/** A blind A/B as the daemon holds it (Linux, when it owns the plan): `playing` is 0 or 1, the same shape as `policy.ts` `Comparison`. */
export interface ComparisonState { channel: string; presets: [NamedPreset, NamedPreset]; playing: 0 | 1; revealed: boolean }
export interface ComparisonResult { one: string; two: string; kept: string | null }

export interface EngineApi {
  listOutputs(): Promise<Device[]>;
  snapshot(): Promise<Snapshot>;
  /** `null` stops audio. The engine plays on the first output that is switched on and moves by itself. */
  setPlan(plan: Plan | null): Promise<void>;
  /** Live EQ edit for the output that is playing. */
  setPreset(preset: Preset): Promise<void>;
  setBypass(bypass: boolean): Promise<void>;
  /** Presets play without their headroom cut; a limiter keeps the peaks in. */
  setLoud(loud: boolean): Promise<void>;
  /** Turns the analyser tap on or off. It only costs anything while it's on. */
  setAnalysing(on: boolean): Promise<void>;
  /** dBFS per log-spaced band from 20 Hz to 20 kHz of what is playing, or null while the analyser is off. */
  spectrum(bands: number): Promise<number[] | null>;
  /** The same for one channel, before its own EQ or after it. Null while the analyser is off or the channel isn't playing through FreeSeries. */
  channelSpectrum(channel: string, afterEq: boolean, bands: number): Promise<number[] | null>;
  /** Plays the ear test's signal in place of everything else; null puts the audio back. Levels are RMS dBFS. */
  setProbe(tone: { hz: number; db: number; referenceDb: number } | null): Promise<void>;
  /** Peak level per channel key, and "out" for the mix, since the last call. Linear: 1 is full scale. */
  levels(): Promise<Record<string, number>>;
  parsePreset(text: string): Promise<Preset>;
  // Linux, when the daemon owns the plan: the blind A/B lives there (`begin_comparison` and friends).
  /** `random` (Math.random(): below 0.5 keeps the order) is the daemon's own draw when left out. Resolves to the comparison as the daemon holds it. */
  beginComparison?(c: { channel: string; a: NamedPreset; b: NamedPreset; random?: number }): Promise<ComparisonState>;
  updateComparison?(change: { playing?: 0 | 1; revealed?: boolean }): Promise<void>;
  /** `keep`: 0 or 1, as heard; null keeps neither. Null when none was running. */
  finishComparison?(keep: 0 | 1 | null): Promise<ComparisonResult | null>;
  /** The comparison running now, or null. */
  comparison?(): Promise<ComparisonState | null>;
  /** The `comparison` event: after every change, including an agent's start and end. */
  onComparison?(onChange: (c: ComparisonState | null) => void): Promise<() => void>;
  /** The `devices` event: the daemon's device list may have changed (coalesced). List outputs and mics again. */
  onDevices?(onChange: () => void): Promise<() => void>;
}

export type ResizeDirection = "North" | "South" | "East" | "West" | "NorthEast" | "NorthWest" | "SouthEast" | "SouthWest";

export interface WindowApi {
  minimize(): void;
  toggleMaximize(): void;
  close(): void;
  /** Linux: the window has no frame, so the CSS resize edges (`ResizeEdges.tsx`) start the resize. */
  startResize?(direction: ResizeDirection): void;
  /** Linux: closes the window for good even where closing only hides it (needs `core:window:allow-destroy`). */
  destroy?(): void;
}

export interface SetupApi {
  /** Installs the virtual audio device. Windows asks for permission first; rejects with a readable reason. */
  installDevice(): Promise<string[]>;
  /** Names the device's endpoint "FreeSeries". No prompt. */
  nameDevice(): Promise<string[]>;
  /** Installs the virtual device for one more channel (Media, then Chat). Windows asks for permission. */
  addChannelDevice(): Promise<string[]>;
  openSoundSettings(): Promise<void>;
  /** Linux: makes the FreeSeries device the default output. */
  makeDefault(): Promise<void>;
  /** Id of the output Windows plays to by default. */
  defaultOutput(): Promise<string | null>;
}

export interface About { version: string; commit: string; dev: boolean }

export interface InfoApi {
  about(): Promise<About>;
  /** Seconds since the keyboard or mouse was last touched. */
  idleSeconds(): Promise<number>;
  // Linux: the page the window was asked to open (`--page ear|compare`, or the `page` of a raise).
  /** Taken once: the page of the launch command line, or null. */
  launchPage?(): Promise<string | null>;
  onPage?(onPage: (page: string) => void): Promise<() => void>;
}

/** What a headset says about itself beyond audio. Fields it can't report stay null. */
export interface HeadsetState {
  model: string | null;
  online: boolean | null;
  /** 0 to 1. */
  battery: number | null;
  micMuted: boolean | null;
  /** The headset's own volume knob, 0 to 1. Null until it has been turned. */
  volume: number | null;
  /** Game and chat side of a ChatMix dial, each 0 to 1: both full in the middle. */
  dial: [number, number] | null;
  /** Counts what the device said by itself that we can't read: someone is doing something at it that we don't follow. */
  activity: number;
}

/** What a headset model can do. The Settings page builds that headset's section from this. */
export interface HeadsetFeatures {
  model: string;
  dial: boolean;
  /** `names`: what the values are called, from `min` up. Empty: a plain level. */
  settings: { key: string; label: string; min: number; max: number; names: string[] }[];
  /** Width and height of a 1-bit display we may draw on. */
  display: [number, number] | null;
}

export interface HeadsetApi {
  state(): Promise<HeadsetState>;
  /** Null: no headset we know is plugged in. */
  features(): Promise<HeadsetFeatures | null>;
  set(key: string, value: number): Promise<void>;
  /** One bit per pixel, row by row, most significant bit first. */
  draw(bits: Uint8Array): Promise<void>;
  /** Gives the display back to the headset's own UI. */
  releaseDisplay(): Promise<void>;
  /** Have the dial report its position to us instead of the hardware using it by itself. */
  setDial(enabled: boolean): Promise<void>;
  subscribe(onChange: (state: HeadsetState) => void): Promise<() => void>;
  // Linux only (the daemon's hidraw code): who may drive the headset.
  access?(): Promise<HeadsetAccess>;
  onAccess?(onChange: (access: HeadsetAccess) => void): Promise<() => void>;
  /** Stops Arctis Sound Manager's units (`asm_takeover`), so FreeSeries gets the headset. */
  takeOver?(): Promise<void>;
}

/** Linux: what the daemon may do with the headset. `readOnly` and `monitor`: another program (Arctis Sound Manager) holds it. */
export type HeadsetAccess = "absent" | "noPermission" | "owner" | "readOnly" | "monitor";

/** The way in for an AI agent: a local MCP endpoint whose messages are answered by the UI (`agent.ts`). */
export interface AgentApi {
  /** Opens or closes the endpoint. Resolves to its URL while open. Rejects when the port is taken. */
  setEnabled(enabled: boolean, token: string): Promise<string | null>;
  /** `answer` gets every JSON-RPC message and resolves to the response, or null for a notification. */
  subscribe(answer: (message: string) => Promise<string | null>): Promise<() => void>;
  // Linux, when the daemon runs the agent area: it opens the endpoint from the settings and says how that went.
  status?(): Promise<AgentStatus>;
  onStatus?(onChange: (status: AgentStatus) => void): Promise<() => void>;
}

export interface AgentStatus { url: string | null; error: string | null }

export type HotkeyAction = "previous-sound" | "next-sound" | "bypass";

export interface HotkeyApi {
  /** Turns the global shortcuts on or off. Resolves to the ones another program already owns. */
  setEnabled(enabled: boolean): Promise<string[]>;
  /** Calls `onAction` when a shortcut is pressed, in any app. Resolves to the unsubscribe function. */
  subscribe(onAction: (action: HotkeyAction) => void): Promise<() => void>;
  // Linux, when the daemon runs the hotkeys: what the portal bound (`hotkeys_state`, event `hotkeys`).
  state?(): Promise<HotkeyState>;
  onState?(onChange: (state: HotkeyState) => void): Promise<() => void>;
}

/** The keys the desktop really bound, by action id; `refused` are the labels of the ones with no key; `hint` says where to set one. */
export interface HotkeyState { bound: { id: string; trigger: string }[]; refused: string[]; hint?: string }

/** The tray icon's right-click menu. The UI owns it: see `tray.ts` for what goes in. */
export interface TrayApi {
  /** Replaces the items between Open and Quit. */
  setMenu(items: TrayItem[]): Promise<void>;
  /** Calls `onPick` with the id of the item clicked. Resolves to the unsubscribe function. */
  subscribe(onPick: (id: string) => void): Promise<() => void>;
}

/** An app with an audio session. `device` is where it is pinned; null means it follows the Windows default. */
/** Raw pixels of an app icon: `width * height * 4` RGBA bytes. */
export interface Icon { width?: number; height?: number; rgba?: number[]; /** Linux: a `data:image/png|svg+xml;base64,…` URL. */ url?: string }
/** What `app_icon` may return: Windows raw pixels, Linux an `{ url }` object or the data URL itself. */
export type IconReply = Icon | string

export interface AudioApp { pid: number; name: string; path: string; device: string | null }

/** Which app plays into which device: the per-app output setting of the Windows volume mixer. */
export interface AppsApi {
  list(): Promise<AudioApp[]>;
  /** Pins an app to a device; `null` lets it follow the default again. Windows remembers it per app. */
  assign(pid: number, device: string | null): Promise<void>;
  /** The icon Windows shows for that executable, or null. */
  icon(path: string): Promise<IconReply | null>;
}

export interface StartupApi {
  startsWithWindows(): Promise<boolean>;
  /** Rejects with a readable message when it can't be changed (e.g. a development build). */
  setStartsWithWindows(enabled: boolean): Promise<void>;
}

export type LogLevel = "info" | "warn" | "error";
export interface LogEntry { level: LogLevel; message: string }

export interface LogApi {
  /** Calls `onEntry` for every engine log line from now on. Resolves to the unsubscribe function. */
  subscribe(onEntry: (entry: LogEntry) => void): Promise<() => void>;
  openFolder(): Promise<void>;
}

export interface AutoEqEntry { name: string; source: string; path: string }

/** The AutoEq headphone database on GitHub. Fetched on demand, nothing is bundled. */
export interface AutoEqApi {
  index(): Promise<AutoEqEntry[]>;
  fetchPreset(entry: AutoEqEntry): Promise<string>;
}

/** `notice`: Linux, something the person should know although the path runs (e.g. "Noise reduction needs 48 kHz"). */
export interface MicSnapshot { running: boolean; error: string | null; notice?: string | null }

/** The microphone path: a real mic, background noise removed, played into VB-CABLE, which apps see as a microphone. */
export interface MicApi {
  listMics(): Promise<Device[]>;
  /** `from` a microphone, `into` the cable's input, `monitor` an output to hear yourself on. `null` stops. A path that dies is reopened by itself. */
  setMic(route: { from: string; into: string; monitor: string | null } | null): Promise<void>;
  /** How much background noise is removed: 0 none, 1 all RNNoise can. */
  setStrength(strength: number): Promise<void>;
  /** The mic's volume, -12 to +12 dB. */
  setVolume(db: number): Promise<void>;
  setEq(preset: Preset): Promise<void>;
  /** The analyser behind `spectrum` only runs while on. */
  setAnalysing(on: boolean): Promise<void>;
  /** dBFS per log-spaced band (20 Hz to 20 kHz) of the voice as it leaves. Null while the analyser is off. */
  spectrum(bands: number): Promise<number[] | null>;
  snapshot(): Promise<MicSnapshot>;
  /** Peak of the cleaned-up voice since the last call, linear: 1 is full scale. */
  level(): Promise<number>;
  /** Windows: opens the VB-CABLE site. Linux: creates the FreeSeries Mic (`install_device`). */
  openCableSite(): Promise<void>;
}

const AUTOEQ = "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results";

export function githubAutoEq(): AutoEqApi {
  let cached: Promise<AutoEqEntry[]> | undefined;
  return {
    index: () =>
      (cached ??= fetch(`${AUTOEQ}/INDEX.md`)
        .then((r) => (r.ok ? r.text() : Promise.reject(new Error(`AutoEq index: HTTP ${r.status}`))))
        .then(parseAutoEqIndex)
        .catch((e) => {
          cached = undefined; // let the next search retry
          throw e;
        })),
    fetchPreset: async (entry) => {
      const file = `${entry.path}/${encodeURIComponent(entry.name)}%20ParametricEQ.txt`;
      const r = await fetch(`${AUTOEQ}/${file}`);
      if (!r.ok) throw new Error(`AutoEq preset: HTTP ${r.status}`);
      return r.text();
    },
  };
}

/** Lines look like `- [Name](./oratory1990/over-ear/Name) by oratory1990 on GRAS 43AG-7`. */
export function parseAutoEqIndex(markdown: string): AutoEqEntry[] {
  const entries: AutoEqEntry[] = [];
  for (const m of markdown.matchAll(/^- \[(.+?)\]\(\.\/(.+?)\)\s+by\s+(.+)$/gm)) {
    entries.push({ name: m[1], path: m[2], source: m[3].trim() });
  }
  return entries;
}

type Invoke = (cmd: string, args?: Record<string, unknown>) => Promise<any>;

/**
 * How commands reach the backend. Windows: the Tauri command of that name. Linux: the thin client has
 * one command, `rpc(cmd, args)`, that relays to the daemon over its socket; the daemon's commands and
 * events keep the Tauri names, so everything below is the same on both. Events come through `listen`
 * on both. Arguments are passed as given: Tauri turns camelCase into snake_case for Rust, the daemon
 * gets what is sent, so the one multi-word argument (`afterEq`) is camelCase on both.
 */
export async function transport(): Promise<Invoke> {
  const { invoke } = await import("@tauri-apps/api/core");
  return platform === "linux" ? (cmd, args) => invoke("rpc", { cmd, args: args ?? {} }) : (cmd, args) => invoke(cmd, args);
}

/** The thin client's connection to the daemon (Linux): "connected" or "reconnecting". Calls fail while it is down. */
export async function onConnection(onChange: (state: "connected" | "reconnecting") => void): Promise<() => void> {
  const { listen } = await import("@tauri-apps/api/event");
  return listen<string>("conn", (e) => onChange(e.payload === "connected" ? "connected" : "reconnecting"));
}

/** The daemon asks the UI to go away (tray Quit, session end). */
export async function onQuit(onQuit: () => void): Promise<() => void> {
  const { listen } = await import("@tauri-apps/api/event");
  return listen("quit", () => onQuit());
}

export async function tauriEngine(): Promise<EngineApi> {
  const invoke = await transport();
  const { listen } = await import("@tauri-apps/api/event");
  return {
    listOutputs: () => invoke("list_outputs"),
    snapshot: () => invoke("snapshot"),
    setPlan: (plan) => invoke("set_plan", { plan }),
    setPreset: (preset) => invoke("set_preset", { preset }),
    setBypass: (bypass) => invoke("set_bypass", { bypass }),
    setLoud: (loud) => invoke("set_loud", { loud }),
    setAnalysing: (on) => invoke("set_analysing", { on }),
    spectrum: (bands) => invoke("spectrum", { bands }),
    channelSpectrum: (channel, afterEq, bands) => invoke("channel_spectrum", { channel, afterEq, bands }),
    setProbe: (tone) => invoke("set_probe", { tone }),
    levels: () => invoke("levels"),
    parsePreset: (text) => invoke("parse_preset", { text }),
    ...(platform === "linux" && {
      beginComparison: (c) => invoke("begin_comparison", c),
      updateComparison: (change) => invoke("update_comparison", change).then(() => {}),
      finishComparison: (keep) => invoke("finish_comparison", { keep }),
      comparison: () => invoke("comparison"),
      onComparison: (onChange) => listen<ComparisonState | null>("comparison", (e) => onChange(e.payload)),
      onDevices: (onChange) => listen("devices", () => onChange()),
    }),
  };
}

export async function tauriSetup(): Promise<SetupApi> {
  const invoke = await transport();
  return {
    installDevice: () => invoke("install_device"),
    nameDevice: () => invoke("name_device"),
    addChannelDevice: () => invoke("add_channel_device"),
    openSoundSettings: () => invoke("open_sound_settings"),
    makeDefault: () => invoke("make_default"),
    defaultOutput: () => invoke("default_output"),
  };
}

export async function tauriInfo(): Promise<InfoApi> {
  const invoke = await transport();
  const linux = platform === "linux" && {
    // `launch_page` is a command of the thin client itself, not of the daemon.
    launchPage: async () => (await import("@tauri-apps/api/core")).invoke<string | null>("launch_page"),
    onPage: async (onPage: (page: string) => void) => (await import("@tauri-apps/api/event")).listen<string>("page", (e) => onPage(e.payload)),
  };
  return { about: () => invoke("about"), idleSeconds: () => invoke("idle_seconds"), ...linux };
}

export async function tauriHotkeys(): Promise<HotkeyApi> {
  const invoke = await transport();
  const { listen } = await import("@tauri-apps/api/event");
  return {
    setEnabled: (enabled) => invoke("set_hotkeys", { enabled }),
    subscribe: (onAction) => listen<HotkeyAction>("hotkey", (e) => onAction(e.payload)),
    ...(platform === "linux" && {
      state: () => invoke("hotkeys_state"),
      onState: (onChange: (state: HotkeyState) => void) => listen<HotkeyState>("hotkeys", (e) => onChange(e.payload)),
    }),
  };
}

export async function tauriHeadset(): Promise<HeadsetApi> {
  const invoke = await transport();
  const { listen } = await import("@tauri-apps/api/event");
  return {
    state: () => invoke("headset_state"),
    features: () => invoke("headset_features"),
    set: (key, value) => invoke("headset_set", { key, value }),
    draw: (bits) => invoke("display_draw", { bits: Array.from(bits) }),
    releaseDisplay: () => invoke("display_release"),
    setDial: (enabled) => invoke("set_dial", { enabled }),
    subscribe: (onChange) => listen<HeadsetState>("headset", (e) => onChange(e.payload)),
    ...(platform === "linux" && {
      access: () => invoke("headset_access").then((r: { access: HeadsetAccess }) => r.access),
      onAccess: (onChange: (access: HeadsetAccess) => void) => listen<{ access: HeadsetAccess }>("headset-access", (e) => onChange(e.payload.access)),
      takeOver: () => invoke("asm_takeover", {}).then(() => {}),
    }),
  };
}

export async function tauriAgent(): Promise<AgentApi> {
  const invoke = await transport();
  const { listen } = await import("@tauri-apps/api/event");
  return {
    setEnabled: (enabled, token) => invoke("set_agent", { enabled, token }),
    ...(platform === "linux" && {
      status: () => invoke("agent_status"),
      onStatus: (onChange: (status: AgentStatus) => void) => listen<AgentStatus>("agent", (e) => onChange(e.payload)),
    }),
    subscribe: (answer) =>
      listen<{ id: number; message: string }>("agent-request", (e) =>
        answer(e.payload.message).then(
          (message) => invoke("agent_reply", { id: e.payload.id, message }),
          () => {}, // no reply: the endpoint answers 503 by itself
        ),
      ),
  };
}

export async function tauriApps(): Promise<AppsApi> {
  const invoke = await transport();
  return { list: () => invoke("audio_apps"), assign: (pid, device) => invoke("assign_app", { pid, device }), icon: (path) => invoke("app_icon", { path }) };
}

export async function tauriStartup(): Promise<StartupApi> {
  const invoke = await transport();
  return {
    startsWithWindows: () => invoke("starts_with_windows"),
    setStartsWithWindows: (enabled) => invoke("set_starts_with_windows", { enabled }),
  };
}

/** Linux: the daemon's log lines arrive as `log` events after `log_subscribe`; there is no log plugin. */
async function daemonLog(): Promise<LogApi> {
  const invoke = await transport();
  const { listen } = await import("@tauri-apps/api/event");
  const level = (l: unknown): LogLevel => (l === "error" || l === "warn" ? l : "info");
  return {
    subscribe: async (onEntry) => {
      const un = await listen<{ level?: string; message?: string } | string>("log", (e) => {
        const p = e.payload;
        onEntry(typeof p === "string" ? { level: "info", message: p } : { level: level(p.level), message: String(p.message ?? "") });
      });
      await invoke("log_subscribe").catch(() => {});
      return un;
    },
    openFolder: () => invoke("open_log_folder"),
  };
}

export async function tauriLog(): Promise<LogApi> {
  if (platform === "linux") return daemonLog();
  const invoke = await transport();
  const { attachLogger } = await import("@tauri-apps/plugin-log");
  // Plugin levels are numeric: 1 trace, 2 debug, 3 info, 4 warn, 5 error.
  const level = (n: number): LogLevel => (n >= 5 ? "error" : n === 4 ? "warn" : "info");
  return {
    // Lines arrive as "[date][time][target][LEVEL] message"; the Log page has its own time column.
    subscribe: (onEntry) => attachLogger((r) => onEntry({ level: level(r.level), message: r.message.replace(/^(\[[^\]]*\])+\s*/, "") })),
    openFolder: () => invoke("open_log_folder"),
  };
}

export async function tauriWindow(): Promise<WindowApi> {
  const { getCurrentWindow } = await import("@tauri-apps/api/window");
  const w = getCurrentWindow();
  return {
    minimize: () => void w.minimize(),
    toggleMaximize: () => void w.toggleMaximize(),
    close: () => void w.close(),
    startResize: (direction) => void w.startResizeDragging(direction),
    destroy: () => void w.destroy().catch(() => w.close()),
  };
}

// Browser preview state. `?fresh` previews a PC where nothing is set up yet.
const preview = { micCreated: !location.search.includes("nocable"), installed: !location.search.includes("fresh"), isDefault: !location.search.includes("fresh"), media: location.search.includes("media") };
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

/** `?linux` preview: what the daemon lists. Its own devices carry a role, the rest do not. `?nocable` leaves out the mic. */
const linuxOutputs = (): Device[] => [
  ...(preview.installed ? [{ id: "pw:freeseries.main", name: "FreeSeries", channels: 2, sampleRate: 48000, role: "main" as const }] : []),
  ...(preview.installed && preview.media ? [{ id: "pw:freeseries.media", name: "FreeSeries Media", channels: 2, sampleRate: 48000, role: "media" as const }] : []),
  { id: "pw:alsa_output.pci-0000_00_1f.3.analog-stereo", name: "Built-in Audio Analog Stereo", channels: 2, sampleRate: 48000 },
  { id: "pw:alsa_output.pci-0000_01_00.1.hdmi-stereo", name: "Navi 21/23 HDMI/DP Audio Controller Digital Stereo (HDMI)", channels: 2, sampleRate: 48000 },
  { id: "pw:alsa_output.usb-SteelSeries_Arctis_Nova_Pro_Wireless.analog-stereo", name: "Arctis Nova Pro Wireless Analog Stereo", channels: 2, sampleRate: 48000 },
  ...(!preview.micCreated ? [] : [{ id: "pw:freeseries.mic.feed", name: "FreeSeries Mic Feed", channels: 2, sampleRate: 48000, role: "micFeed" as const }]),
];

export const mockSetup = (): SetupApi => ({
  installDevice: async () => {
    await wait(1400);
    preview.installed = true;
    return platform === "linux" ? ["created FreeSeries (freeseries.main)"] : ["driver installed", "endpoint: 'Speakers' -> 'FreeSeries'"];
  },
  nameDevice: async () => ["endpoint: 'Speakers' -> 'FreeSeries'"],
  addChannelDevice: async () => {
    await wait(1400);
    preview.media = true;
    return platform === "linux" ? ["created FreeSeries Media (freeseries.media)"] : ["driver installed", "endpoint: 'Speakers' -> 'FreeSeries Media'"];
  },
  makeDefault: async () => void (preview.isDefault = true),
  openSoundSettings: async () => void wait(2500).then(() => (preview.isDefault = true)), // "the user" picks it
  defaultOutput: async () => (platform === "linux" ? (preview.installed && preview.isDefault ? "pw:freeseries.main" : "pw:alsa_output.pci-0000_00_1f.3.analog-stereo") : preview.installed && preview.isDefault ? "wasapi:fx" : "wasapi:rtk"),
});

/** Browser preview: a fake engine with the devices of a typical setup. */
export function mockEngine(): EngineApi {
  let state: Snapshot = { status: { state: "stopped" }, bypass: false };
  const kinds: Record<string, Kind> = { PK: "peak", LSC: "lowShelf", LS: "lowShelf", HSC: "highShelf", HS: "highShelf" };
  return {
    listOutputs: async () => platform === "linux" ? linuxOutputs() : [
      ...(preview.installed ? [{ id: "wasapi:fx", name: "FreeSeries (FxSound Audio Enhancer)", channels: 2, sampleRate: 48000, spatial: true }] : []),
      ...(preview.installed && preview.media ? [{ id: "wasapi:fx2", name: "FreeSeries Media (2- FxSound Audio Enhancer)", channels: 2, sampleRate: 48000 }] : []),
      { id: "wasapi:hdmi", name: "Odyssey G65B (NVIDIA High Definition Audio)", channels: 2, sampleRate: 48000, spatial: true },
      { id: "wasapi:rtk", name: "Speakers (Realtek(R) Audio)", channels: 2, sampleRate: 48000 },
      { id: "wasapi:arctis", name: "Headphones (Arctis Nova Pro Wireless)", channels: 2, sampleRate: 48000 },
      ...(location.search.includes("nocable") ? [] : [{ id: "wasapi:cable", name: "FreeSeries Mic Feed - do not pick (VB-Audio Virtual Cable)", channels: 2, sampleRate: 48000 }]),
    ],
    snapshot: async () => state,
    setPlan: async (plan) => void (state = { ...state, status: plan?.outputs.length ? { state: "running", output: plan.outputs[0].id } : { state: "stopped" } }),
    setPreset: async () => {},
    setBypass: async (bypass) => void (state = { ...state, bypass }),
    setLoud: async () => {},
    setAnalysing: async () => {},
    // Something that moves like a game, a voice and the two together.
    levels: async (): Promise<Record<string, number>> => {
      if (state.status.state !== "running") return {};
      const t = performance.now() / 1000;
      const main = 0.35 + 0.25 * Math.abs(Math.sin(t * 5.3)) * Math.abs(Math.sin(t * 0.9));
      const media = Math.sin(t * 0.6) > 0 ? 0.12 + 0.2 * Math.abs(Math.sin(t * 9)) : 0.002;
      return { main, media, chat: 0, out: Math.min(1, main + media) };
    },
    // Something that moves like music: a pink-ish slope, a bass pulse, a wandering presence bump.
    spectrum: async (bands) => {
      if (state.status.state !== "running") return null;
      const t = performance.now() / 1000;
      return Array.from({ length: bands }, (_, i) => {
        const octave = (i / bands) * 10;
        const bass = 14 * Math.exp(-((octave - 1.6) ** 2)) * (0.6 + 0.4 * Math.sin(t * 7));
        const presence = 9 * Math.exp(-((octave - 6.5 - Math.sin(t * 0.7)) ** 2) / 1.5);
        return -34 - octave * 3.2 + bass + presence + 4 * Math.sin(i * 1.7 + t * 9);
      });
    },
    setProbe: async () => {},
    channelSpectrum: async (channel, afterEq, bands) => {
      if (state.status.state !== "running" || !["main", "media", "chat"].includes(channel)) return null;
      const t = performance.now() / 1000;
      return Array.from({ length: bands }, (_, i) => -40 - (i / bands) * 30 + (afterEq ? 3 : 0) + 4 * Math.sin(i * 1.3 + t * 7));
    },
    parsePreset: async (text) => {
      const preset: Preset = { preampDb: 0, bands: [] };
      for (const line of text.split("\n")) {
        const pre = line.match(/^Preamp:\s*(-?[\d.]+)/i);
        if (pre) preset.preampDb = Number(pre[1]);
        const f = line.match(/^Filter.*?ON\s+(\w+)\s+Fc\s+([\d.]+)\s+Hz\s+Gain\s+(-?[\d.]+)\s+dB(?:\s+Q\s+([\d.]+))?/i);
        if (f && kinds[f[1]]) preset.bands.push({ kind: kinds[f[1]], fc: Number(f[2]), gainDb: Number(f[3]), q: Number(f[4] ?? 0.707) });
      }
      return preset;
    },
  };
}

export function mockStartup(): StartupApi {
  let on = false;
  return { startsWithWindows: async () => on, setStartsWithWindows: async (enabled) => void (on = enabled) };
}

export const mockInfo = (): InfoApi => ({ about: async () => ({ version: "0.0.0", commit: "preview", dev: true }), idleSeconds: async () => (window as any).idleSeconds ?? 0 });

/** A Nova Pro at 75 %. `window.dial(game, chat)` turns its dial in the preview. */
export const mockHeadset = (): HeadsetApi => {
  let state: HeadsetState = { model: "Arctis Nova Pro Wireless", online: true, battery: 0.75, micMuted: false, volume: null, dial: null, activity: 0 };
  const listeners = new Set<{ onChange(state: HeadsetState): void }>(); // wrapped: React subscribes the same function twice in dev
  (window as any).volume = (volume: number) => listeners.forEach((l) => l.onChange((state = { ...state, volume })));
  (window as any).touch = () => listeners.forEach((l) => l.onChange((state = { ...state, activity: state.activity + 1 }))); // a button on the device
  (window as any).dial = (game: number, chat: number) => {
    state = { ...state, dial: [game, chat] };
    listeners.forEach((l) => l.onChange(state));
  };
  return {
    state: async () => state,
    features: async () => ({
      model: "Arctis Nova Pro Wireless",
      dial: true,
      settings: [
        { key: "sidetone", label: "Sidetone (hear your own voice)", min: 0, max: 3, names: ["Off", "Low", "Medium", "High"] },
        { key: "anc", label: "Noise cancelling", min: 0, max: 2, names: ["Off", "Transparent", "On"] },
      ],
      display: [128, 64],
    }),
    set: async (key, value) => void ((window as any).headsetWrites = [...((window as any).headsetWrites ?? []), [key, value]]),
    draw: async (bits) => void ((window as any).lastFrame = bits),
    releaseDisplay: async () => void ((window as any).lastFrame = null),
    setDial: async () => {},
    subscribe: async (onChange) => {
      const listener = { onChange };
      listeners.add(listener);
      return () => void listeners.delete(listener);
    },
  };
};

/** No endpoint in the browser preview; `window.agent(message)` talks to the same handler instead. */
export const mockAgent = (): AgentApi => ({
  setEnabled: async (enabled) => (enabled ? "http://127.0.0.1:47630/mcp" : null),
  subscribe: async (answer) => {
    (window as any).agent = answer;
    return () => void ((window as any).agent === answer && delete (window as any).agent); // a later subscriber stays
  },
});

export const mockHotkeys = (): HotkeyApi => ({ setEnabled: async () => [], subscribe: async () => () => {} });

export async function tauriTray(): Promise<TrayApi> {
  const invoke = await transport();
  const { listen } = await import("@tauri-apps/api/event");
  return {
    setMenu: (items) => invoke("set_tray_menu", { items }),
    subscribe: (onPick) => listen<string>("tray", (e) => onPick(e.payload)),
  };
}

export const mockTray = (): TrayApi => ({ setMenu: async () => {}, subscribe: async () => () => {} });

export function mockApps(): AppsApi {
  const apps: AudioApp[] = [
    { pid: 101, name: "Discord", path: "", device: null },
    { pid: 102, name: "Discord", path: "", device: null },
    { pid: 201, name: "chrome", path: "", device: null },
    { pid: 301, name: "Spotify", path: "", device: null },
    { pid: 401, name: "VALORANT-Win64-Shipping", path: "", device: null },
  ];
  return { list: async () => apps.map((a) => ({ ...a })), assign: async (pid, device) => void (apps.find((a) => a.pid === pid)!.device = device), icon: async () => null };
}

export const mockLog = (): LogApi => ({
  subscribe: async (onEntry) => {
    onEntry({ level: "info", message: platform === "linux" ? "[preview] opening FreeSeries (2 ch) -> Arctis Nova Pro Wireless Analog Stereo (2 ch) at 48000 Hz" : "[preview] opening FxSound Audio Enhancer (2 ch) -> Arctis Nova Pro Wireless (2 ch) at 48000 Hz" });
    onEntry({ level: "info", message: "[preview] engine Running" });
    onEntry({ level: "warn", message: platform === "linux" ? "[preview] xrun on the output stream" : "[preview] capture glitch: A buffer underrun or overrun occurred." });
    onEntry({ level: "error", message: platform === "linux" ? "[preview] the output node was removed" : "[preview] capture stream died: device invalidated" });
    return () => {};
  },
  openFolder: async () => {},
});

export const mockWindow = (): WindowApi => ({ minimize() {}, toggleMaximize() {}, close() {}, startResize() {} });

export async function tauriMic(): Promise<MicApi> {
  const invoke = await transport();
  return {
    listMics: () => invoke("list_mics"),
    setMic: (route) => invoke("set_mic", { from: route?.from ?? null, into: route?.into ?? null, monitor: route?.monitor ?? null }),
    setStrength: (strength) => invoke("set_mic_strength", { strength }),
    setVolume: (db) => invoke("set_mic_volume", { db }),
    setEq: (preset) => invoke("set_mic_eq", { preset }),
    setAnalysing: (on) => invoke("set_mic_analysing", { on }),
    spectrum: (bands) => invoke("mic_spectrum", { bands }),
    snapshot: () => invoke("mic_snapshot"),
    level: () => invoke("mic_level"),
    openCableSite: () => (platform === "linux" ? invoke("install_device").then(() => {}) : invoke("open_cable_site")),
  };
}

/** Browser preview: the mics of this PC and a voice that moves. `?nocable` previews a PC without VB-CABLE. */
export function mockMic(): MicApi {
  let running = false;
  return {
    listMics: async () => platform === "linux" ? [
      ...(!preview.micCreated ? [] : [{ id: "pw:freeseries.mic", name: "FreeSeries Mic", channels: 1, sampleRate: 48000, role: "mic" as const }]),
      { id: "pw:alsa_input.usb-SteelSeries_Arctis_Nova_Pro_Wireless.mono-fallback", name: "Arctis Nova Pro Wireless Mono", channels: 1, sampleRate: 48000 },
      { id: "pw:alsa_input.pci-0000_00_1f.3.analog-stereo", name: "Built-in Audio Analog Stereo", channels: 2, sampleRate: 48000 },
    ] : [
      { id: "mic:cable", name: "FreeSeries Mic (VB-Audio Virtual Cable)", channels: 2, sampleRate: 48000 },
      { id: "mic:arctis", name: "Microphone (7- Arctis Nova Pro Wireless)", channels: 1, sampleRate: 48000 },
      { id: "mic:rtk", name: "Microphone Array (Realtek(R) Audio)", channels: 2, sampleRate: 48000 },
    ],
    setMic: async (route) => void (running = route !== null),
    setStrength: async () => {},
    setVolume: async () => {},
    setEq: async () => {},
    setAnalysing: async () => {},
    // A voice: energy from 100 Hz to 4 kHz, a room below and hiss above.
    spectrum: async (bands) => (running ? Array.from({ length: bands }, (_, i) => -70 + 30 * Math.exp(-(((i / bands) * 10 - 4) ** 2) / 4) + 6 * Math.sin(i * 1.3 + performance.now() / 150)) : null),
    snapshot: async () => ({ running, error: null }),
    level: async () => (running ? 0.03 + 0.6 * Math.abs(Math.sin(performance.now() / 300)) * Math.abs(Math.sin(performance.now() / 1700)) : 0),
    openCableSite: async () => {
      if (platform !== "linux") return void window.open("https://vb-audio.com/Cable/", "_blank");
      await wait(800);
      preview.micCreated = true;
    },
  };
}
