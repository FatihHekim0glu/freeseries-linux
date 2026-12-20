//! What the engine plays: App.tsx lines 164-215 (channels, gainOf, the A/B override, the planned
//! channels and outputs, the shape that gates `setPlan`), the closures that change a channel's
//! sound (applyPreset, replaceSound, start/endComparison, the hotkey sound cycle), and the
//! name-based device helpers of devices.ts and the presets of builtin.ts they need.
//!
//! In TypeScript these are a React render: values recomputed from state on every change. Here
//! they are functions of borrowed state; the daemon calls [`derive`] after any change to the
//! inputs and hands the plan to the engine when [`PlanGate::changed`] says so.

use std::cell::Cell;
use std::sync::OnceLock;

use freeseries::engine::{DeviceInfo, DeviceRole};
use freeseries::eq::Preset;
use serde::{Deserialize, Serialize};

use super::eqmath::{js, level_match};
use super::ordmap::OrdMap as JsMap;
use super::settings::{NamedPreset, SavedChannel, SavedOutput};

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
///
/// Stays false until the window sends its settings to the daemon (`main.tsx` awaits `chooseSettings()`
/// and App applies `settings-changed`) and calls the comparison commands: with the UI still saving to
/// localStorage the daemon would derive the plan from a `settings.json` the UI never writes. The
/// integrator flips it together with those UI changes. While false, [`start`] does nothing, so the
/// Stage 1 plan restore and the UI's `setPlan` stay in charge.
pub const OWNED: bool = false;

/// Environment switch that runs the area in the daemon although [`OWNED`] is false (the sandbox
/// tests; `hello.owns` is not changed by it).
pub const FORCE_ENV: &str = "FREESERIES_PLAN_FORCE";

fn enabled() -> bool {
    OWNED || std::env::var_os(FORCE_ENV).is_some()
}

/// store.ts's `FLAT`: no preamp, no bands.
pub const FLAT: Preset = Preset {
    preamp_db: 0.0,
    bands: Vec::new(),
};

/// store.ts's `DEFAULT_CHANNEL`.
pub fn default_channel() -> &'static SavedChannel {
    static D: OnceLock<SavedChannel> = OnceLock::new();
    D.get_or_init(SavedChannel::default)
}

// ---- builtin.ts ---------------------------------------------------------------------------------

/// The presets that ship with the app, in builtin.ts's order (WP20's table, built once, about 1 KB).
pub fn builtin() -> &'static [NamedPreset] {
    static B: OnceLock<Vec<NamedPreset>> = OnceLock::new();
    B.get_or_init(super::settings::builtin::named)
}

/// `sounds = [...BUILTIN, ...library]`, without building it.
pub fn sounds(library: &[NamedPreset]) -> impl Iterator<Item = &NamedPreset> + Clone {
    builtin().iter().chain(library)
}

/// `sounds.find((n) => n.name === name)?.preset ?? null`: App's `find` for followOutput.
pub fn find_sound<'a>(library: &'a [NamedPreset], name: &str) -> Option<&'a Preset> {
    sounds(library).find(|n| n.name == name).map(|n| &n.preset)
}

// ---- devices.ts (name based; WP18 makes it role aware, re-port then) -----------------------------

fn find_ci(hay: &str, needle: &str) -> bool {
    // `/needle/i` for an ASCII needle: non-ASCII never folds to ASCII without the `u` flag.
    hay.as_bytes()
        .windows(needle.len())
        .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}
pub(crate) fn strip_prefix_ci<'a>(hay: &'a str, prefix: &str) -> Option<&'a str> {
    let b = hay.as_bytes();
    (b.len() >= prefix.len() && b[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes()))
        .then(|| &hay[prefix.len()..])
}
pub(crate) fn contains_ci(hay: &str, needle: &str) -> bool {
    needle.len() <= hay.len() && find_ci(hay, needle)
}

thread_local! {
    static LINUX: Cell<bool> = const { Cell::new(true) };
}

/// devices.ts's `platform === "linux"`: on Linux our own devices are told by `role` and names are
/// never looked at. The daemon is always Linux; the golden tests switch this per thread to replay the
/// Windows (name based) fixtures. A device with a role is told by it on either platform.
pub fn set_linux(linux: bool) {
    LINUX.with(|l| l.set(linux));
}

pub(crate) fn by_role(d: &DeviceInfo) -> bool {
    LINUX.with(Cell::get) || d.role.is_some()
}

fn is_role(d: &DeviceInfo, roles: &[DeviceRole]) -> bool {
    d.role.is_some_and(|r| roles.contains(&r))
}

