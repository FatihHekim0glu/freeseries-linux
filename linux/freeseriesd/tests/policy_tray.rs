//! WP23 acceptance without a daemon: the Rust tray model, hotkey and tray-click decisions and AutoEq logic
//! equal the TypeScript's output (WP19's golden fixtures in tests/fixtures/policy/settings), the hotkey table
//! is the Windows table, and AutoEq downloads work through `curl file://` fixtures with nothing kept in memory.
//! The daemon's own behaviour (tray clicks and hotkeys with no UI) is in tests/sandbox_tray.rs.
#![cfg(target_os = "linux")]

use std::io::BufReader;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use freeseries::eq::Preset;
use freeseriesd::policy::actions::*;
use freeseriesd::policy::autoeq;
use freeseriesd::policy::jsnum::to_js_string;
use freeseriesd::policy::settings::{NamedPreset, SavedChannel};
use freeseriesd::policy::tray::*;
use serde_json::{Value, json};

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
fn cases(name: &str) -> &'static Value {
    use std::sync::OnceLock;
    static M: OnceLock<Value> = OnceLock::new();
    &M.get_or_init(|| fixture_at("manifest.json"))["files"][format!("settings/{name}")]["cases"]
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

/// `JSON.stringify` of the menu, the way the UI sends it: the key order of tray.ts.
fn menu_json(items: &[TrayItem]) -> Value {
    Value::Array(
        items
            .iter()
            .map(|i| {
                let mut o = serde_json::Map::new();
                o.insert("id".into(), json!(i.id));
                o.insert("label".into(), json!(i.label));
                if let Some(c) = i.checked {
                    o.insert("checked".into(), json!(c));
                }
                if let Some(sub) = &i.items {
                    o.insert("items".into(), menu_json(sub));
                }
                Value::Object(o)
            })
            .collect(),
    )
}

#[test]
fn the_tray_menu_equals_the_fixture() {
    let list = fixture("tray-menu.json");
    let list = list.as_array().unwrap();
    assert_eq!(list.len() as u64, cases("tray-menu.json").as_u64().unwrap());
    for c in list {
        let state: TrayState = serde_json::from_value(c["state"].clone()).unwrap();
        let want: Value = serde_json::from_str(s(&c["menu"])).unwrap();
        assert_eq!(menu_json(&tray_menu(&state)), want, "{}", c["state"]);
    }
    let picks = fixture("tray-pick.json");
    assert_eq!(
        picks.as_array().unwrap().len() as u64,
        cases("tray-pick.json").as_u64().unwrap()
    );
    for c in picks.as_array().unwrap() {
        let (k, v) = tray_pick(s(&c["id"]));
        assert_eq!(c["pick"], json!([k, v]), "{}", c["id"]);
    }
    let names = fixture("shortname.json");
    assert_eq!(
        names.as_array().unwrap().len() as u64,
        cases("shortname.json").as_u64().unwrap()
    );
    for c in names.as_array().unwrap() {
        assert_eq!(short_name(s(&c["name"])), s(&c["short"]), "{}", c["name"]);
    }
}

fn effect_json(e: &Effect) -> Value {
    match e {
        Effect::None => json!({}),
        Effect::SetBypass(b) => json!({ "bypass": b }),
        Effect::SetChannel(c) => {
            json!({ "channel": serde_json::from_str::<Value>(&to_js_string(c)).unwrap() })
        }
        Effect::SetChosenOutput(v) => json!({ "chosen": v }),
        Effect::SetMic(b) => json!({ "micOn": b }),
        Effect::SetRunning(b) => json!({ "running": b }),
    }
}

