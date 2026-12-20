//! owned by WP23: hotkey and tray actions (App.tsx `onHotkey`, `onTray`, `applyPreset`; lib.rs
//! `HOTKEYS`), and `freeseriesd action <id>` (plan §11.5).
//!
//! The decisions are pure functions of state that return an [`Effect`]; the daemon side applies the
//! effect to the settings (`settings::patch`), and the plan (WP21) and the tray follow from there. A
//! hotkey, a tray click and `freeseriesd action` therefore all work with no UI.

use std::rc::Rc;

use freeseries::eq::Preset;

use super::ordmap::OrdMap;
use super::plan;
use super::settings::{self, Json, NamedPreset, Saved, SavedChannel};
use super::tray::{strip_edited, tray_pick as pick_of};
use crate::daemon::Daemon;

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
///
/// Stays false until the window stops handling the `hotkey` and `tray` events (the integrator flips it
/// with `tray::OWNED` and the App.tsx change). While false [`start`] installs nothing, and a hotkey goes
/// to the window as in Stage 1.
pub const OWNED: bool = false;

/// Environment switch that runs the area in the daemon although [`OWNED`] is false (the sandbox tests).
pub const FORCE_ENV: &str = "FREESERIES_HOTKEYS_FORCE";

pub fn enabled() -> bool {
    OWNED || std::env::var_os(FORCE_ENV).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    PreviousSound,
    NextSound,
    Bypass,
}

/// One row of the table. Windows: `app/src-tauri/src/lib.rs` HOTKEYS and the Settings page.
pub struct HotkeyDef {
    pub action: HotkeyAction,
    /// The wire name: Tauri event payload on Windows, GlobalShortcuts shortcut id and `freeseriesd action <id>` on Linux.
    pub id: &'static str,
    /// The label the Settings page shows on Windows ("Ctrl+Shift+F9").
    pub windows_label: &'static str,
    /// `preferred_trigger` for `GlobalShortcuts.BindShortcuts` (plan 11.5).
    pub preferred_trigger: &'static str,
    /// The Settings page's text for the row.
    pub description: &'static str,
}

/// In lib.rs order (F9, F10, F11).
pub const HOTKEYS: [HotkeyDef; 3] = [
    HotkeyDef {
        action: HotkeyAction::PreviousSound,
        id: "previous-sound",
        windows_label: "Ctrl+Shift+F9",
        preferred_trigger: "CTRL+SHIFT+F9",
        description: "Previous sound preset",
    },
    HotkeyDef {
        action: HotkeyAction::NextSound,
        id: "next-sound",
        windows_label: "Ctrl+Shift+F10",
        preferred_trigger: "CTRL+SHIFT+F10",
        description: "Next sound preset",
    },
    HotkeyDef {
        action: HotkeyAction::Bypass,
        id: "bypass",
        windows_label: "Ctrl+Shift+F11",
        preferred_trigger: "CTRL+SHIFT+F11",
        description: "EQ on / bypass",
    },
];

impl HotkeyAction {
    /// Unknown names are `None`. (In the TypeScript any name other than "bypass" and "next-sound" acts as
    /// "previous-sound"; only the three known names are ever emitted, so rejecting the rest is safe.)
    pub fn from_id(id: &str) -> Option<HotkeyAction> {
        HOTKEYS.iter().find(|h| h.id == id).map(|h| h.action)
    }
}

/// `sounds = [...BUILTIN, ...library]` without copying either.
#[derive(Clone, Copy)]
pub struct Sounds<'a> {
    pub library: &'a [NamedPreset],
}

impl<'a> Sounds<'a> {
    pub fn len(&self) -> usize {
        plan::builtin().len() + self.library.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn at(&self, i: usize) -> &'a NamedPreset {
        let b = plan::builtin();
        if i < b.len() {
            &b[i]
        } else {
            &self.library[i - b.len()]
        }
    }
    pub fn name(&self, i: usize) -> &'a str {
        &self.at(i).name
    }
    pub fn preset(&self, i: usize) -> Preset {
        self.at(i).preset.clone()
    }
    /// `findIndex(n => n.name === name)`: the first match, built-ins first.
    pub fn position(&self, name: &str) -> Option<usize> {
        (0..self.len()).find(|&i| self.name(i) == name)
    }
}

