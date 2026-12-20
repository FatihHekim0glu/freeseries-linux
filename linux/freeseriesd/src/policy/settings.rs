//! owned by WP20: settings.json, owned by the daemon (plan §15 "Settings move first").
//!
//! The persisted schema is a serde mirror of `app/src/store.ts`'s `Saved` (pre-work policy-settings-tray):
//! `JSON.stringify(saved)` and this module's `to_json` are byte-equal, `migrate` is ported, and fields
//! only a newer UI knows survive (`extra`). On top of it, [`Settings`] holds the file: load at start,
//! shallow-merge patches, and write atomically (tmp, fsync, rename; mode 0600, since the file holds the
//! agent token) at most every 500 ms from one main-loop hook, with a final flush at exit. No thread.
//!
//! Wrong-typed values reset that one field (as `load()` does); a file that cannot be read or is not a JSON
//! object is kept as `settings.json.corrupt` before the first write replaces it (when it cannot be moved
//! aside, nothing is written over it). A failing write is retried with a growing delay (500 ms up to 60 s).
//!
//! The one-time localStorage import: `state_get` answers `{}` until the window itself has patched
//! (`Settings::patch_from_ui`) or a file was loaded. Daemon-side patches (`patch`: dial, ctl, agent) never
//! count, so they cannot make the UI skip the upload. WP21/WP22/WP25: patch freely; the file may then hold
//! just your keys until the UI's first upload, which merges over them.
//!
use super::jsnum::to_js_string;
use super::ordmap::OrdMap;
use freeseries::eq::Preset;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::daemon::Daemon;
use crate::paths::{WriteThrottle, sweep_temps, write_atomic};
use serde::de::{DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

// ------------------------------------------------------------------ a JS-shaped JSON value

/// A JSON value with JavaScript's object semantics: ordered keys, numbers are f64, plus `Undef` (a key
/// whose value is `undefined`, which `JSON.stringify` drops). Used for `migrate` and unknown fields.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Undef,
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(OrdMap<Json>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(o) => o.get(key).filter(|v| !matches!(v, Json::Undef)),
            _ => None,
        }
    }
    /// JS truthiness.
    pub fn truthy(&self) -> bool {
        match self {
            Json::Undef | Json::Null => false,
            Json::Bool(b) => *b,
            Json::Num(n) => *n != 0.0 && !n.is_nan(),
            Json::Str(s) => !s.is_empty(),
            Json::Arr(_) | Json::Obj(_) => true,
        }
    }
    fn nullish(v: Option<&Json>) -> bool {
        matches!(v, None | Some(Json::Null) | Some(Json::Undef))
    }
    pub fn parse(text: &str) -> Option<Json> {
        serde_json::from_str(text).ok()
    }
}

