//! Every fixture written by node/export-fixtures.mjs (from the original TypeScript) reproduced by
//! the Rust port: strings, booleans, integers and structure exactly; floats bit-exact or within
//! 1e-9 (relative above 1); JSON text byte-equal wherever the TS object's key order is canonical.

#![cfg(target_os = "linux")]

mod policy_support;

use freeseries::engine::DeviceInfo;
use freeseries::eq::{Band, Kind, Preset};
use freeseriesd::policy::eqmath::{self, EarAnswer, EarPoint, EarState, js};
use freeseriesd::policy::follow::{self, Follower};
use freeseriesd::policy::microute;
use freeseriesd::policy::ordmap::OrdMap as JsMap;
use freeseriesd::policy::plan::{self, Comparison, Inputs};
use freeseriesd::policy::settings::{NamedPreset, SavedChannel, SavedMic, SavedOutput};
use policy_support::{Stats, f, from, js_json, load, load_typed};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// `DeviceInfo` as the fixtures write it: TypeScript's `Device` may leave out what it does not know.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Dev {
    id: String,
    name: String,
    #[serde(default = "two")]
    channels: u16,
    #[serde(default = "rate")]
    sample_rate: u32,
    #[serde(default)]
    spatial: bool,
    #[serde(default)]
    role: Option<freeseries::engine::DeviceRole>,
}
fn two() -> u16 {
    2
}
fn rate() -> u32 {
    48000
}
impl From<Dev> for DeviceInfo {
    fn from(d: Dev) -> DeviceInfo {
        DeviceInfo {
            id: d.id,
            name: d.name,
            channels: d.channels,
            sample_rate: d.sample_rate,
            spatial: d.spatial,
            role: d.role,
            usb: None,
        }
    }
}
fn devs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<DeviceInfo>, D::Error> {
    Ok(Vec::<Dev>::deserialize(d)?
        .into_iter()
        .map(Into::into)
        .collect())
}
fn devices_of(v: &Value) -> Vec<DeviceInfo> {
    from::<Vec<Dev>>(v).into_iter().map(Into::into).collect()
}