/// Something apps play into: a channel by role, on Windows `/fxsound/i`.
pub fn is_virtual_device(d: &DeviceInfo) -> bool {
    if by_role(d) {
        is_role(d, &[DeviceRole::Main, DeviceRole::Media, DeviceRole::Chat])
    } else {
        contains_ci(&d.name, "fxsound")
    }
}

/// The main virtual device: named "freeseries (…", else any FxSound device not named "freeseries …".
pub fn find_virtual_device(devices: &[DeviceInfo]) -> Option<&DeviceInfo> {
    devices
        .iter()
        .find(|d| {
            if by_role(d) {
                is_role(d, &[DeviceRole::Main])
            } else {
                strip_prefix_ci(&d.name, "freeseries (").is_some()
            }
        })
        .or_else(|| {
            devices.iter().find(|d| {
                !by_role(d)
                    && is_virtual_device(d)
                    && strip_prefix_ci(&d.name, "freeseries ").is_none()
            })
        })
}

fn line_terminator(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// `name.match(/\((?:\d+- )?(.+)\)$/)?.[1] ?? name`: "Headphones (8- Arctis)" -> "Arctis".
pub fn short_name(name: &str) -> &str {
    if !name.ends_with(')') {
        return name;
    }
    let end = name.len() - 1;
    for (i, c) in name.char_indices() {
        if c != '(' || i >= end {
            continue;
        }
        let inner = &name[i + 1..end];
        if inner.is_empty() || inner.chars().any(line_terminator) {
            continue;
        }
        let digits = inner.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && inner[digits..].starts_with("- ") && inner.len() > digits + 2 {
            return &inner[digits + 2..];
        }
        return inner;
    }
    name
}

/// `/^freeseries (\w+) \(/i` capture.
fn channel_label(d: &DeviceInfo) -> Option<&str> {
    if by_role(d) {
        return None;
    }
    let rest = strip_prefix_ci(&d.name, "freeseries ")?;
    let n = rest
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    (n > 0 && rest[n..].starts_with(" (")).then(|| &rest[..n])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VirtualChannel {
    /// Stable key settings are stored under: "main", "media", "chat".
    pub key: String,
    pub label: String,
    pub device: DeviceInfo,
}

/// One channel per freeseries virtual device, the main one first.
pub fn virtual_channels(devices: &[DeviceInfo]) -> Vec<VirtualChannel> {
    let Some(main) = find_virtual_device(devices) else {
        return Vec::new();
    };
    let extras: Vec<VirtualChannel> = devices
        .iter()
        .filter(|d| d.id != main.id && is_virtual_device(d))
        .map(|d| match channel_label(d) {
            _ if by_role(d) => VirtualChannel {
                key: d.role.map_or_else(|| d.id.clone(), |r| r.as_str().into()),
                label: match d.role {
                    Some(DeviceRole::Media) => "Media".into(),
                    Some(DeviceRole::Chat) => "Chat".into(),
                    _ => short_name(&d.name).into(),
                },
                device: d.clone(),
            },
            Some(label) => VirtualChannel {
                key: label.to_ascii_lowercase(),
                label: label.into(),
                device: d.clone(),
            },
            None => VirtualChannel {
                key: d.id.clone(),
                label: short_name(&d.name).into(),
                device: d.clone(),
            },
        })
        .collect();
    let first = VirtualChannel {
        key: "main".into(),
        label: if extras.is_empty() {
            "Everything"
        } else {
            "Game"
        }
        .into(),
        device: main.clone(),
    };
    std::iter::once(first).chain(extras).collect()
}

/// `findVirtualDevice(devices)?.id ?? source`
pub fn virtual_id<'a>(devices: &'a [DeviceInfo], source: Option<&'a str>) -> Option<&'a str> {
    find_virtual_device(devices)
        .map(|d| d.id.as_str())
        .or(source)
}

/// App's `channels`: the virtual channels, or one "Everything" channel on a hand-picked source.
pub fn channels(devices: &[DeviceInfo], source: Option<&str>) -> Vec<VirtualChannel> {
    let found = virtual_channels(devices);
    if !found.is_empty() {
        return found;
    }
    match virtual_id(devices, source) {
        Some(v) if !v.is_empty() => vec![VirtualChannel {
            key: "main".into(),
            label: "Everything".into(),
            device: devices
                .iter()
                .find(|d| d.id == v)
                .cloned()
                .unwrap_or_else(|| placeholder(v)),
        }],
        _ => Vec::new(),
    }
}

/// `o.correction?.preset`
pub fn correction_preset(o: &SavedOutput) -> Option<&Preset> {
    o.correction
        .as_ref()
        .and_then(|c| c.as_ref())
        .map(|n| &n.preset)
}

/// What App.tsx makes up for a hand-picked source that is not listed.
pub fn placeholder(id: &str) -> DeviceInfo {
    DeviceInfo {
        id: id.to_owned(),
        name: String::new(),
        channels: 2,
        sample_rate: 48000,
        ..DeviceInfo::default()
    }
}

// ---- the plan -----------------------------------------------------------------------------------

/// A blind A/B on one channel: two presets in a random order, the louder one turned down.
/// Held by the daemon in Stage 2 (a plan override, not a setting).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub channel: String,
    pub presets: [NamedPreset; 2],
    /// 0 or 1.
    pub playing: usize,
    pub revealed: bool,
}

/// Sliders are positions; gains are their square. The balance only ever turns one side down.
pub fn gain_of(
    mixer: &JsMap<SavedChannel>,
    balance: f64,
    channels: &[VirtualChannel],
    key: &str,
) -> f64 {
    let c = mixer.get(key).unwrap_or_else(|| default_channel());
    let pull = if channels.get(1).is_some_and(|c| c.key == key) {
        js::min(0.0, balance)
    } else if key == "main" {
        js::min(0.0, -balance)
    } else {
        0.0
    };
    if c.muted {
        0.0
    } else {
        js::pow(c.volume * (1.0 + pull), 2.0)
    }
}

/// `matchDb`: the two presets' level-match offsets while a comparison runs.
pub fn match_db(comparison: Option<&Comparison>, loud: bool) -> Option<[f64; 2]> {
    comparison.map(|c| level_match(&c.presets[0].preset, &c.presets[1].preset, loud))
}

/// One channel of the plan. `volume` is f64 here, as in TS; the engine's `Channel` takes f32.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedChannel {
    pub id: String,
    pub from: String,
    pub volume: f64,
    pub preset: Preset,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlannedOutput {
    pub id: String,
    pub preset: Preset,
}

/// What `engine.setPlan` gets: `freeseries::engine::Plan` with f64 volumes (see [`PlannedChannel`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub channels: Vec<PlannedChannel>,
    pub outputs: Vec<PlannedOutput>,
}