impl Serialize for Json {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Json::Undef | Json::Null => s.serialize_unit(),
            Json::Bool(b) => s.serialize_bool(*b),
            Json::Num(n) => s.serialize_f64(*n),
            Json::Str(v) => s.serialize_str(v),
            Json::Arr(a) => {
                let mut q = s.serialize_seq(Some(a.len()))?;
                for v in a {
                    q.serialize_element(v)?;
                }
                q.end()
            }
            Json::Obj(o) => {
                let mut m = s.serialize_map(None)?;
                for (k, v) in o.iter() {
                    if !matches!(v, Json::Undef) {
                        m.serialize_entry(k, v)?;
                    }
                }
                m.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Json {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Json;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Json, E> {
                Ok(Json::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Json, E> {
                Ok(Json::Num(v as f64))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Json, E> {
                Ok(Json::Num(v as f64))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Json, E> {
                Ok(Json::Num(v))
            }
            fn visit_str<E>(self, v: &str) -> Result<Json, E> {
                Ok(Json::Str(v.to_owned()))
            }
            fn visit_string<E>(self, v: String) -> Result<Json, E> {
                Ok(Json::Str(v))
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_none<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = a.next_element()? {
                    v.push(x);
                }
                Ok(Json::Arr(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Json, A::Error> {
                let mut o = OrdMap::new();
                while let Some((k, v)) = a.next_entry::<String, Json>()? {
                    o.insert(k, v);
                }
                Ok(Json::Obj(o))
            }
        }
        d.deserialize_any(V)
    }
}

/// Typed read of a JSON subtree (round trip through text: this path runs once per load).
fn typed<T: DeserializeOwned>(j: &Json) -> Option<T> {
    serde_json::from_str(&to_js_string(j)).ok()
}

/// The built-in presets `migrate` looks sounds up in: a private copy of what WP23's `policy/builtin.rs` will
/// hold (generated from builtin.ts; that file is not WP20's to fill in).
pub mod builtin {
    use super::NamedPreset;
    use freeseries::eq::{Band, Kind, Preset};

    pub struct Builtin {
        pub name: &'static str,
        pub preamp_db: f64,
        pub bands: &'static [Band],
    }

    impl Builtin {
        pub fn preset(&self) -> Preset {
            Preset {
                preamp_db: self.preamp_db,
                bands: self.bands.to_vec(),
            }
        }
        pub fn to_named(&self) -> NamedPreset {
            NamedPreset {
                name: self.name.to_string(),
                preset: self.preset(),
            }
        }
    }

    /// `BUILTIN` of builtin.ts, in the same order.
    pub static BUILTIN: [Builtin; 6] = [
        Builtin {
            name: "Footsteps",
            preamp_db: -4.7,
            bands: &[
                Band {
                    kind: Kind::LowShelf,
                    fc: 110.0,
                    gain_db: -4.0,
                    q: 0.71,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 250.0,
                    gain_db: -2.0,
                    q: 1.0,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 2500.0,
                    gain_db: 4.0,
                    q: 1.2,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 4500.0,
                    gain_db: 3.0,
                    q: 1.5,
                },
                Band {
                    kind: Kind::HighShelf,
                    fc: 9000.0,
                    gain_db: 1.5,
                    q: 0.71,
                },
            ],
        },
        Builtin {
            name: "Bass boost",
            preamp_db: -6.0,
            bands: &[
                Band {
                    kind: Kind::LowShelf,
                    fc: 90.0,
                    gain_db: 6.0,
                    q: 0.71,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 250.0,
                    gain_db: -1.5,
                    q: 1.0,
                },
            ],
        },
        Builtin {
            name: "Voice clarity",
            preamp_db: -3.5,
            bands: &[
                Band {
                    kind: Kind::LowShelf,
                    fc: 120.0,
                    gain_db: -3.0,
                    q: 0.71,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 300.0,
                    gain_db: -2.0,
                    q: 1.0,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 3000.0,
                    gain_db: 3.5,
                    q: 1.0,
                },
                Band {
                    kind: Kind::HighShelf,
                    fc: 8000.0,
                    gain_db: 1.0,
                    q: 0.71,
                },
            ],
        },
        Builtin {
            name: "Late night",
            preamp_db: -4.0,
            bands: &[
                Band {
                    kind: Kind::LowShelf,
                    fc: 80.0,
                    gain_db: 4.0,
                    q: 0.71,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 1000.0,
                    gain_db: -1.0,
                    q: 0.8,
                },
                Band {
                    kind: Kind::HighShelf,
                    fc: 8000.0,
                    gain_db: 3.0,
                    q: 0.71,
                },
            ],
        },
        Builtin {
            name: "PSense Game",
            preamp_db: -4.5,
            bands: &[
                Band {
                    kind: Kind::Peak,
                    fc: 31.0,
                    gain_db: 2.2,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 62.0,
                    gain_db: 4.5,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 125.0,
                    gain_db: -2.0,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 250.0,
                    gain_db: -2.2,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 500.0,
                    gain_db: -0.6,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 1000.0,
                    gain_db: -0.3,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 2000.0,
                    gain_db: 2.5,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 4000.0,
                    gain_db: 0.1,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 8000.0,
                    gain_db: 3.3,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 16000.0,
                    gain_db: 1.3,
                    q: 1.41,
                },
            ],
        },
        Builtin {
            name: "PSense Media",
            preamp_db: -6.1,
            bands: &[
                Band {
                    kind: Kind::Peak,
                    fc: 31.0,
                    gain_db: 5.0,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 62.0,
                    gain_db: 5.5,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 125.0,
                    gain_db: -2.4,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 250.0,
                    gain_db: -1.6,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 500.0,
                    gain_db: -1.1,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 1000.0,
                    gain_db: -0.6,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 2000.0,
                    gain_db: 2.1,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 4000.0,
                    gain_db: -0.3,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 8000.0,
                    gain_db: 2.9,
                    q: 1.41,
                },
                Band {
                    kind: Kind::Peak,
                    fc: 16000.0,
                    gain_db: 1.8,
                    q: 1.41,
                },
            ],
        },
    ];

    /// All built-ins as owned presets (for `migrate`, tests and the RPC listing).
    pub fn named() -> Vec<NamedPreset> {
        BUILTIN.iter().map(Builtin::to_named).collect()
    }
}

// ------------------------------------------------------------------ schema

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedPreset {
    pub name: String,
    pub preset: Preset,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EarPoint {
    pub hz: f64,
    pub deviation_db: f64,
    pub limited: bool,
}

/// The last ear test on an output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EarTest {
    pub date: String,
    pub correction: Option<String>,
    pub points: Vec<EarPoint>,
}

/// `correction` distinguishes "absent" (`None`) from `null` (`Some(None)`), as JSON.stringify does.
fn some_option<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

/// One of the user's real outputs. `id` is `pw:<node.name>` on Linux.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedOutput {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "some_option"
    )]
    pub correction: Option<Option<NamedPreset>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presets: Option<OrdMap<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ear_test: Option<EarTest>,
    #[serde(flatten)]
    pub extra: OrdMap<Json>,
}

/// A channel: mixer settings and its sound. Missing fields take `DEFAULT_CHANNEL`'s values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedChannel {
    pub volume: f64,
    pub muted: bool,
    pub preset_name: String,
    pub preset: Preset,
    #[serde(flatten)]
    pub extra: OrdMap<Json>,
}

impl Default for SavedChannel {
    fn default() -> Self {
        SavedChannel {
            volume: 1.0,
            muted: false,
            preset_name: "Flat".into(),
            preset: Preset::default(),
            extra: OrdMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenMode {
    Stock,
    Ours,
    Off,
}

/// `DEFAULT_SCREEN`: `{ mode: "stock", shift: true, idleMinutes: 5 }`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScreenSettings {
    pub mode: ScreenMode,
    pub shift: bool,
    pub idle_minutes: f64,
}

impl Default for ScreenSettings {
    fn default() -> Self {
        ScreenSettings {
            mode: ScreenMode::Stock,
            shift: true,
            idle_minutes: 5.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SavedMic {
    pub device: Option<String>,
    pub on: bool,
    /// 0 to 1.
    pub strength: f64,
    /// -12 to +12.
    pub volume_db: f64,
    pub eq: Preset,
    pub monitor: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// Includes 0.3.x's `suppress`, which the TypeScript also keeps in the object.
    #[serde(flatten)]
    pub extra: OrdMap<Json>,
}

impl Default for SavedMic {
    fn default() -> Self {
        SavedMic {
            device: None,
            on: false,
            strength: 1.0,
            volume_db: 0.0,
            eq: Preset::default(),
            monitor: false,
            device_name: None,
            extra: OrdMap::new(),
        }
    }
}

/// `Saved` of store.ts. Field order is the order the UI writes (App.tsx `settings.save({...})`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub source: Option<String>,
    pub outputs: Vec<SavedOutput>,
    pub running: bool,
    pub auto_switch: bool,
    pub chosen: Option<String>,
    pub hotkeys: bool,
    pub channels: OrdMap<SavedChannel>,
    pub balance: f64,
    pub bypass: bool,
    pub loud: bool,
    pub library: Vec<NamedPreset>,
    pub assignments: OrdMap<String>,
    pub dial: bool,
    pub display: bool,
    pub screen: ScreenSettings,
    pub headset_settings: OrdMap<f64>,
    pub agent: bool,
    pub agent_token: String,
    pub mic: SavedMic,
    /// Keys only a newer UI knows. Written after the known ones, in file order.
    #[serde(flatten)]
    pub extra: OrdMap<Json>,
}

impl Default for Saved {
    /// `EMPTY` in store.ts.
    fn default() -> Self {
        Saved {
            source: None,
            outputs: vec![],
            running: false,
            auto_switch: true,
            chosen: None,
            hotkeys: true,
            channels: OrdMap::new(),
            balance: 0.0,
            bypass: false,
            loud: false,
            library: vec![],
            assignments: OrdMap::new(),
            dial: true,
            display: true,
            screen: ScreenSettings::default(),
            headset_settings: OrdMap::new(),
            agent: false,
            agent_token: String::new(),
            mic: SavedMic::default(),
            extra: OrdMap::new(),
        }
    }
}

// ------------------------------------------------------------------ migrate (store.ts `migrate`, `fromRoute`)

type Obj = OrdMap<Json>;

fn obj(entries: Vec<(&str, Json)>) -> Json {
    let mut o = OrdMap::new();
    for (k, v) in entries {
        o.insert(k.to_owned(), v);
    }
    Json::Obj(o)
}

/// 0.1.x stored a single route with one global preset.
fn from_route(raw: Obj) -> Obj {
    let truthy = |k: &str| raw.get(k).is_some_and(Json::truthy);
    if truthy("outputs") || !truthy("route") {
        return raw;
    }
    let undef = |v: Option<&Json>| v.cloned().unwrap_or(Json::Undef);
    let route = raw.get("route").unwrap();
    let preset_name = match raw.get("presetName") {
        Some(v) if !Json::nullish(Some(v)) => v.clone(),
        _ => Json::Str("Flat".into()),
    };
    let output = obj(vec![
        ("id", undef(route.get("to"))),
        ("name", Json::Str(String::new())),
        ("presetName", preset_name),
        ("preset", undef(raw.get("preset"))),
    ]);
    let Json::Obj(o) = obj(vec![
        ("bypass", undef(raw.get("bypass"))),
        ("library", undef(raw.get("library"))),
        ("running", Json::Bool(true)),
        ("outputs", Json::Arr(vec![output])),
    ]) else {
        unreachable!()
    };
    o
}

/// store.ts `migrate`. Err is where the TypeScript throws (the UI then starts from `EMPTY`).
#[allow(clippy::result_unit_err)] // the only failure is "the TS would throw"; there is nothing to report
pub fn migrate(stored: Obj) -> Result<Obj, ()> {
    let raw = from_route(stored);
    // `raw` is an OrdMap: `from_route` leaves `undefined` values in it, which `??` treats like null.
    let old: Vec<Json> = match raw.get("outputs") {
        None | Some(Json::Null | Json::Undef) => vec![],
        Some(Json::Arr(a)) => a.clone(),
        Some(_) => return Err(()), // `.some` is not a function
    };
    // `"preset" in o` throws for a primitive.
    let mut any_preset = false;
    for o in &old {
        match o {
            Json::Obj(m) => any_preset |= m.iter().any(|(k, _)| k == "preset"),
            _ => return Err(()),
        }
    }
    let channels_values: Vec<&Json> = match raw.get("channels") {
        Some(Json::Obj(m)) => m.iter().map(|(_, v)| v).collect(),
        Some(Json::Arr(a)) => a.iter().collect(),
        _ => vec![],
    };
    let mut channel_without_preset = false;
    for c in &channels_values {
        match c {
            Json::Null | Json::Undef => return Err(()), // c.preset on null
            c => channel_without_preset |= !c.get("preset").is_some_and(Json::truthy),
        }
    }
    if !any_preset && !channel_without_preset {
        return Ok(raw);
    }
    // [...BUILTIN, ...(raw.library ?? [])]
    let library: Vec<Json> = match raw.get("library") {
        None | Some(Json::Null | Json::Undef) => vec![],
        Some(Json::Arr(a)) => a.clone(),
        Some(_) => return Err(()),
    };
    let builtin_json: Vec<Json> = builtin::named()
        .iter()
        .filter_map(|n| Json::parse(&to_js_string(n)))
        .collect();
    let named: Vec<&Json> = builtin_json.iter().chain(library.iter()).collect();
    for n in &named {
        if matches!(n, Json::Null) {
            return Err(());
        }
    }

    let mut entries: Vec<(String, Json)> = vec![("main".into(), Json::Obj(OrdMap::new()))];
    if let Some(Json::Obj(m)) = raw.get("channels") {
        for (k, v) in m.iter() {
            match entries.iter_mut().find(|(ek, _)| ek == k) {
                Some(slot) => slot.1 = v.clone(),
                None => entries.push((k.to_owned(), v.clone())),
            }
        }
    }
    let mut channels = OrdMap::new();
    for (key, c) in &entries {
        if matches!(c, Json::Null) {
            return Err(());
        }
        let c_preset_name = c.get("presetName");
        let picked = named.iter().find(|n| n.get("name") == c_preset_name);
        let first = old.first();
        let (preset_name, preset) = if c.get("preset").is_some_and(Json::truthy) {
            (
                if Json::nullish(c_preset_name) {
                    Json::Str("Flat".into())
                } else {
                    c_preset_name.unwrap().clone()
                },
                c.get("preset").unwrap().clone(),
            )
        } else if let Some(p) = picked {
            (
                p.get("name").cloned().unwrap_or(Json::Undef),
                p.get("preset").cloned().unwrap_or(Json::Undef),
            )
        } else if key == "main"
            && first
                .and_then(|o| o.get("preset"))
                .is_some_and(Json::truthy)
        {
            let o = first.unwrap();
            (
                if Json::nullish(o.get("presetName")) {
                    Json::Str("Flat".into())
                } else {
                    o.get("presetName").unwrap().clone()
                },
                o.get("preset").unwrap().clone(),
            )
        } else {
            (
                Json::Str("Flat".into()),
                obj(vec![
                    ("preampDb", Json::Num(0.0)),
                    ("bands", Json::Arr(vec![])),
                ]),
            )
        };
        let nn = |k: &str, d: Json| match c.get(k) {
            Some(v) if !Json::nullish(Some(v)) => v.clone(),
            _ => d,
        };
        channels.insert(
            key.clone(),
            obj(vec![
                ("volume", nn("volume", Json::Num(1.0))),
                ("muted", nn("muted", Json::Bool(false))),
                ("presetName", preset_name),
                ("preset", preset),
            ]),
        );
    }
    let outputs: Vec<Json> = old
        .iter()
        .map(|o| {
            obj(vec![
                ("id", o.get("id").cloned().unwrap_or(Json::Undef)),
                ("name", o.get("name").cloned().unwrap_or(Json::Undef)),
                (
                    "correction",
                    o.get("correction").cloned().unwrap_or(Json::Undef),
                ),
            ])
        })
        .collect();
    let mut out = raw;
    out.insert("channels".into(), Json::Obj(channels));
    out.insert("outputs".into(), Json::Arr(outputs));
    Ok(out)
}

// ------------------------------------------------------------------ load

/// Takes `key` as a `T`; absent, undefined or of the wrong type gives `default`.
fn take<T: DeserializeOwned>(o: &mut Obj, key: &str, default: T) -> T {
    o.remove(key)
        .filter(|v| !matches!(v, Json::Undef))
        .and_then(|v| typed(&v))
        .unwrap_or(default)
}

fn take_vec<T: DeserializeOwned>(o: &mut Obj, key: &str) -> Vec<T> {
    match o.remove(key) {
        Some(Json::Arr(a)) => a.iter().filter_map(typed).collect(), // an unreadable element is dropped, not the list
        _ => vec![],
    }
}

fn take_map<T: DeserializeOwned>(o: &mut Obj, key: &str) -> OrdMap<T> {
    let mut out = OrdMap::new();
    if let Some(Json::Obj(m)) = o.remove(key) {
        for (k, v) in m.iter() {
            if let Some(t) = typed(v) {
                out.insert(k.to_owned(), t);
            }
        }
    }
    out
}

impl Saved {
    /// store.ts `localSettings().load()` applied to the stored text. Unreadable text gives the defaults.
    /// (TypeScript quirks not reproduced: a JSON string or array at the top level spreads its characters or
    /// indices into the object; here it is simply unreadable. `undefined` keys are read as absent.)
    pub fn from_json(text: &str) -> Saved {
        match Json::parse(text) {
            Some(Json::Obj(o)) => migrate(o)
                .map(|o| Saved::from_obj(o, true))
                .unwrap_or_default(),
            _ => Saved::default(),
        }
    }

    fn from_obj(mut o: Obj, legacy_mic: bool) -> Saved {
        // `{ ...EMPTY.mic, ...raw.mic }`, then 0.3.x's `suppress` switch becomes `strength`.
        let mut mic_obj = match o.remove("mic") {
            Some(Json::Obj(m)) => m,
            _ => OrdMap::new(),
        };
        if let Some(s) = mic_obj.get("suppress").cloned().filter(|_| legacy_mic) {
            mic_obj.insert(
                "strength".into(),
                Json::Num(if s.truthy() { 1.0 } else { 0.0 }),
            );
        }
        let mic = SavedMic::from_obj(mic_obj);
        let d = Saved::default();
        let saved = Saved {
            source: take(&mut o, "source", d.source),
            outputs: take_vec(&mut o, "outputs"),
            running: take(&mut o, "running", d.running),
            auto_switch: take(&mut o, "autoSwitch", d.auto_switch),
            chosen: take(&mut o, "chosen", d.chosen),
            hotkeys: take(&mut o, "hotkeys", d.hotkeys),
            channels: take_map(&mut o, "channels"),
            balance: take(&mut o, "balance", d.balance),
            bypass: take(&mut o, "bypass", d.bypass),
            loud: take(&mut o, "loud", d.loud),
            library: take_vec(&mut o, "library"),
            assignments: take_map(&mut o, "assignments"),
            dial: take(&mut o, "dial", d.dial),
            display: take(&mut o, "display", d.display),
            screen: take(&mut o, "screen", d.screen),
            headset_settings: take_map(&mut o, "headsetSettings"),
            agent: take(&mut o, "agent", d.agent),
            agent_token: take(&mut o, "agentToken", d.agent_token),
            mic,
            extra: OrdMap::new(),
        };
        let mut saved = saved;
        for (k, v) in o.iter() {
            if !matches!(v, Json::Undef) {
                saved.extra.insert(k.to_owned(), v.clone());
            }
        }
        saved
    }

    /// `JSON.stringify(saved)`, byte for byte as the UI writes it.
    pub fn to_json(&self) -> String {
        to_js_string(self)
    }

    /// Shallow merge of top-level keys, like `{ ...saved, ...patch }` (the `settings_patch` RPC).
    /// A value of the wrong type resets that field to its default, exactly as `from_json` would on load,
    /// so the RPC layer should validate first if it wants to reject instead.
    /// Returns whether the serialized settings changed.
    pub fn apply_patch(&mut self, patch: &Json) -> bool {
        let Json::Obj(p) = patch else { return false };
        let old = self.to_json();
        let Some(Json::Obj(mut cur)) = Json::parse(&old) else {
            return false;
        };
        for (k, v) in p.iter() {
            if !matches!(v, Json::Undef) {
                cur.insert(k.to_owned(), v.clone());
            }
        }
        *self = Saved::from_obj(cur, false);
        self.to_json() != old
    }
}

impl SavedMic {
    fn from_obj(mut o: Obj) -> SavedMic {
        let d = SavedMic::default();
        let mut m = SavedMic {
            device: take(&mut o, "device", d.device),
            on: take(&mut o, "on", d.on),
            strength: take(&mut o, "strength", d.strength),
            volume_db: take(&mut o, "volumeDb", d.volume_db),
            eq: take(&mut o, "eq", d.eq),
            monitor: take(&mut o, "monitor", d.monitor),
            device_name: take(&mut o, "deviceName", d.device_name),
            extra: OrdMap::new(),
        };
        for (k, v) in o.iter() {
            if !matches!(v, Json::Undef) {
                m.extra.insert(k.to_owned(), v.clone());
            }
        }
        m
    }
}

// ------------------------------------------------------------------ the file, in memory

/// Settings are written at most this often (plan §15: 30 patches a second make 2 writes a second).
pub const WRITE_INTERVAL: Duration = Duration::from_millis(500);

/// A failing write is retried at most this rarely.
const MAX_BACKOFF: Duration = Duration::from_secs(60);

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
pub const OWNED: bool = true;

/// settings.json in memory, with its debounced writer. Pure bookkeeping around one file: the daemon
/// drives it from the main loop (`tick` at `deadline`, `flush` at exit); tests drive it directly.
pub struct Settings {
    saved: Saved,
    path: PathBuf,
    throttle: WriteThrottle,
    /// A settings file exists (it was read, or has been written). False means a first start: the UI then
    /// uploads its Stage-1 localStorage once.
    existed: bool,
    /// The window has uploaded (or a file was loaded): `state_get` may answer the whole of `Saved`.
    imported: bool,
    failing: bool,
    /// The delay before the next retry of a failing write.
    backoff: Duration,
    /// The file could not be read and could not be moved aside: never write over it.
    locked: bool,
}

impl Settings {
    /// Reads `path`. A missing file gives the defaults; so does an unreadable one, after it is moved aside
    /// to `<path>.corrupt` so the first write cannot destroy it. Stale temp files of a killed writer
    /// (they hold the agent token) are removed: the daemon is the only writer.
    pub fn load(path: PathBuf) -> Settings {
        sweep_temps(&path);
        let mut locked = false;
        let mut aside = |why: String| {
            let aside = path.with_extension("json.corrupt");
            log::warn!("{}: {why}; kept as {}", path.display(), aside.display());
            if let Err(e) = std::fs::rename(&path, &aside) {
                log::error!("could not move it aside ({e}): not writing over it");
                locked = true;
            }
        };
        let (saved, existed) = match std::fs::read_to_string(&path) {
            Ok(text) => {
                if !matches!(Json::parse(&text), Some(Json::Obj(_))) {
                    aside("not a settings object".into());
                    (Saved::default(), false)
                } else {
                    (Saved::from_json(&text), true)
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Saved::default(), false),
            Err(e) => {
                aside(format!("unreadable ({e})"));
                (Saved::default(), false)
            }
        };
        Settings {
            saved,
            path,
            throttle: WriteThrottle::new(WRITE_INTERVAL),
            existed,
            imported: existed,
            failing: false,
            backoff: WRITE_INTERVAL,
            locked,
        }
    }

    pub fn saved(&self) -> &Saved {
        &self.saved
    }

    /// First start: no settings file yet.
    pub fn is_empty(&self) -> bool {
        !self.existed
    }

    /// What `state_get` answers: `{}` until the window has uploaded or a file was loaded (the UI's cue to
    /// upload its localStorage), else the whole of `Saved`.
    pub fn state_json(&self) -> String {
        if self.imported {
            self.saved.to_json()
        } else {
            "{}".into()
        }
    }

    /// Shallow merge of top-level keys (`{...saved, ...patch}`). Returns whether anything changed; only a
    /// change schedules a write. A patch that is not an object is an error.
    pub fn patch(&mut self, patch: &Json, now: Instant) -> Result<bool, String> {
        self.patch_as(patch, now, false)
    }

    /// `patch` from the window. The first one, even an all-default upload, marks the import done and
    /// makes the file exist (that is how an all-default localStorage is remembered).
    pub fn patch_from_ui(&mut self, patch: &Json, now: Instant) -> Result<bool, String> {
        self.patch_as(patch, now, true)
    }

    fn patch_as(&mut self, patch: &Json, now: Instant, from_ui: bool) -> Result<bool, String> {
        if !matches!(patch, Json::Obj(_)) {
            return Err("settings_patch: patch must be an object".into());
        }
        let nonempty = matches!(patch, Json::Obj(o) if o.iter().next().is_some());
        let mut changed = self.saved.apply_patch(patch);
        if from_ui && !self.imported && nonempty {
            self.imported = true;
            changed = true;
        }
        if changed {
            self.existed = true;
            self.throttle.touch(now);
        }
        Ok(changed)
    }

    /// When the next write is due, if one is pending.
    pub fn deadline(&self) -> Option<Instant> {
        self.throttle.deadline()
    }

    /// Writes when the throttle says it is due. Call from the loop hook.
    pub fn tick(&mut self, now: Instant) {
        if self.throttle.take_due(now) {
            self.write(now);
        }
    }

    /// Writes anything still pending (exit).
    pub fn flush(&mut self) {
        if self.throttle.take_pending() {
            self.write(Instant::now());
        }
    }

    fn write(&mut self, now: Instant) {
        if self.locked {
            return;
        }
        match write_atomic(&self.path, self.saved.to_json().as_bytes()) {
            Ok(()) => {
                if self.failing {
                    log::info!("{} written again", self.path.display());
                }
                self.failing = false;
                self.backoff = WRITE_INTERVAL;
                self.throttle = WriteThrottle::new(WRITE_INTERVAL);
            }
            Err(e) => {
                // Keep the change and try again later, with a growing delay (a read-only config dir must
                // not cost two wakeups a second); say so once.
                if !self.failing {
                    log::error!("could not write {}: {e}", self.path.display());
                }
                self.failing = true;
                self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                self.throttle = WriteThrottle::new(self.backoff);
                self.throttle.touch(now);
            }
        }
    }
}

// ------------------------------------------------------------------ the daemon's one instance

type Listener = Rc<dyn Fn(&Saved)>;

thread_local! {
    static STORE: RefCell<Option<Settings>> = const { RefCell::new(None) };
    static LISTENERS: RefCell<Vec<Listener>> = const { RefCell::new(Vec::new()) };
}

/// Start-up (plan §4 step 3): `daemon::startup` calls it once, before the engine and the nodes.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let settings = Settings::load(cx.paths.settings());
    log::info!(
        "settings: {} ({})",
        cx.paths.settings().display(),
        if settings.is_empty() { "new" } else { "loaded" }
    );
    STORE.with(|s| *s.borrow_mut() = Some(settings));
    cx.on_iteration(|| {
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            let s = s.as_mut()?;
            s.tick(Instant::now());
            s.deadline()
        })
    });
    cx.on_exit(crate::daemon::ExitStage::Flush, |_| {
        STORE.with(|s| {
            if let Some(s) = s.borrow_mut().as_mut() {
                s.flush();
            }
        })
    });
    Ok(())
}

/// Reads the settings (main loop). `None` before `start`.
pub fn with<R>(f: impl FnOnce(&Saved) -> R) -> Option<R> {
    STORE.with(|s| s.borrow().as_ref().map(|s| f(s.saved())))
}

/// `state_get`'s answer.
pub fn state_json() -> Option<String> {
    STORE.with(|s| s.borrow().as_ref().map(Settings::state_json))
}

/// Calls `f` after every change (main loop). The listener runs inside `patch`: it must not patch.
pub fn on_change(f: impl Fn(&Saved) + 'static) {
    LISTENERS.with(|l| l.borrow_mut().push(Rc::new(f)));
}

/// Merges `patch` (main loop). Returns whether anything changed. Listeners run when it did.
/// Daemon-side policy patches with this; it does not count as the UI's one-time import.
pub fn patch(patch: &Json) -> Result<bool, String> {
    merge(patch, false)
}

/// `patch` for a patch the window sent (`settings_patch` from the UI).
pub fn patch_from_ui(patch: &Json) -> Result<bool, String> {
    merge(patch, true)
}

fn merge(patch: &Json, from_ui: bool) -> Result<bool, String> {
    let changed = STORE.with(|s| {
        let mut s = s.borrow_mut();
        let s = s
            .as_mut()
            .ok_or_else(|| "settings are not loaded yet".to_string())?;
        if from_ui {
            s.patch_from_ui(patch, Instant::now())
        } else {
            s.patch(patch, Instant::now())
        }
    })?;
    if changed {
        let listeners: Vec<Listener> = LISTENERS.with(|l| l.borrow().clone());
        if !listeners.is_empty()
            && let Some(saved) = with(Saved::clone)
        {
            for f in listeners {
                f(&saved);
            }
        }
    }
    Ok(changed)
}
