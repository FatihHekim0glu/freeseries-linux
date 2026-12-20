//! WP22: the placement and dial policy reproduces what the ORIGINAL TypeScript did under Node (fixtures
//! written by `app/scripts/export-fixtures.ts` into `tests/fixtures/policy/placement/`). JSON is compared
//! byte for byte (key order included), numbers as the same double and the same `String()` text.
//! Adopted from the verified pre-work `policy-placement-dial` (tests/golden.rs).
#![cfg(target_os = "linux")]

use freeseries::engine::DeviceInfo;
use freeseries::headset::{Features, SettingInfo};
use freeseries::routing::AudioApp;
use freeseriesd::policy::dial::{self, DialFollower, DialSwitch, ModelChange, Resend};
use freeseriesd::policy::jsnum::{number_string, to_js_string};
use freeseriesd::policy::ordmap::OrdMap;
use freeseriesd::policy::placement::{self, Placer};
use freeseriesd::policy::plan::VirtualChannel;
use serde_json::Value;
use std::path::PathBuf;
use support::*;

mod support {
    #![allow(dead_code)]
    use super::*;

    pub fn fixtures() -> PathBuf {
        std::env::var_os("FIXTURES")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/policy/placement"
                ))
            })
    }

    pub fn text(name: &str) -> String {
        let path = fixtures().join(format!("{name}.json"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!(
                "{}: {e} (run ../run.sh or node/export-fixtures.mjs first)",
                path.display()
            )
        })
    }

    /// A fixture array. Empty, or not the length the manifest says, is a failure: a test that compares
    /// nothing must not pass.
    pub fn cases(name: &str) -> Vec<Value> {
        let v: Value = serde_json::from_str(&text(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let list = v
            .as_array()
            .unwrap_or_else(|| panic!("{name}: not an array"))
            .clone();
        assert!(!list.is_empty(), "{name}.json has no cases");
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(fixtures().join("../manifest.json"))
                .expect("tests/fixtures/policy/manifest.json"),
        )
        .unwrap();
        let want = manifest["files"][format!("placement/{name}.json")]["cases"]
            .as_u64()
            .unwrap_or_else(|| panic!("manifest has no count for {name}"));
        assert_eq!(
            list.len() as u64,
            want,
            "{name}.json is not the length the manifest says"
        );
        list
    }

    /// A JSON object's text, typed, keeping its key order.
    pub fn ordmap<T: serde::de::DeserializeOwned>(json: &str) -> OrdMap<T> {
        serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {json}"))
    }

    pub fn s(v: &Value) -> &str {
        v.as_str().unwrap_or_else(|| panic!("not a string: {v}"))
    }

    pub fn leak(s: &str) -> &'static str {
        Box::leak(s.to_owned().into_boxed_str())
    }

    pub fn features(v: &Value) -> Option<Features> {
        if v.is_null() {
            return None;
        }
        let settings = v["settings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| {
                let names: Vec<&'static str> = x["names"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|n| leak(s(n)))
                    .collect();
                SettingInfo {
                    key: leak(s(&x["key"])),
                    label: leak(s(&x["label"])),
                    min: x["min"].as_u64().unwrap() as u8,
                    max: x["max"].as_u64().unwrap() as u8,
                    names: Box::leak(names.into_boxed_slice()),
                }
            })
            .collect();
        let display = v["display"].as_array().map(|d| {
            (
                d[0].as_u64().unwrap() as usize,
                d[1].as_u64().unwrap() as usize,
            )
        });
        Some(Features {
            model: leak(s(&v["model"])),
            dial: v["dial"].as_bool().unwrap(),
            settings,
            display,
        })
    }

    pub fn apps(v: &Value) -> Vec<AudioApp> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|a| AudioApp {
                pid: a["pid"].as_u64().unwrap() as u32,
                name: s(&a["name"]).to_owned(),
                path: s(&a["path"]).to_owned(),
                device: a["device"].as_str().map(str::to_owned),
            })
            .collect()
    }

    /// `[{key, label, id}]` or App's `[{key, label, device: {id, name}}]`.
    pub fn channels(v: &Value) -> Vec<VirtualChannel> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|c| VirtualChannel {
                key: s(&c["key"]).to_owned(),
                label: s(&c["label"]).to_owned(),
                device: DeviceInfo {
                    id: s(c.get("id").unwrap_or(&c["device"]["id"])).to_owned(),
                    name: String::new(),
                    channels: 2,
                    sample_rate: 48000,
                    spatial: false,
                    role: None,
                    usb: None,
                },
            })
            .collect()
    }

    pub fn f32_bits(v: &Value) -> f32 {
        f32::from_bits(u32::from_str_radix(s(v), 16).unwrap())
    }

    pub fn f64_bits(v: &Value) -> f64 {
        f64::from_bits(u64::from_str_radix(s(v), 16).unwrap())
    }

    /// A JS number written as `{ v: <JSON number>, s: String(v) }`: equal means the same double and
    /// the same `String()` text from Rust.
    #[track_caller]
    pub fn same_number(rust: f64, js: &Value, what: &str) {
        let v = js["v"]
            .as_f64()
            .unwrap_or_else(|| panic!("{what}: not a number: {js}"));
        assert!(
            rust.to_bits() == v.to_bits() || (rust == 0.0 && v == 0.0),
            "{what}: Rust {rust:?} vs TS {v:?}"
        );
        assert_eq!(number_string(rust), s(&js["s"]), "{what}: String()");
    }
}

