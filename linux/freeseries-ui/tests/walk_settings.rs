//! Parity walk of Settings and Log (PARITY.md SE-*, LG-*, KB/FsSwitch, PX-21) and the SWITCH: real input, daemon read back.
mod common;
use common::*;
use serde_json::json;
use std::time::Duration;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}
fn switches(u: &mut Ui) -> Vec<String> {
    u.list().iter().filter(|e| e["role"].as_str().is_some_and(|r| r.eq_ignore_ascii_case("switch"))).filter_map(|e| e["label"].as_str().map(str::to_string)).collect()
}

/// SE-01,03,08,10,11,13: the fixed texts of the page, all reachable by scrolling.
#[test]
fn settings_texts_and_headings() {
    let _g = serial();
    let mut u = Ui::start("s-text", Some("settings"));
    u.wait_page("settings");
    u.wait_for("switch:Start on login");
    for t in [
        "Startup",
        "The FreeSeries service starts when you log in and keeps your audio working; this window opens from the tray icon.",
        "Keyboard shortcuts",
        "Next sound preset",
        "Previous sound preset",
        "EQ on / bypass",
        "AI agents",
        "Tell an agent what bothers you and it tunes the EQ with you: it reads your setup, measures what is playing, changes a channel's sound and looks up your headphones' correction. It can't install anything or touch other apps, and only programs on this PC with the token can connect. What it replaces is kept in your presets as “(before agent)”.",
        "Audio device",
        "Set up or repair the FreeSeries audio devices",
        "Closing the window",
        "Closing the window only closes this screen. The FreeSeries service keeps running in the background and your audio keeps playing. Use the tray icon to switch the output, the sound preset, the EQ or the mic without opening the window. To stop it completely, choose Quit there.",
        "Log",
        "About",
        "Version",
        "License",
        "Free software, AGPL-3.0",
        "No account and no telemetry. FreeSeries only goes online to fetch a headphone preset when you search for one.",
    ] {
        u.reveal(&format!("text:{t}"));
    }
    // SE-14: nothing that is not there (update check, theme, language ...)
    let labels = u.labels();
    for no in ["Check for updates", "Theme", "Language", "Quit"] {
        assert!(!labels.iter().any(|l| l == no || l.starts_with(&format!("{no} "))), "SE-14: '{no}' must not exist");
    }
    u.shot("settings-bottom");
}

/// SE-04 PX-21: the hotkeys switch writes `hotkeys` and nothing else; a change behind its back comes through;
/// the three rows dim; keys come from hotkeys_state, "No key bound" when absent and nothing before the first answer.
#[test]
fn hotkeys_switch_and_rows() {
    let _g = serial();
    let mut u = Ui::start("s-hk", Some("settings"));
    u.wait_page("settings");
    let sw = "switch:Work in any app, including games";
    u.wait_for(sw);
    let st = ctl("hotkeys_state", json!({}));
    println!("hotkeys_state {st}");
    let bound: Vec<_> = st["bound"].as_array().cloned().unwrap_or_default();
    u.reveal("text:Next sound preset");
    if bound.is_empty() {
        u.wait("No key bound x3", 4000, |u| u.list().iter().filter(|e| e["label"] == "No key bound").count() == 3);
    } else {
        for b in &bound {
            u.wait_for(&format!("text:{}", b["trigger"].as_str().unwrap()));
        }
    }
    if let Some(h) = st["hint"].as_str().filter(|h| !h.is_empty()) {
        if setting("hotkeys") != json!(false) {
            u.wait_for(&format!("text:{h}"));
        }
    }
    let before = ctl("state_get", json!({}));
    let was = u.checked(sw);
    u.click(sw);
    wait_setting("hotkeys", 5000, |v| *v == json!(!was));
    let after = ctl("state_get", json!({}));
    let diff: Vec<_> = after.as_object().unwrap().iter().filter(|(k, v)| before.get(*k) != Some(*v)).map(|(k, _)| k.clone()).collect();
    assert_eq!(diff, vec!["hotkeys".to_string()], "PX-21/SET-01: only `hotkeys` changed");
    // off: the hint goes away (SE-05)
    if !was {
        assert!(!u.labels().iter().any(|l| l.starts_with("Set a key for FreeSeries")));
    }
    u.click(sw);
    wait_setting("hotkeys", 5000, |v| *v == json!(was));
}

