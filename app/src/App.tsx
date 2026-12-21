import { useCallback, useEffect, useRef, useState } from "react";
import { transport } from "./api";
import type { AgentApi, HeadsetAccess, HeadsetApi, HeadsetFeatures, HeadsetState, AppsApi, AutoEqApi, Device, EngineApi, HotkeyApi, HotkeyState, InfoApi, LogApi, LogEntry, MicApi, MicSnapshot, Preset, SetupApi, StartupApi, Status, TrayApi, WindowApi } from "./api";
import { trayMenu, trayPick } from "./tray";
import { findVirtualDevice, isCable, isCableInput, isCableUnnamed, shortName } from "./devices";
import { BUILTIN } from "./builtin";
import { createAgent } from "./agent";
import { useScreen } from "./screen";
import type { AgentHost } from "./agent";
import { DEFAULT_CHANNEL, FLAT } from "./store";
import type { DaemonSettingsStore, NamedPreset, SavedMic, SavedOutput, SettingsStore } from "./store";
import { platform } from "./platform";
import { activeOutput, adoptOutputs, assignApp, channelsOf, chooseSetting, comparisonResult, dialBalance, editingChannelOf, editingOutput, findSound, followActive, followMic, followsNow, headsetReport, idleCorrections, isSearching, listeningOutput, matchDbOf, matchHeadphones, mergeBackups, micRoute, monitorOutput, orderedOutputs, ownedAreas, ownsAtStart, placeRound, planOf, planShape, plannedChannels as planChannels, plannedOutputs, replaceSound as replaced, resendSettings, saveCurve, savePreset, soundOf, startedComparison, stepSound, stillComparing, trayState, uiRuns, virtualId, withAdopted, withCorrection, withPreset, withRule, withSound } from "./policy";
import type { Comparison, PolicyArea } from "./policy";
import { BlindTest, Devices, EarTest, Equalizer, Log, Mic, Mixer, Plugins, PresetPicker, Settings, Setup, channelColor } from "./views";

/** "channel" is the EQ page of the channel in `editingKey`: its sound, its presets, its switches. */
type View = "mixer" | "channel" | "devices" | "ear" | "mic" | "plugins" | "settings" | "log" | "setup";

const TITLES: Partial<Record<View, string>> = { mixer: "Mixer", devices: "Devices", ear: "Ear test", mic: "Mic", plugins: "Plugins", settings: "Settings", log: "Log", setup: "Set up FreeSeries" };
/** Pages reached from Settings keep it lit in the sidebar. */
const UNDER_SETTINGS = new Set<View>(["log"]);