/// What the scenario replay knows about the headset: the last state App received.
#[derive(Default, Clone, Copy)]
struct Headset {
    model: Option<&'static str>,
    online: Option<bool>,
    dial: Option<(f32, f32)>,
}

fn headset_of(text: &str, dial_bits: &Value) -> Headset {
    let v: Value = serde_json::from_str(text).unwrap();
    Headset {
        model: v["model"].as_str().map(leak),
        online: v["online"].as_bool(),
        dial: dial_bits
            .as_array()
            .map(|d| (f32_bits(&d[0]), f32_bits(&d[1]))),
    }
}

/// App.tsx's placement/dial/headset state, driven by the Rust policy.
struct Sim {
    placer: Placer,
    switch: DialSwitch,
    follower: DialFollower,
    resend: Resend,
    audio: bool,
    balance: f64,
    assignments: OrdMap<String>,
    dial_on: bool,
    display_on: bool,
    chosen: OrdMap<f64>,
    features: Option<Features>,
    headset: Headset,
    channels: Vec<VirtualChannel>,
    // calls made during the current step
    lists: usize,
    assigns: Vec<(u32, String)>,
    features_asked: usize,
    sets: Vec<(String, f64)>,
    set_dial: Vec<bool>,
}

#[derive(Default)]
struct Seen {
    rounds: usize,
    adoptions: usize,
    moves: usize,
    dial_balances: usize,
    dial_zero: usize,
    resends: usize,
    record_refused: usize,
    restarts: usize,
    gone: usize,
    linux: usize,
    linux_moves: usize,
}

impl Sim {
    fn new(saved: &Value) -> Sim {
        Sim {
            placer: Placer::default(),
            switch: DialSwitch::default(),
            follower: DialFollower::default(),
            resend: Resend::default(),
            audio: false,
            balance: saved["balance"].as_f64().unwrap(),
            assignments: ordmap(s(&saved["assignments"])),
            dial_on: saved["dial"].as_bool().unwrap(),
            display_on: saved["display"].as_bool().unwrap(),
            chosen: ordmap(s(&saved["headsetSettings"])),
            features: None,
            headset: Headset::default(),
            channels: Vec::new(),
            lists: 0,
            assigns: Vec::new(),
            features_asked: 0,
            sets: Vec::new(),
            set_dial: Vec::new(),
        }
    }

    /// A fresh App: every effect's first run (headset not known yet, audio stopped).
    fn mount(&mut self, seen: &mut Seen) {
        self.placer = Placer::default();
        self.switch = DialSwitch::default();
        self.follower = DialFollower::default();
        self.resend = Resend::default();
        self.audio = false;
        self.features = None;
        self.headset = Headset::default();
        self.devices_changed();
        self.headset_changed(Headset::default(), &mut std::iter::empty(), seen);
    }