pub fn planned_channels(
    channels: &[VirtualChannel],
    mixer: &JsMap<SavedChannel>,
    balance: f64,
    comparison: Option<&Comparison>,
    match_db: Option<[f64; 2]>,
) -> Vec<PlannedChannel> {
    channels
        .iter()
        .map(|c| {
            let testing = comparison.filter(|t| t.channel == c.key);
            let factor = match (testing, match_db) {
                (Some(t), Some(m)) => js::pow(10.0, m[t.playing] / 20.0),
                _ => 1.0,
            };
            PlannedChannel {
                id: c.key.clone(),
                from: c.device.id.clone(),
                volume: gain_of(mixer, balance, channels, &c.key) * factor,
                preset: match testing {
                    Some(t) => t.presets[t.playing].preset.clone(),
                    None => mixer
                        .get(&c.key)
                        .unwrap_or_else(|| default_channel())
                        .preset
                        .clone(),
                },
            }
        })
        .collect()
}

/// The output picked by hand first, then the rest in the user's order.
pub fn ordered<'a>(outputs: &'a [SavedOutput], chosen: Option<&str>) -> Vec<&'a SavedOutput> {
    let first = outputs.iter().filter(|o| Some(o.id.as_str()) == chosen);
    let rest = outputs.iter().filter(|o| Some(o.id.as_str()) != chosen);
    first.chain(rest).collect()
}

/// With switching off the engine only ever hears about the first output.
pub fn planned<'a>(ordered: &[&'a SavedOutput], auto_switch: bool) -> Vec<&'a SavedOutput> {
    if auto_switch {
        ordered.to_vec()
    } else {
        ordered.iter().take(1).copied().collect()
    }
}

/// Off the first output, or the mic failing: look for re-detected devices every 5 s.
pub fn searching(
    running: bool,
    ordered: &[&SavedOutput],
    active_now: Option<&str>,
    mic_on: bool,
    mic_error: Option<&str>,
) -> bool {
    (running
        && ordered
            .first()
            .is_some_and(|o| active_now != Some(o.id.as_str())))
        || (mic_on && mic_error.is_some_and(|e| !e.is_empty()))
}

/// What a change has to touch for the plan to be sent again. The playing output's correction is
/// left out on purpose: it is changed live (`engine.setPreset`), not by a new plan.
#[derive(Debug, Clone, PartialEq)]
pub struct Shape {
    pub channels: Vec<PlannedChannel>,
    pub outputs: Vec<String>,
    pub idle: Vec<Option<Preset>>,
}

/// Everything App derives for the engine from one state.
#[derive(Debug, Clone, PartialEq)]
pub struct Derived {
    pub channels: Vec<VirtualChannel>,
    pub match_db: Option<[f64; 2]>,
    pub planned_channels: Vec<PlannedChannel>,
    /// Output ids, preferred first.
    pub ordered: Vec<String>,
    pub planned: Vec<String>,
    pub shape: Option<Shape>,
    /// `Some` exactly when `shape` is: what `engine.setPlan` gets (None stops audio).
    pub plan: Option<Plan>,
}