fn libraries(f: &Value) -> Vec<Vec<NamedPreset>> {
    f["libraries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| serde_json::from_value(l.clone()).unwrap())
        .collect()
}

#[test]
fn hotkeys_act_as_the_ui_does() {
    let f = fixture("hotkeys.json");
    let libs = libraries(&f);
    let list = f["cases"].as_array().unwrap();
    assert_eq!(
        list.len() as u64,
        cases("hotkeys.json")["cases"].as_u64().unwrap()
    );
    for c in list {
        let sound: SavedChannel = serde_json::from_value(c["sound"].clone()).unwrap();
        let st = ActionState {
            bypass: c["bypass"].as_bool().unwrap(),
            running: false,
            mic_on: false,
            has_channel: c["hasChannel"].as_bool().unwrap(),
            sound: &sound,
            sounds: Sounds {
                library: &libs[c["set"].as_u64().unwrap() as usize],
            },
        };
        let got = effect_json(&hotkey(
            HotkeyAction::from_id(s(&c["action"])).unwrap(),
            &st,
        ));
        assert_eq!(got, c["effect"], "{c}");
    }
}

#[test]
fn tray_clicks_act_as_the_ui_does() {
    let f = fixture("tray-click.json");
    let libs = libraries(&f);
    let list = f["cases"].as_array().unwrap();
    assert_eq!(
        list.len() as u64,
        cases("tray-click.json")["cases"].as_u64().unwrap()
    );
    for c in list {
        let sound: SavedChannel = serde_json::from_value(c["sound"].clone()).unwrap();
        let flag = c["flag"].as_bool().unwrap();
        let st = ActionState {
            bypass: flag,
            running: flag,
            mic_on: flag,
            has_channel: c["hasChannel"].as_bool().unwrap(),
            sound: &sound,
            sounds: Sounds {
                library: &libs[c["set"].as_u64().unwrap() as usize],
            },
        };
        assert_eq!(
            effect_json(&tray_click(s(&c["id"]), &st)),
            c["effect"],
            "{c}"
        );
    }
}

#[test]
fn the_hotkey_table_is_the_windows_table() {
    let rows: Vec<_> = HOTKEYS
        .iter()
        .map(|h| (h.id, h.windows_label, h.preferred_trigger))
        .collect();
    assert_eq!(
        rows,
        [
            ("previous-sound", "Ctrl+Shift+F9", "CTRL+SHIFT+F9"),
            ("next-sound", "Ctrl+Shift+F10", "CTRL+SHIFT+F10"),
            ("bypass", "Ctrl+Shift+F11", "CTRL+SHIFT+F11"),
        ]
    );
    // The same keys lib.rs registers on Windows, and the same ids the portal binds.
    let lib = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../app/src-tauri/src/lib.rs"
    ))
    .unwrap();
    for h in HOTKEYS.iter() {
        assert!(
            lib.contains(&format!("\"{}\", \"{}\"", h.id, h.windows_label)),
            "{}",
            h.id
        );
    }
    let portal: Vec<_> = freeseriesd::dbus::portal::HOTKEYS
        .iter()
        .map(|k| k.0)
        .collect();
    assert_eq!(portal, HOTKEYS.iter().map(|h| h.id).collect::<Vec<_>>());
    assert!(HotkeyAction::from_id("dance").is_none());
}

#[test]
fn a_hotkey_with_no_channel_changes_no_sound_but_bypass_still_flips() {
    let sound = SavedChannel::default();
    let st = ActionState {
        bypass: false,
        running: true,
        mic_on: false,
        has_channel: false,
        sound: &sound,
        sounds: Sounds { library: &[] },
    };
    assert_eq!(hotkey(HotkeyAction::NextSound, &st), Effect::None);
    assert_eq!(tray_click("sound:Flat", &st), Effect::None);
    assert_eq!(hotkey(HotkeyAction::Bypass, &st), Effect::SetBypass(true));
    assert_eq!(tray_click("running", &st), Effect::SetRunning(false));
    assert_eq!(tray_click("mic", &st), Effect::SetMic(true));
    assert_eq!(
        tray_click("output:pw:a.b:c", &st),
        Effect::SetChosenOutput("pw:a.b:c".into())
    );
    assert_eq!(tray_click("outputs", &st), Effect::None);
}

// ---- AutoEq ---------------------------------------------------------------------------------------------