    fn devices_changed(&mut self) {
        if let Some(on) = self
            .switch
            .update(self.dial_on, dial::has_balance(self.channels.len()))
        {
            self.set_dial.push(on);
        }
    }

    fn headset_changed(
        &mut self,
        now: Headset,
        answers: &mut dyn Iterator<Item = Option<Features>>,
        seen: &mut Seen,
    ) {
        self.headset = now;
        match self.resend.update(now.model) {
            Some(ModelChange::Gone) => {
                self.features = None;
                seen.gone += 1;
            }
            Some(ModelChange::Appeared(_)) => {
                self.features_asked += 1;
                self.features = answers
                    .next()
                    .expect("App asked for features: the fixture has the answer");
                let sets: Vec<(String, f64)> = dial::resend(self.features.as_ref(), &self.chosen)
                    .map(|(k, v)| (k.to_owned(), v))
                    .collect();
                seen.resends += sets.len();
                self.sets.extend(sets);
            }
            None => {}
        }
        self.follow_dial(seen);
    }

    fn follow_dial(&mut self, seen: &mut Seen) {
        if let Some(b) = self.follower.update(self.headset.dial, self.dial_on) {
            seen.dial_balances += 1;
            seen.dial_zero += usize::from(b == 0.0);
            self.balance = b;
        }
    }

    fn round(&mut self, found: &Value, seen: &mut Seen) {
        self.lists += 1;
        seen.rounds += 1;
        let found = if found.is_null() {
            Vec::new()
        } else {
            apps(found)
        };
        let round = self.placer.round(&found, &self.channels, &self.assignments);
        seen.moves += round.moves.len();
        self.assigns
            .extend(round.moves.iter().map(|&(pid, d)| (pid, d.to_owned())));
        if let Some(next) = round.assignments {
            seen.adoptions += 1;
            self.assignments = next;
        }
    }
}