/// The state the plan is derived from: settings (WP20) plus live state.
#[derive(Debug, Clone, Copy)]
pub struct Inputs<'a> {
    pub devices: &'a [DeviceInfo],
    pub source: Option<&'a str>,
    pub outputs: &'a [SavedOutput],
    pub chosen: Option<&'a str>,
    pub auto_switch: bool,
    pub running: bool,
    pub mixer: &'a JsMap<SavedChannel>,
    pub balance: f64,
    pub loud: bool,
    pub comparison: Option<&'a Comparison>,
    pub running_output: Option<&'a str>,
}

pub fn derive(i: &Inputs) -> Derived {
    let channels = channels(i.devices, i.source);
    let match_db = match_db(i.comparison, i.loud);
    let planned_channels = planned_channels(&channels, i.mixer, i.balance, i.comparison, match_db);
    let ordered = ordered(i.outputs, i.chosen);
    let planned = planned(&ordered, i.auto_switch);
    let active_now = i.running_output;
    let (shape, plan) = if i.running && !planned_channels.is_empty() && !planned.is_empty() {
        let idle = planned
            .iter()
            .filter(|o| Some(o.id.as_str()) != active_now)
            .map(|o| correction_preset(o).cloned())
            .collect();
        let shape = Shape {
            channels: planned_channels.clone(),
            outputs: planned.iter().map(|o| o.id.clone()).collect(),
            idle,
        };
        let outputs = planned
            .iter()
            .map(|o| PlannedOutput {
                id: o.id.clone(),
                preset: correction_preset(o).cloned().unwrap_or(FLAT),
            })
            .collect();
        (
            Some(shape),
            Some(Plan {
                channels: planned_channels.clone(),
                outputs,
            }),
        )
    } else {
        (None, None)
    };
    Derived {
        channels,
        match_db,
        planned_channels,
        ordered: ordered.iter().map(|o| o.id.clone()).collect(),
        planned: planned.iter().map(|o| o.id.clone()).collect(),
        shape,
        plan,
    }
}

/// `useEffect(() => engine.setPlan(...), [engine, shape])`: sent once at start, then whenever
/// the shape changes (stopping is a change to None).
#[derive(Debug, Default)]
pub struct PlanGate {
    last: Option<Option<Shape>>,
}

impl PlanGate {
    /// The engine has no plan: a derived "stop" is not news (nothing is sent at start-up for a
    /// settings file that says "not running", so a plan another client set stays).
    pub fn assume_stopped(&mut self) {
        self.last = Some(None);
    }

    /// True when the plan must be sent now. Keeps the shape for the next call.
    pub fn changed(&mut self, shape: &Option<Shape>) -> bool {
        if self.last.as_ref() == Some(shape) {
            return false;
        }
        self.last = Some(shape.clone());
        true
    }
}

// ---- which output and channel the pages (and the hotkeys) act on --------------------------------

/// The output whose correction is shown and changed: the playing one, or the first.
pub fn editing_output<'a>(
    outputs: &'a [SavedOutput],
    active_id: Option<&str>,
) -> Option<&'a SavedOutput> {
    outputs
        .iter()
        .find(|o| Some(o.id.as_str()) == active_id)
        .or(outputs.first())
}

/// The channel whose page is open, and what the hotkeys and the tray switch.
pub fn editing_channel<'a>(
    channels: &'a [VirtualChannel],
    editing_key: &str,
) -> Option<&'a VirtualChannel> {
    channels
        .iter()
        .find(|c| c.key == editing_key)
        .or(channels.first())
}

/// `(editingChannel && mixer[editingChannel.key]) ?? DEFAULT_CHANNEL`
pub fn sound<'a>(
    mixer: &'a JsMap<SavedChannel>,
    editing: Option<&VirtualChannel>,
) -> &'a SavedChannel {
    editing
        .and_then(|c| mixer.get(&c.key))
        .unwrap_or_else(|| default_channel())
}

/// `name.replace(/ \(edited\)$/, "")`
pub fn base_name(name: &str) -> &str {
    name.strip_suffix(" (edited)").unwrap_or(name)
}

/// applyPreset's name: "Flat" for a flat curve, else the name given, else the old one marked edited.
pub fn edited_name(was: &str, next: &Preset, name: Option<&str>) -> String {
    let preamp_zero = next.preamp_db == 0.0 || next.preamp_db.is_nan(); // `!next.preampDb`
    if next.bands.is_empty() && preamp_zero {
        return "Flat".into();
    }
    match name {
        Some(n) => n.into(),
        None if was.ends_with(" (edited)") || was == "Flat" => was.into(),
        None => format!("{was} (edited)"),
    }
}