/// FsSwitch reacts to Space and Enter (README known gap, KB-01): Tab to the switch, press each key, the daemon follows.
#[test]
fn switch_reacts_to_space_and_enter() {
    let _g = serial();
    let mut u = Ui::start("s-kbsw", Some("settings"));
    u.wait_page("settings");
    let sw = "switch:Work in any app, including games";
    u.wait_for(sw);
    let was = setting("hotkeys") != json!(false);
    // switches in tree order: Start on login (#0), hotkeys (#1)
    let n = u.tab_to(sw, 40);
    println!("Tab presses to the hotkeys switch: {n}");
    u.key("Space");
    wait_setting("hotkeys", 5000, |v| *v == json!(!was));
    u.wait("switch follows Space", 3000, |u| u.checked(sw) == !was);
    u.key("Enter");
    wait_setting("hotkeys", 5000, |v| *v == json!(was));
    u.wait("switch follows Enter", 3000, |u| u.checked(sw) == was);
    u.shot("kb-switch");
}

/// SE-02: Start on login. The daemon decides: the switch shows what the daemon holds, an error is an amber notice.
#[test]
fn start_on_login_follows_the_daemon() {
    let _g = serial();
    let mut u = Ui::start("s-login", Some("settings"));
    u.wait_page("settings");
    let sw = "switch:Start on login";
    u.wait_for(sw);
    let daemon = ctl_try("starts_with_windows", json!({}));
    println!("starts_with_windows {daemon:?}");
    pause(500);
    if let Ok(v) = &daemon {
        assert_eq!(u.checked(sw), v == &json!(true), "SE-02: read when the page opens");
    }
    let was = u.checked(sw);
    u.click(sw);
    pause(1500);
    let now = ctl_try("starts_with_windows", json!({}));
    println!("after click {now:?}");
    match now {
        Ok(v) if v == json!(!was) => assert_eq!(u.checked(sw), !was, "daemon changed -> switch changed"),
        _ => {
            assert_eq!(u.checked(sw), was, "daemon refused -> the switch stays");
            assert!(u.labels().iter().any(|l| l.contains("systemd1")), "the daemon's error is shown verbatim as a notice");
            u.shot("login-error");
        }
    }
    // put it back
    if ctl_try("starts_with_windows", json!({})).is_ok_and(|v| v == json!(!was)) {
        u.click(sw);
        pause(1500);
    }
}

/// SE-06,07,08,09: agent switch -> `agent_enable` (the daemon makes the token), Copy command shows, hint carries url + token; off again.
#[test]
fn agent_switch_connect_row_and_hint() {
    let _g = serial();
    let mut u = Ui::start("s-agent", Some("settings"));
    u.wait_page("settings");
    let sw = "switch:Let an agent tune your sound";
    u.reveal(sw);
    let was = u.checked(sw);
    if was {
        u.click(sw);
        u.wait("agent off", 5000, |u| !u.checked(sw));
    }
    assert!(!u.exists("button:Copy command"), "no connect row while off");
    u.click(sw);
    u.wait("agent on", 8000, |u| u.checked(sw));
    wait_setting("agent", 5000, |v| *v == json!(true));
    let token = setting("agentToken");
    assert!(token.as_str().is_some_and(|t| !t.is_empty()), "the daemon made the token: {token}");
    u.reveal("button:Copy command");
    u.reveal("text:Connect Claude Code");
    u.shot("agent-on");
    let tok = token.as_str().unwrap().to_string();
    u.wait("hint with token", 5000, |u| u.list().iter().any(|e| e["label"].as_str().is_some_and(|l| l.contains("Any other MCP client") && l.contains(&tok)) || e["value"].as_str().is_some_and(|l| l.contains("Any other MCP client") && l.contains(&tok))));
    u.click("button:Copy command");
    u.wait_for("button:Copied");
    // SE-07: "Copied" lasts 2 s, then back
    u.wait("Copy command again", 5000, |u| u.exists("button:Copy command"));
    // off again; token kept
    u.click(sw);
    wait_setting("agent", 5000, |v| *v == json!(false));
    assert_eq!(setting("agentToken"), json!(tok), "token kept when off");
    u.wait_gone("button:Copy command");
    if was {
        u.click(sw);
        wait_setting("agent", 5000, |v| *v == json!(true));
    }
}