#[test]
fn scenarios_match_ts() {
    let mut seen = Seen::default();
    let mut steps = 0;
    for (n, sc) in cases("scenarios").iter().enumerate() {
        // App ran as the Windows UI or as the Linux Stage-1 UI (platform.ts; our devices found by role).
        let linux = match sc["platform"].as_str() {
            Some("linux") => true,
            Some("windows") => false,
            other => panic!("scenario {n}: platform {other:?}"),
        };
        let moves_before = seen.moves;
        let mut sim = Sim::new(&sc["saved"]);
        for (i, step) in sc["steps"].as_array().unwrap().iter().enumerate() {
            let what = format!("scenario {n} step {i} {}", step["event"]["t"]);
            let ev = &step["event"];
            let mut lists = step["answers"]["lists"].as_array().unwrap().iter();
            let mut answers = step["answers"]["features"]
                .as_array()
                .unwrap()
                .iter()
                .map(features);
            // App's channels after this step: an input here (WP21 derives them; proven there).
            sim.channels = channels(&step["channels"]);
            match ev["t"].as_str().unwrap() {
                "mount" | "restart" => {
                    // The new App asks the headset for its state: what it last reported.
                    let now = if ev["t"] == "mount" {
                        headset_of(s(&ev["headset"]), &ev["dial"])
                    } else {
                        sim.headset
                    };
                    seen.restarts += usize::from(ev["t"] == "restart");
                    sim.mount(&mut seen);
                    sim.headset_changed(now, &mut answers, &mut seen);
                }
                "devices" => sim.devices_changed(),
                "status" => {
                    let on = ev["running"].as_bool().unwrap();
                    if on && !sim.audio {
                        sim.audio = true;
                        sim.round(lists.next().expect("a round at audio start"), &mut seen);
                    }
                    sim.audio = on;
                }
                "tick" => {
                    if sim.audio {
                        sim.round(lists.next().expect("a round per tick"), &mut seen);
                    }
                }
                "apps" | "listFail" => {}
                "assignUI" => {
                    placement::assign(&mut sim.assignments, s(&ev["name"]), s(&ev["key"]))
                }
                "headset" => {
                    let now = headset_of(s(&ev["text"]), &ev["dial"]);
                    sim.headset_changed(now, &mut answers, &mut seen);
                }
                "dialOn" => {
                    sim.dial_on = ev["on"].as_bool().unwrap();
                    sim.devices_changed();
                    sim.follow_dial(&mut seen);
                }
                "displayOn" => sim.display_on = ev["on"].as_bool().unwrap(),
                "balanceUI" => sim.balance = ev["value"].as_f64().unwrap(),
                "setting" => {
                    let (key, value) = (s(&ev["key"]), ev["value"].as_f64().unwrap());
                    if dial::record_setting(sim.features.as_ref(), &mut sim.chosen, key, value) {
                        sim.sets.push((key.to_owned(), value));
                    } else {
                        seen.record_refused += 1;
                    }
                }
                other => panic!("{what}: unknown event {other}"),
            }
            assert!(
                lists.next().is_none(),
                "{what}: TS listed apps more often than Rust ran rounds"
            );
            assert!(
                answers.next().is_none(),
                "{what}: TS asked for features more often than Rust"
            );

            let calls = &step["calls"];
            assert_eq!(
                sim.lists as u64,
                calls["list"].as_u64().unwrap(),
                "{what}: rounds"
            );
            let assign: Vec<(u32, String)> = calls["assign"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| (c[0].as_u64().unwrap() as u32, s(&c[1]).to_owned()))
                .collect();
            assert_eq!(sim.assigns, assign, "{what}: apps.assign calls");
            assert_eq!(
                sim.features_asked as u64,
                calls["features"].as_u64().unwrap(),
                "{what}: features() calls"
            );
            let set = calls["set"].as_array().unwrap();
            assert_eq!(
                sim.sets.len(),
                set.len(),
                "{what}: headset.set calls {:?} vs {set:?}",
                sim.sets
            );
            for ((k, v), want) in sim.sets.iter().zip(set) {
                assert_eq!(k, s(&want[0]), "{what}: set key");
                same_number(*v, &want[1], &format!("{what}: set {k}"));
            }
            let set_dial: Vec<bool> = calls["setDial"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_bool().unwrap())
                .collect();
            assert_eq!(sim.set_dial, set_dial, "{what}: setDial calls");
            same_number(sim.balance, &step["balance"], &format!("{what}: balance"));
            assert_eq!(
                to_js_string(&sim.assignments),
                s(&step["assignments"]),
                "{what}: assignments"
            );
            assert_eq!(
                to_js_string(&sim.chosen),
                s(&step["headsetSettings"]),
                "{what}: headsetSettings"
            );
            assert_eq!(
                to_js_string(&sim.features),
                s(&step["featuresState"]),
                "{what}: features"
            );
            assert_eq!(
                sim.audio,
                step["audioOn"].as_bool().unwrap(),
                "{what}: audioOn"
            );
            assert_eq!(
                dial::has_balance(sim.channels.len()),
                step["hasBalance"].as_bool().unwrap(),
                "{what}: hasBalance"
            );
            assert_eq!(
                sim.placer.adopted(),
                step["adopted"].as_bool().unwrap(),
                "{what}: adopted"
            );
            assert_eq!(
                sim.dial_on,
                step["dialOn"].as_bool().unwrap(),
                "{what}: dialOn"
            );
            assert_eq!(
                sim.display_on,
                step["displayOn"].as_bool().unwrap(),
                "{what}: displayOn"
            );
            let overlay = dial::overlay(sim.dial_on, sim.display_on, &sim.channels, sim.balance);
            assert_eq!(
                to_js_string(&overlay),
                s(&step["overlay"]),
                "{what}: OLED overlay"
            );
            let report =
                dial::headset_report(sim.features.as_ref(), sim.headset.online, &sim.chosen);
            assert_eq!(
                to_js_string(&report),
                s(&step["report"]),
                "{what}: agent headset report"
            );
            sim.lists = 0;
            sim.assigns.clear();
            sim.features_asked = 0;
            sim.sets.clear();
            sim.set_dial.clear();
            steps += 1;
        }
        if linux {
            seen.linux += 1;
            seen.linux_moves += seen.moves - moves_before;
        }
    }
    eprintln!(
        "scenarios: {steps} steps; rounds {}, adoptions {}, moves {}, dial->balance {} (dead zone {}), resent settings {}, \
         settings refused (no features) {}, restarts {}, headset gone {}; Linux UI scenarios {} with {} moves",
        seen.rounds,
        seen.adoptions,
        seen.moves,
        seen.dial_balances,
        seen.dial_zero,
        seen.resends,
        seen.record_refused,
        seen.restarts,
        seen.gone,
        seen.linux,
        seen.linux_moves
    );
    // Coverage floor: a fixture that never exercised a path must not pass as if it had.
    for (what, count) in [
        ("rounds", seen.rounds),
        ("adoptions", seen.adoptions),
        ("moves", seen.moves),
        ("dial balances", seen.dial_balances),
        ("dial dead zone", seen.dial_zero),
        ("resends", seen.resends),
        ("refused settings", seen.record_refused),
        ("restarts", seen.restarts),
        ("headset gone", seen.gone),
        ("the Linux UI", seen.linux),
        ("moves in the Linux UI", seen.linux_moves),
    ] {
        assert!(count > 0, "the scenarios never exercised {what}");
    }
}

