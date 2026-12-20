//! owned by WP23: the tray model: `trayMenu`/`trayPick` of `app/src/tray.ts` and `trayState` of
//! `app/src/policy.ts`, and the daemon side that keeps the dbusmenu in step with the settings (plan §11.3).
//!
//! The model is plain data. `dbus/menu.rs` (WP14) renders the `Vec<TrayItem>` and diffs it; this module
//! only rebuilds it when something it shows changed (settings, the engine's output, the graph) and hands
//! it to `sni::set_menu`. A pick runs `actions::tray_click` in the daemon, so the tray works with no UI.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::daemon::{Daemon, try_cx};
pub use crate::dbus::menu::TrayItem;
use crate::dbus::sni;
use crate::policy::{microute, settings};

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
///
/// Stays false until the window stops sending `set_tray_menu` and handling the `tray` event (WP18/WP19
/// change App.tsx together with the flip, as for `plan`). While false [`start`] does nothing, so the
/// Stage 1 menu from the window is in charge.
pub const OWNED: bool = false;

/// Environment switch that runs the area in the daemon although [`OWNED`] is false (the sandbox tests;
/// `hello.owns` is not changed by it).
pub const FORCE_ENV: &str = "FREESERIES_TRAY_FORCE";

pub fn enabled() -> bool {
    OWNED || std::env::var_os(FORCE_ENV).is_some()
}

#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct TrayOutput {
    pub id: String,
    pub name: String,
}

/// `TrayState`. `listening` is the output in use, or the one that would be.
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayState {
    pub outputs: Vec<TrayOutput>,
    #[serde(default)]
    pub listening: Option<String>,
    pub sounds: Vec<String>,
    /// The main channel's preset, "(edited)" and all.
    pub sound: String,
    pub bypass: bool,
    pub running: bool,
    /// None when there is no mic path or no microphone picked: nothing to switch on.
    pub mic_on: Option<bool>,
}

const EDITED: &str = " (edited)";

/// `s.replace(/ \(edited\)$/, "")`
pub fn strip_edited(name: &str) -> &str {
    name.strip_suffix(EDITED).unwrap_or(name)
}

fn item(id: String, label: &str, checked: Option<bool>, items: Option<Vec<TrayItem>>) -> TrayItem {
    TrayItem {
        id,
        label: label.to_owned(),
        checked,
        items,
    }
}

/// `trayMenu`: the items between Open and Quit.
pub fn tray_menu(s: &TrayState) -> Vec<TrayItem> {
    let mut items = Vec::with_capacity(5);
    if !s.outputs.is_empty() {
        let sub = s
            .outputs
            .iter()
            .map(|o| {
                item(
                    format!("output:{}", o.id),
                    &o.name,
                    Some(s.listening.as_deref() == Some(o.id.as_str())),
                    None,
                )
            })
            .collect();
        items.push(item("outputs".into(), "Play on", None, Some(sub)));
    }
    if !s.sounds.is_empty() {
        let current = strip_edited(&s.sound);
        let sub = s
            .sounds
            .iter()
            .map(|n| item(format!("sound:{n}"), n, Some(n == current), None))
            .collect();
        items.push(item("sounds".into(), "Sound", None, Some(sub)));
    }
    items.push(item("bypass".into(), "EQ on", Some(!s.bypass), None));
    if let Some(on) = s.mic_on {
        items.push(item("mic".into(), "Mic on", Some(on), None));
    }
    items.push(item(
        "running".into(),
        "Audio processing",
        Some(s.running),
        None,
    ));
    items
}

/// `trayPick`: "output:pw:alsa_output.x" is kind "output", value "pw:alsa_output.x": only the first colon
/// splits.
pub fn tray_pick(id: &str) -> (&str, &str) {
    match id.find(':') {
        Some(at) => (&id[..at], &id[at + 1..]),
        None => (id, ""),
    }
}

