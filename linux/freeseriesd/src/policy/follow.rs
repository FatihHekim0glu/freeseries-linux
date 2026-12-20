//! Presets that follow the output (store.ts's followOutput and App.tsx's effect around it), the
//! per-output preset rule (App.tsx's setRule), corrections (applyCorrection), and devices.ts's
//! adoptRenamed with App.tsx's chosen-output fix-up.

use freeseries::engine::DeviceInfo;
use freeseries::eq::Preset;

use super::ordmap::OrdMap as JsMap;
use super::plan::{FLAT, base_name, default_channel};
use super::settings::{NamedPreset, SavedChannel, SavedOutput};

/// The channels after an output with rules starts playing, and the unsaved edits kept as presets.
#[derive(Debug, Clone, PartialEq)]
pub struct Followed {
    pub channels: JsMap<SavedChannel>,
    pub backups: Vec<NamedPreset>,
}

/// store.ts's followOutput. None: nothing changes. A channel already on the rule's preset, edited
/// or not, is left alone; a rule naming a preset that is gone is skipped. `find` is App's lookup
/// in builtin + library ([`super::plan::find_sound`]).
pub fn follow_output<'p>(
    channels: &JsMap<SavedChannel>,
    rules: Option<&JsMap<String>>,
    find: impl Fn(&str) -> Option<&'p Preset>,
) -> Option<Followed> {
    let mut next = channels.clone();
    let mut backups = Vec::new();
    let mut changed = false;
    for (key, name) in rules.into_iter().flat_map(|r| r.iter()) {
        let channel = channels.get(key).unwrap_or_else(|| default_channel());
        let preset = if name == "Flat" {
            Some(&FLAT)
        } else {
            find(name)
        };
        let Some(preset) = preset else { continue };
        if base_name(&channel.preset_name) == name {
            continue;
        }
        if channel.preset_name.ends_with(" (edited)") {
            backups.push(NamedPreset {
                name: format!(
                    "{} (before switching output)",
                    base_name(&channel.preset_name)
                ),
                preset: channel.preset.clone(),
            });
        }
        next.insert(
            key.to_string(),
            SavedChannel {
                preset_name: name.clone(),
                preset: preset.clone(),
                ..channel.clone()
            },
        );
        changed = true;
    }
    (changed || !backups.is_empty()).then_some(Followed {
        channels: next,
        backups,
    })
}

/// `setLibrary((old) => [...old.filter((n) => !backups.some(...)), ...backups])`
pub fn merge_backups(library: &mut Vec<NamedPreset>, backups: &[NamedPreset]) {
    library.retain(|n| !backups.iter().any(|b| b.name == n.name));
    library.extend(backups.iter().cloned());
}

/// The `followed` ref: rules load only on a real change of output, so a reconnect to the same
/// one doesn't undo an edit.
#[derive(Debug, Default, Clone)]
pub struct Follower {
    followed: Option<String>,
}

impl Follower {
    /// Starts as if `followed` had already been seen (None: as App mounts).
    pub fn new(followed: Option<String>) -> Self {
        Follower { followed }
    }

    /// Whether `changed(active)` would say yes, without remembering it.
    pub fn pending(&self, active: Option<&str>) -> bool {
        matches!(active, Some(a) if !a.is_empty() && self.followed.as_deref() != Some(a))
    }

    /// True when `active` is a new output whose rules should be applied now (and remembers it).
    pub fn changed(&mut self, active: Option<&str>) -> bool {
        match active {
            Some(a) if !a.is_empty() && self.followed.as_deref() != Some(a) => {
                self.followed = Some(a.to_owned());
                true
            }
            _ => false,
        }
    }
}

/// The whole effect: when `active` changed, apply its rules to `mixer` and keep backups in `library`.
/// Returns whether anything changed.
pub fn on_active_output(
    follower: &mut Follower,
    active: Option<&str>,
    outputs: &[SavedOutput],
    mixer: &mut JsMap<SavedChannel>,
    library: &mut Vec<NamedPreset>,
) -> bool {
    if !follower.changed(active) {
        return false;
    }
    let rules = outputs
        .iter()
        .find(|o| Some(o.id.as_str()) == active)
        .and_then(|o| o.presets.as_ref());
    let Some(result) = follow_output(mixer, rules, |name| super::plan::find_sound(library, name))
    else {
        return false;
    };
    *mixer = result.channels;
    if !result.backups.is_empty() {
        merge_backups(library, &result.backups);
    }
    true
}