#[test]
fn place_rounds_match_ts() {
    let (mut adopted, mut moves, mut prototype) = (0, 0, 0);
    let list = cases("place");
    for (n, c) in list.iter().enumerate() {
        let found = apps(&c["found"]);
        let channels = channels(&c["channels"]);
        let assignments: OrdMap<String> = ordmap(s(&c["assignments"]));
        let mut placer = Placer::default();
        if c["adopted"].as_bool().unwrap() {
            placer.round(
                &[AudioApp {
                    pid: 0,
                    name: String::new(),
                    path: String::new(),
                    device: None,
                }],
                &[],
                &OrdMap::new(),
            );
        }
        let round = placer.round(&found, &channels, &assignments);
        let out = &c["out"];
        let want: Vec<(u32, &str)> = out["assign"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m[0].as_u64().unwrap() as u32, s(&m[1])))
            .collect();
        assert_eq!(round.moves, want, "case {n}: moves");
        let set: Vec<&str> = out["set"].as_array().unwrap().iter().map(s).collect();
        match (&round.assignments, set.as_slice()) {
            (None, []) => {}
            (Some(a), [json]) => {
                assert_eq!(to_js_string(a), *json, "case {n}: adopted assignments");
                adopted += 1;
            }
            (got, want) => panic!("case {n}: assignments {got:?} vs TS {want:?}"),
        }
        assert_eq!(
            placer.adopted(),
            out["adopted"].as_bool().unwrap(),
            "case {n}: adopted flag"
        );
        moves += round.moves.len();
        prototype += usize::from(found.iter().any(|a| a.name == "constructor"));
    }
    eprintln!(
        "place: {} rounds, {adopted} adoptions, {moves} moves",
        list.len()
    );
    assert!(
        adopted > 0 && moves > 0,
        "the place fixture never adopted or moved"
    );
    assert_eq!(
        prototype, 0,
        "prototype-named apps are a documented divergence; the generator must not make them"
    );
}

#[test]
fn js_number_f32_is_what_the_webview_parses() {
    let list = cases("f32js");
    let mut differs_as_f64 = 0;
    for c in &list {
        let v = f32_bits(&c["bits"]);
        let got = dial::js_number_f32(v);
        match &c["js"] {
            Value::Null => assert_eq!(got, None, "{v:?}"),
            js => {
                let want = f64_bits(&js["bits"]);
                let got = got.unwrap_or_else(|| panic!("{v:?}: None"));
                assert_eq!(
                    got.to_bits(),
                    want.to_bits(),
                    "{v:?}: {got:?} vs JSON.parse {want:?}"
                );
                assert_eq!(number_string(got), s(&js["s"]));
                differs_as_f64 += usize::from(f64::from(v).to_bits() != want.to_bits());
            }
        }
    }
    eprintln!(
        "f32 -> JS number: {} values equal; `as f64` would differ on {differs_as_f64}",
        list.len()
    );
    assert!(differs_as_f64 > 0);
}