/// applyPreset: the editing channel gets `next`. No channel: nothing changes.
pub fn apply_preset(
    mixer: &mut JsMap<SavedChannel>,
    editing: Option<&VirtualChannel>,
    next: Preset,
    name: Option<&str>,
) {
    let Some(ch) = editing else { return };
    let sound = sound(mixer, Some(ch));
    let preset_name = edited_name(&sound.preset_name, &next, name);
    let entry = SavedChannel {
        preset: next,
        preset_name,
        ..sound.clone()
    };
    mixer.insert(ch.key.clone(), entry);
}

/// replaceSound (an agent's write): an unsaved edit goes into the library first, as
/// "<name> (before agent)", replacing one of that name.
pub fn replace_sound(
    mixer: &mut JsMap<SavedChannel>,
    library: &mut Vec<NamedPreset>,
    key: &str,
    name: &str,
    preset: Preset,
) {
    let channel = mixer.get(key).unwrap_or_else(|| default_channel()).clone();
    if channel.preset_name.ends_with(" (edited)") {
        let backup = format!("{} (before agent)", base_name(&channel.preset_name));
        library.retain(|n| n.name != backup);
        library.push(NamedPreset {
            name: backup,
            preset: channel.preset.clone(),
        });
    }
    mixer.insert(
        key.to_string(),
        SavedChannel {
            preset_name: name.into(),
            preset,
            ..channel
        },
    );
}

/// startComparison: `random` is `Math.random()`; below 0.5 keeps the order. The UI also opens
/// the channel's page and closes the picker (view state, not policy).
pub fn start_comparison(channel: &str, a: NamedPreset, b: NamedPreset, random: f64) -> Comparison {
    let presets = if random < 0.5 { [a, b] } else { [b, a] };
    Comparison {
        channel: channel.into(),
        presets,
        playing: 0,
        revealed: false,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComparisonResult {
    pub one: String,
    pub two: String,
    pub kept: Option<String>,
}

/// endComparison: `keep` (0 or 1, as heard) is loaded into the channel. The caller drops the
/// comparison. None when there was none.
pub fn end_comparison(
    comparison: Option<&Comparison>,
    keep: Option<usize>,
    mixer: &mut JsMap<SavedChannel>,
) -> Option<ComparisonResult> {
    let c = comparison?;
    let result = ComparisonResult {
        one: c.presets[0].name.clone(),
        two: c.presets[1].name.clone(),
        kept: keep.map(|k| c.presets[k].name.clone()),
    };
    if let Some(k) = keep {
        let named = &c.presets[k];
        let old = mixer
            .get(&c.channel)
            .unwrap_or_else(|| default_channel())
            .clone();
        mixer.insert(
            c.channel.clone(),
            SavedChannel {
                preset_name: named.name.clone(),
                preset: named.preset.clone(),
                ..old
            },
        );
    }
    Some(result)
}

/// The hotkeys' "next-sound"/"previous-sound" (WP23's actions.rs uses it): the preset after or
/// before the channel's (an unknown one counts as before the first). Then [`apply_preset`].
pub fn cycle_sound<'a>(library: &'a [NamedPreset], current: &str, next: bool) -> &'a NamedPreset {
    let n = builtin().len() + library.len();
    let base = base_name(current);
    let at = sounds(library)
        .position(|s| s.name == base)
        .map_or(-1, |i| i as i64);
    let i = (at + if next { 1 } else { n as i64 - 1 }).rem_euclid(n as i64) as usize;
    sounds(library)
        .nth(i)
        .expect("builtin presets are never empty")
}

// ---- the daemon side ----------------------------------------------------------------------------
//
// App.tsx's effects, run by the daemon from the settings file alone (plan §15, area `plan`). Nothing
// here is periodic and nothing polls: settings changes, graph changes that can matter and engine status
// changes each mark the state dirty, and one main-loop hook (`settle`) runs after the wakeup they came
// with. Everything the effects derive is settled in one go: when a rule moves the settings (a follow,
// an adopted device), the plan and the mic route wait for the next round, which sees the new settings,
// so no transient plan reaches the engine.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use freeseries::engine::{Channel, Output};

use super::follow::{self, Follower};
use super::jsnum::to_js_string;
use super::microute::{self, MicRoute};
use super::settings::{self, Json, Saved};
use crate::daemon::{Daemon, try_cx};
use crate::pw::{loopguard, mic, registry::lock};
use crate::state;

