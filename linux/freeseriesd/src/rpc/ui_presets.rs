//! owned by the native window's presets package (S2): `presets_state`, `preset_use`, `preset_store`,
//! `preset_remove`, `preset_to_text`, `preset_import_file`, `preset_export_file`, `preset_rule`, `preset_compare`.
//!
//! The preset menu of the Slint window (views.tsx `PresetPicker`) as intents: the window sends a name and a
//! channel, the daemon holds the curves, applies App.tsx's naming rules (`plan::edited_name`) and writes the
//! settings (`settings-changed` goes to the window as for any daemon-side patch). Equalizer APO text is parsed
//! and written here (`freeseries::eq::parse`, `eqmath::format_preset`): the window never sees a curve.
//! These names are new, so no older command is shadowed.

use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::ipc::Peer;
use crate::policy::jsnum::to_js_string;
use crate::policy::ordmap::OrdMap;
use crate::policy::settings::{self, Json, NamedPreset, Saved, SavedChannel};
use crate::policy::{eqmath, follow, plan};
use freeseries::engine::Status;
use freeseries::eq::{self, Preset};

pub fn handle(call: &Call) -> Handled {
    let r = match call.cmd {
        "presets_state" => state(call),
        "preset_use" => change(call, use_preset),
        "preset_store" => change(call, store_preset),
        "preset_remove" => change(call, remove_preset),
        "preset_to_text" => to_text(call),
        "preset_import_file" => import_file(call),
        "preset_export_file" => export_file(call),
        "preset_rule" => rule(call),
        "preset_compare" => compare(call),
        _ => return Handled::NotMine,
    };
    Handled::Now(r)
}

type Patch = Vec<(&'static str, Json)>;

fn to_json<T: serde::Serialize>(v: &T) -> Json {
    Json::parse(&to_js_string(v)).unwrap_or(Json::Null)
}

fn channel_arg(call: &Call) -> Result<String, String> {
    let key: String = call.get("channel")?;
    Ok(if key.is_empty() { "main".into() } else { key })
}

/// A daemon-side patch, told to the window as `settings-changed` (as `plan.rs` does).
/// Started by the window (its own intent): it counts as the UI's import, so `state_get` returns the saved
/// settings to a reopened window.
fn apply(call: &Call, patch: Patch) -> Result<(), String> {
    let mut obj = OrdMap::new();
    for (k, v) in patch {
        obj.insert(k.into(), v);
    }
    let patch = Json::Obj(obj);
    let from_ui = matches!(call.peer(), Some((Peer::Ui, _)));
    let changed = if from_ui {
        settings::patch_from_ui(&patch)?
    } else {
        settings::patch(&patch)?
    };
    if changed
        && let Json::Obj(keys) = &patch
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
        if let Ok(raw) = serde_json::value::RawValue::from_string(to_js_string(&Json::Obj(out))) {
            crate::ipc::send_event_raw(ui, "settings-changed", &raw);
        }
    }
    Ok(())
}

/// Runs a pure change on the saved settings and writes what it patches.
fn change(call: &Call, f: fn(&Saved, &Call) -> Result<Patch, String>) -> Result<Value, String> {
    let patch = settings::with(|s| f(s, call)).ok_or("settings are not loaded yet")??;
    apply(call, patch)?;
    Ok(Value::Null)
}

/// Flat, a built-in or a saved preset by name.
fn find(s: &Saved, name: &str) -> Option<Preset> {
    find_from(s, name, false)
}

/// `library_first`: a "Yours" row, which may share a built-in's name.
fn find_from(s: &Saved, name: &str, library_first: bool) -> Option<Preset> {
    if library_first && let Some(n) = s.library.iter().find(|n| n.name == name) {
        return Some(n.preset.clone());
    }
    if name == "Flat" {
        return Some(plan::FLAT);
    }
    plan::find_sound(&s.library, name).cloned()
}

fn channel_of(s: &Saved, key: &str) -> SavedChannel {
    s.channels
        .get(key)
        .cloned()
        .unwrap_or_else(|| plan::default_channel().clone())
}

/// `applyPreset(preset, name)` on one channel.
fn put(s: &Saved, key: &str, preset: Preset, name: Option<&str>) -> Patch {
    let was = channel_of(s, key);
    let preset_name = plan::edited_name(&was.preset_name, &preset, name);
    let mut channels = s.channels.clone();
    channels.insert(
        key.into(),
        SavedChannel {
            preset,
            preset_name,
            ..was
        },
    );
    vec![("channels", to_json(&channels))]
}