#[test]
fn dial_matches_ts() {
    let list = cases("dial");
    let (mut fired, mut zero, mut naive_wrong) = (0, 0, 0);
    for (n, c) in list.iter().enumerate() {
        let d = c["dial"]
            .as_array()
            .map(|d| (f32_bits(&d[0]), f32_bits(&d[1])));
        let on = c["on"].as_bool().unwrap();
        let got = DialFollower::default().update(d, on);
        match (&c["balance"], got) {
            (Value::Null, None) => {}
            (want @ Value::Object(_), Some(b)) => {
                same_number(b, want, &format!("case {n}: {d:?}"));
                fired += 1;
                zero += usize::from(b == 0.0);
                let (g, ch) = d.unwrap();
                naive_wrong += usize::from(
                    dial::balance_from_dial(f64::from(g), f64::from(ch)).to_bits() != b.to_bits(),
                );
            }
            (want, got) => panic!("case {n}: {d:?} on {on}: Rust {got:?} vs TS {want}"),
        }
    }
    eprintln!(
        "dial: {} cases, {fired} set a balance ({zero} in the dead zone); with `as f64` {naive_wrong} would differ",
        list.len()
    );
    assert!(fired > 10_000 && zero > 0 && naive_wrong > 0);
}

#[test]
fn resend_matches_ts() {
    let list = cases("resend");
    let mut sent = 0;
    for (n, c) in list.iter().enumerate() {
        let f = features(&c["features"]);
        let chosen: OrdMap<f64> = ordmap(s(&c["chosen"]));
        let got: Vec<(&str, f64)> = dial::resend(f.as_ref(), &chosen).collect();
        let want = c["set"].as_array().unwrap();
        assert_eq!(got.len(), want.len(), "case {n}: {got:?} vs {want:?}");
        for ((k, v), w) in got.iter().zip(want) {
            assert_eq!(*k, s(&w[0]), "case {n}");
            same_number(*v, &w[1], &format!("case {n} {k}"));
        }
        assert_eq!(
            to_js_string(&f),
            s(&c["featuresSet"]),
            "case {n}: setFeatures"
        );
        sent += got.len();
    }
    eprintln!("resend: {} cases, {sent} values sent", list.len());
    assert!(sent > 0);
}

#[test]
fn headset_report_matches_ts() {
    let list = cases("report");
    let mut some = 0;
    for (n, c) in list.iter().enumerate() {
        let f = features(&c["features"]);
        let chosen: OrdMap<f64> = ordmap(s(&c["chosen"]));
        let got = dial::headset_report(f.as_ref(), c["online"].as_bool(), &chosen);
        assert_eq!(to_js_string(&got), s(&c["report"]), "case {n}");
        some += usize::from(got.is_some_and(|r| !r.settings.is_empty()));
    }
    eprintln!("report: {} cases, {some} with settings", list.len());
    assert!(some > 0);
}

#[test]
fn on_assign_matches_ts() {
    let list = cases("onassign");
    for (n, c) in list.iter().enumerate() {
        let mut a: OrdMap<String> = ordmap(s(&c["before"]));
        placement::assign(&mut a, s(&c["name"]), s(&c["key"]));
        assert_eq!(to_js_string(&a), s(&c["after"]), "case {n}");
    }
    eprintln!("onAssign: {} cases", list.len());
}

#[test]
fn on_headset_setting_matches_ts() {
    let list = cases("onsetting");
    let mut refused = 0;
    for (n, c) in list.iter().enumerate() {
        let f = features(&c["features"]);
        let mut chosen: OrdMap<f64> = ordmap(s(&c["before"]));
        let (key, value) = (s(&c["key"]), c["value"].as_f64().unwrap());
        let sent = dial::record_setting(f.as_ref(), &mut chosen, key, value);
        assert_eq!(to_js_string(&chosen), s(&c["after"]), "case {n}");
        let want = c["set"].as_array().unwrap();
        assert_eq!(usize::from(sent), want.len(), "case {n}");
        if sent {
            assert_eq!(key, s(&want[0][0]));
            same_number(value, &want[0][1], &format!("case {n}"));
        }
        refused += usize::from(!sent);
    }
    eprintln!(
        "onHeadsetSetting: {} cases, {refused} without features",
        list.len()
    );
    assert!(refused > 0 && refused < list.len());
}