/// `shortName` of devices.ts: "Headphones (8- Arctis Nova Pro Wireless)" -> "Arctis Nova Pro Wireless".
/// Regex `\((?:\d+- )?(.+)\)$` first match (leftmost `(`), `.` not matching line terminators.
pub fn short_name(name: &str) -> &str {
    let term = |c: char| matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}');
    if !name.ends_with(')') {
        return name;
    }
    let end = name.len() - 1;
    for (at, c) in name.char_indices() {
        if c != '(' || at >= end {
            continue;
        }
        let rest = &name[at + 1..end]; // must be `(?:\d+- )?(.+)` with `.+` non-empty and terminator-free
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        // Greedy optional prefix first: "\d+- " then at least one char; else the whole rest.
        let inner = if digits > 0 && rest[digits..].starts_with("- ") && rest.len() > digits + 2 {
            &rest[digits + 2..]
        } else {
            rest
        };
        if !inner.is_empty() && !inner.chars().any(term) {
            return inner;
        }
        // The prefix may also be given back: "(12- )" tries `.+` = "12- ".
        if !rest.is_empty() && !rest.chars().any(term) {
            return rest;
        }
    }
    name
}

// ---- the daemon side ----------------------------------------------------------------------------------

/// The tray state from the settings (App.tsx `trayState(...)`): `outputs` are the saved outputs with
/// their short names, `listening` the playing output or the one that would play, `sound` the editing
/// channel's preset. On Linux the virtual mic always exists, so `micOn` is `mic.device.is_some()`.
pub fn state_of(
    s: &settings::Saved,
    running_output: Option<&str>,
    sound: &settings::SavedChannel,
) -> TrayState {
    let sounds = super::actions::Sounds {
        library: &s.library,
    };
    TrayState {
        outputs: s
            .outputs
            .iter()
            .map(|o| TrayOutput {
                id: o.id.clone(),
                name: short_name(&o.name).to_owned(),
            })
            .collect(),
        listening: microute::listening(running_output, &s.outputs, s.chosen.as_deref())
            .map(str::to_owned),
        sounds: (0..sounds.len())
            .map(|i| sounds.name(i).to_owned())
            .collect(),
        sound: sound.preset_name.clone(),
        bypass: s.bypass,
        running: s.running,
        mic_on: s.mic.device.as_ref().map(|_| s.mic.on),
    }
}

#[derive(Default)]
struct Runtime {
    running_output: Option<String>,
    last: Option<Vec<TrayItem>>,
}

thread_local! {
    static RT: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    static DIRTY: Cell<bool> = const { Cell::new(true) };
}

fn mark() {
    DIRTY.with(|d| d.set(true));
}

/// Start-up (called by `policy::start`): from now on the tray menu is built here and its picks run here.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    RT.with(|r| *r.borrow_mut() = Some(Runtime::default()));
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
        let first = note.clone();
        engine.on_status(Box::new(move |s| note(s)));
        first(&engine.status());
    }
    settings::on_change(|_| mark());
    // The editing channel's sound is looked up through the graph's virtual devices.
    cx.pw.observe(|ev| {
        use crate::pw::Event;
        use crate::pw::registry::Kind;
        if matches!(
            ev,
            Event::Added {
                kind: Kind::Node,
                ..
            } | Event::Removed(_)
                | Event::Synced
        ) {
            mark();
        }
    });
    sni::set_pick_handler(super::actions::pick);
    cx.on_iteration(|| {
        let cx = try_cx()?;
        refresh(&cx);
        None
    });
    Ok(())
}

/// Rebuilds the menu when something it shows has changed.
fn refresh(cx: &Rc<Daemon>) {
    if !DIRTY.with(|d| d.replace(false)) {
        return;
    }
    let running = RT.with(|r| r.borrow().as_ref().and_then(|r| r.running_output.clone()));
    let items = settings::with(|s| {
        let sound = super::actions::editing_sound(cx, s);
        tray_menu(&state_of(s, running.as_deref(), &sound))
    });
    let Some(items) = items else { return };
    let changed = RT.with(|r| {
        let mut r = r.borrow_mut();
        let Some(r) = r.as_mut() else { return false };
        if r.last.as_ref() == Some(&items) {
            return false;
        }
        r.last = Some(items.clone());
        true
    });
    if changed {
        sni::set_menu(&items);
    }
}

/// The menu as last handed to the tray (tests, `ctl`).
pub fn current() -> Option<Vec<TrayItem>> {
    RT.with(|r| r.borrow().as_ref().and_then(|r| r.last.clone()))
}