/// setRule: the preset a channel loads whenever this output starts playing. None removes the
/// rule. A changed rule moves to the end, as `{ ...rest, [key]: name }` does.
pub fn set_rule(outputs: &mut [SavedOutput], output_id: &str, key: &str, name: Option<&str>) {
    for o in outputs.iter_mut().filter(|o| o.id == output_id) {
        let mut rest = o.presets.take().unwrap_or_default();
        rest.remove(key);
        if let Some(n) = name {
            rest.insert(key.to_string(), n.to_owned());
        }
        o.presets = Some(rest);
    }
}

/// applyCorrection: the output's correction changes; when it is the one playing, the returned
/// preset goes to `engine.setPreset` (a live edit, not a new plan). `correction`: as stored
/// (absent, null or a preset).
pub fn apply_correction(
    outputs: &mut [SavedOutput],
    output_id: &str,
    correction: Option<Option<NamedPreset>>,
    active_id: Option<&str>,
) -> Option<Preset> {
    let live = (Some(output_id) == active_id).then(|| {
        correction
            .clone()
            .flatten()
            .map(|c| c.preset)
            .unwrap_or(FLAT)
    });
    for o in outputs.iter_mut().filter(|o| o.id == output_id) {
        o.correction = correction.clone();
    }
    live
}

// ---- devices.ts: re-detected devices ------------------------------------------------------------

/// `a.replace(/\(\d+- /, "(")`
fn strip_counter(s: &str) -> std::borrow::Cow<'_, str> {
    let b = s.as_bytes();
    for i in 0..b.len() {
        if b[i] != b'(' {
            continue;
        }
        let d = b[i + 1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if d > 0 && b[i + 1 + d..].starts_with(b"- ") {
            return format!("{}({}", &s[..i], &s[i + 1 + d + 2..]).into();
        }
    }
    s.into()
}

/// The same device under Windows' re-detection counter: "(7- Arctis…)" and "(8- Arctis…)".
pub fn same_device(a: &str, b: &str) -> bool {
    strip_counter(a) == strip_counter(b)
}

/// adoptRenamed: a saved output whose id is no longer listed, while a device of the same name is
/// listed and not saved yet, is that device under a new id. None when nothing moved.
pub fn adopt_renamed(outputs: &[SavedOutput], devices: &[DeviceInfo]) -> Option<Vec<SavedOutput>> {
    let mut saved: Vec<&str> = outputs.iter().map(|o| o.id.as_str()).collect();
    let mut moved = false;
    let mut next = Vec::with_capacity(outputs.len());
    for o in outputs {
        if saved.contains(&o.id.as_str()) && devices.iter().any(|d| d.id == o.id) {
            next.push(o.clone());
            continue;
        }
        let same = devices.iter().find(|d| {
            same_device(&d.name, &o.name)
                && !saved.contains(&d.id.as_str())
                && !super::plan::is_virtual_device(d)
        });
        match same {
            None => next.push(o.clone()),
            Some(d) => {
                moved = true;
                saved.push(&d.id);
                next.push(SavedOutput {
                    id: d.id.clone(),
                    name: d.name.clone(),
                    ..o.clone()
                });
            }
        }
    }
    moved.then_some(next)
}

/// App's devices effect: the outputs after adoption, and the hand-picked output's new id.
/// None: nothing moved. The inner Option is the new `chosen`, when it has to change.
pub fn on_devices(
    outputs: &[SavedOutput],
    devices: &[DeviceInfo],
    chosen: Option<&str>,
) -> Option<(Vec<SavedOutput>, Option<String>)> {
    let moved = adopt_renamed(outputs, devices)?;
    let was = outputs.iter().position(|o| Some(o.id.as_str()) == chosen);
    let chosen = was
        .filter(|&i| Some(moved[i].id.as_str()) != chosen)
        .map(|i| moved[i].id.clone());
    Some((moved, chosen))
}