/// `headset_set(key, value: u8)` behind Tauri's JSON: `to_u8` must accept exactly what serde does.
#[test]
fn u8_rule_matches_serde() {
    let list = cases("u8");
    let mut ok = 0;
    for c in &list {
        let v = f64_bits(&c["bits"]);
        let serde: Option<u8> = serde_json::from_str(s(&c["json"])).ok();
        assert_eq!(dial::to_u8(v), serde, "{v:?} written {}", s(&c["json"]));
        ok += usize::from(serde.is_some());
    }
    eprintln!("u8: {} values, {ok} accepted", list.len());
    assert!(ok > 0 && ok < list.len());
}

/// Documented divergence (NOTES.md): an app named like an `Object.prototype` property. The TS reads
/// `assignments["constructor"]` as a function, so it never adopts such an app; Rust treats the name
/// as any other. Everything else about the round is the same.
#[test]
fn prototype_names_differ_only_in_adoption() {
    let list = cases("proto");
    for c in &list {
        let name = s(&c["name"]);
        let found = apps(&c["found"]);
        let channels = channels(&c["channels"]);
        let round = Placer::default().round(&found, &channels, &OrdMap::new());
        let want: Vec<(u32, &str)> = c["out"]["assign"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| (m[0].as_u64().unwrap() as u32, s(&m[1])))
            .collect();
        assert_eq!(round.moves, want, "{name}: moves");
        let ts = s(&c["out"]["set"][0]);
        assert_eq!(
            ts, r#"{"Discord":"chat"}"#,
            "{name}: the TS adopts only Discord"
        );
        let rust = to_js_string(&round.assignments.unwrap());
        assert_eq!(
            rust,
            format!(r#"{{"{name}":"chat","Discord":"chat"}}"#),
            "{name}: Rust adopts both"
        );
    }
    eprintln!(
        "prototype names: {} cases, divergence confined to adoption",
        list.len()
    );
}

/// For WP13/WP06: the `JsFormatter` of jsnum.rs writes an f32 through `as f64`, so a headset
/// `State` sent to a Stage-1 UI with it would carry 0.9100000262260437 where Tauri sends 0.91, and
/// the UI's balance would differ from Windows and from `DialFollower`. Send f32 with serde_json's
/// own writer (or convert with `js_number_f32` first).
#[test]
fn js_formatter_writes_f32_unlike_tauri() {
    assert_eq!(serde_json::to_string(&0.91f32).unwrap(), "0.91");
    assert_eq!(to_js_string(&0.91f32), "0.9100000262260437");
    assert_eq!(dial::js_number_f32(0.91), Some(0.91));
}

// ---- WP22 acceptance: the daemon's policy object driven by fake headset events ----------------------

use freeseries::headset::State;
use freeseriesd::policy::dial::{DialPolicy, HeadsetIo, Input};
use std::cell::RefCell;

/// A headset that records what the policy asked of it.
#[derive(Default)]
struct FakeHeadset {
    features: Option<Features>,
    calls: RefCell<Vec<String>>,
}

impl HeadsetIo for FakeHeadset {
    fn set_dial(&self, wanted: bool) {
        self.calls.borrow_mut().push(format!("dial {wanted}"));
    }
    fn features(&self) -> Option<Features> {
        self.features.clone()
    }
    fn set(&self, key: &str, value: u8) -> Result<(), String> {
        self.calls.borrow_mut().push(format!("set {key} {value}"));
        Ok(())
    }
}

/// Fake dial events give the fixture balance: every dial position the TS saw gives the balance it
/// computed (dead zone and the f32 -> JS number route included).
#[test]
fn fake_dial_events_give_the_fixture_balance() {
    let none = OrdMap::new();
    let (mut set, mut zero) = (0, 0);
    for (n, c) in cases("dial").iter().enumerate() {
        let dial = c["dial"]
            .as_array()
            .map(|d| (f32_bits(&d[0]), f32_bits(&d[1])));
        let on = c["on"].as_bool().unwrap();
        let state = State {
            model: Some("Fake headset"),
            online: Some(true),
            dial,
            ..State::default()
        };
        let headset = FakeHeadset::default();
        let input = Input {
            state: &state,
            dial_on: on,
            channels: 2,
            chosen: &none,
        };
        let got = DialPolicy::default().settle(&input, Some(&headset));
        match (&c["balance"], got) {
            (Value::Null, None) => {}
            (want @ Value::Object(_), Some(b)) => {
                same_number(b, want, &format!("case {n}: {dial:?}"));
                set += 1;
                zero += usize::from(b == 0.0);
            }
            (want, got) => panic!("case {n}: {dial:?} on {on}: Rust {got:?} vs TS {want}"),
        }
        assert_eq!(
            headset.calls.borrow()[0],
            format!("dial {on}"),
            "case {n}: claims the dial iff it is on"
        );
    }
    assert!(
        set > 1000 && zero > 0,
        "{set} balances, {zero} in the dead zone"
    );
}

/// Settings are resent when the headset appears (and again when it comes back), in the order of the
/// model's settings, only the values the headset accepts.
#[test]
fn settings_are_resent_when_the_headset_appears() {
    let mut resent = 0;
    for (n, c) in cases("resend").iter().enumerate() {
        let Some(f) = features(&c["features"]) else {
            continue;
        };
        let chosen: OrdMap<f64> = ordmap(s(&c["chosen"]));
        let want: Vec<String> = c["set"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| {
                dial::to_u8(w[1]["v"].as_f64().unwrap()).map(|v| format!("set {} {v}", s(&w[0])))
            })
            .collect();
        let headset = FakeHeadset {
            features: Some(f.clone()),
            ..FakeHeadset::default()
        };
        let mut policy = DialPolicy::default();
        fn input<'a>(state: &'a State, chosen: &'a OrdMap<f64>) -> Input<'a> {
            Input {
                state,
                dial_on: true,
                channels: 1,
                chosen,
            }
        }
        let mut state = State::default();
        policy.settle(&input(&state, &chosen), Some(&headset));
        assert!(
            headset.calls.borrow().iter().all(|c| c.starts_with("dial")),
            "case {n}: nothing to send without a headset"
        );
        headset.calls.borrow_mut().clear();

        state.model = Some(f.model);
        policy.settle(&input(&state, &chosen), Some(&headset));
        let sets: Vec<String> = headset
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("set"))
            .cloned()
            .collect();
        assert_eq!(sets, want, "case {n}: resent on appearing");
        assert_eq!(policy.features(), Some(&f));
        headset.calls.borrow_mut().clear();

        state.online = Some(false); // the base station stays plugged in: no resend
        state.model = Some(f.model);
        policy.settle(&input(&state, &chosen), Some(&headset));
        assert!(
            headset.calls.borrow().is_empty(),
            "case {n}: no resend when only `online` changes"
        );

        state.model = None; // unplugged
        policy.settle(&input(&state, &chosen), Some(&headset));
        assert_eq!(policy.features(), None);
        state.model = Some(f.model); // plugged in again
        policy.settle(&input(&state, &chosen), Some(&headset));
        let again = headset
            .calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("set"))
            .count();
        assert_eq!(again, want.len(), "case {n}: resent when it comes back");
        resent += want.len();
    }
    assert!(resent > 0, "the fixture sent nothing");
}

/// The dial is claimed only while there is a second channel to balance against, and a repeat costs
/// the headset nothing.
#[test]
fn the_dial_is_claimed_only_with_a_second_channel() {
    let none = OrdMap::new();
    let state = State::default();
    let headset = FakeHeadset::default();
    let mut p = DialPolicy::default();
    let mut run = |dial_on, channels| {
        p.settle(
            &Input {
                state: &state,
                dial_on,
                channels,
                chosen: &none,
            },
            Some(&headset),
        );
        headset.calls.borrow_mut().drain(..).collect::<Vec<_>>()
    };
    assert_eq!(run(true, 1), ["dial false"]);
    assert_eq!(run(true, 1), Vec::<String>::new());
    assert_eq!(run(true, 2), ["dial true"]);
    assert_eq!(run(false, 2), ["dial false"]);
    assert_eq!(run(false, 2), Vec::<String>::new());
}