#[derive(Deserialize)]
struct MicStatus {
    #[allow(dead_code)]
    running: bool,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
enum Status {
    Stopped,
    Running { output: String },
    Reconnecting {},
}
impl Status {
    fn running_output(&self) -> Option<&str> {
        match self {
            Status::Running { output } => Some(output),
            _ => None,
        }
    }
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}
fn opt_s(v: &Value) -> Option<&str> {
    v.as_str()
}

#[test]
fn js_number_semantics() {
    let mut st = Stats::default();
    for c in load("js_numbers").as_array().unwrap() {
        st.cases += 1;
        let x = f(&c["x"]);
        st.eq("toString", s(&c["str"]), &js::to_string(x));
        st.eq("toFixed(0)", s(&c["fixed0"]), &js::to_fixed(x, 0));
        st.eq("toFixed(1)", s(&c["fixed1"]), &js::to_fixed(x, 1));
        st.eq("toFixed(2)", s(&c["fixed2"]), &js::to_fixed(x, 2));
        let r = js::round(x);
        if f(&c["round"]).to_bits() != r.to_bits() && !(r == 0.0 && f(&c["round"]) == 0.0) {
            st.fail(format!(
                "Math.round({x:?}): expected {}, got {r:?}",
                c["round"]
            ));
        }
    }
    st.finish("js numbers");
}

#[test]
fn v8_math_is_reproduced_bit_for_bit() {
    let bits = |v: &Value| f64::from_bits(u64::from_str_radix(s(v), 16).unwrap());
    let mut n = std::collections::BTreeMap::<&str, (usize, usize, usize)>::new();
    let mut failures = Vec::new();
    let rows = load("jsmath");
    for row in rows.as_array().unwrap() {
        let op = s(&row[0]);
        let (x, y, want) = (bits(&row[1]), bits(&row[2]), bits(&row[3]));
        let got = match op {
            "pow" => js::pow(x, y),
            "log" => js::log(x),
            "log10" => js::log10(x),
            "sin" => js::sin(x),
            "cos" => js::cos(x),
            _ => unreachable!(),
        };
        let libm = match op {
            "pow" => x.powf(y),
            "log" => x.ln(),
            "log10" => x.log10(),
            "sin" => x.sin(),
            _ => x.cos(),
        };
        let e = n.entry(op).or_default();
        e.0 += 1;
        let same = |a: f64| a.to_bits() == want.to_bits() || (a.is_nan() && want.is_nan());
        if !same(libm) {
            e.2 += 1;
        }
        if same(got) {
            e.1 += 1;
        } else if failures.len() < 20 {
            failures.push(format!("{op}({x:e}, {y:e}): V8 {want:e}, port {got:e}"));
        }
    }
    for (op, (all, exact, libm_diff)) in &n {
        println!("Math.{op}: {exact}/{all} bit-exact (the platform libm differs on {libm_diff})");
    }
    assert_eq!(
        n.len(),
        5,
        "jsmath fixture lacks an operation: {:?}",
        n.keys()
    );
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn eqmath_matches_typescript() {
    let fx = load("eqmath");
    let mut st = Stats::default();
    assert_eq!(
        (
            f(&fx["consts"]["F_MIN"]),
            f(&fx["consts"]["F_MAX"]),
            f(&fx["consts"]["DB_RANGE"])
        ),
        (eqmath::F_MIN, eqmath::F_MAX, eqmath::DB_RANGE)
    );
    for c in fx["bandGainDb"].as_array().unwrap() {
        st.cases += 1;
        let b: Band = from(&c["band"]);
        st.num(
            &format!("bandGainDb {} at {}", c["band"], c["f"]),
            f(&c["db"]),
            eqmath::band_gain_db(&b, f(&c["f"])),
        );
    }
    for c in fx["totalGainDb"].as_array().unwrap() {
        st.cases += 1;
        let p: Preset = from(&c["preset"]);
        st.num(
            "totalGainDb",
            f(&c["db"]),
            eqmath::total_gain_db(&p, f(&c["f"])),
        );
    }
    for c in fx["frequencies"].as_array().unwrap() {
        st.cases += 1;
        let n = c["n"].as_u64().unwrap() as usize;
        // Element-wise: frequencies(1) is [NaN] (0/0), which serde_json would write as null.
        let want = c["f"].as_array().unwrap();
        st.eq(
            "frequencies length",
            want.len(),
            eqmath::frequencies(n).len(),
        );
        for (i, (w, got)) in want.iter().zip(eqmath::frequencies(n)).enumerate() {
            st.num(&format!("frequencies({n})[{i}]"), f(w), got);
        }
    }
    for c in fx["clamp"].as_array().unwrap() {
        st.cases += 1;
        let got = eqmath::clamp(f(&c["v"]), f(&c["lo"]), f(&c["hi"]));
        st.eq("clamp", f(&c["out"]).to_bits(), got.to_bits());
    }
    for c in fx["formatHz"].as_array().unwrap() {
        st.cases += 1;
        st.eq("formatHz", s(&c["s"]), &eqmath::format_hz(f(&c["hz"])));
    }
    for c in fx["formatDb"].as_array().unwrap() {
        st.cases += 1;
        st.eq("formatDb", s(&c["s"]), &eqmath::format_db(f(&c["db"])));
    }
    for c in fx["combine"].as_array().unwrap() {
        st.cases += 1;
        let corr: Option<Preset> = from(&c["correction"]);
        let sound: Preset = from(&c["sound"]);
        let got = eqmath::combine(corr.as_ref(), &sound);
        st.eq(
            "combine returns the sound itself",
            c["same"].as_bool().unwrap(),
            matches!(got, std::borrow::Cow::Borrowed(_)),
        );
        st.json("combine", s(&c["json"]), &*got);
    }
    for c in fx["formatPreset"].as_array().unwrap() {
        st.cases += 1;
        let p: Preset = from(&c["preset"]);
        st.eq("formatPreset", s(&c["text"]), &eqmath::format_preset(&p));
    }
    for c in fx["loudnessDb"].as_array().unwrap() {
        st.cases += 1;
        let p: Preset = from(&c["preset"]);
        st.num(
            "loudnessDb",
            f(&c["db"]),
            eqmath::loudness_db(&p, c["loud"].as_bool().unwrap()),
        );
    }
    for c in fx["levelMatch"].as_array().unwrap() {
        st.cases += 1;
        let (a, b): (Preset, Preset) = (from(&c["a"]), from(&c["b"]));
        let m = eqmath::level_match(&a, &b, c["loud"].as_bool().unwrap());
        st.num("levelMatch[0]", f(&c["m"][0]), m[0]);
        st.num("levelMatch[1]", f(&c["m"][1]), m[1]);
    }
    st.finish("eqmath");
}

#[test]
fn eartest_matches_typescript() {
    let fx = load("eartest");
    let mut st = Stats::default();
    st.same("EAR_BANDS", &fx["consts"]["EAR_BANDS"], &eqmath::EAR_BANDS);
    st.num(
        "REFERENCE_DB",
        f(&fx["consts"]["REFERENCE_DB"]),
        eqmath::REFERENCE_DB,
    );
    st.num(
        "CEILING_DB",
        f(&fx["consts"]["CEILING_DB"]),
        eqmath::CEILING_DB,
    );
    st.same("startEar", &fx["start"], &eqmath::start_ear());
    for c in fx["typicalDb"].as_array().unwrap() {
        st.cases += 1;
        st.num("typicalDb", f(&c["db"]), eqmath::typical_db(f(&c["hz"])));
    }
    for (n, run) in fx["runs"].as_array().unwrap().iter().enumerate() {
        st.cases += 1;
        let mut state = eqmath::start_ear();
        for (i, (a, want)) in run["answers"]
            .as_array()
            .unwrap()
            .iter()
            .zip(run["states"].as_array().unwrap())
            .enumerate()
        {
            let heard: EarAnswer = from(a);
            state = eqmath::answer(&state, heard);
            st.same(&format!("run {n} answer {i}"), want, &state);
            // Continue from TS's state, so one far-off ulp cannot cascade into every later step.
            state = from::<EarState>(want);
        }
    }
    for c in fx["earPreset"].as_array().unwrap() {
        st.cases += 1;
        let points: Vec<EarPoint> = from(&c["points"]);
        st.json("earPreset", s(&c["json"]), &eqmath::ear_preset(&points));
    }
    st.finish("eartest");
}

#[test]
fn builtin_presets_are_byte_equal() {
    let fx = load("builtin");
    assert_eq!(js_json(plan::builtin()), s(&fx["json"]));
    println!(
        "builtin: {} presets, JSON byte-equal",
        plan::builtin().len()
    );
}

#[test]
fn devices_match_typescript() {
    devices("devices", false);
}

#[test]
fn linux_devices_are_told_by_role() {
    devices("linux-devices", true);
}

/// The array `key` of a fixture; `must` says it has to be there and not empty (the Windows file has
/// the name cases, the Linux file only the role ones), so a broken export cannot pass silently.
fn rows<'a>(fx: &'a Value, key: &str, must: bool) -> &'a [Value] {
    match fx[key].as_array() {
        Some(a) if !must || !a.is_empty() => a,
        None if !must => &[],
        _ => panic!("fixture array {key} is missing or empty"),
    }
}

