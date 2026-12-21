//! WP20 acceptance without a daemon: the Rust settings port equals the TypeScript's output (WP19's golden
//! fixtures in tests/fixtures/policy/settings), unknown fields round-trip, writes are atomic, private and
//! throttled. The daemon's own behaviour (events, the file written by the running process) is in
//! tests/sandbox_settings.rs.
#![cfg(target_os = "linux")]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use freeseriesd::paths::write_atomic;
use freeseriesd::policy::jsnum::{number_string, round, to_fixed, to_js_string};
use freeseriesd::policy::settings::{Json, Saved, Settings, builtin, migrate};
use serde_json::Value;

fn manifest() -> Value {
    fixture_at("manifest.json")
}

fn fixture_at(name: &str) -> Value {
    let p = format!(
        "{}/tests/fixtures/policy/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{p}: {e}")))
        .unwrap()
}

fn fixture(name: &str) -> Value {
    fixture_at(&format!("settings/{name}"))
}

/// The case count WP19's exporter wrote for `settings/<name>`.
fn cases(name: &str) -> usize {
    manifest()["files"][format!("settings/{name}")]["cases"]
        .as_u64()
        .unwrap() as usize
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fsd-wp20-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn numbers_match_js() {
    let list = fixture("numbers.json");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), cases("numbers.json"));
    for c in list {
        let x = f64::from_bits(u64::from_str_radix(s(&c["bits"]), 16).unwrap());
        assert_eq!(number_string(x), s(&c["str"]), "String({x:?})");
        if x.is_finite() {
            // JSON.parse(String(x)) === x: reading must be correctly rounded too (float_roundtrip).
            let back = match Json::parse(s(&c["str"])) {
                Some(Json::Num(v)) => v,
                other => panic!("{other:?}"),
            };
            assert_eq!(
                back.to_bits(),
                if x == 0.0 {
                    0f64.to_bits()
                } else {
                    x.to_bits()
                },
                "parse {}",
                s(&c["str"])
            );
        }
        for (key, d) in [("fixed0", 0), ("fixed1", 1), ("fixed2", 2)] {
            if let Some(want) = c[key].as_str() {
                assert_eq!(to_fixed(x, d), want, "{x:?}.toFixed({d})");
            }
        }
        if x.is_finite() {
            assert_eq!(number_string(round(x)), s(&c["round"]), "Math.round({x:?})");
        }
    }
}

#[test]
fn builtin_matches_ts() {
    let want = s(&fixture("builtin.json")["json"]).to_owned();
    assert_eq!(to_js_string(&builtin::named()), want);
}

#[test]
fn settings_load_and_save_match_ts() {
    let list = fixture("settings.json");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), cases("settings.json"));
    let (mut exact, mut filled) = (0, 0);
    for c in list {
        let name = s(&c["name"]);
        let stored = c["stored"].as_str().unwrap_or("{}");
        let rust = Saved::from_json(stored).to_json();
        let ts = s(&c["loaded"]);
        if name == "json-string" {
            // JSON.parse('"x"') is a string the UI spreads into {"0":"x"}; Rust starts from defaults.
            assert_eq!(rust, Saved::default().to_json(), "{name}");
            continue;
        }
        if name.starts_with("legacy-0.1-route") && !stored.contains("\"bypass\"")
            || name == "partial-screen-is-not-merged-in-ts"
        {
            // The TS leaves keys `undefined` (omitted from its JSON) or a partial `screen`; Rust fills defaults.
            let (Some(Json::Obj(r)), Some(Json::Obj(t))) = (Json::parse(&rust), Json::parse(ts))
            else {
                panic!()
            };
            let d = Json::parse(&Saved::default().to_json()).unwrap();
            for (k, v) in r.iter() {
                match t.get(k) {
                    Some(_) if k == "screen" && name == "partial-screen-is-not-merged-in-ts" => {
                        assert_eq!(
                            to_js_string(v),
                            r#"{"mode":"off","shift":true,"idleMinutes":5}"#
                        )
                    }
                    Some(tv) => assert_eq!(to_js_string(tv), to_js_string(v), "{name}.{k}"),
                    None => assert_eq!(
                        to_js_string(v),
                        to_js_string(d.get(k).unwrap()),
                        "{name}: {k}"
                    ),
                }
            }
            assert!(
                t.iter().all(|(k, _)| r.get(k).is_some()),
                "{name}: a TS key is missing"
            );
            assert_eq!(
                Saved::from_json(&rust).to_json(),
                rust,
                "{name}: not idempotent"
            );
            filled += 1;
            continue;
        }
        assert_eq!(rust, ts, "{name}");
        assert_eq!(s(&c["written"]), ts, "{name}");
        assert_eq!(
            Saved::from_json(&rust).to_json(),
            rust,
            "{name}: not idempotent"
        );
        exact += 1;
    }
    assert_eq!(exact + filled + 1, list.len());
    assert!(exact >= 25 && filled == 3, "{exact} exact, {filled} filled");
}