/// What the daemon remembers between rounds (App's refs and effect dependencies).
#[derive(Default)]
struct Runtime {
    gate: PlanGate,
    follower: Follower,
    /// The A/B override: a plan override held here, never a setting.
    comparison: Option<Comparison>,
    /// The output the engine plays on, from its status.
    running_output: Option<String>,
    /// The mic route last handed to the mic path (`None`: not yet).
    route: Option<Option<MicRoute>>,
    strength: Option<f64>,
    volume_db: Option<f64>,
    eq: Option<Preset>,
    bypass: Option<bool>,
    loud: Option<bool>,
    /// The correction of the playing output as the engine has it, so a later change is applied live.
    live: Option<(String, Preset)>,
}

thread_local! {
    static RT: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    static DIRTY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn mark() {
    DIRTY.with(|d| d.set(true));
}

/// Start-up (plan §4 step 6, called by `policy::start`): from now on the plan is derived from the
/// settings. The plan the previous run left in `state.json` (Stage 1) is dropped.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    // `engine_host::start` restored the last plan of an earlier run: when there was one, the first
    // round sends the derived plan (or the stop) over it; when there was none, a stop is not news.
    let stale = !state::plan().is_null();
    state::set_plan(serde_json::Value::Null);
    let mut rt = Runtime::default();
    if !stale {
        rt.gate.assume_stopped();
    }
    RT.with(|r| *r.borrow_mut() = Some(rt));
    if let Some(engine) = cx.engine() {
        let main = cx.main.clone();
        let note = move |s: &freeseries::engine::Status| {
            let output = match s {
                freeseries::engine::Status::Running { output } => Some(output.clone()),
                _ => None,
            };
            main.post(move || {
                RT.with(|r| {
                    if let Some(rt) = r.borrow_mut().as_mut() {
                        rt.running_output = output;
                    }
                });
                mark();
            });
        };
        // Register first, then read: a change between the two is seen by the callback (engine.rs).
        let first = note.clone();
        engine.on_status(Box::new(move |s| note(s)));
        first(&engine.status());
    }
    settings::on_change(|_| mark());
    let graph = cx.pw.graph.clone();
    cx.pw.observe(move |ev| {
        use crate::pw::Event;
        use crate::pw::registry::Kind;
        if crate::pw::backend::outputs_may_have_changed(ev, &graph)
            || matches!(
                ev,
                Event::Added {
                    kind: Kind::Node,
                    ..
                } | Event::Removed(_)
                    | Event::Synced
            )
        {
            mark();
        }
    });
    mark();
    cx.on_iteration(|| {
        let cx = try_cx()?;
        settle(&cx)
    });
    Ok(())
}

/// Runs the effects until nothing moves (at most four rounds; a later wakeup, or the returned
/// deadline, finishes a longer chain).
fn settle(cx: &Rc<Daemon>) -> Option<Instant> {
    for _ in 0..4 {
        if !DIRTY.with(|d| d.replace(false)) {
            return None;
        }
        round(cx);
    }
    DIRTY.with(|d| d.get()).then(Instant::now)
}

/// A daemon-side settings patch, told to the window as `settings-changed` with the effective values
/// of the keys it names (what `settings_patch` does for the window's own patches), so the window's
/// store does not keep, and later send back, the old values.
fn patch_and_announce(patch: &Json) -> Result<bool, String> {
    let changed = settings::patch(patch)?;
    if changed
        && let Json::Obj(keys) = patch
        && let Some(ui) = crate::ipc::ui_client()
        && let Some(Json::Obj(mut now)) =
            settings::with(|s| s.to_json()).and_then(|j| Json::parse(&j))
    {
        let mut out = super::ordmap::OrdMap::new();
        for (k, _) in keys.iter() {
            if let Some(v) = now.remove(k) {
                out.insert(k.to_owned(), v);
            }
        }
        if let Ok(raw) = serde_json::value::RawValue::from_string(to_js_string(&Json::Obj(out))) {
            crate::ipc::send_event_raw(ui, "settings-changed", &raw);
        }
    }
    Ok(changed)
}

fn to_json<T: serde::Serialize>(v: &T) -> Json {
    Json::parse(&to_js_string(v)).unwrap_or(Json::Null)
}

/// A preset the audio thread can take without growing its buffers: at most `eq::MAX_BANDS` bands
/// (settings.json is persistent and applied at every boot, so a long preset can arrive with no UI).
fn capped(p: &Preset) -> Preset {
    let mut p = p.clone();
    p.bands.truncate(freeseries::eq::MAX_BANDS);
    p
}