/// What the daemon must do.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    None,
    SetBypass(bool),
    /// Replace the edited channel (the main/open channel) with this value.
    SetChannel(SavedChannel),
    SetChosenOutput(String),
    SetMic(bool),
    SetRunning(bool),
}

/// `applyPreset(next, name)` of App.tsx for a channel: the preset replaces the curve and the name is
/// rederived ("Flat" for an empty curve, the given name, or "<was> (edited)").
pub fn apply_preset(sound: &SavedChannel, next: Preset, name: Option<&str>) -> SavedChannel {
    let preset_name = plan::edited_name(&sound.preset_name, &next, name);
    SavedChannel {
        preset: next,
        preset_name,
        ..sound.clone()
    }
}

pub struct ActionState<'a> {
    pub bypass: bool,
    pub running: bool,
    pub mic_on: bool,
    /// Is there a channel whose page is open (`editingChannel`)? Without one, preset hotkeys do nothing.
    pub has_channel: bool,
    /// The edited channel's current sound (`DEFAULT_CHANNEL` when there is none).
    pub sound: &'a SavedChannel,
    pub sounds: Sounds<'a>,
}

/// App.tsx `onHotkey`.
pub fn hotkey(action: HotkeyAction, st: &ActionState) -> Effect {
    match action {
        HotkeyAction::Bypass => Effect::SetBypass(!st.bypass),
        _ if !st.has_channel => Effect::None,
        _ => {
            let n = st.sounds.len() as i64;
            let at = st
                .sounds
                .position(strip_edited(&st.sound.preset_name))
                .map_or(-1, |i| i as i64);
            // JS: sounds[(at + (next ? 1 : n - 1)) % n]; the remainder keeps the sign of the dividend, and an
            // index of -0 is index 0.
            let step = if action == HotkeyAction::NextSound {
                1
            } else {
                n - 1
            };
            let i = ((at + step) % n).max(0) as usize;
            Effect::SetChannel(apply_preset(
                st.sound,
                st.sounds.preset(i),
                Some(st.sounds.name(i)),
            ))
        }
    }
}

/// App.tsx `onTray`: what a click on item `id` does.
pub fn tray_click(id: &str, st: &ActionState) -> Effect {
    match pick_of(id) {
        ("output", value) => Effect::SetChosenOutput(value.to_owned()),
        // applyPreset returns early when no channel is open (`if (!editingChannel) return;`).
        ("sound", value) => match st.sounds.position(value) {
            Some(i) if st.has_channel => Effect::SetChannel(apply_preset(
                st.sound,
                st.sounds.preset(i),
                Some(st.sounds.name(i)),
            )),
            _ => Effect::None,
        },
        ("bypass", _) => Effect::SetBypass(!st.bypass),
        ("mic", _) => Effect::SetMic(!st.mic_on),
        ("running", _) => Effect::SetRunning(!st.running),
        _ => Effect::None,
    }
}

// ---- the daemon side ----------------------------------------------------------------------------------

/// The channel the pages (and so the hotkeys and the tray) act on. No UI exists to say which page is
/// open, so it is App's initial `editingKey`, "main", or the first channel: the main one.
fn editing_key(cx: &Rc<Daemon>, s: &Saved) -> Option<String> {
    let devices = {
        let g = crate::pw::registry::lock(&cx.pw.graph);
        crate::pw::loopguard::outputs(&g)
    };
    let channels = plan::channels(&devices, s.source.as_deref());
    plan::editing_channel(&channels, "main").map(|c| c.key.clone())
}

/// `soundOf(mixer, editingChannel)`.
pub fn editing_sound(cx: &Rc<Daemon>, s: &Saved) -> SavedChannel {
    let key = editing_key(cx, s);
    key.and_then(|k| s.channels.get(&k).cloned())
        .unwrap_or_else(|| plan::default_channel().clone())
}