export default function App(p: {
  engine: EngineApi;
  win: WindowApi;
  log: LogApi;
  startup: StartupApi;
  setup: SetupApi;
  info: InfoApi;
  hotkeys: HotkeyApi;
  apps: AppsApi;
  agent: AgentApi;
  headset: HeadsetApi;
  mic: MicApi;
  tray: TrayApi;
  autoEq: AutoEqApi;
  settings: SettingsStore;
  /** A development build sits next to the installed app, so it must not start playing by itself. */
  autoStart: boolean;
}) {
  const { engine, settings } = p;
  const [saved] = useState(() => settings.load());
  const [view, setView] = useState<View>(saved.outputs.length ? "mixer" : "devices");
  const [devices, setDevices] = useState<Device[]>([]);
  const [source, setSource] = useState<string | null>(saved.source);
  const [outputs, setOutputs] = useState<SavedOutput[]>(saved.outputs);
  const [running, setRunning] = useState(saved.running && p.autoStart);
  const [autoSwitch, setAutoSwitch] = useState(saved.autoSwitch);
  const [chosenOutput, setChosenOutput] = useState<string | null>(saved.chosen ?? null);
  // A development build must not open a second mic path next to the installed app's.
  const [mic, setMicSettings] = useState<SavedMic>({ ...saved.mic, on: saved.mic.on && p.autoStart });
  const [micStatus, setMicStatus] = useState<MicSnapshot>({ running: false, error: null });
  const [mics, setMics] = useState<Device[]>([]);
  const [hotkeysOn, setHotkeysOn] = useState(saved.hotkeys);
  const [mixer, setMixer] = useState(saved.channels);
  const [balance, setBalance] = useState(saved.balance);
  const [editingKey, setEditingKey] = useState("main");
  const [pickerOpen, setPickerOpen] = useState(false);
  // Linux, when the daemon runs hotkeys / the headset: what the desktop bound, and who may drive the headset.
  const [hotkeyState, setHotkeyState] = useState<HotkeyState | null>(null);
  const [access, setAccess] = useState<HeadsetAccess | null>(null);
  // A blind A/B on one channel: two presets in a random order, the louder one turned down to match.
  // The channel's own sound is untouched underneath, so ending the test without keeping one puts it back.
  const [comparison, setComparison] = useState<Comparison | null>(null);
  useEffect(() => void (view !== "channel" && setPickerOpen(false)), [view]);
  // Leaving the channel ends its test: a way in has a way out, and nothing keeps playing a preset nobody sees.
  useEffect(() => setComparison((c) => stillComparing(c, view, editingKey)), [view, editingKey]);
  // In the daemon (Linux, it owns the plan) the test lives there: leaving the page ends it there too.
  const comparisonRef = useRef(comparison);
  comparisonRef.current = comparison;
  useEffect(() => {
    if (owns?.includes("plan") && comparison && !stillComparing(comparison, view, editingKey)) engine.finishComparison?.(null).catch(() => {});
  }, [view, editingKey]); // eslint-disable-line react-hooks/exhaustive-deps
  // Which output's correction the Devices page should open with, when another page sends people there.
  const [openCorrection, setOpenCorrection] = useState<string>();
  const [refused, setRefused] = useState<string[]>([]);
  const [bypass, setBypass] = useState(saved.bypass);
  const [loud, setLoud] = useState(saved.loud);
  const [library, setLibrary] = useState(saved.library);
  const [assignments, setAssignments] = useState(saved.assignments);
  const [dialOn, setDialOn] = useState(saved.dial);
  const [headset, setHeadset] = useState<HeadsetState>();
  const [features, setFeatures] = useState<HeadsetFeatures | null>(null);
  const [displayOn, setDisplayOn] = useState(saved.display);
  const [screen, setScreen] = useState(saved.screen);
  const [headsetSettings, setHeadsetSettings] = useState(saved.headsetSettings);
  const [agentOn, setAgentOn] = useState(saved.agent);
  const [agentToken, setAgentToken] = useState(saved.agentToken);
  const [agentUrl, setAgentUrl] = useState<string | null>(null);
  const [agentError, setAgentError] = useState<string>();
  const [status, setStatus] = useState<Status>({ state: "stopped" });
  const [entries, setEntries] = useState<(LogEntry & { time: string })[]>([]);
  // The policy areas the daemon runs itself (Linux, plan §15): each effect of an area below starts with
  // `runs(area)`. Windows owns none, so everything runs as it always has. Linux: unknown (null) until
  // the daemon's hello answers, and stays unknown when it fails (main.tsx reloads on the connection).
  const [owns, setOwns] = useState<readonly PolicyArea[] | null>(() => ownsAtStart(platform, "__TAURI_INTERNALS__" in globalThis));
  const runs = (area: PolicyArea) => uiRuns(owns, area);
  useEffect(() => {
    if (owns) return;
    transport()
      .then((invoke) => invoke("hello", { client: "ui" }))
      // A failed hello leaves `owns` unknown: no area runs here until the page is reloaded on a connection.
      .then((reply) => setOwns(ownedAreas(reply)), () => {});
  }, []); // eslint-disable-line react-hooks/exhaustive-deps
  const daemon = (area: PolicyArea) => owns?.includes(area) ?? false;

  // The daemon changed settings (the tray, an agent, ctl): they reach the state here, whole, as the daemon holds
  // them. Until they do, the next change of such a key would send its stale value back (the patch is a shallow merge).
  useEffect(() => {
    const store = settings as Partial<DaemonSettingsStore>;
    return store.onChange?.((c) => {
      if ("source" in c) setSource(c.source ?? null);
      if ("outputs" in c) setOutputs(c.outputs ?? []);
      if ("running" in c) setRunning(!!c.running);
      if ("autoSwitch" in c) setAutoSwitch(!!c.autoSwitch);
      if ("chosen" in c) setChosenOutput(c.chosen ?? null);
      if ("hotkeys" in c) setHotkeysOn(!!c.hotkeys);
      if ("channels" in c && c.channels) setMixer(c.channels);
      if ("balance" in c && c.balance !== undefined) setBalance(c.balance);
      if ("bypass" in c) setBypass(!!c.bypass);
      if ("loud" in c) setLoud(!!c.loud);
      if ("library" in c && c.library) setLibrary(c.library);
      if ("assignments" in c && c.assignments) setAssignments(c.assignments);
      if ("dial" in c) setDialOn(!!c.dial);
      if ("display" in c) setDisplayOn(!!c.display);
      if ("screen" in c && c.screen) setScreen(c.screen);
      if ("headsetSettings" in c && c.headsetSettings) setHeadsetSettings(c.headsetSettings);
      if ("agent" in c) setAgentOn(!!c.agent);
      if ("agentToken" in c) setAgentToken(c.agentToken ?? "");
      if ("mic" in c && c.mic) setMicSettings(c.mic);
    });
  }, [settings]);

  // A blind A/B the daemon holds (an agent started it, or this window did): follow it, and go to its channel when it is new.
  const applyComparison = (c: Comparison | null) => {
    if (c && comparisonRef.current?.channel !== c.channel) {
      setPickerOpen(false);
      setEditingKey(c.channel);
      setView("channel");
    }
    setComparison(c);
  };
  useEffect(() => {
    if (!daemon("plan") || !engine.comparison) return;
    engine.comparison().then((c) => c && applyComparison(c), () => {});
    const stop = engine.onComparison?.(applyComparison);
    return () => void stop?.then((unsubscribe) => unsubscribe?.());
  }, [engine, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  // The window the daemon opened for `--page ear|compare`, or raised with a page.
  useEffect(() => {
    if (!p.info.launchPage) return;
    const go = (page: string | null) => {
      if (page === "ear") setView("ear");
      else if (page === "compare") engine.comparison?.().then((c) => c && applyComparison(c), () => {});
    };
    p.info.launchPage().then(go, () => {});
    const stop = p.info.onPage?.(go);
    return () => void stop?.then((unsubscribe) => unsubscribe?.());
  }, [p.info, engine]); // eslint-disable-line react-hooks/exhaustive-deps

  // The daemon runs the hotkeys / the agent endpoint: what the desktop bound, what the endpoint did.
  useEffect(() => {
    // On Linux whenever the API exists (the daemon binds through the portal in both stages).
    if (!p.hotkeys.state) return;
    const apply = (state: HotkeyState | null) => state && (setHotkeyState(state), setRefused(state.refused ?? []));
    p.hotkeys.state().then(apply, () => {});
    const stop = p.hotkeys.onState?.(apply);
    return () => void stop?.then((unsubscribe) => unsubscribe?.());
  }, [p.hotkeys, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!daemon("agent") || !p.agent.status) return;
    const apply = (state: { url: string | null; error: string | null } | null) => state && (setAgentUrl(state.url ?? null), setAgentError(state.error ?? undefined));
    p.agent.status().then(apply, () => {});
    const stop = p.agent.onStatus?.(apply);
    return () => void stop?.then((unsubscribe) => unsubscribe?.());
  }, [p.agent, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  // Who may drive the headset (the udev rule, Arctis Sound Manager).
  useEffect(() => {
    if (!p.headset.access) return;
    p.headset.access().then(setAccess, () => {});
    const stop = p.headset.onAccess?.(setAccess);
    return () => void stop?.then((unsubscribe) => unsubscribe?.());
  }, [p.headset]);
  // The daemon says the devices changed: list again. In Stage 2 the 5 s search below is the daemon's.
  useEffect(() => {
    if (!daemon("plan") || !engine.onDevices) return;
    const stop = engine.onDevices(() => {
      engine.listOutputs().then(setDevices, () => {});
      p.mic.listMics().then(setMics, () => {});
    });
    return () => void stop.then((unsubscribe) => unsubscribe?.());
  }, [engine, p.mic, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  // Subscribed for the whole life of the app, so the Log page has history whenever it is opened.
  useEffect(() => {
    const stop = p.log.subscribe((entry) =>
      setEntries((old) => [...old.slice(-499), { ...entry, time: new Date().toLocaleTimeString([], { hour12: false }) }]),
    );
    return () => void stop.then((unsubscribe) => unsubscribe());
  }, [p.log]);

  useEffect(() => {
    if (!runs("plan")) return;
    engine.setBypass(saved.bypass);
    engine.setLoud(saved.loud);
  }, [engine, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    engine.listOutputs().then((found) => {
      setDevices(found);
      // Nothing to play into yet: this PC hasn't been set up (unless the user picked their own virtual cable).
      if (!findVirtualDevice(found) && !saved.source) setView("setup");
    });
    const poll = setInterval(() => engine.snapshot().then((s) => setStatus(s.status)), 1000);
    return () => clearInterval(poll);
  }, [engine]);

  useEffect(
    () => settings.save({ source, outputs, running, autoSwitch, chosen: chosenOutput, hotkeys: hotkeysOn, channels: mixer, balance, bypass, loud, library, assignments, dial: dialOn, display: displayOn, screen, headsetSettings, agent: agentOn, agentToken, mic }),
    [source, outputs, running, autoSwitch, chosenOutput, hotkeysOn, mixer, balance, bypass, loud, library, assignments, dialOn, displayOn, screen, headsetSettings, agentOn, agentToken, mic],
  );

  // The mic path follows its settings; the backend keeps it open and reopens it by itself.
  // A monitor comes back from a restart under a new endpoint id; the saved entry follows it.
  useEffect(() => {
    if (!runs("plan")) return;
    const moved = adoptOutputs(outputs, chosenOutput, devices);
    if (!moved) return;
    setOutputs(moved.outputs);
    if (moved.chosen !== undefined) setChosenOutput(moved.chosen);
  }, [devices, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  const cable = devices.find(isCableInput);
  // A cable still under VB-Audio's names gets ours: "FreeSeries Mic" to pick, "FreeSeries Mic Feed - do not pick" the other end.
  useEffect(() => {
    if (!cable || !isCableUnnamed(cable)) return;
    p.setup.nameDevice().then(() => {
      engine.listOutputs().then(setDevices, () => {});
      p.mic.listMics().then(setMics, () => {});
    }, () => {});
  }, [p.setup, p.mic, engine, cable?.name]);
  // "Hear yourself" plays on the output in use, or the first one when the engine is not running.
  const listening = listeningOutput(status, outputs, chosenOutput);
  const monitor = monitorOutput(mic, listening);
  useEffect(() => {
    if (!runs("plan")) return;
    p.mic.setMic(micRoute(mic, cable, monitor)).catch((e) => setMicStatus({ running: false, error: String(e) }));
  }, [p.mic, mic.on, mic.device, cable?.id, monitor, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  // The headset re-detected over USB comes back as a new mic ("8-" for "7-"); the old id stays
  // listed by Windows as unplugged and fails to open for ever. Follow it by name, and re-list the
  // mics whenever the path reports an error so that happens without a restart.
  useEffect(() => {
    if (!runs("plan")) return;
    const change = followMic(mics, mic);
    if (change) setMicSettings((m) => ({ ...m, ...change }));
  }, [mics, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (micStatus.error) p.mic.listMics().then(setMics, () => {});
  }, [p.mic, micStatus.error]);
  useEffect(() => void (runs("plan") && p.mic.setStrength(mic.strength).catch(() => {})), [p.mic, mic.strength, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => void (runs("plan") && p.mic.setVolume(mic.volumeDb).catch(() => {})), [p.mic, mic.volumeDb, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => void (runs("plan") && p.mic.setEq(mic.eq).catch(() => {})), [p.mic, mic.eq, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!mic.on) return;
    const check = () => p.mic.snapshot().then(setMicStatus, () => {});
    check();
    const poll = setInterval(check, 1000);
    return () => clearInterval(poll);
  }, [p.mic, mic.on]);
  useEffect(() => {
    if (view === "mic") p.mic.listMics().then(setMics, () => {});
  }, [p.mic, view]);
  useEffect(() => void (runs("hotkeys") && p.hotkeys.setEnabled(hotkeysOn).then(setRefused, () => {})), [p.hotkeys, hotkeysOn, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  // The virtual device is found by name; `source` only matters when that fails and the user picked one.
  const virtual = virtualId(devices, source);

  // Every channel owns its sound; an output only carries the correction for the device itself.
  // A plan whose devices are unchanged retunes the running session, so editing a curve is just a new plan.
  // One channel per freeseries virtual device. A manually picked cable (no freeseries device) is one channel too.
  const channels = channelsOf(devices, virtual);
  const sounds = [...BUILTIN, ...library];
  const matchDb = matchDbOf(comparison, loud);
  const plannedChannels = planChannels(channels, mixer, balance, comparison, matchDb);

  // With switching off the engine only ever hears about the first output, so it can't move.
  // The output picked by hand goes first; the order still stands behind it, so audio has somewhere to go when it switches off.
  const ordered = orderedOutputs(outputs, chosenOutput);
  const planned = plannedOutputs(ordered, autoSwitch);
  const latest = useRef({ planned, plannedChannels });
  latest.current = { planned, plannedChannels };
  const activeNow = activeOutput(status);
  // Off the first output, or the mic failing: Windows may have re-detected the device under a new
  // id, which only a fresh list shows. Looked for every 5 s until it is back, not only on a change
  // of error (2026-11-16 council: the first error came before the new id was listed, then none).
  const searching = isSearching(running, ordered, activeNow, mic.on, micStatus.error);
  useEffect(() => {
    if (!searching || !runs("plan")) return;
    const look = setInterval(() => {
      engine.listOutputs().then(setDevices, () => {});
      p.mic.listMics().then(setMics, () => {});
    }, 5000);
    return () => clearInterval(look);
  }, [searching, engine, p.mic, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  const idle = idleCorrections(planned, activeNow);
  const shape = planShape(running, plannedChannels, planned, idle);
  useEffect(() => {
    if (!runs("plan")) return;
    const now = latest.current;
    engine.setPlan(shape ? planOf(now.plannedChannels, now.planned) : null);
  }, [engine, shape, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  // Windows keeps an app pinned to a channel's device whether FreeSeries runs or not, and without the
  // engine that device is a dead end. So quitting hands every app back to the Windows default
  // (`release_apps` in lib.rs), and this puts them where they belong whenever audio is running:
  // apps that were there before the quit, and apps that start later.
  const placing = useRef({ assignments, channels, adopted: false });
  placing.current.assignments = assignments;
  placing.current.channels = channels;
  const audioOn = status.state === "running";
  useEffect(() => {
    if (!audioOn || !runs("placement")) return;
    const place = async () => {
      const found = await p.apps.list().catch(() => []);
      const now = placing.current;
      // Pins from before FreeSeries kept track (or made in Windows' own volume mixer) are taken over once.
      const round = placeRound(found, now.assignments, now.channels, now.adopted);
      now.adopted = round.adopted;
      const take = round.take;
      if (take) setAssignments((old) => withAdopted(old, take));
      for (const [pid, target] of round.assign) p.apps.assign(pid, target).catch(() => {}); // not ready yet: the next round tries again
    };
    place();
    const poll = setInterval(place, 5000);
    return () => clearInterval(poll);
  }, [p.apps, audioOn, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  // The headset's own dial is the balance, for as long as there is a second channel to balance against.
  const hasBalance = channels.length > 1;
  useEffect(() => void (runs("dial") && p.headset.setDial(dialOn && hasBalance).catch(() => {})), [p.headset, dialOn, hasBalance, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    p.headset.state().then(setHeadset, () => {});
    const stop = p.headset.subscribe(setHeadset);
    return () => void stop.then((unsubscribe) => unsubscribe());
  }, [p.headset]);
  // A headset appeared (or another one): learn what it can do, and send it the user's choices again, since it doesn't report them.
  const model = headset?.model ?? null;
  const chosen = useRef(headsetSettings);
  chosen.current = headsetSettings;
  useEffect(() => {
    if (!model) return setFeatures(null);
    p.headset.features().then((found) => {
      setFeatures(found);
      if (runs("dial")) for (const [key, value] of resendSettings(found, chosen.current)) p.headset.set(key, value).catch(() => {});
    }, () => {});
  }, [p.headset, model, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  const [dialGame, dialChat] = headset?.dial ?? [null, null];
  useEffect(() => {
    if (!runs("dial")) return;
    const turned = dialBalance(dialGame, dialChat, dialOn);
    if (turned !== null) setBalance(turned);
  }, [dialGame, dialChat, dialOn, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  const second = channels[1]?.label;
  useScreen({
    headset: p.headset,
    idle: p.info.idleSeconds,
    features: runs("screen") ? features : null,
    state: headset,
    settings: screen,
    balance: dialOn && displayOn && second ? { value: balance, left: "Game", right: second } : null,
    sound: (mixer.main ?? DEFAULT_CHANNEL).presetName,
  });

  // Stable identities: the graph restarts its analyser loop when these change.
  const spectrum = useCallback(() => engine.spectrum(96), [engine]);
  const setAnalysing = useCallback((on: boolean) => void engine.setAnalysing(on), [engine]);
  const micSpectrum = useCallback(() => p.mic.spectrum(96), [p.mic]);
  const setMicAnalysing = useCallback((on: boolean) => void p.mic.setAnalysing(on).catch(() => {}), [p.mic]);

  // The output whose correction is shown and changed: the one that is playing, or the preferred one while stopped.
  const activeId = activeOutput(status);
  const editing = editingOutput(outputs, activeId);
  // The channel whose page is open, and what the hotkeys and the tray switch.
  const editingChannel = editingChannelOf(channels, editingKey);
  const sound = soundOf(mixer, editingChannel);

  const applyPreset = (next: Preset, name?: string) => {
    if (!editingChannel) return;
    setMixer({ ...mixer, [editingChannel.key]: withPreset(sound, next, name) });
  };

  /** An agent's write. A curve tuned by hand that was never saved goes into the presets first, so it can't be lost. */
  const replaceSound = (key: string, name: string, preset: Preset) => {
    const next = replaced(mixer, library, key, name, preset);
    if (next.library) setLibrary(next.library);
    setMixer(next.mixer);
  };
  const viewRef = useRef(view);
  viewRef.current = view;
  const analyserOff = useRef(0);
  const micAnalyserOff = useRef(0);

  const startComparison = (channel: string, a: NamedPreset, b: NamedPreset) => {
    const next = startedComparison(channel, a, b, Math.random());
    setPickerOpen(false);
    setEditingKey(channel);
    setView("channel");
    setComparison(next);
  };
  /** Ends the test. `keep`: load that one (1 or 2, as the person heard it) into the channel. */
  const endComparison = (keep: 0 | 1 | null) => {
    if (!comparison) return null;
    const result = comparisonResult(comparison, keep);
    if (keep !== null) {
      const named = comparison.presets[keep];
      setMixer((old) => withSound(old, comparison.channel, named));
    }
    setComparison(null);
    return result;
  };

  /** The preset a channel loads whenever this output starts playing. Null removes the rule. */
  const setRule = (outputId: string, key: string, name: string | null) => setOutputs((old) => withRule(old, outputId, key, name));

  // Presets that follow the output: when another output starts playing, its rules load their presets.
  // Only on a real change of output, so a reconnect to the same one doesn't undo an edit.
  const followed = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!runs("plan") || !followsNow(activeId, followed.current)) return;
    followed.current = activeId;
    const result = followActive(mixer, outputs, activeId, sounds);
    if (!result) return;
    setMixer(result.channels);
    if (result.backups.length) setLibrary((old) => mergeBackups(old, result.backups));
  }, [activeId, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  const applyCorrection = (outputId: string, correction: SavedOutput["correction"]) => {
    setOutputs(withCorrection(outputs, outputId, correction));
    if (outputId === activeId) engine.setPreset(correction?.preset ?? FLAT);
  };

  // Shortcuts arrive while a game has the screen, so they act on the latest state without the
  // subscription being torn down and rebuilt on every render.
  const onHotkey = useRef<(action: string) => void>(() => {});
  onHotkey.current = (action) => {
    if (action === "bypass") {
      setBypass(!bypass);
      engine.setBypass(!bypass);
    } else if (editingChannel) {
      const next = stepSound(sounds, sound, action);
      applyPreset(next.preset, next.name);
    }
  };
  useEffect(() => {
    if (!runs("hotkeys")) return;
    const stop = p.hotkeys.subscribe((action) => onHotkey.current(action));
    return () => void stop.then((unsubscribe) => unsubscribe());
  }, [p.hotkeys, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  // The tray's right-click menu shows the same state as the pages and acts through the same setters.
  const trayItems = trayMenu(trayState({ outputs, listening, sounds, sound, bypass, running, cable, mic }));
  const trayKey = JSON.stringify(trayItems);
  useEffect(() => void (runs("tray") && p.tray.setMenu(JSON.parse(trayKey)).catch(() => {})), [p.tray, trayKey, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  const onTray = useRef<(id: string) => void>(() => {});
  onTray.current = (id) => {
    const [kind, value] = trayPick(id);
    if (kind === "output") setChosenOutput(value);
    else if (kind === "sound") {
      const named = findSound(sounds, value);
      if (named) applyPreset(named.preset, named.name);
    } else if (kind === "bypass") {
      setBypass(!bypass);
      engine.setBypass(!bypass);
    } else if (kind === "mic") setMicSettings((m) => ({ ...m, on: !m.on }));
    else if (kind === "running") setRunning(!running);
  };
  useEffect(() => {
    if (!runs("tray")) return;
    const stop = p.tray.subscribe((id) => onTray.current(id));
    return () => void stop.then((unsubscribe) => unsubscribe());
  }, [p.tray, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  // The blind A/B when the daemon holds it: the same pages, but the test, and the sound it keeps, are the daemon's.
  // The window shows what it first thinks (the daemon draws its own order) until the daemon's answer replaces it.
  const startTest = (channel: string, a: NamedPreset, b: NamedPreset) => {
    startComparison(channel, a, b);
    if (daemon("plan")) engine.beginComparison?.({ channel, a, b }).then(setComparison, () => setComparison(null));
  };
  const changeTest = (change: { playing?: 0 | 1; revealed?: boolean }) => {
    if (!comparison) return;
    setComparison({ ...comparison, ...change });
    if (daemon("plan")) engine.updateComparison?.(change).catch(() => {});
  };
  const endTest = (keep: 0 | 1 | null) => {
    if (!daemon("plan")) return endComparison(keep);
    // The daemon loads the kept sound into the channel; it reaches `mixer` as a settings change.
    engine.finishComparison?.(keep).catch(() => {});
    setComparison(null);
    return null;
  };

  // An agent's tools act on whatever the state is when they are called, through the same setters as the UI.
  const agentHost = useRef<AgentHost>(null!);
  agentHost.current = {
    state: () => ({
      running: activeId !== undefined,
      bypass,
      channels: channels.map((c) => ({ key: c.key, label: c.label, ...(mixer[c.key] ?? DEFAULT_CHANNEL) })),
      output: editing ? { name: nameOf(editing.id), correction: editing.correction ?? null, spatial: devices.find((d) => d.id === editing.id)?.spatial ?? null, presets: editing.presets ?? {}, earTest: editing.earTest ?? null } : null,
      device: findVirtualDevice(devices) ? { name: findVirtualDevice(devices)!.name, spatial: findVirtualDevice(devices)!.spatial ?? null } : null,
      headset: headsetReport(features, headset, headsetSettings),
      presets: sounds.map((n) => n.name),
      comparison: comparison && { channel: comparison.channel, playing: comparison.playing ? 2 : 1, revealed: comparison.revealed },
    }),
    preset: (name) => findSound(sounds, name)?.preset ?? null,
    startComparison,
    openEarTest: () => setView("ear"),
    endComparison: (keep) => endComparison(keep === null ? null : keep === 1 ? 0 : 1),
    setDevicePreset: (key, name) => activeId && setRule(activeId, key, name),
    saveCurve: (name, preset) => setLibrary((old) => saveCurve(old, name, preset)),
    setSound: (key, name, preset) => replaceSound(key, name, preset),
    usePreset: (key, name) => {
      const named = name === "Flat" ? { name, preset: FLAT } : findSound(sounds, name);
      if (named) replaceSound(key, named.name, named.preset);
      return !!named;
    },
    savePreset: (key, name) => {
      const next = savePreset(mixer, library, key, name);
      setLibrary(next.library);
      setMixer(next.mixer);
    },
    // The analyser only runs while someone looks at it; a channel page keeps it on for itself.
    spectrum: async (bands, channel) => {
      engine.setAnalysing(true);
      clearTimeout(analyserOff.current);
      analyserOff.current = window.setTimeout(() => viewRef.current !== "channel" && engine.setAnalysing(false), 1500);
      return channel ? engine.channelSpectrum(channel.key, channel.afterEq, bands) : engine.spectrum(bands);
    },
    searchHeadphones: async (query) => matchHeadphones(await p.autoEq.index(), query, 20),
    useCorrection: async (name) => {
      if (!editing) return false;
      if (name === null) return applyCorrection(editing.id, null), true;
      const entry = (await p.autoEq.index()).find((e) => e.name === name);
      if (entry) applyCorrection(editing.id, { name: entry.name, preset: await engine.parsePreset(await p.autoEq.fetchPreset(entry)) });
      return !!entry;
    },
    mic: async () => {
      const list = (await p.mic.listMics().catch(() => [])).filter((d) => !isCable(d));
      return { cable: !!cable, on: mic.on, running: micStatus.running, error: micStatus.error, device: list.find((d) => d.id === mic.device)?.name ?? null, devices: list.map((d) => d.name), strength: mic.strength, eq: mic.eq };
    },
    setMic: (change) => setMicSettings((m) => ({ ...m, ...change })),
    micSpectrum: async (bands) => {
      p.mic.setAnalysing(true);
      clearTimeout(micAnalyserOff.current);
      micAnalyserOff.current = window.setTimeout(() => viewRef.current !== "mic" && p.mic.setAnalysing(false), 1500);
      return p.mic.spectrum(bands);
    },
  };
  useEffect(() => {
    if (!runs("agent")) return;
    const version = p.info.about().then((a) => a.version, () => "unknown");
    const answer = async (message: string) => createAgent(agentHost.current, await version)(message);
    const stop = p.agent.subscribe(answer);
    return () => void stop.then((unsubscribe) => unsubscribe());
  }, [p.agent, p.info, owns]); // eslint-disable-line react-hooks/exhaustive-deps
  useEffect(() => {
    if (!runs("agent")) return;
    setAgentError(undefined);
    p.agent.setEnabled(agentOn && !!agentToken, agentToken).then(setAgentUrl, (e) => (setAgentUrl(null), setAgentError(String(e))));
  }, [p.agent, agentOn, agentToken, owns]); // eslint-disable-line react-hooks/exhaustive-deps

  const nameOf = (id: string) => shortName(devices.find((d) => d.id === id)?.name ?? outputs.find((o) => o.id === id)?.name ?? "Unknown device");
  const statusHead = status.state === "running" ? "Playing on" : status.state === "reconnecting" ? "Reconnecting" : "Stopped";
  const statusLine = status.state === "running" ? nameOf(status.output) : status.state === "reconnecting" ? status.error : outputs.length ? "Press Start in Devices" : "Pick your outputs to start";
  const battery = status.state === "running" && headset?.online && headset.battery !== null && headset.model && nameOf(status.output).includes(headset.model.replace(/ Wireless$/, "")) ? `Battery ${Math.round(headset.battery * 100)} %` : null;
  const micState = !mic.on ? "off" : micStatus.error ? "error" : "on";
  const openChannel = (key: string) => {
    setEditingKey(key);
    setView("channel");
  };
  const toDevices = () => {
    setOpenCorrection(editing?.id);
    setView("devices");
  };
  const navButton = (to: View, label: React.ReactNode, extra?: { current?: boolean; detail?: string; color?: string; onClick?(): void }) => (
    <button
      key={typeof label === "string" ? label : to}
      className="nav"
      aria-current={(extra?.current ?? view === to) ? "page" : undefined}
      onClick={extra?.onClick ?? (() => setView(to))}
    >
      {extra?.color && <i className="swatch" style={{ background: extra.color }} aria-hidden="true" />}
      <span className="nav-label">{label}</span>
      {extra?.detail && <small>{extra.detail}</small>}
    </button>
  );

  return (
    <div className="window">
      <aside className="sidebar">
        <h1 className="brand" data-tauri-drag-region>
          FreeSeries
          {import.meta.env.DEV && <small>dev</small>}
        </h1>
        <div className="codes" aria-hidden="true" data-tauri-drag-region>
          {(channels.length ? channels : [{ key: "main" }]).map((c) => (
            <i key={c.key} style={{ background: channelColor(c.key) }} />
          ))}
        </div>
        <nav className="nav-primary" aria-label="Pages">
          {navButton("mixer", "Mixer")}
          {channels.map((c) =>
            navButton("channel", c.label, {
              current: view === "channel" && c === editingChannel,
              detail: (mixer[c.key] ?? DEFAULT_CHANNEL).presetName.replace(/ \(edited\)$/, "*"),
              color: channelColor(c.key),
              onClick: () => openChannel(c.key),
            }),
          )}
          {navButton("mic", "Mic", { detail: cable ? micState : undefined, color: channelColor("mic") })}
          <span className="nav-rule" aria-hidden="true" />
          {navButton("devices", "Devices", { current: view === "devices" || view === "ear" })}
          {(features || access === "noPermission" || access === "readOnly" || access === "monitor") && navButton("plugins", "Plugins")}
        </nav>
        <nav className="nav-secondary" aria-label="App">
          {navButton("settings", "Settings", { current: view === "settings" || UNDER_SETTINGS.has(view) })}
        </nav>
        <button className="status" onClick={() => setView("devices")} title={statusLine}>
          <span className="cap">
            <span className={`status-dot is-${status.state}`} />
            {statusHead}
          </span>
          <b>{statusLine}</b>
          {battery && <small>{battery}</small>}
        </button>
        {mic.on && micStatus.error && (
          <button className="status status-alert" onClick={() => setView("mic")} title={micStatus.error}>
            <span className="cap">
              <span className="status-dot is-reconnecting" />
              Mic off
            </span>
            <small>{micStatus.error}</small>
          </button>
        )}
      </aside>

      <main className="main">
        <header className="toolbar" data-tauri-drag-region>
          <h2 className="toolbar-title" data-tauri-drag-region>
            {view === "channel" && editingChannel ? (
              <>
                <i className="swatch" style={{ background: channelColor(editingChannel.key) }} aria-hidden="true" />
                {editingChannel.label}
              </>
            ) : (
              TITLES[view]
            )}
          </h2>
          {view === "channel" && editingChannel && (
            <>
              {!comparison && <PresetPicker
                open={pickerOpen}
                onOpen={setPickerOpen}
                builtin={BUILTIN}
                library={library}
                current={sound.presetName}
                sound={sound.preset}
                onLoad={(named) => applyPreset(named.preset, named.name)}
                onFlat={() => applyPreset(FLAT)}
                onImport={async (name, text) => applyPreset(await engine.parsePreset(text), name)}
                onSave={(name) => {
                  setLibrary([...library.filter((n) => n.name !== name), { name, preset: sound.preset }]);
                  setMixer({ ...mixer, [editingChannel.key]: { ...sound, presetName: name } });
                }}
                onDelete={(name) => setLibrary(library.filter((n) => n.name !== name))}
                onDevices={toDevices}
                device={activeId ? { name: nameOf(activeId), rule: outputs.find((o) => o.id === activeId)?.presets?.[editingChannel.key] ?? null } : null}
                onRule={(name) => activeId && setRule(activeId, editingChannel.key, name)}
                onCompare={(a, b) => startTest(editingChannel.key, a, b)}
              />}
              <div className="segmented" role="radiogroup" aria-label="Compare">
                {[false, true].map((off) => (
                  <button
                    key={String(off)}
                    role="radio"
                    aria-checked={bypass === off}
                    onClick={() => {
                      setBypass(off);
                      engine.setBypass(off);
                    }}
                  >
                    {off ? "Bypass" : "EQ on"}
                  </button>
                ))}
              </div>
              <div className="segmented" role="radiogroup" aria-label="Level">
                {[false, true].map((on) => (
                  <button
                    key={String(on)}
                    role="radio"
                    aria-checked={loud === on}
                    title={on ? "Full level: a limiter turns the loudest moments down" : "Everything turned down by the preamp to make room for the boosts"}
                    onClick={() => {
                      setLoud(on);
                      engine.setLoud(on);
                    }}
                  >
                    {on ? "Loud" : "Headroom"}
                  </button>
                ))}
              </div>
            </>
          )}
          {view === "mic" && cable && (
            <label className="toolbar-switch">
              <span className={`cap${micState === "on" && micStatus.running ? " is-live" : ""}`}>
                {micState === "on" && micStatus.running && <i className="swatch" style={{ background: channelColor("mic") }} aria-hidden="true" />}
                {micState === "on" && micStatus.running ? "Live in FreeSeries Mic" : micState === "error" ? "Mic failed" : "Mic off"}
              </span>
              <input type="checkbox" role="switch" className="switch" aria-label="Mic on" checked={mic.on} disabled={!mic.device} onChange={(e) => setMicSettings((m) => ({ ...m, on: e.target.checked }))} />
            </label>
          )}
          <div className="window-controls">
            <button onClick={p.win.minimize} aria-label="Minimize">
              <svg viewBox="0 0 10 10"><path d="M1 5h8" /></svg>
            </button>
            <button onClick={p.win.toggleMaximize} aria-label="Maximize">
              <svg viewBox="0 0 10 10"><rect x="1.5" y="1.5" width="7" height="7" /></svg>
            </button>
            <button className="is-close" onClick={p.win.close} aria-label="Close to tray" title="Close to tray. Audio keeps running.">
              <svg viewBox="0 0 10 10"><path d="M1.5 1.5l7 7m0-7l-7 7" /></svg>
            </button>
          </div>
        </header>

        {view === "channel" &&
          (editing && editingChannel && comparison?.channel === editingChannel.key && matchDb ? (
            <BlindTest
              names={[comparison.presets[0].name, comparison.presets[1].name]}
              matchDb={matchDb}
              playing={comparison.playing}
              revealed={comparison.revealed}
              playingAudio={audioOn}
              accent={channelColor(editingChannel.key)}
              onPlay={(playing) => changeTest({ playing })}
              onReveal={() => changeTest({ revealed: true })}
              onEnd={endTest}
            />
          ) : editing && editingChannel ? (
            <Equalizer
              preset={sound.preset}
              correction={editing.correction?.preset}
              bypass={bypass}
              accent={channelColor(editingChannel.key)}
              morphKey={`${editingChannel.key}|${sound.presetName.replace(/ \(edited\)$/, "")}`}
              onPreset={applyPreset}
              spectrum={spectrum}
              onAnalysing={setAnalysing}
              onBrowsePresets={() => setPickerOpen(true)}
            />
          ) : (
            <div className="page">
              <p className="hint">Add the headphones or speakers you listen on, then come back to tune them.</p>
              <div className="actions">
                <button className="button button-primary" onClick={() => setView("devices")}>
                  Open Devices
                </button>
              </div>
            </div>
          ))}
        {view === "mixer" && (
          <Mixer
            apps={p.apps}
            levels={engine.levels}
            output={editing && { name: nameOf(activeId ?? editing.id), correction: editing.correction ?? null, playing: activeId !== undefined }}
            headset={headset?.online && headset.model && nameOf(activeId ?? editing?.id ?? "").includes(headset.model.replace(/ Wireless$/, "")) ? headset : undefined}
            channels={channels.map((c) => ({ key: c.key, label: c.label, deviceId: c.device.id, device: c.device.name.replace(/ \(.*\)$/, ""), ...(mixer[c.key] ?? DEFAULT_CHANNEL) }))} // the name to look for in an app's device list
            balance={balance}
            setup={p.setup}
            onBalance={setBalance}
            onChannel={(key, next) => setMixer({ ...mixer, [key]: next })}
            onAssign={(name, key) => setAssignments((old) => assignApp(old, name, key))}
            onEdit={openChannel}
            onPick={(key) => {
              openChannel(key);
              setPickerOpen(true);
            }}
            onOutput={toDevices}
            onRefresh={() => engine.listOutputs().then(setDevices)}
          />
        )}
        {view === "plugins" && (
          <Plugins
            headset={features}
            state={headset}
            hasBalance={hasBalance}
            dial={dialOn}
            onDial={setDialOn}
            display={displayOn}
            onDisplay={setDisplayOn}
            screen={screen}
            onScreen={setScreen}
            headsetSettings={headsetSettings}
            access={access}
            onTakeOver={p.headset.takeOver}
            onHeadsetSetting={(key, value) => {
              const next = chooseSetting(headsetSettings, features, key, value);
              if (!next) return;
              setHeadsetSettings(next);
              p.headset.set(key, value).catch(() => {});
            }}
          />
        )}
        {view === "settings" && (
          <Settings
            startup={p.startup}
            info={p.info}
            problems={entries.filter((e) => e.level !== "info").length}
            hotkeys={hotkeysOn}
            refusedHotkeys={refused}
            boundHotkeys={p.hotkeys.state ? hotkeyState ?? undefined : undefined}
            onHotkeys={setHotkeysOn}
            agent={{ on: agentOn, url: agentUrl, token: agentToken, error: agentError }}
            onAgent={(on) => {
              if (on && !agentToken) setAgentToken(crypto.randomUUID().replace(/-/g, ""));
              setAgentOn(on);
            }}
            onSetup={() => setView("setup")}
            onLog={() => setView("log")}
            onOpenLogFolder={p.log.openFolder}
          />
        )}
        {view === "setup" && (
          <Setup
            setup={p.setup}
            detected={findVirtualDevice(devices)}
            hasOutputs={outputs.length > 0}
            onRefresh={() => engine.listOutputs().then(setDevices)}
            onDone={() => setView("devices")}
          />
        )}
        {view === "log" && <Log entries={entries} onOpenFolder={p.log.openFolder} onBack={() => setView("settings")} />}
        {view === "mic" && (
          <Mic
            mics={mics}
            cable={cable}
            mic={mic}
            status={micStatus}
            level={p.mic.level}
            onMic={setMicSettings}
            onRefresh={() => {
              engine.listOutputs().then(setDevices);
              p.mic.listMics().then(setMics, () => {});
            }}
            onCableSite={p.mic.openCableSite}
            spectrum={micSpectrum}
            onAnalysing={setMicAnalysing}
          />
        )}
        {view === "devices" && (
          <Devices
            devices={devices}
            detected={findVirtualDevice(devices)}
            source={source}
            outputs={outputs}
            activeId={activeId}
            running={running}
            autoSwitch={autoSwitch}
            onAutoSwitch={setAutoSwitch}
            chosen={chosenOutput}
            onChoose={setChosenOutput}
            headsetAway={headset?.online === false && headset.model ? headset.model.replace(/ Wireless$/, "") : null}
            status={status}
            onSource={setSource}
            onOutputs={setOutputs}
            onRunning={(next) => {
              setRunning(next);
              if (next) setView("mixer"); // just started: see it play
            }}
            onRefresh={() => engine.listOutputs().then(setDevices)}
            onSetup={() => setView("setup")}
            setup={p.setup}
            autoEq={p.autoEq}
            onCorrection={applyCorrection}
            onLoadAutoEq={async (id, entry) => applyCorrection(id, { name: entry.name, preset: await engine.parsePreset(await p.autoEq.fetchPreset(entry)) })}
            openCorrection={openCorrection}
            onEarTest={() => setView("ear")}
          />
        )}
        {view === "ear" && editing && (
          <EarTest
            device={nameOf(editing.id)}
            playing={activeId === editing.id}
            correction={bypass ? null : (editing.correction?.name ?? null)}
            last={editing.earTest ?? null}
            onTone={(tone) => void engine.setProbe(tone).catch(() => {})}
            onDone={(points) => {
              const date = new Date().toISOString().slice(0, 10);
              const correction = bypass ? null : (editing.correction?.name ?? null);
              setOutputs((old) => old.map((o) => (o.id === editing.id ? { ...o, earTest: { date, correction, points } } : o)));
            }}
            onSave={(name, preset) => setLibrary((old) => [...old.filter((n) => n.name !== name), { name, preset }])}
            onBack={() => setView("devices")}
          />
        )}
      </main>
    </div>
  );
}