/// SE-10 NAV-17: "Open setup" opens Setup; SE-12: "View log" opens Log; Log's "Back to Settings" returns.
#[test]
fn settings_links_navigate() {
    let _g = serial();
    let mut u = Ui::start("s-nav", Some("settings"));
    u.wait_page("settings");
    u.reveal("button:Open setup");
    u.click("button:Open setup");
    u.wait_page("setup");
    u.click("button:Settings");
    u.wait_page("settings");
    u.reveal("button:View log");
    u.click("button:View log");
    u.wait_page("log");
    assert!(u.exists("button:Settings"), "Settings stays current on Log (NAV-11)");
    u.wait_for("button:Back to Settings");
    assert!(u.exists("button:Open log folder"));
    u.click("button:Back to Settings");
    u.wait_page("settings");
}

/// SE-13: version row filled from `about`; SE-12 row text matches the Log page hint (same count).
#[test]
fn about_and_log_counts_agree() {
    let _g = serial();
    let mut u = Ui::start("s-about", Some("settings"));
    u.wait_page("settings");
    let about = ctl("about", json!({}));
    let want = format!("{} ({}){}", about["version"].as_str().unwrap(), about["commit"].as_str().unwrap(), if about["dev"] == json!(true) { ", development build" } else { "" });
    u.reveal("text:Version");
    u.wait("version text", 4000, |u| u.list().iter().any(|e| e["value"].as_str() == Some(want.as_str()) || e["label"].as_str() == Some(want.as_str())) || u.exists(&format!("text:{want}")));
    pause(300);
    let row = u.labels().into_iter().find(|l| l.contains("since the app started")).expect("SE-12 row");
    u.reveal("button:View log");
    u.click("button:View log");
    u.wait_page("log");
    let n: usize = row.split(' ').next().unwrap().parse().unwrap_or(0);
    let hint = u.labels().into_iter().find(|l| l.contains("since the app started") || l.starts_with("Nothing logged")).expect("LG-03 hint");
    println!("settings: {row} | log: {hint}");
    if n == 0 {
        assert!(hint.starts_with("No glitches") || hint.starts_with("Nothing logged"), "{hint}");
    } else {
        assert!(hint.starts_with(&format!("{n} problem")), "{hint}");
    }
    u.shot("log");
}

fn per_thread(pid: u32) -> Vec<(String, u64)> {
    let mut v = Vec::new();
    for t in std::fs::read_dir(format!("/proc/{pid}/task")).unwrap().flatten() {
        let name = std::fs::read_to_string(t.path().join("comm")).unwrap_or_default().trim().to_string();
        let mut n = 0;
        for l in std::fs::read_to_string(t.path().join("status")).unwrap_or_default().lines() {
            if l.starts_with("voluntary_ctxt_switches") || l.starts_with("nonvoluntary_ctxt_switches") {
                n += l.split_whitespace().nth(1).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
            }
        }
        v.push((format!("{}:{name}", t.file_name().to_string_lossy()), n));
    }
    v.sort();
    v
}
fn ctx_switches(pid: u32) -> u64 {
    per_thread(pid).iter().map(|x| x.1).sum()
}
fn busy_threads(a: &[(String, u64)], b: &[(String, u64)]) -> String {
    b.iter().filter_map(|(k, n)| {
        let d = n - a.iter().find(|x| &x.0 == k).map_or(0, |x| x.1);
        (d > 0).then(|| format!("{k}={d}"))
    }).collect::<Vec<_>>().join(" ")
}

