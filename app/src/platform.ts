// Which system the UI runs on, and the words that differ between them. The Windows strings are the
// ones the UI always had and must stay byte-identical (eqmath.check.ts pins them); Linux gets its own.
export type Platform = "windows" | "linux";

/**
 * Windows is the default. Linux when the page is opened with `?linux` (browser preview) or runs in the
 * Tauri webview of a Linux machine (WebKitGTK: the user agent says Linux, WebView2 says Windows).
 */
export function detectPlatform(search: string, userAgent: string, inTauri: boolean): Platform {
  if (/(^|[?&])linux(=|&|$)/.test(search)) return "linux";
  return inTauri && /linux/i.test(userAgent) && !/windows/i.test(userAgent) ? "linux" : "windows";
}

const g = globalThis as { location?: { search: string }; navigator?: { userAgent: string } };

/** Live binding: only tests call `setPlatform`. */
export let platform: Platform = detectPlatform(g.location?.search ?? "", g.navigator?.userAgent ?? "", "__TAURI_INTERNALS__" in globalThis);
export const setPlatform = (next: Platform): void => void (platform = next);

const AGENT_REST = `
You cannot hear. Ask what the person listens on and what bothers them, call get_state first, and use listen while their game or music is playing to see where the energy actually is. If they name their headphones and no correction is set, offer search_headphones and use_headphone_correction before shaping the sound: a sound curve on uncorrected headphones is guesswork.
Tune with few, broad bands (Q 0.7 to 2) and changes of 1 to 4 dB; cut before you boost. Leave preamp_db out and FreeSeries keeps the loudest point at 0 dB so nothing clips. Every change is audible at once, so tell the person what you changed and ask what they hear. A curve the person tuned by hand and never saved is kept in the presets as "(before agent)" when you replace it. To work out or store curves without the person hearing them, use preview_eq, get_preset and save_preset with bands: none of them touch the live sound. listen with a channel and stage shows that channel alone before or after its own EQ. To settle between two curves, use compare_presets: a blind, level-matched A/B the person runs, because louder nearly always sounds better. ear_test gives a rough response of the headset on this person's ears; read it before shaping a correction, and offer to open it if there is none. If they use more than one output (a headset and speakers), set_device_preset makes an output load its own preset whenever it starts playing.
The microphone is separate: a real mic, RNNoise noise removal (strength 0 to 1), a mic EQ, then a virtual microphone ("FreeSeries Mic") that Discord and games record from. get_mic shows it; listen_mic measures the voice as it leaves, so ask the person to speak normally while you listen, and to stay silent for a second measurement if you want to see what noise removal leaves. For a voice, cut below 80 Hz, tame 200 to 400 Hz if it is boomy, and add 2 to 3 dB around 3 kHz for clarity; never boost above 8 kHz on a cheap mic, that is hiss.`;

const windows = {
  agentInstructions: `freeseries is a system-wide equalizer for Windows. Audio is split into channels (Game, and optionally Media and Chat); each channel has its own sound: a parametric EQ that runs after Windows spatial sound (Dolby Atmos, DTS). The output device carries a separate headphone correction (AutoEq measurements).${AGENT_REST}`,
  agentGetState: "Channels with their sound (bands, preamp, loudest point) and volume; the output device, its headphone correction and whether Windows spatial sound (Atmos, DTS, Sonic) is on for it and for the FreeSeries device; the connected headset and what FreeSeries set on it; the names of all presets.",
  agentGetMic: "Whether the virtual microphone exists (VB-CABLE) and runs, which microphone feeds it, the noise removal strength and the mic EQ.",
  agentSpatialOn: "on (Atmos, DTS or Windows Sonic: Windows doesn't say which)",
  agentNoMic: "not available: VB-CABLE is not installed. The Mic page explains how to get it.",
  agentNoMicSet: "VB-CABLE is not installed, there is no mic path to set",

  outputTitle: "Your Windows output",
  outputNote: "Everything plays into this device and FreeSeries passes it on to what you listen on. Turn spatial sound on for it if you use Atmos or DTS.",
  notInstalled: "The FreeSeries audio device isn't installed, so there's nothing for your apps to play into yet.",
  ownCable: "Already use another virtual cable? Pick it here.",
  startupLabel: "Start with Windows",
  closeHint: "Closing FreeSeries hides it in the tray next to the clock and your audio keeps running. Right-click the tray icon to switch the output, the sound preset, the EQ or the mic without opening the window. To stop it completely, choose Quit there.",

  setupIntro: "FreeSeries sits between your apps and your headphones. Three steps get it there; the first one is the only one that needs your permission.",
  setupInstallTitle: "Install the FreeSeries audio device",
  setupInstallBody: "Your apps play into this device, and FreeSeries passes the sound on to your headphones with your EQ applied. It's a driver signed by Microsoft, so Windows will ask for permission once.",
  setupInstallBusy: "Waiting for Windows…",
  setupDefaultTitle: "Make it your default output",
  setupDefaultBody: "In Sound settings, under Output, choose the FreeSeries device. This page notices when you've done it.",
  setupDefaultDone: "Windows is playing into FreeSeries",
  setupInstallButton: "Install",
  setupDefaultButton: "Open Sound settings",
  setupDefaultLink: null as string | null,
  doubledFix: "Set Spatial sound to Off for {it}.",
  doubledLink: "Open Sound settings" as string | null,
  setupOutputsBody: "Pick your headphones and anything else you listen on. For surround in games, turn spatial sound on for the FreeSeries device and off for your headphones, so it's only applied once. Dolby Atmos and DTS Headphone:X work if you own them; Windows Sonic for Headphones is built in and free.",

  channelPermission: " Windows asks for permission once.",
  channelBusy: "Waiting for Windows…",

  micNeedsCable: "FreeSeries cleans up your microphone and hands the result to Discord and your games as a microphone of its own. That needs a virtual audio cable: VB-CABLE, by VB-Audio Software, from www.vb-cable.com. VB-CABLE is donationware; all participations are welcome.",
  micCableButton: "Get VB-CABLE" as string | null,
  micCableAfter: "Install it, restart Windows, then come back here.",
  micVolumeNote: "Use this, not Windows' slider",
  micCredit: "The virtual microphone is VB-CABLE by VB-Audio Software, www.vb-cable.com. VB-CABLE is donationware; all participations are welcome.",
};