#[test]
fn autoeq_parse_search_and_urls_equal_the_fixtures() {
    let parse = fixture("autoeq-parse.json");
    assert_eq!(
        parse.as_array().unwrap().len() as u64,
        cases("autoeq-parse.json").as_u64().unwrap()
    );
    let mut crossed = 0;
    for c in parse.as_array().unwrap() {
        // The reader equals the TS parser run line by line; the whole-text TS result differs only where JS's
        // \s+ crossed a line break (pre-work NOTES 4.7).
        let want = s(&c["entriesPerLine"]);
        if want != s(&c["entries"]) {
            crossed += 1;
        }
        assert_eq!(
            to_js_string(&autoeq::parse_index(s(&c["text"]))),
            want,
            "{:?}",
            c["text"]
        );
        let mut streamed = vec![];
        autoeq::for_each_entry(
            BufReader::with_capacity(16, s(&c["text"]).as_bytes()),
            |e| {
                streamed.push(e.to_owned());
                true
            },
        )
        .unwrap();
        assert_eq!(to_js_string(&streamed), want);
    }
    assert_eq!(
        crossed, 2,
        "only the two hand-made texts with `by` at a line end differ"
    );

    let index = fixture("autoeq-index.json");
    assert_eq!(
        to_js_string(&autoeq::parse_index(s(&index["text"]))),
        s(&index["entriesJson"])
    );
    let search = fixture("autoeq-search.json");
    assert_eq!(
        search.as_array().unwrap().len() as u64,
        cases("autoeq-search.json").as_u64().unwrap()
    );
    let names = |v: &Value| {
        v.as_array()
            .unwrap()
            .iter()
            .map(|x| s(x).to_owned())
            .collect::<Vec<_>>()
    };
    for c in search.as_array().unwrap() {
        let q = s(&c["query"]);
        let text = s(&index["text"]).as_bytes();
        assert_eq!(
            autoeq::search(text, q, 20).unwrap(),
            names(&c["limit20"]),
            "{q:?}"
        );
        assert_eq!(
            autoeq::search(text, q, 40).unwrap(),
            names(&c["limit40"]),
            "{q:?}"
        );
    }
    let urls = fixture("autoeq-urls.json");
    assert_eq!(autoeq::index_url(autoeq::DEFAULT_BASE), s(&urls["index"]));
    for c in urls["presets"].as_array().unwrap() {
        assert_eq!(
            autoeq::preset_url(
                autoeq::DEFAULT_BASE,
                s(&c["entry"]["path"]),
                s(&c["entry"]["name"])
            ),
            s(&c["url"])
        );
    }
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fsd-wp23-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn have_curl() -> bool {
    std::process::Command::new("curl")
        .arg("--version")
        .output()
        .is_ok()
}

#[test]
fn curl_file_urls_download_cache_and_search() {
    if !have_curl() {
        eprintln!("SKIP: no curl");
        return;
    }
    let d = tmp("curl");
    std::fs::create_dir_all(d.join("results/a/b")).unwrap();
    std::fs::write(
        d.join("results/INDEX.md"),
        "# Index\n\n- [Arctis Nova Pro](./a/b) by me\n- [HD 650](./o/ov) by x on y\n",
    )
    .unwrap();
    std::fs::write(
        d.join("results/a/b/Arctis Nova Pro ParametricEQ.txt"),
        "Preamp: -3.0 dB\nFilter 1: ON PK Fc 105 Hz Gain -2.5 dB Q 0.70\n",
    )
    .unwrap();
    let base = format!("file://{}/results", d.display());
    let dest = d.join("cache/freeseries/autoeq/INDEX.md");
    assert!(!autoeq::cache_fresh(&dest, Duration::from_secs(60)));
    autoeq::curl_download(&autoeq::index_url(&base), &dest, 1 << 20).unwrap();
    assert!(autoeq::cache_fresh(&dest, Duration::from_secs(60)));
    assert!(
        !dest.with_extension("md.part").exists(),
        "no temp file is left"
    );
    let names = autoeq::search(
        BufReader::new(std::fs::File::open(&dest).unwrap()),
        "nova ARCTIS",
        20,
    )
    .unwrap();
    assert_eq!(names, ["Arctis Nova Pro"]);
    let hit = autoeq::find(
        BufReader::new(std::fs::File::open(&dest).unwrap()),
        "Arctis Nova Pro",
    )
    .unwrap()
    .unwrap();
    let text_path = d.join("preset.txt");
    autoeq::curl_download(
        &autoeq::preset_url(&base, &hit.path, &hit.name),
        &text_path,
        1 << 20,
    )
    .unwrap();
    let p: Preset = freeseries::eq::parse(&std::fs::read_to_string(&text_path).unwrap());
    assert_eq!(p.bands.len(), 1);
    assert_eq!(p.preamp_db, -3.0);
    assert!(autoeq::curl_download(&format!("{base}/missing.md"), &d.join("x"), 1 << 20).is_err());
    assert!(!d.join("x").exists() && !d.join("x.part").exists());
    // Refused by --proto (curl exit 1), not merely unreachable.
    let e = autoeq::curl_download("http://127.0.0.1:9/INDEX.md", &d.join("y"), 1 << 20)
        .unwrap_err()
        .to_string();
    assert!(
        e.contains("Protocol"),
        "plain http must be refused by --proto: {e}"
    );
    let _ = std::fs::remove_dir_all(d);
}

/// The daemon's way: a child polled from the loop, no thread, nothing blocking, atomic rename.
#[test]
fn downloads_are_polled_children_and_rename_atomically() {
    if !have_curl() {
        return;
    }
    let d = tmp("poll");
    std::fs::write(d.join("src.md"), "- [A](./a) by s\n").unwrap();
    let mut dl = autoeq::Downloads::default();
    let dest = d.join("cache/INDEX.md");
    let url = format!("file://{}", d.join("src.md").display());
    dl.start(autoeq::Kind::Index, &url, &dest, Instant::now())
        .unwrap();
    dl.start(
        autoeq::Kind::Preset,
        &format!("file://{}/nope", d.display()),
        &d.join("p.txt"),
        Instant::now(),
    )
    .unwrap();
    assert!(dl.running(autoeq::Kind::Index) && !dl.is_idle());
    let mut done = vec![];
    let until = Instant::now() + Duration::from_secs(10);
    while !dl.is_idle() && Instant::now() < until {
        done.extend(dl.poll(Instant::now()));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(done.len(), 2);
    let idx = done.iter().find(|x| x.kind == autoeq::Kind::Index).unwrap();
    assert!(idx.result.is_ok());
    assert_eq!(std::fs::read_to_string(&dest).unwrap(), "- [A](./a) by s\n");
    let bad = done
        .iter()
        .find(|x| x.kind == autoeq::Kind::Preset)
        .unwrap();
    assert!(bad.result.is_err());
    assert!(!d.join("p.txt").exists() && !d.join("p.txt.part").exists());
    // An overdue child is killed.
    dl.start(
        autoeq::Kind::Index,
        "file:///dev/zero",
        &d.join("z"),
        Instant::now() - autoeq::TIMEOUT - Duration::from_secs(1),
    )
    .unwrap();
    let out = dl.poll(Instant::now());
    assert!(dl.is_idle());
    assert!(out.len() == 1 && out[0].result.is_err(), "{out:?}");
    let _ = std::fs::remove_dir_all(d);
}