fn to_json<T: serde::Serialize>(v: &T) -> Json {
    Json::parse(&super::jsnum::to_js_string(v)).unwrap_or(Json::Null)
}

/// A daemon-side settings patch, told to the window as `settings-changed` with the effective values of
/// the keys it names (what `settings_patch` does for the window's own patches).
fn patch_and_announce(patch: &Json) -> Result<bool, String> {
    let changed = settings::patch(patch)?;
    if changed
        && let Json::Obj(keys) = patch
        && let Some(ui) = crate::ipc::ui_client()
        && let Some(Json::Obj(mut now)) =
            settings::with(|s| s.to_json()).and_then(|j| Json::parse(&j))
    {
        let mut out = OrdMap::new();
        for (k, _) in keys.iter() {
            if let Some(v) = now.remove(k) {
                out.insert(k.to_owned(), v);
            }
        }
        if let Ok(raw) =
            serde_json::value::RawValue::from_string(super::jsnum::to_js_string(&Json::Obj(out)))
        {
            crate::ipc::send_event_raw(ui, "settings-changed", &raw);
        }
    }
    Ok(changed)
}

fn one(key: &str, v: Json) -> Json {
    let mut m = OrdMap::new();
    m.insert(key.to_owned(), v);
    Json::Obj(m)
}

/// Runs `decide` against the current settings and applies its effect. False when the settings are not
/// loaded yet.
fn run(cx: &Rc<Daemon>, decide: impl FnOnce(&ActionState) -> Effect) -> bool {
    let planned = settings::with(|s| {
        let key = editing_key(cx, s);
        let sound = key
            .as_ref()
            .and_then(|k| s.channels.get(k).cloned())
            .unwrap_or_else(|| plan::default_channel().clone());
        let st = ActionState {
            bypass: s.bypass,
            running: s.running,
            mic_on: s.mic.on,
            has_channel: key.is_some(),
            sound: &sound,
            sounds: Sounds {
                library: &s.library,
            },
        };
        let effect = decide(&st);
        let patch = match effect {
            Effect::None => return None,
            Effect::SetBypass(b) => one("bypass", Json::Bool(b)),
            Effect::SetRunning(b) => one("running", Json::Bool(b)),
            Effect::SetChosenOutput(id) => one("chosen", Json::Str(id)),
            Effect::SetMic(on) => {
                // A patch replaces a whole top-level value: send the mic with its other keys.
                let mut mic = s.mic.clone();
                mic.on = on;
                one("mic", to_json(&mic))
            }
            Effect::SetChannel(c) => {
                let mut mixer = s.channels.clone();
                mixer.insert(key?, c);
                one("channels", to_json(&mixer))
            }
        };
        Some(patch)
    });
    match planned {
        None => false,
        Some(None) => true,
        Some(Some(patch)) => {
            if let Err(e) = patch_and_announce(&patch) {
                log::warn!("action: {e}");
            }
            true
        }
    }
}

/// A hotkey or `freeseriesd action <id>`: true when it was ours.
pub fn hotkey_by_id(id: &str) -> bool {
    let (Some(action), Some(cx)) = (HotkeyAction::from_id(id), crate::daemon::try_cx()) else {
        return false;
    };
    run(&cx, |st| hotkey(action, st))
}

/// A tray pick. False for ids this module does not know, so the window hears them as in Stage 1.
pub fn pick(id: &str) -> bool {
    if !matches!(
        pick_of(id).0,
        "output" | "sound" | "bypass" | "mic" | "running"
    ) {
        return false;
    }
    let Some(cx) = crate::daemon::try_cx() else {
        return false;
    };
    run(&cx, |st| tray_click(id, st))
}

/// Start-up (called by `policy::start`): hotkeys and `freeseriesd action` run in the daemon.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    if enabled() {
        crate::rpc::input::set_action_hook(hotkey_by_id);
    }
    Ok(())
}