fn devices(file: &str, linux: bool) {
    plan::set_linux(linux);
    let fx = load(file);
    let mut st = Stats::default();
    let dev = |name: &str| DeviceInfo {
        id: "x".into(),
        name: name.into(),
        channels: 2,
        sample_rate: 48000,
        ..DeviceInfo::default()
    };
    for c in rows(&fx, "strings", !linux) {
        st.cases += 1;
        let d = dev(s(&c["s"]));
        st.eq(
            &format!("isVirtual {:?}", d.name),
            c["isVirtual"].as_bool().unwrap(),
            plan::is_virtual_device(&d),
        );
        st.eq(
            &format!("isCable {:?}", d.name),
            c["isCable"].as_bool().unwrap(),
            microute::is_cable(&d),
        );
        st.eq(
            &format!("isCableInput {:?}", d.name),
            c["isCableInput"].as_bool().unwrap(),
            microute::is_cable_input(&d),
        );
        st.eq(
            &format!("isCableUnnamed {:?}", d.name),
            c["isCableUnnamed"].as_bool().unwrap(),
            microute::is_cable_unnamed(&d),
        );
        st.eq(
            &format!("shortName {:?}", d.name),
            s(&c["shortName"]),
            plan::short_name(&d.name),
        );
    }
    for c in rows(&fx, "pairs", !linux) {
        st.cases += 1;
        st.eq(
            &format!("sameDevice {:?} {:?}", c["a"], c["b"]),
            c["same"].as_bool().unwrap(),
            follow::same_device(s(&c["a"]), s(&c["b"])),
        );
    }
    for c in fx["lists"].as_array().unwrap() {
        st.cases += 1;
        let devices = devices_of(&c["devices"]);
        st.eq(
            "findVirtualDevice",
            opt_s(&c["findVirtual"]),
            plan::find_virtual_device(&devices).map(|d| d.id.as_str()),
        );
        let got: Vec<Value> = plan::virtual_channels(&devices)
            .iter()
            .map(|v| serde_json::json!({ "key": v.key, "label": v.label, "id": v.device.id }))
            .collect();
        st.same("virtualChannels", &c["channels"], &got);
    }
    for c in fx["adopt"].as_array().unwrap() {
        st.cases += 1;
        let outputs: Vec<SavedOutput> = from(&c["outputs"]);
        let devices = devices_of(&c["devices"]);
        let got = follow::adopt_renamed(&outputs, &devices);
        st.eq(
            "adoptRenamed returns the same array",
            c["same"].as_bool().unwrap(),
            got.is_none(),
        );
        st.json("adoptRenamed", s(&c["json"]), &got.unwrap_or(outputs));
    }
    st.finish(file);
}