fn use_preset(s: &Saved, call: &Call) -> Result<Patch, String> {
    let key = channel_arg(call)?;
    let name: String = call.get("name")?;
    let yours = call.arg("source").and_then(Value::as_str) == Some("library");
    let preset =
        find_from(s, &name, yours).ok_or_else(|| format!("no preset called \"{name}\""))?;
    // Flat is applied without a name: `applyPreset(FLAT)`.
    Ok(put(
        s,
        &key,
        preset,
        (name != "Flat").then_some(name.as_str()),
    ))
}

fn store_preset(s: &Saved, call: &Call) -> Result<Patch, String> {
    let key = channel_arg(call)?;
    let name: String = call.get("name")?;
    let name = name.trim();
    if name.is_empty() {
        return Err("Give it a name.".into());
    }
    if name == "Flat" || plan::builtin().iter().any(|b| b.name == name) {
        return Err("\"Flat\" and the built-in names are taken.".into());
    }
    let ch = channel_of(s, &key);
    let mut library = s.library.clone();
    library.retain(|n| n.name != name);
    library.push(NamedPreset {
        name: name.into(),
        preset: ch.preset.clone(),
    });
    let mut channels = s.channels.clone();
    channels.insert(
        key,
        SavedChannel {
            preset_name: name.into(),
            ..ch
        },
    );
    Ok(vec![
        ("library", to_json(&library)),
        ("channels", to_json(&channels)),
    ])
}

fn remove_preset(s: &Saved, call: &Call) -> Result<Patch, String> {
    let name: String = call.get("name")?;
    let mut library = s.library.clone();
    library.retain(|n| n.name != name);
    Ok(vec![("library", to_json(&library))])
}

/// The playing output's id.
fn playing() -> Option<String> {
    match cx().engine()?.status() {
        Status::Running { output } => Some(output),
        _ => None,
    }
}

/// `{builtin: [{name, bands}], device: {id, name, rule}|null}`: what the menu lists besides the settings.
fn state(call: &Call) -> Result<Value, String> {
    let key = channel_arg(call)?;
    let builtin: Vec<Value> = plan::builtin()
        .iter()
        .map(|b| json!({"name": b.name, "bands": b.preset.bands.len()}))
        .collect();
    let active = playing();
    let device = settings::with(|s| device_of(s, &key, active.as_deref())).flatten();
    // The output whose correction "Open Devices" shows: the playing one, else the first saved (React `editingOutput`).
    let correction = settings::with(|s| correction_id(s, active.as_deref())).flatten();
    Ok(json!({"builtin": builtin, "device": device, "correctionId": correction}))
}

fn correction_id(s: &Saved, active: Option<&str>) -> Option<String> {
    active
        .map(str::to_string)
        .or_else(|| s.outputs.first().map(|o| o.id.clone()))
}

fn device_of(s: &Saved, key: &str, active: Option<&str>) -> Option<Value> {
    let id = active?;
    let out = s.outputs.iter().find(|o| o.id == id);
    let name = out
        .map(|o| plan::short_name(&o.name))
        .filter(|n| !n.is_empty())
        .unwrap_or("Unknown device");
    let rule = out
        .and_then(|o| o.presets.as_ref())
        .and_then(|p| p.get(key).cloned());
    Some(json!({"id": id, "name": name, "rule": rule}))
}

fn text_of(s: &Saved, key: &str) -> String {
    eqmath::format_preset(&channel_of(s, key).preset)
}

fn to_text(call: &Call) -> Result<Value, String> {
    let key = channel_arg(call)?;
    let text = settings::with(|s| text_of(s, &key)).ok_or("settings are not loaded yet")?;
    Ok(json!({ "text": text }))
}

const MAX_FILE: u64 = 64 * 1024;

/// `file.name.replace(/(\s*ParametricEQ)?\.txt$/i, "")`
fn name_of_file(path: &std::path::Path) -> String {
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut name = file.as_str();
    if name.len() >= 4 && name[name.len() - 4..].eq_ignore_ascii_case(".txt") {
        name = &name[..name.len() - 4];
        let t = name.trim_end();
        if t.len() >= 12 && t[t.len() - 12..].eq_ignore_ascii_case("ParametricEQ") {
            name = t[..t.len() - 12].trim_end();
        }
    }
    name.to_string()
}

/// The preset of an Equalizer APO file's text, or why it is not one.
fn parse_apo(text: &str) -> Result<Preset, String> {
    let apo = text.lines().any(|l| {
        let l = l.trim_start().to_ascii_lowercase();
        l.starts_with("preamp:") || l.starts_with("filter")
    });
    if !apo {
        return Err("That file is not an Equalizer APO preset.".into());
    }
    Ok(eq::parse(text))
}

fn read_apo(path: &std::path::Path) -> Result<Preset, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Could not read that file: {e}"))?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return Err("That file is not an Equalizer APO preset.".into());
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Could not read that file: {e}"))?;
    parse_apo(&String::from_utf8_lossy(&bytes))
}