#[test]
fn random_settings_match_ts() {
    let list = fixture("settings-random.json");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), cases("settings-random.json"));
    for c in list {
        let rust = Saved::from_json(s(&c["stored"])).to_json();
        assert_eq!(rust, s(&c["loaded"]), "stored {}", c["stored"]);
        assert_eq!(Saved::from_json(&rust).to_json(), rust, "not idempotent");
    }
}

#[test]
fn migrate_matches_ts() {
    let list = fixture("migrate.json");
    let list = list.as_array().unwrap();
    assert_eq!(list.len(), cases("migrate.json"));
    let mut n = 0;
    for c in list {
        let Some(Json::Obj(o)) = Json::parse(s(&c["input"])) else {
            continue;
        };
        let name = s(&c["name"]);
        let got = to_js_string(&Json::Obj(migrate(o).unwrap_or_else(|_| {
            panic!("{name}: Rust migrate failed where the TS did not")
        })));
        assert_eq!(got, s(&c["output"]), "{name}");
        n += 1;
    }
    assert_eq!(n, list.len());
}

#[test]
fn unknown_fields_round_trip_and_patches_merge_shallowly() {
    let text = r#"{"zeta":{"b":1},"balance":0.5,"mic":{"on":true,"future":[1,2]},"outputs":[{"id":"pw:x","name":"X","vendor":"v"}]}"#;
    let mut saved = Saved::from_json(text);
    let out = saved.to_json();
    assert!(out.contains(r#""zeta":{"b":1}"#), "{out}");
    assert!(out.contains(r#""future":[1,2]"#), "{out}");
    assert!(out.contains(r#""vendor":"v""#), "{out}");
    assert_eq!(Saved::from_json(&out).to_json(), out);
    saved.apply_patch(
        &Json::parse(r#"{"balance":-0.25,"hotkeys":false,"mic":{"on":false,"strength":0.5}}"#)
            .unwrap(),
    );
    assert_eq!(saved.balance, -0.25);
    assert!(!saved.hotkeys);
    assert_eq!(saved.extra.get("zeta"), Json::parse(r#"{"b":1}"#).as_ref());
    assert!(!saved.mic.on && saved.mic.strength == 0.5);
    // shallow: the patched mic object replaced the old one, its unknown key went with it
    assert!(!saved.to_json().contains("future"));
}

#[test]
fn a_settings_object_with_a_wrong_typed_value_keeps_the_rest() {
    let s = Saved::from_json(r#"{"balance":"loud","bypass":true,"hotkeys":3}"#);
    assert_eq!((s.balance, s.bypass, s.hotkeys), (0.0, true, true));
}

#[test]
fn atomic_write_is_0600_and_replaces() {
    let d = tmp("atomic");
    let f = d.join("freeseries").join("settings.json");
    write_atomic(&f, b"{\"a\":1}").unwrap();
    write_atomic(&f, b"{\"a\":2}").unwrap();
    assert_eq!(std::fs::read_to_string(&f).unwrap(), "{\"a\":2}");
    assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(
        f.parent().unwrap().metadata().unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(std::fs::read_dir(f.parent().unwrap()).unwrap().count(), 1);
    let _ = std::fs::remove_dir_all(d);
}

/// Re-run by `a_kill_during_a_write_leaves_valid_json` as the writer: rewrites `$FSD_WRITE_LOOP` forever.
#[test]
fn writer_child() {
    let Some(path) = std::env::var_os("FSD_WRITE_LOOP") else {
        return;
    };
    let pad = "x".repeat(20_000);
    for n in 1u64..=u64::MAX {
        let body = format!("{{\"n\":{n},\"pad\":\"{pad}\"}}");
        write_atomic(Path::new(&path), body.as_bytes()).expect("write");
    }
}

/// A writer process killed with SIGKILL at random moments never leaves a torn file; the loader then
/// removes the temp file a killed writer left (it holds the agent token).
#[test]
fn a_kill_during_a_write_leaves_valid_json() {
    let d = tmp("kill");
    let f = d.join("settings.json");
    write_atomic(&f, br#"{"n":0}"#).unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut seed = 12345u64;
    let mut max_n = 0;
    let mut kills_after_progress = 0;
    for _ in 0..40 {
        // Each writer starts from n = 0 and is killed once it has written at least once: what is measured
        // is atomicity, not how many fsync'd writes this disk finishes in a fixed time.
        write_atomic(&f, br#"{"n":0}"#).unwrap();
        let mut child = std::process::Command::new(&exe)
            .args(["--exact", "writer_child", "--nocapture", "--test-threads=1"])
            .env("FSD_WRITE_LOOP", &f)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_secs(10)
            && std::fs::read_to_string(&f)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| v["n"].as_u64())
                .unwrap_or(0)
                == 0
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        std::thread::sleep(Duration::from_millis((seed >> 33) % 25));
        child.kill().unwrap();
        child.wait().unwrap();
        let text = std::fs::read_to_string(&f).unwrap();
        let v: Value =
            serde_json::from_str(&text).unwrap_or_else(|e| panic!("torn file {text:?}: {e}"));
        let n = v["n"].as_u64().expect("n");
        assert_eq!(
            v["pad"].as_str().map_or(0, str::len),
            if n == 0 { 0 } else { 20_000 },
            "torn pad at n={n}"
        );
        max_n = max_n.max(n);
        kills_after_progress += usize::from(n >= 1);
    }
    assert!(
        kills_after_progress >= 38 && max_n >= 1,
        "the writer made no progress in {} of 40 runs",
        40 - kills_after_progress
    );
    // The loader sweeps what the killed writers left.
    let leftovers = |d: &Path| {
        std::fs::read_dir(d)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count()
    };
    let before = leftovers(&d);
    let _ = Settings::load(f.clone());
    assert_eq!(leftovers(&d), 0, "{before} temp files before the sweep");
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn thirty_patches_a_second_make_two_writes_a_second_or_fewer() {
    let d = tmp("throttle");
    let f = d.join("settings.json");
    let mut st = Settings::load(f.clone());
    assert!(st.is_empty() && st.state_json() == "{}");
    let t0 = Instant::now();
    let mut writes = 0;
    let mut last = std::fs::read(&f).ok();
    for ms in 0..10_000u64 {
        let now = t0 + Duration::from_millis(ms);
        if ms % 33 == 0 {
            let patch = Json::parse(&format!(
                r#"{{"balance":{}}}"#,
                (ms as f64 / 10_000.0) - 0.5
            ))
            .unwrap();
            assert!(st.patch(&patch, now).unwrap());
        }
        st.tick(now);
        let now_bytes = std::fs::read(&f).ok();
        if now_bytes != last {
            writes += 1;
            last = now_bytes;
        }
    }
    // 304 patches over 10 s: at most 2 writes a second, and never starved.
    assert!((18..=20).contains(&writes), "{writes} writes in 10 s");
    // A single change is written once, 500 ms later; an unchanged patch schedules nothing.
    let t1 = t0 + Duration::from_secs(20);
    st.tick(t1);
    let p = Json::parse(r#"{"bypass":true}"#).unwrap();
    assert!(st.patch(&p, t1).unwrap());
    assert!(!st.patch(&p, t1).unwrap(), "same value, no change");
    st.tick(t1 + Duration::from_millis(499));
    assert!(
        !std::fs::read_to_string(&f)
            .unwrap()
            .contains(r#""bypass":true"#)
    );
    st.tick(t1 + Duration::from_millis(500));
    assert!(
        std::fs::read_to_string(&f)
            .unwrap()
            .contains(r#""bypass":true"#)
    );
    assert_eq!(st.deadline(), None);
    // Shutdown writes what is pending.
    st.patch(&Json::parse(r#"{"loud":true}"#).unwrap(), t1)
        .unwrap();
    st.flush();
    assert!(
        std::fs::read_to_string(&f)
            .unwrap()
            .contains(r#""loud":true"#)
    );
    assert_eq!(f.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn first_start_patch_and_reload() {
    let d = tmp("first");
    let f = d.join("freeseries").join("settings.json");
    let mut st = Settings::load(f.clone());
    assert!(st.is_empty());
    assert!(
        st.patch(&Json::parse("[1]").unwrap(), Instant::now())
            .is_err()
    );
    assert!(
        !st.patch_from_ui(&Json::parse("{}").unwrap(), Instant::now())
            .unwrap()
    );
    assert!(st.is_empty(), "an empty patch is no upload");
    // A first upload equal to the defaults still marks the file as existing.
    let defaults = Json::parse(&Saved::default().to_json()).unwrap();
    assert!(st.patch_from_ui(&defaults, Instant::now()).unwrap());
    assert!(!st.is_empty());
    st.flush();
    let again = Settings::load(f.clone());
    assert!(!again.is_empty());
    assert_eq!(again.state_json(), Saved::default().to_json());
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn an_unreadable_file_is_kept_aside_not_overwritten() {
    let d = tmp("corrupt");
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("settings.json");
    std::fs::write(&f, "{ not json").unwrap();
    let st = Settings::load(f.clone());
    assert!(st.is_empty());
    assert_eq!(
        std::fs::read_to_string(d.join("settings.json.corrupt")).unwrap(),
        "{ not json"
    );
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_daemon_side_patch_is_not_the_one_time_import() {
    let d = tmp("import");
    let f = d.join("settings.json");
    let mut st = Settings::load(f.clone());
    // dial -> balance at login, before any window: the file exists, but the window must still upload.
    assert!(
        st.patch(&Json::parse(r#"{"balance":0.5}"#).unwrap(), Instant::now())
            .unwrap()
    );
    assert!(!st.is_empty());
    assert_eq!(
        st.state_json(),
        "{}",
        "state_get keeps asking for the upload"
    );
    let upload = Json::parse(r#"{"balance":0.1,"loud":true}"#).unwrap();
    assert!(st.patch_from_ui(&upload, Instant::now()).unwrap());
    assert!(st.state_json().contains(r#""loud":true"#));
    st.flush();
    // A restart: the file was read, so nothing is asked again.
    assert!(Settings::load(f).state_json().contains(r#""loud":true"#));
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_file_that_cannot_be_read_is_kept_aside_too() {
    let d = tmp("badutf8");
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("settings.json");
    std::fs::write(&f, [0xff, 0xfe, b'{', b'}']).unwrap();
    let mut st = Settings::load(f.clone());
    assert!(st.is_empty());
    assert_eq!(
        std::fs::read(d.join("settings.json.corrupt")).unwrap(),
        [0xff, 0xfe, b'{', b'}']
    );
    st.patch_from_ui(&Json::parse(r#"{"loud":true}"#).unwrap(), Instant::now())
        .unwrap();
    st.flush();
    assert!(
        std::fs::read_to_string(&f)
            .unwrap()
            .contains(r#""loud":true"#)
    );
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn a_failing_write_backs_off_and_recovers() {
    let d = tmp("backoff");
    std::fs::create_dir_all(&d).unwrap();
    // A read-only directory: every write fails.
    let ro = d.join("ro");
    std::fs::create_dir_all(&ro).unwrap();
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o500)).unwrap();
    let f = ro.join("settings.json");
    let mut st = Settings::load(f);
    let t0 = Instant::now();
    st.patch(&Json::parse(r#"{"loud":true}"#).unwrap(), t0)
        .unwrap();
    let mut now = t0;
    let mut tries = 0;
    let mut last = None;
    for _ in 0..200 {
        let Some(due) = st.deadline() else { break };
        if Some(due) != last {
            tries += 1;
            last = Some(due);
        }
        now = due;
        st.tick(now);
        if now > t0 + Duration::from_secs(600) {
            break;
        }
    }
    // 1 s, 2 s, 4 s ... capped at 60 s: about a dozen tries in ten minutes, not 1200.
    assert!(tries <= 20, "{tries} tries in 600 s");
    let gap = st.deadline().unwrap() - now;
    assert_eq!(gap, Duration::from_secs(60));
    std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn apply_patch_reports_a_change_only_when_the_text_changed() {
    let mut s = Saved::default();
    assert!(!s.apply_patch(&Json::parse(r#"{"loud":false}"#).unwrap()));
    assert!(s.apply_patch(&Json::parse(r#"{"loud":true}"#).unwrap()));
    assert!(!s.apply_patch(&Json::parse(r#"{"loud":true}"#).unwrap()));
}

#[test]
fn record_keys_keep_their_order_through_patch_and_file() {
    let d = tmp("order");
    let f = d.join("settings.json");
    let mut st = Settings::load(f.clone());
    let patch =
        Json::parse(r#"{"assignments":{"zoom":"main","Firefox":"chat","10":"media","9":"main"}}"#)
            .unwrap();
    st.patch_from_ui(&patch, Instant::now()).unwrap();
    st.flush();
    let text = std::fs::read_to_string(&f).unwrap();
    assert!(
        text.contains(r#""assignments":{"9":"main","10":"media","zoom":"main","Firefox":"chat"}"#),
        "{text}"
    );
    let _ = std::fs::remove_dir_all(d);
}