#[derive(Deserialize)]
struct FollowCase {
    channels: JsMap<SavedChannel>,
    rules: Option<JsMap<String>>,
    library: Vec<NamedPreset>,
    json: String,
}

#[test]
fn follow_output_matches_typescript() {
    let mut st = Stats::default();
    // Typed straight from the text: a JsMap keeps the object's key order (a Value would sort it).
    for c in load_typed::<Vec<FollowCase>>("follow") {
        st.cases += 1;
        let got = follow::follow_output(&c.channels, c.rules.as_ref(), |name| {
            plan::find_sound(&c.library, name)
        });
        let got = got.map(|r| Followed {
            channels: r.channels,
            backups: r.backups,
        });
        st.json("followOutput", &c.json, &got);
    }
    st.finish("followOutput");
}

#[derive(Serialize)]
struct Followed {
    channels: JsMap<SavedChannel>,
    backups: Vec<NamedPreset>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppInput {
    #[serde(deserialize_with = "devs")]
    devices: Vec<DeviceInfo>,
    source: Option<String>,
    outputs: Vec<SavedOutput>,
    running: bool,
    auto_switch: bool,
    chosen_output: Option<String>,
    mic: SavedMic,
    mic_status: MicStatus,
    #[serde(deserialize_with = "devs")]
    mics: Vec<DeviceInfo>,
    mixer: JsMap<SavedChannel>,
    balance: f64,
    editing_key: String,
    #[allow(dead_code)]
    view: String,
    comparison: Option<Comparison>,
    bypass: bool,
    loud: bool,
    library: Vec<NamedPreset>,
    status: Status,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Action {
    kind: String,
    args: Value,
    random: Option<f64>,
    ret: Value,
    sets: Value,
    sets_json: BTreeMap<String, String>,
    calls: Vec<Value>,
}

#[derive(Deserialize)]
struct AppCase {
    input: AppInput,
    followed: Option<String>,
    out: Value,
    actions: Vec<Action>,
}

impl AppInput {
    fn inputs(&self) -> Inputs<'_> {
        Inputs {
            devices: &self.devices,
            source: self.source.as_deref(),
            outputs: &self.outputs,
            chosen: self.chosen_output.as_deref(),
            auto_switch: self.auto_switch,
            running: self.running,
            mixer: &self.mixer,
            balance: self.balance,
            loud: self.loud,
            comparison: self.comparison.as_ref(),
            running_output: self.status.running_output(),
        }
    }
}

/// TS set `name` in this action, to what `value` is now (JSON bytes, or structurally within TOL).
fn expect_set<T: Serialize>(st: &mut Stats, a: &Action, what: &str, name: &str, value: &T) {
    match a.sets_json.get(name) {
        Some(text) => st.json(what, text, value),
        None => st.fail(format!("{what}: TS did not set {name}")),
    }
}

/// [`expect_set`] that tolerates a key-order-only difference (applyCorrection's outputs only).
fn expect_set_any_order<T: Serialize>(
    st: &mut Stats,
    a: &Action,
    what: &str,
    name: &str,
    value: &T,
) {
    match a.sets_json.get(name) {
        Some(text) => st.json_any_order(what, text, value),
        None => st.fail(format!("{what}: TS did not set {name}")),
    }
}

#[test]
fn app_policy_matches_typescript() {
    app("app", false);
}

#[test]
fn linux_app_policy_matches_typescript() {
    app("linux-app", true);
}

fn app(file: &str, linux: bool) {
    plan::set_linux(linux);
    let mut st = Stats::default();
    let mut acts = BTreeMap::<String, usize>::new();
    let mut effects = BTreeMap::<&str, usize>::new();
    // The cases in file order stand for one App whose state keeps changing.
    let mut gate = plan::PlanGate::default();
    let mut prev_shape: Option<Value> = None;
    let mut gate_sends = 0;
    for (n, c) in load_typed::<Vec<AppCase>>(file).iter().enumerate() {
        st.cases += 1;
        let app = &c.input;
        let out = &c.out;
        let w = |what: &str| format!("case {n} {what}");
        let d = plan::derive(&app.inputs());
        let active = app.status.running_output();
        let chosen = app.chosen_output.as_deref();

        st.eq(
            &w("virtual"),
            opt_s(&out["virtual"]),
            plan::virtual_id(&app.devices, app.source.as_deref()),
        );
        let got: Vec<Value> = d.channels.iter().map(|v| serde_json::json!({ "key": v.key, "label": v.label, "id": v.device.id, "name": v.device.name })).collect();
        let want: Vec<Value> = out["channels"].as_array().unwrap().iter().map(|v| serde_json::json!({ "key": v["key"], "label": v["label"], "id": v["device"]["id"], "name": v["device"]["name"] })).collect();
        st.eq(&w("channels"), want, got);
        let gains: Vec<f64> = d
            .channels
            .iter()
            .map(|ch| plan::gain_of(&app.mixer, app.balance, &d.channels, &ch.key))
            .collect();
        st.same(&w("gains"), &out["gains"], &gains);
        st.same(&w("matchDb"), &out["matchDb"], &d.match_db);
        st.same(
            &w("plannedChannels"),
            &out["plannedChannels"],
            &d.planned_channels,
        );
        st.same(&w("ordered"), &out["ordered"], &d.ordered);
        st.same(&w("planned"), &out["planned"], &d.planned);
        st.eq(&w("activeNow"), opt_s(&out["activeNow"]), active);
        let ordered = plan::ordered(&app.outputs, chosen);
        st.eq(
            &w("searching"),
            out["searching"].as_bool().unwrap(),
            plan::searching(
                app.running,
                &ordered,
                active,
                app.mic.on,
                app.mic_status.error.as_deref(),
            ),
        );
        match &d.shape {
            Some(shape) => {
                st.same(&w("idle"), &out["idle"], &shape.idle);
                let text = format!(
                    "{}|{}|{}",
                    js_json(&shape.channels),
                    shape.outputs.join("|"),
                    js_json(&shape.idle)
                );
                st.json_compared += 1;
                if out["shape"].as_str() == Some(text.as_str()) {
                    st.json_byte_equal += 1;
                } else if !out["shape"].is_string() {
                    st.fail(format!(
                        "case {n} shape: expected {}, got Some",
                        out["shape"]
                    ));
                } else {
                    // The same parts within tolerance (a transcendental's last ulp moved a volume).
                    st.same(
                        &w("shape.channels"),
                        &out["plannedChannels"],
                        &shape.channels,
                    );
                }
            }
            None => st.eq(&w("shape"), &Value::Null, &out["shape"]),
        }
        st.json(&w("plan"), s(&out["planJson"]), &d.plan);
        // PlanGate: App's plan effect fires on mount and whenever the shape string changes
        // (React compares deps with Object.is); the same state again sends nothing.
        let ts_sends = prev_shape.as_ref() != Some(&out["shape"]);
        let sends = gate.changed(&d.shape);
        gate_sends += usize::from(sends);
        st.eq(&w("PlanGate sends"), ts_sends, sends);
        st.eq(&w("PlanGate repeat"), false, gate.changed(&d.shape));
        prev_shape = Some(out["shape"].clone());

        let listening = microute::listening(active, &app.outputs, chosen);
        st.eq(&w("listening"), opt_s(&out["listening"]), listening);
        st.eq(
            &w("monitor"),
            opt_s(&out["monitor"]),
            microute::monitor(&app.mic, listening),
        );
        st.eq(
            &w("cable"),
            opt_s(&out["cable"]),
            microute::cable(&app.devices).map(|d| d.id.as_str()),
        );
        st.same(
            &w("micRoute"),
            &out["micRoute"],
            &microute::derive(&app.mic, &app.devices, active, &app.outputs, chosen),
        );

        let editing = plan::editing_output(&app.outputs, active);
        st.eq(
            &w("editing"),
            opt_s(&out["editing"]),
            editing.map(|o| o.id.as_str()),
        );
        let editing_channel = plan::editing_channel(&d.channels, &app.editing_key);
        st.eq(
            &w("editingChannel"),
            opt_s(&out["editingChannel"]),
            editing_channel.map(|c| c.key.as_str()),
        );
        st.same(
            &w("sound"),
            &out["sound"],
            plan::sound(&app.mixer, editing_channel),
        );
        st.eq(
            &w("hasBalance"),
            out["hasBalance"].as_bool().unwrap(),
            d.channels.len() > 1,
        );

        // Mount effects that decide state.
        let fx = &out["effects"];
        match follow::on_devices(&app.outputs, &app.devices, chosen) {
            Some((moved, new_chosen)) => {
                *effects.entry("adoptRenamed").or_default() += 1;
                st.json(&w("effect outputs"), s(&fx["outputs"]["json"]), &moved);
                match new_chosen {
                    Some(id) => st.eq(
                        &w("effect chosenOutput"),
                        Some(id.as_str()),
                        fx["chosenOutput"]["value"].as_str(),
                    ),
                    None => st.eq(&w("effect chosenOutput"), &Value::Null, &fx["chosenOutput"]),
                }
            }
            None => {
                st.eq(&w("effect outputs"), &Value::Null, &fx["outputs"]);
                st.eq(&w("effect chosenOutput"), &Value::Null, &fx["chosenOutput"]);
            }
        }
        let mut mic = app.mic.clone();
        if microute::follow_mic(&app.mic, &app.mics).apply(&mut mic) {
            *effects.entry("micFollow").or_default() += 1;
            st.same(&w("effect mic"), &fx["mic"]["value"], &mic);
        } else {
            st.eq(&w("effect mic"), &Value::Null, &fx["mic"]);
        }
        let mut follower = Follower::new(c.followed.clone());
        let (mut mixer, mut library) = (app.mixer.clone(), app.library.clone());
        if follow::on_active_output(
            &mut follower,
            active,
            &app.outputs,
            &mut mixer,
            &mut library,
        ) {
            *effects.entry("followOutput").or_default() += 1;
            st.json(&w("effect mixer"), s(&fx["mixer"]["json"]), &mixer);
            match fx["library"].as_object() {
                None => st.eq(&w("effect library (unchanged)"), &app.library, &library),
                Some(_) => {
                    *effects.entry("followOutput backups").or_default() += 1;
                    st.json(&w("effect library"), s(&fx["library"]["json"]), &library)
                }
            }
        } else {
            st.eq(&w("effect mixer"), &Value::Null, &fx["mixer"]);
            st.eq(&w("effect library"), &Value::Null, &fx["library"]);
        }

        for a in &c.actions {
            let kind = a.kind.as_str();
            *acts.entry(kind.into()).or_default() += 1;
            let w = |what: &str| format!("case {n} {kind} {what}");
            let args = &a.args;
            let mut mixer = app.mixer.clone();
            let mut library = app.library.clone();
            let mut outputs = app.outputs.clone();
            match kind {
                "applyPreset" => {
                    let next: Preset = from(&args[0]);
                    plan::apply_preset(&mut mixer, editing_channel, next, opt_s(&args[1]));
                    if editing_channel.is_some() {
                        expect_set(&mut st, a, &w("mixer"), "mixer", &mixer);
                    } else {
                        st.eq(&w("no set"), &serde_json::json!({}), &a.sets);
                    }
                }
                "replaceSound" => {
                    plan::replace_sound(
                        &mut mixer,
                        &mut library,
                        s(&args[0]),
                        s(&args[1]),
                        from(&args[2]),
                    );
                    expect_set(&mut st, a, &w("mixer"), "mixer", &mixer);
                    if a.sets_json.contains_key("library") {
                        expect_set(&mut st, a, &w("library"), "library", &library);
                    } else {
                        st.eq(&w("library unchanged"), &app.library, &library);
                    }
                }
                "startComparison" => {
                    let cmp = plan::start_comparison(
                        s(&args[0]),
                        from(&args[1]),
                        from(&args[2]),
                        a.random.unwrap(),
                    );
                    expect_set(&mut st, a, &w("comparison"), "comparison", &cmp);
                    st.eq(
                        &w("editingKey"),
                        Some(s(&args[0])),
                        a.sets["editingKey"].as_str(),
                    );
                }
                "endComparison" => {
                    let keep = args[0].as_u64().map(|k| k as usize);
                    let ret = plan::end_comparison(app.comparison.as_ref(), keep, &mut mixer);
                    st.same(&w("result"), &a.ret, &ret);
                    if app.comparison.is_some() {
                        st.eq(
                            &w("comparison cleared"),
                            Some(&Value::Null),
                            a.sets.get("comparison"),
                        );
                        if keep.is_some() {
                            expect_set(&mut st, a, &w("mixer"), "mixer", &mixer);
                        }
                    } else {
                        st.eq(&w("no set"), &serde_json::json!({}), &a.sets);
                    }
                }
                "setRule" => {
                    follow::set_rule(&mut outputs, s(&args[0]), s(&args[1]), opt_s(&args[2]));
                    expect_set(&mut st, a, &w("outputs"), "outputs", &outputs);
                }
                "applyCorrection" => {
                    let corr: Option<NamedPreset> = from(&args[1]);
                    let live =
                        follow::apply_correction(&mut outputs, s(&args[0]), Some(corr), active);
                    expect_set_any_order(&mut st, a, &w("outputs"), "outputs", &outputs);
                    let calls: Vec<&Value> =
                        a.calls.iter().filter(|c| c["fn"] == "setPreset").collect();
                    match live {
                        Some(p) => {
                            st.eq(&w("setPreset calls"), 1, calls.len());
                            if let Some(call) = calls.first() {
                                st.same(&w("setPreset"), &call["args"][0], &p);
                            }
                        }
                        None => st.eq(&w("setPreset calls"), 0, calls.len()),
                    }
                }
                "hotkey" => {
                    let action = s(&args[0]);
                    if action == "bypass" {
                        st.eq(&w("bypass"), Some(!app.bypass), a.sets["bypass"].as_bool());
                    } else if let Some(ch) = editing_channel {
                        let current = plan::sound(&app.mixer, Some(ch)).preset_name.clone();
                        let next =
                            plan::cycle_sound(&app.library, &current, action == "next-sound")
                                .clone();
                        plan::apply_preset(&mut mixer, Some(ch), next.preset, Some(&next.name));
                        expect_set(&mut st, a, &w("mixer"), "mixer", &mixer);
                    } else {
                        st.eq(&w("no set"), &serde_json::json!({}), &a.sets);
                    }
                }
                other => panic!("unknown action {other}"),
            }
        }
    }
    println!("app actions: {acts:?}; effects that fired: {effects:?}");
    println!(
        "PlanGate: sent on {gate_sends} of {} consecutive states (TS's shape string changed), never on a repeat",
        st.cases
    );
    st.finish(file);
}

/// Cost of the policy on the daemon's control thread (never the audio thread). Run with
/// `cargo test --release --test golden -- --ignored --nocapture cost`.
#[test]
#[ignore]
fn cost_of_the_policy() {
    use std::hint::black_box;
    use std::time::Instant;
    let per = |what: &str, n: usize, t: Instant| {
        let ns = t.elapsed().as_nanos() as f64 / n as f64;
        println!("{what}: {ns:.0} ns per call ({n} calls)");
    };

    let app = load_typed::<Vec<AppCase>>("app");
    let reps = 20;
    let t = Instant::now();
    for _ in 0..reps {
        for c in &app {
            black_box(plan::derive(&black_box(&c.input).inputs()));
        }
    }
    per(
        "plan::derive (channels, match, plan, shape, idle) over the app fixture",
        reps * app.len(),
        t,
    );
    for with in [false, true] {
        let cases: Vec<_> = app
            .iter()
            .filter(|c| c.input.inputs().comparison.is_some() == with)
            .collect();
        let t = Instant::now();
        for _ in 0..reps {
            for c in &cases {
                black_box(plan::derive(&black_box(&c.input).inputs()));
            }
        }
        per(
            &format!(
                "  of which {} cases with a comparison running = {with}",
                cases.len()
            ),
            reps * cases.len(),
            t,
        );
    }

    let follow = load_typed::<Vec<FollowCase>>("follow");
    let t = Instant::now();
    for _ in 0..reps {
        for c in &follow {
            black_box(follow::follow_output(
                &c.channels,
                c.rules.as_ref(),
                |name| plan::find_sound(&c.library, name),
            ));
        }
    }
    per(
        "follow::follow_output over the follow fixture",
        reps * follow.len(),
        t,
    );

    let presets: Vec<Preset> = plan::builtin().iter().map(|p| p.preset.clone()).collect();
    let t = Instant::now();
    let n = 2000;
    for i in 0..n {
        black_box(eqmath::level_match(
            &presets[i % presets.len()],
            &presets[(i + 1) % presets.len()],
            i % 2 == 0,
        ));
    }
    per(
        "eqmath::level_match (A/B matchDb: 2 presets x 200 frequencies x (bands + K-weighting))",
        n,
        t,
    );

    let band = Band {
        kind: Kind::Peak,
        fc: 1000.0,
        gain_db: 3.0,
        q: 1.41,
    };
    let t = Instant::now();
    let n = 1_000_000;
    let mut acc = 0.0;
    for i in 0..n {
        acc += eqmath::band_gain_db(black_box(&band), 20.0 + i as f64 % 20000.0);
    }
    black_box(acc);
    per("eqmath::band_gain_db (V8-exact pow/sin/cos/log10)", n, t);
}