/// `{channel, path}`: the file's curve goes to the channel, named after the file.
fn import_file(call: &Call) -> Result<Value, String> {
    let key = channel_arg(call)?;
    let path: String = call.get("path")?;
    let path = std::path::PathBuf::from(path);
    let preset = read_apo(&path)?;
    let name = name_of_file(&path);
    let bands = preset.bands.len();
    let patch = settings::with(|s| put(s, &key, preset, Some(&name)))
        .ok_or("settings are not loaded yet")?;
    apply(call, patch)?;
    Ok(json!({"name": name, "bands": bands}))
}

/// `{channel, path}`: the channel's curve as an Equalizer APO file (the window asked the portal where).
fn export_file(call: &Call) -> Result<Value, String> {
    let key = channel_arg(call)?;
    let path: String = call.get("path")?;
    let text = settings::with(|s| text_of(s, &key)).ok_or("settings are not loaded yet")?;
    std::fs::write(&path, text).map_err(|e| format!("Could not write that file: {e}"))?;
    Ok(Value::Null)
}

/// `{channel, on}`: the playing output loads the channel's current preset (or none) whenever it plays.
fn rule(call: &Call) -> Result<Value, String> {
    let key = channel_arg(call)?;
    let on: bool = call.get("on")?;
    let active = playing();
    let patch = settings::with(|s| rule_patch(s, &key, active.as_deref(), on))
        .ok_or("settings are not loaded yet")??;
    apply(call, patch)?;
    Ok(Value::Null)
}

fn rule_patch(s: &Saved, key: &str, active: Option<&str>, on: bool) -> Result<Patch, String> {
    let id = active.ok_or("Start audio first.")?;
    let ch = channel_of(s, key);
    let base = plan::base_name(&ch.preset_name).to_string();
    if on {
        let saved = !ch.preset_name.ends_with(" (edited)") && find(s, &base).is_some();
        if !saved {
            return Err("Save the edit as a preset first.".into());
        }
    }
    let mut outputs = s.outputs.clone();
    follow::set_rule(&mut outputs, id, key, on.then_some(base.as_str()));
    Ok(vec![("outputs", to_json(&outputs))])
}