/// `freeseries::engine::Plan` from the policy's plan: the engine's volume is f32 (a NaN, which valid
/// settings cannot make, plays as silence).
fn engine_plan(p: &Plan) -> freeseries::engine::Plan {
    freeseries::engine::Plan {
        channels: p
            .channels
            .iter()
            .map(|c| Channel {
                id: c.id.clone(),
                from: c.from.clone(),
                volume: if c.volume.is_nan() {
                    0.0
                } else {
                    c.volume as f32
                },
                preset: capped(&c.preset),
            })
            .collect(),
        outputs: p
            .outputs
            .iter()
            .map(|o| Output {
                id: o.id.clone(),
                preset: capped(&o.preset),
            })
            .collect(),
    }
}

/// What one round decided, applied after the settings are no longer borrowed.
#[derive(Default)]
struct Round {
    patch: super::ordmap::OrdMap<Json>,
    plan: Option<Option<Plan>>,
    live: Option<Preset>,
    route: Option<Option<MicRoute>>,
    strength: Option<f64>,
    volume_db: Option<f64>,
    eq: Option<Preset>,
    bypass: Option<bool>,
    loud: Option<bool>,
}

fn decide(
    s: &Saved,
    rt: &mut Runtime,
    devices: &[DeviceInfo],
    mics: &[DeviceInfo],
    active: Option<&str>,
) -> Round {
    let mut r = Round::default();
    // 1. Devices that came back under a new id (adoptRenamed and the chosen-output fix-up).
    if let Some((outputs, chosen)) = follow::on_devices(&s.outputs, devices, s.chosen.as_deref()) {
        r.patch.insert("outputs".into(), to_json(&outputs));
        if let Some(id) = chosen {
            r.patch.insert("chosen".into(), Json::Str(id));
        }
    }
    // 2. The picked mic re-detected under a new name.
    let mut mic_now = s.mic.clone();
    if microute::follow_mic(&s.mic, mics).apply(&mut mic_now) {
        r.patch.insert("mic".into(), to_json(&mic_now));
    }
    // 3. Another output started playing: its rules load their presets.
    if rt.follower.pending(active) {
        let (mut mixer, mut library) = (s.channels.clone(), s.library.clone());
        if follow::on_active_output(
            &mut rt.follower,
            active,
            &s.outputs,
            &mut mixer,
            &mut library,
        ) {
            r.patch.insert("channels".into(), to_json(&mixer));
            if library != s.library {
                r.patch.insert("library".into(), to_json(&library));
            }
        }
    }
    if !r.patch.is_empty() {
        return r; // the next round sees the new settings
    }
    // 4. The plan, sent when its shape changes.
    let d = derive(&Inputs {
        devices,
        source: s.source.as_deref(),
        outputs: &s.outputs,
        chosen: s.chosen.as_deref(),
        auto_switch: s.auto_switch,
        running: s.running,
        mixer: &s.channels,
        balance: s.balance,
        loud: s.loud,
        comparison: rt.comparison.as_ref(),
        running_output: active,
    });
    let sent = rt.gate.changed(&d.shape);
    if sent {
        r.plan = Some(d.plan);
    }
    // The playing output's correction is not part of the shape: a change is applied live.
    let live = active.and_then(|a| {
        let o = s.outputs.iter().find(|o| o.id == a)?;
        Some((a.to_owned(), correction_preset(o).cloned().unwrap_or(FLAT)))
    });
    match (&rt.live, &live) {
        (Some((was, old)), Some((id, now))) if was == id && old != now && !sent => {
            r.live = Some(now.clone());
        }
        _ => {}
    }
    rt.live = live;
    // 5. The mic route and its settings.
    let route = microute::derive(&s.mic, devices, active, &s.outputs, s.chosen.as_deref());
    if rt.route.as_ref() != Some(&route) {
        r.route = Some(route);
    }
    if rt.strength != Some(s.mic.strength) {
        r.strength = Some(s.mic.strength);
    }
    if rt.volume_db != Some(s.mic.volume_db) {
        r.volume_db = Some(s.mic.volume_db);
    }
    if rt.eq.as_ref() != Some(&s.mic.eq) {
        r.eq = Some(s.mic.eq.clone());
    }
    if rt.bypass != Some(s.bypass) {
        r.bypass = Some(s.bypass);
    }
    if rt.loud != Some(s.loud) {
        r.loud = Some(s.loud);
    }
    r
}