const linux: typeof windows = {
  agentInstructions: `freeseries is a system-wide equalizer for Linux, built on PipeWire. Audio is split into channels (Game, and optionally Media and Chat); each channel has its own sound: a parametric EQ that runs after any spatial sound PipeWire applies, if one is in use. The output device carries a separate headphone correction (AutoEq measurements).${AGENT_REST}`,
  agentGetState: "Channels with their sound (bands, preamp, loudest point) and volume; the output device, its headphone correction and whether a spatial sound filter is in use on it and on the FreeSeries device; the connected headset and what FreeSeries set on it; the names of all presets.",
  agentGetMic: "Whether the virtual microphone exists and runs, which microphone feeds it, the noise removal strength and the mic EQ.",
  agentSpatialOn: "on (a PipeWire spatial sound filter)",
  agentNoMic: "not set up yet: the virtual microphone has not been created. The Mic page has a button that creates it.",
  agentNoMicSet: "the virtual microphone is not set up yet, there is no mic path to set. The Mic page creates it",

  outputTitle: "Your system output",
  outputNote: "Everything plays into this device and FreeSeries passes it on to what you listen on.",
  notInstalled: "The FreeSeries audio devices aren't available, so there's nothing for your apps to play into yet.",
  ownCable: "Pick the device your apps play into here.",
  startupLabel: "Start on login",
  closeHint: "Closing the window only closes this screen. The FreeSeries service keeps running in the background and your audio keeps playing. Use the tray icon to switch the output, the sound preset, the EQ or the mic without opening the window. To stop it completely, choose Quit there.",

  setupIntro: "FreeSeries sits between your apps and your headphones. Three steps get it there.",
  setupInstallTitle: "Create the FreeSeries audio devices",
  setupInstallBody: "Your apps play into this device, and FreeSeries passes the sound on to your headphones with your EQ applied. It needs no extra software and no permission.",
  setupInstallBusy: "Setting up…",
  setupDefaultTitle: "Make it your default output",
  setupDefaultBody: "Make the FreeSeries device the default output, so your apps play into it. This page notices when it is.",
  setupDefaultDone: "Your apps are playing into FreeSeries",
  setupInstallButton: "Create",
  setupDefaultButton: "Make it the default",
  setupDefaultLink: "Open Sound settings",
  doubledFix: "Route {it} without a spatial filter, or turn the filter off there.",
  doubledLink: null,
  setupOutputsBody: "Pick your headphones and anything else you listen on. If a spatial sound filter is in use, FreeSeries applies the EQ after it.",

  channelPermission: "",
  channelBusy: "Adding…",

  micNeedsCable: "FreeSeries cleans up your microphone and hands the result to Discord and your games as a microphone of its own. The microphone is not set up yet: the button below creates it.",
  micCableButton: "Create FreeSeries Mic" as string | null,
  micCableAfter: "It takes a moment. If nothing appears, check again.",
  micVolumeNote: "Use this, not the system slider",
  micCredit: "Noise removal is RNNoise by Xiph.Org. The virtual microphone is a PipeWire device.",
};

export type Copy = typeof windows;
export const copyTable: Record<Platform, Copy> = { windows, linux };
/** The words for the platform the UI runs on right now. */
export const copy = (): Copy => copyTable[platform];