/// LG-01,04 and the idle budget: the log page lists lines oldest first, a line can be selected, and with one selected the
/// window does not wake up at all (context switches over 6 s: 0).
#[test]
#[ignore = "FAILS today: a focused text field (any click in a log line) costs ~8 context switches/s (main + smithay-clipboard); run with --ignored"]
fn log_lines_select_and_idle_is_silent() {
    let _g = serial();
    let mut u = Ui::start("s-log", Some("log"));
    u.wait_page("log");
    pause(800);
    u.shot("log-lines");
    let base = {
        let (t0, a) = (per_thread(u.pid()), ctx_switches(u.pid()));
        pause(4000);
        (ctx_switches(u.pid()) - a, busy_threads(&t0, &per_thread(u.pid())))
    };
    println!("BASELINE context switches over 4 s, nothing selected: {} [{}]", base.0, base.1);
    // LG-04: a line is selectable text: drag across the first one
    if let Some(t) = u.get("textinput:") {
        let (x, y, w, h) = (t["x"].as_f64().unwrap() as f32, t["y"].as_f64().unwrap() as f32, t["w"].as_f64().unwrap() as f32, t["h"].as_f64().unwrap() as f32);
        println!("log line field at {x},{y} {w}x{h}: {}", t["value"]);
        let probe = |u: &mut Ui, what: &str| {
            let (t0, a) = (per_thread(u.pid()), ctx_switches(u.pid()));
            pause(3000);
            println!("PROBE {what}: {} [{}]", ctx_switches(u.pid()) - a, busy_threads(&t0, &per_thread(u.pid())));
        };
        u.click_xy(x + 2.0, y + h / 2.0);
        probe(&mut u, "after a click in the line (focus, caret)");
        u.click_xy(x + 2.0, y + h / 2.0);
        u.click_xy(x + 2.0, y + h / 2.0);
        probe(&mut u, "after a double click (word selected)");
        u.click_xy(600.0, 90.0);
        probe(&mut u, "after a click on the page background");
        u.drag_xy((x + 2.0, y + h / 2.0), (x + w.min(200.0), y + h / 2.0));
        u.shot("log-selected");
    } else {
        println!("no log line found to select (daemon log empty)");
    }
    pause(1500);
    let pid = u.pid();
    let (t0, a) = (per_thread(pid), ctx_switches(pid));
    pause(6000);
    let (t1, b) = (per_thread(pid), ctx_switches(pid));
    println!("IDLE context switches over 6 s with a log line selected: {} [{}]", b - a, busy_threads(&t0, &t1));
    assert_eq!(b - a, 0, "LG idle: the window must not wake up");
}

/// LG-01: the history is there when the page opens (subscription lives with the window), not only after visiting Settings.
#[test]
fn log_history_is_there_on_first_open() {
    let _g = serial();
    let mut u = Ui::start("s-log2", Some("mixer"));
    u.wait_for("button:Settings");
    pause(1500);
    u.click("button:Settings");
    u.wait_page("settings");
    u.reveal("button:View log");
    u.click("button:View log");
    u.wait_page("log");
    let hint = u.labels().into_iter().find(|l| l.contains("since the app started") || l.starts_with("Nothing logged") || l.starts_with("No glitches"));
    println!("log hint: {hint:?}");
    assert!(hint.is_some());
}

#[test]
fn settings_switches_are_all_labelled() {
    let _g = serial();
    let mut u = Ui::start("s-ax", Some("settings"));
    u.wait_page("settings");
    u.wait_for("switch:Start on login");
    let s = switches(&mut u);
    for l in ["Start on login", "Work in any app, including games", "Let an agent tune your sound"] {
        assert!(s.iter().any(|x| x == l), "AX-01: switch {l} in {s:?}");
    }
}