/// `{channel, a, b}` by name: the blind test of two presets starts (the window's compare page shows it).
fn compare(call: &Call) -> Result<Value, String> {
    let key = channel_arg(call)?;
    let (a, b): (String, String) = (call.get("a")?, call.get("b")?);
    let pair = settings::with(|s| -> Result<[NamedPreset; 2], String> {
        let one = |n: &str| {
            find(s, n)
                .map(|preset| NamedPreset {
                    name: n.into(),
                    preset,
                })
                .ok_or_else(|| format!("no preset called \"{n}\""))
        };
        Ok([one(&a)?, one(&b)?])
    })
    .ok_or("settings are not loaded yet")??;
    let [pa, pb] = pair;
    let c = plan::start_comparison(&key, pa, pb, crate::policy::agent::daemon::random());
    plan::begin_comparison(c)?;
    super::compare::announce();
    serde_json::to_value(plan::comparison()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn saved(json: &str) -> Saved {
        Saved::from_json(json)
    }

    #[test]
    fn file_names_lose_parametric_eq_and_txt() {
        assert_eq!(
            name_of_file(Path::new("/x/HD 650 ParametricEQ.txt")),
            "HD 650"
        );
        assert_eq!(name_of_file(Path::new("/x/mine.TXT")), "mine");
        assert_eq!(name_of_file(Path::new("/x/plain")), "plain");
    }

    #[test]
    fn only_apo_text_is_a_preset() {
        let p =
            parse_apo("Preamp: -6.2 dB\nFilter 1: ON PK Fc 105 Hz Gain -2.5 dB Q 0.70\n").unwrap();
        assert_eq!((p.preamp_db, p.bands.len()), (-6.2, 1));
        assert!(parse_apo("hello world").is_err());
    }

    fn run(
        f: fn(&Saved, &Call) -> Result<Patch, String>,
        s: &Saved,
        args: Value,
    ) -> Result<Patch, String> {
        let id = Value::Null;
        f(s, &Call::new("t", &args, Default::default(), &id))
    }

    #[test]
    fn use_store_remove_and_rule() {
        let s = saved(
            r#"{"channels":{"main":{"volume":1,"muted":false,"presetName":"Flat","preset":{"preampDb":0,"bands":[]}}},"outputs":[{"id":"o1","name":"Cans"}]}"#,
        );
        let patch = run(
            use_preset,
            &s,
            json!({"channel": "main", "name": "Bass boost"}),
        )
        .unwrap();
        let channels = to_js_string(&patch[0].1);
        assert!(
            channels.contains("\"presetName\":\"Bass boost\""),
            "{channels}"
        );
        assert!(run(use_preset, &s, json!({"channel": "main", "name": "Nope"})).is_err());

        assert_eq!(
            run(store_preset, &s, json!({"channel": "main", "name": "  "})).unwrap_err(),
            "Give it a name."
        );
        assert!(
            run(
                store_preset,
                &s,
                json!({"channel": "main", "name": "Bass boost"})
            )
            .is_err()
        );
        let p = run(
            store_preset,
            &s,
            json!({"channel": "main", "name": " Mine "}),
        )
        .unwrap();
        assert!(to_js_string(&p[0].1).contains("\"name\":\"Mine\""));
        let s2 = saved(r#"{"library":[{"name":"Mine","preset":{"preampDb":0,"bands":[]}}]}"#);
        let p = run(remove_preset, &s2, json!({"name": "Mine"})).unwrap();
        assert_eq!(to_js_string(&p[0].1), "[]");

        assert_eq!(
            rule_patch(&s, "main", None, true).unwrap_err(),
            "Start audio first."
        );
        let p = rule_patch(&s, "main", Some("o1"), true).unwrap();
        assert!(
            to_js_string(&p[0].1).contains("\"presets\":{\"main\":\"Flat\"}"),
            "{}",
            to_js_string(&p[0].1)
        );
        let d = device_of(&s, "main", Some("o1")).unwrap();
        assert_eq!(d["name"], "Cans");
        assert!(d["rule"].is_null());
    }

    #[test]
    fn the_correction_target_is_the_playing_output_or_the_first_saved() {
        let s = saved(r#"{"outputs":[{"id":"o1","name":"A"},{"id":"o2","name":"B"}]}"#);
        assert_eq!(correction_id(&s, Some("o2")).as_deref(), Some("o2"));
        assert_eq!(correction_id(&s, None).as_deref(), Some("o1"));
        assert_eq!(correction_id(&saved("{}"), None), None);
    }

    #[test]
    fn edited_names_and_the_device_rule_follow_the_daemons_rules() {
        // a channel on a built-in, then one band moved: the name carries " (edited)" (plan::edited_name), and the
        // per-device rule refuses an edited sound but takes a saved one.
        let s = saved(
            r#"{"channels":{"main":{"volume":1,"muted":false,"presetName":"Bass boost (edited)","preset":{"preampDb":0,"bands":[]}}},"outputs":[{"id":"o1","name":"Cans"}]}"#,
        );
        assert_eq!(
            rule_patch(&s, "main", Some("o1"), true).unwrap_err(),
            "Save the edit as a preset first."
        );
        // switching a rule off never needs a saved sound
        assert!(rule_patch(&s, "main", Some("o1"), false).is_ok());
        // loading a built-in over an edited channel gives the plain name, Flat gives "Flat"
        let p = run(
            use_preset,
            &s,
            json!({"channel": "main", "name": "Footsteps"}),
        )
        .unwrap();
        assert!(to_js_string(&p[0].1).contains("\"presetName\":\"Footsteps\""));
        let p = run(use_preset, &s, json!({"channel": "main", "name": "Flat"})).unwrap();
        assert!(to_js_string(&p[0].1).contains("\"presetName\":\"Flat\""));
        // saving under a name clears "(edited)" and a re-save replaces the entry, moved to the end
        let s2 = saved(
            r#"{"channels":{"main":{"volume":1,"muted":false,"presetName":"Mine (edited)","preset":{"preampDb":-1,"bands":[]}}},"library":[{"name":"Mine","preset":{"preampDb":0,"bands":[]}},{"name":"Other","preset":{"preampDb":0,"bands":[]}}]}"#,
        );
        let p = run(
            store_preset,
            &s2,
            json!({"channel": "main", "name": "Mine"}),
        )
        .unwrap();
        let lib = to_js_string(&p[0].1);
        assert!(
            lib.find("Other").unwrap() < lib.find("Mine").unwrap(),
            "{lib}"
        );
        assert!(to_js_string(&p[1].1).contains("\"presetName\":\"Mine\""));
    }

    #[test]
    fn a_patch_from_the_window_makes_state_get_answer_the_library() {
        use std::time::Instant;
        let dir = std::env::temp_dir().join(format!("fs-ui-presets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let patch =
            Json::parse(r#"{"library":[{"name":"Mine","preset":{"preampDb":0,"bands":[]}}]}"#)
                .unwrap();
        let mut a = settings::Settings::load(dir.join("a.json"));
        assert_eq!(a.state_json(), "{}");
        a.patch(&patch, Instant::now()).unwrap();
        assert_eq!(
            a.state_json(),
            "{}",
            "a daemon-side patch is not the window's import"
        );
        let mut b = settings::Settings::load(dir.join("b.json"));
        b.patch_from_ui(&patch, Instant::now()).unwrap();
        assert!(b.state_json().contains("Mine"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