fn round(cx: &Rc<Daemon>) {
    let Some(engine) = cx.engine() else { return };
    let devices = {
        let g = lock(&cx.pw.graph);
        let mut d = loopguard::outputs(&g);
        // Plan §9: `list_outputs` shows `freeseries.mic` once more as the cable's input (role
        // `micFeed`), which is what the route derivation looks for.
        d.extend(mic::own_mic_in(&g, cx.instance).map(|mut m| {
            m.role = Some(DeviceRole::MicFeed);
            m
        }));
        d
    };
    let path = mic::get();
    let mics = path.as_ref().map(|m| m.list_mics()).unwrap_or_default();
    let r = RT.with(|rt| {
        let mut rt = rt.borrow_mut();
        let rt = rt.as_mut()?;
        let active = rt.running_output.clone();
        settings::with(|s| decide(s, rt, &devices, &mics, active.as_deref()))
    });
    let Some(r) = r else { return };
    if !r.patch.is_empty() {
        let patch = Json::Obj(r.patch);
        if let Err(e) = patch_and_announce(&patch) {
            log::warn!("plan: {e}");
        }
        return; // the change marked the state dirty
    }
    let remember = |mut f: &mut dyn FnMut(&mut Runtime)| {
        RT.with(|rt| rt.borrow_mut().as_mut().map(&mut f));
    };
    if let Some(plan) = r.plan {
        log::debug!(
            "plan: {}",
            plan.as_ref().map_or("stop".into(), |p| format!(
                "{} channels, {} outputs",
                p.channels.len(),
                p.outputs.len()
            ))
        );
        engine.set_plan(plan.as_ref().map(engine_plan));
    }
    if let Some(preset) = r.live {
        engine.set_preset(capped(&preset));
    }
    let dsp = engine.dsp();
    if let Some(b) = r.bypass {
        dsp.set_bypass(b);
        remember(&mut |rt| rt.bypass = Some(b));
    }
    if let Some(l) = r.loud {
        dsp.set_loud(l);
        remember(&mut |rt| rt.loud = Some(l));
    }
    // The mic path may not exist yet (no mic set up): nothing is remembered then, so the next round
    // sends it again.
    let Some(path) = path else { return };
    if let Some(route) = r.route {
        let to = route.as_ref().map(|m| mic::Route {
            from: m.from.clone(),
            monitor: m.monitor.clone(),
        });
        // The source missing is not an error: the path waits for it (`mic_snapshot` says so).
        let _ = path.set_route(to);
        remember(&mut |rt| rt.route = Some(route.clone()));
    }
    if let Some(v) = r.strength {
        path.set_strength(v as f32);
        remember(&mut |rt| rt.strength = Some(v));
    }
    if let Some(v) = r.volume_db {
        path.set_volume_db(v as f32);
        remember(&mut |rt| rt.volume_db = Some(v));
    }
    if let Some(mut eq) = r.eq {
        let sent = eq.clone();
        // More bands than the audio thread has room for would allocate there.
        eq.bands.truncate(freeseries::eq::MAX_BANDS);
        path.settings().eq.set(eq);
        remember(&mut |rt| rt.eq = Some(sent.clone()));
    }
}

// ---- the A/B override ---------------------------------------------------------------------------

/// Starts a blind comparison on a channel (held here, in the plan, until it ends).
pub fn begin_comparison(c: Comparison) -> Result<(), String> {
    if c.playing > 1 {
        return Err("a comparison plays preset 0 or 1".into());
    }
    set_comparison(Some(c));
    Ok(())
}

fn set_comparison(c: Option<Comparison>) {
    RT.with(|r| {
        if let Some(rt) = r.borrow_mut().as_mut() {
            rt.comparison = c;
        }
    });
    mark();
}

/// Which preset a running comparison plays (0 or 1), and whether it is revealed.
pub fn update_comparison(playing: Option<usize>, revealed: Option<bool>) -> Result<(), String> {
    if playing.is_some_and(|p| p > 1) {
        return Err("a comparison plays preset 0 or 1".into());
    }
    RT.with(|r| {
        if let Some(c) = r
            .borrow_mut()
            .as_mut()
            .and_then(|rt| rt.comparison.as_mut())
        {
            if let Some(p) = playing {
                c.playing = p;
            }
            if let Some(v) = revealed {
                c.revealed = v;
            }
        }
    });
    mark();
    Ok(())
}

/// The comparison now running.
pub fn comparison() -> Option<Comparison> {
    RT.with(|r| r.borrow().as_ref().and_then(|rt| rt.comparison.clone()))
}

/// Ends the comparison; `keep` (0 or 1, as heard) is loaded into the channel through the settings.
pub fn finish_comparison(keep: Option<usize>) -> Result<Option<ComparisonResult>, String> {
    if keep.is_some_and(|k| k > 1) {
        return Err("a comparison keeps preset 0 or 1".into());
    }
    let Some(c) = comparison() else {
        return Ok(None);
    };
    let mut mixer = settings::with(|s| s.channels.clone()).unwrap_or_default();
    let result = end_comparison(Some(&c), keep, &mut mixer);
    set_comparison(None);
    if keep.is_some() {
        let mut patch = super::ordmap::OrdMap::new();
        patch.insert("channels".into(), to_json(&mixer));
        patch_and_announce(&Json::Obj(patch))?;
    }
    Ok(result)
}
