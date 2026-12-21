//! Interaction tests of the real window (see README.md, "Interaction tests"): tools/linux/slint-uitest.sh.
//! One test per behaviour a user can do; each starts its own window against the sandbox daemon.
mod common;
use common::*;
use serde_json::json;
use std::time::Duration;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// The first-run flow through the window itself: add the (fake) headphones to "You listen on", create the FreeSeries
/// devices in the private PipeWire, press Start; waits until the daemon says the engine runs. Idempotent.
fn start_audio(u: &mut Ui) {
    u.wait_for("button:Devices");
    u.click("button:Devices");
    u.wait_page("devices");
    pause(600);
    if setting("outputs").as_array().is_none_or(|a| a.is_empty()) {
        u.click("text:Add#1");
        wait_setting("outputs", 5000, |v| v.as_array().is_some_and(|a| !a.is_empty()));
    }
    if u.exists("text:Set it up") {
        u.click("text:Set it up");
        u.wait_page("setup");
        u.click("button:Create");
        u.wait_for("text:Installed as FreeSeries");
        u.click("button:Devices");
        u.wait_page("devices");
        pause(600);
    }
    if setting("running") != json!(true) {
        u.reveal("button:Start");
        u.click("button:Start");
        wait_setting("running", 15000, |v| v == &json!(true));
    }
}

#[test]
fn navigation_between_all_pages() {
    let _g = serial();
    let mut u = Ui::start("nav", None);
    u.wait_for("button:Settings");
    for (label, page) in [("Mixer", "mixer"), ("Mic", "mic"), ("Devices", "devices"), ("Settings", "settings"), ("Mixer", "mixer")] {
        u.click(&format!("button:{label}"));
        u.wait_page(page);
        u.shot(page);
    }
    // the status button at the bottom of the sidebar opens Devices
    let status = if u.exists("button:has:Stopped") { "button:has:Stopped" } else { "button:has:Playing" };
    u.click(status);
    u.wait_page("devices");
    // an audio channel of the sidebar opens its EQ page
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.click("button:has:Everything");
    u.wait_page("channel");
    u.shot("channel");
    u.click("button:Settings");
    u.wait_page("settings");
    // the window buttons are there (closing is its own test)
    assert!(u.exists("button:Close") && u.exists("button:Minimize") && u.exists("button:Maximize"));
}

#[test]
fn settings_toggle_reaches_the_daemon() {
    let _g = serial();
    let mut u = Ui::start("settings", Some("settings"));
    u.wait_page("settings");
    let sw = "switch:Work in any app, including games";
    u.wait_for(sw);
    let was = u.checked(sw);
    assert_eq!(was, setting("hotkeys") != json!(false), "window and daemon agree before the click");
    u.click(sw);
    u.wait(&format!("switch to be {}", !was), 3000, |u| u.checked(sw) == !was);
    wait_setting("hotkeys", 5000, |v| *v == json!(!was));
    u.click(sw);
    u.wait(&format!("switch to be {}", was), 3000, |u| u.checked(sw) == was);
    wait_setting("hotkeys", 5000, |v| *v == json!(was));
    // a change made behind the window's back arrives as a settings-changed event and flips the switch
    ctl("settings_patch", json!({"patch": {"hotkeys": !was}}));
    u.wait(&format!("daemon change to show ({})", !was), 5000, |u| u.checked(sw) == !was);
    ctl("settings_patch", json!({"patch": {"hotkeys": was}}));
    u.wait("daemon change back", 5000, |u| u.checked(sw) == was);
}

#[test]
fn settings_scroll_by_wheel_and_by_drag() {
    let _g = serial();
    let mut u = Ui::start("scroll", Some("settings"));
    u.wait_page("settings");
    let row = "button:Start on login";
    u.wait_for(row);
    let y0 = u.get(row).unwrap()["y"].as_f64().unwrap();
    u.wheel(row, 0.0, -30.0);
    u.wait("the wheel to scroll the page by 30", 3000, |u| u.get(row).is_some_and(|e| (e["y"].as_f64().unwrap() - (y0 - 30.0)).abs() < 1.0));
    let was = u.checked(row);
    u.drag(row, 0.0, 30.0);
    u.wait("the drag to bring it back", 3000, |u| u.get(row).is_some_and(|e| (e["y"].as_f64().unwrap() - y0).abs() < 1.0));
    assert_eq!(u.checked(row), was, "a drag on the row must not toggle it");
    // the end of the page: wheel far, the last row shows
    u.reveal("text:License");
}

#[test]
fn devices_add_and_remove_an_output() {
    let _g = serial();
    let mut u = Ui::start("devices", Some("devices"));
    u.wait_page("devices");
    u.wait_for("text:Add");
    let n = |v: serde_json::Value| v.as_array().map_or(0, |a| a.len());
    let before = n(setting("outputs"));
    u.click("text:Add#0");
    wait_setting("outputs", 5000, |v| n(v.clone()) == before + 1);
    let name = setting("outputs").as_array().and_then(|a| a.last().cloned()).and_then(|o| o["name"].as_str().map(str::to_string)).expect("added output has a name");
    let remove = format!("button:Remove {name}");
    u.wait_for(&remove);
    u.shot("added");
    u.click(&remove);
    wait_setting("outputs", 5000, |v| n(v.clone()) == before);
    u.wait_gone(&remove);
}

#[test]
fn devices_text_field_takes_typing_and_keys() {
    let _g = serial();
    let mut u = Ui::start("typing", Some("devices"));
    start_audio(&mut u);
    u.click("button:Devices");
    u.wait_page("devices");
    pause(600);
    let f = "textinput:";
    u.reveal("has:Full path of an HRIR");
    u.click(f);
    u.type_text("/tmp/x y.wav");
    pause(200);
    assert_eq!(u.get(f).unwrap()["value"], "/tmp/x y.wav");
    u.key("Backspace");
    assert_eq!(u.get(f).unwrap()["value"], "/tmp/x y.wa");
    u.key("Ctrl+a");
    u.key("Backspace");
    assert_eq!(u.get(f).unwrap()["value"], "");
}

#[test]
fn ear_test_starts_answers_and_stops() {
    let _g = serial();
    let mut u = Ui::start("ear", Some("devices"));
    start_audio(&mut u);
    u.click("button:Devices");
    u.wait_page("devices");
    pause(600);
    u.reveal("text:Ear test");
    u.reveal("text:Start");
    u.click("text:Start");
    u.wait_page("ear");
    u.wait_for("button:Start the test");
    u.click("button:Start the test");
    u.wait_for("has:Band 1 of 8");
    u.shot("band1");
    // the daemon holds the staircase: it answers an answer while the test runs
    u.click("button:About the same");
    u.wait_for("has:Band 2 of 8");
    // keys 1 / 2 / 3 answer too: "louder" and "quieter" stay on the band (the daemon moves the level), "same" goes on
    u.key("3");
    u.key("1");
    pause(500);
    assert!(u.exists("has:Band 2 of 8") && u.exists("button:About the same"), "still on band 2 after 3 and 1");
    u.key("2");
    u.wait_for("has:Band 3 of 8");
    u.click("button:Stop");
    u.wait_gone("button:About the same");
    // the daemon forgot the test: an answer is refused, and no tone is left to answer
    let r = ctl_try("ear_answer", json!({"heard": "same"}));
    assert!(r.is_err(), "the daemon still runs an ear test after Stop: {r:?}");
    // and it can start again
    u.click("button:Start the test");
    u.wait_for("has:Band 1 of 8");
    u.click("button:Stop");
    u.wait_gone("button:About the same");
}

#[test]
fn raise_with_a_token_opens_the_page_the_second_launch_names() {
    let _g = serial();
    let mut u = Ui::start("raise", Some("settings"));
    u.wait_page("settings");
    let second = |page: &str| {
        let st = std::process::Command::new(env!("CARGO_BIN_EXE_freeseries-ui")).args(["--page", page]).env("XDG_ACTIVATION_TOKEN", "fs-test-token").status().expect("second launch");
        assert!(st.success(), "a second launch exits 0 at once");
    };
    second("mic");
    u.wait_page("mic");
    // `compare` with no comparison running changes nothing (React's go("compare") does nothing without compare_state)
    second("compare");
    pause(800);
    assert_eq!(u.page()["page"], "mic");
    // the window is still alive and answers after the activation request
    assert!(u.exists("button:Close"));
}

#[test]
fn first_page_and_state_come_from_the_daemon() {
    let _g = serial();
    let shell = ctl("ui_shell", json!({}));
    let first = shell["firstPage"].as_str().unwrap().to_string();
    assert!(["setup", "mixer", "devices"].contains(&first.as_str()), "{first}");
    assert!(ctl("ui_state_get", json!({})).as_object().is_some_and(|o| !o.is_empty()), "ui_state_get answers the whole of Saved");
    let mut u = Ui::start("firstpage", None);
    u.wait_page(&first);
    // the sidebar's status block is the daemon's line
    let line = shell["status"]["line"].as_str().unwrap().to_string();
    if !line.is_empty() && shell["status"]["state"] != "running" {
        u.wait_for(&line);
    }
}

#[test]
fn selftest_flag_asks_the_daemon_and_opens_no_window() {
    let _g = serial();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_freeseries-ui")).arg("--selftest").output().expect("selftest");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(Ui::windows_left().is_empty());
}

#[test]
fn zz_close_ends_the_process_and_leaves_nothing() {
    let _g = serial();
    let mut u = Ui::start("close", None);
    u.wait_for("button:Close");
    assert_eq!(Ui::windows_left().len(), 1, "one window of this sandbox while it runs");
    u.click("button:Close");
    let code = u.wait_exit(5000);
    assert_eq!(code, Some(0), "the window exits 0 when closed (None: still running)");
    assert!(Ui::windows_left().is_empty(), "a freeseries-ui is left: {:?}", Ui::windows_left());
    // a pure client: the daemon is still there and answers
    assert!(ctl_try("state_get", json!({})).is_ok(), "the daemon went away with the window");
    // and a new window opens fine afterwards
    let mut u2 = Ui::start("close2", None);
    u2.wait_for("button:Settings");
}

/// The populated walk: the engine runs on the fake output (first-run flow through the window), then every page is
/// visited with data in it; the labels the window offers are printed (`-- --nocapture`) and a screenshot of each is kept.
#[test]
fn populated_pages_show_and_answer() {
    let _g = serial();
    let mut u = Ui::start("populated", None);
    start_audio(&mut u);
    for (label, page) in [("Mixer", "mixer"), ("Mic", "mic"), ("Devices", "devices"), ("Settings", "settings"), ("Mixer", "mixer")] {
        u.click(&format!("button:{label}"));
        u.wait_page(page);
        pause(700);
        let labels = u.labels();
        println!("PAGE {page}: {}", labels.join(" | "));
        u.shot(&format!("pop-{page}"));
    }
    // Mixer: Mute reaches the daemon and back
    let before = ctl("state_get", json!({}));
    u.click("button:Mute Everything");
    u.wait("the daemon's state to change after Mute", 5000, |_| ctl("state_get", json!({})) != before);
    u.shot("pop-muted");
    let muted = ctl("state_get", json!({}));
    u.click("button:Mute Everything");
    u.wait("the daemon's state to change again after the second click", 5000, |_| ctl("state_get", json!({})) != muted);
    u.click("button:has:Everything");
    u.wait_page("channel");
    pause(1200);
    println!("PAGE channel: {}", u.labels().join(" | "));
    u.shot("pop-channel");
    // EQ: double-click on the graph adds a band (and the daemon's preset changes), a click selects it, Add band adds one
    let before = ctl("state_get", json!({}));
    u.click_xy(600.0, 250.0);
    u.click_xy(600.0, 250.0);
    u.wait_for("button:Select band 1");
    u.wait("the daemon's state to change after adding a band", 5000, |_| ctl("state_get", json!({})) != before);
    u.shot("pop-band");
    u.click("button:Add band");
    u.wait_for("button:Select band 2");
    u.shot("pop-bands");
}

// ---- the Equalizer page (P1) ----

const GRAPH: &str = "groupbox:Frequency response. Double-click to add a band.";

/// The channel page with `bands` = (kind, fc, gain, q) on "main", flat preamp.
fn eq_page(name: &str, bands: &[(&str, f64, f64, f64)]) -> Ui {
    let mut u = Ui::start(name, None);
    start_audio(&mut u);
    let mut ch = setting("channels");
    let preset = json!({"preampDb": 0, "bands": bands.iter().map(|b| json!({"kind": b.0, "fc": b.1, "gainDb": b.2, "q": b.3})).collect::<Vec<_>>()});
    ch["main"]["preset"] = preset;
    ch["main"]["presetName"] = json!("Flat");
    ctl("settings_patch", json!({"patch": {"channels": ch, "bypass": false, "loud": false}}));
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.click("button:has:Everything");
    u.wait_page("channel");
    u.wait_for(GRAPH);
    pause(500);
    u
}

fn main_bands() -> Vec<serde_json::Value> {
    setting("channels")["main"]["preset"]["bands"].as_array().cloned().unwrap_or_default()
}

/// Window position of a (hz, dB) point of the graph, from the graph's own size (EQ-07).
fn at(u: &mut Ui, hz: f64, db: f64) -> (f32, f32) {
    let g = u.get(GRAPH).expect("graph");
    let (x, y, w, h) = (g["x"].as_f64().unwrap(), g["y"].as_f64().unwrap(), g["w"].as_f64().unwrap(), g["h"].as_f64().unwrap());
    let px = x + 36.0 + (hz / 20.0).ln() / 1000f64.ln() * (w - 50.0);
    let py = y + 14.0 + (0.5 - db.clamp(-18.0, 18.0) / 36.0) * (h - 38.0);
    (px as f32, py as f32)
}

fn near(a: &serde_json::Value, b: f64, tol: f64) -> bool {
    a.as_f64().is_some_and(|a| (a - b).abs() <= tol)
}

const THREE: [(&str, f64, f64, f64); 3] = [("lowShelf", 100.0, 3.0, 0.7), ("peak", 1000.0, -4.0, 1.41), ("peak", 5000.0, 2.0, 2.0)];

#[test]
fn eq_drag_a_band_moves_frequency_and_gain() {
    let _g = serial();
    let mut u = eq_page("eqdrag", &THREE);
    u.shot("before");
    let from = at(&mut u, 1000.0, -4.0);
    let to = at(&mut u, 2000.0, 6.0);
    u.drag_xy(from, to);
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["fc"].as_f64().is_some_and(|f| (f - 2000.0).abs() < 60.0));
    let b = main_bands();
    assert!(near(&b[1]["fc"], 2000.0, 60.0) && near(&b[1]["gainDb"], 6.0, 0.6), "{:?}", b[1]);
    assert!(near(&b[1]["q"], 1.41, 0.001), "Q is kept by a drag");
    assert!(near(&b[0]["fc"], 100.0, 0.001), "other bands untouched");
    u.shot("after");
}

#[test]
fn eq_wheel_over_a_handle_changes_q() {
    let _g = serial();
    let mut u = eq_page("eqwheel", &THREE);
    let (x, y) = at(&mut u, 1000.0, -4.0);
    u.wheel_xy(x, y, 0.0, 20.0);
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["q"].as_f64().is_some_and(|q| q > 1.5));
    assert!(near(&main_bands()[1]["q"], 1.55, 0.011), "{:?}", main_bands()[1]);
    u.wheel_xy(x, y, 0.0, -20.0);
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["q"].as_f64().is_some_and(|q| q < 1.5));
    assert!(near(&main_bands()[1]["q"], 1.41, 0.011));
}

#[test]
fn eq_double_click_adds_and_removes_a_band() {
    let _g = serial();
    let mut u = eq_page("eqdbl", &THREE);
    let (x, y) = at(&mut u, 300.0, 8.0);
    u.dblclick_xy(x, y);
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"].as_array().is_some_and(|a| a.len() == 4));
    let added = main_bands().into_iter().find(|b| near(&b["fc"], 300.0, 15.0)).expect("new band near 300 Hz");
    assert!(near(&added["gainDb"], 8.0, 0.6) && near(&added["q"], 1.41, 0.001) && added["kind"] == "peak", "{added}");
    u.wait_for("button:Remove band 4");
    u.shot("added");
    // double-click on a handle removes it
    let (x, y) = at(&mut u, 1000.0, -4.0);
    u.dblclick_xy(x, y);
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"].as_array().is_some_and(|a| a.len() == 3));
    assert!(!main_bands().iter().any(|b| near(&b["fc"], 1000.0, 1.0)), "band at 1 kHz is gone");
}

#[test]
fn eq_choose_a_preset_link_opens_the_picker() {
    let _g = serial();
    let mut u = eq_page("eqchoose", &[]);
    u.wait_for("text:Choose a preset");
    let before = u.list().len();
    u.click("text:Choose a preset");
    u.wait("preset popover", 5000, |u| u.list().len() > before);
    u.shot("choose");
}

#[test]
fn eq_keyboard_nudges_the_selected_band() {
    let _g = serial();
    let mut u = eq_page("eqkeys", &THREE);
    let (x, y) = at(&mut u, 1000.0, -4.0);
    u.click_xy(x, y); // select and focus
    u.key("Up");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["gainDb"].as_f64().is_some_and(|g| g > -4.0));
    assert!(near(&main_bands()[1]["gainDb"], -3.5, 0.01), "{:?}", main_bands()[1]);
    u.key("Shift+Down");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["gainDb"].as_f64().is_some_and(|g| g < -5.9));
    assert!(near(&main_bands()[1]["gainDb"], -6.0, 0.01));
    u.key("Right");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["fc"].as_f64().is_some_and(|f| f > 1000.0));
    assert!(near(&main_bands()[1]["fc"], 1020.0, 1.0));
    u.key("Left");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["fc"].as_f64().is_some_and(|f| f < 1010.0));
    assert!(near(&main_bands()[1]["fc"], 1000.0, 1.0));
    u.key("Delete");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"].as_array().is_some_and(|a| a.len() == 2));
}

#[test]
fn eq_band_table_takes_typing() {
    let _g = serial();
    let mut u = eq_page("eqtable", &THREE);
    u.wait_for("textinput:Band 2 gain");
    // type "-3,5" (a decimal comma) into the gain of band 2: applies live as -3.5
    u.click("textinput:Band 2 gain");
    u.type_text("-3,5");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["gainDb"].as_f64().is_some_and(|g| (g + 3.5).abs() < 0.01));
    u.key("Enter");
    // letters change nothing
    u.click("textinput:Band 2 frequency");
    u.key("Ctrl+a");
    u.type_text("abc");
    pause(400);
    assert!(near(&main_bands()[1]["fc"], 1000.0, 0.001), "{:?}", main_bands()[1]);
    u.key("Ctrl+a");
    u.type_text("1200");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][1]["fc"].as_f64().is_some_and(|f| (f - 1200.0).abs() < 0.01));
    // Shift+Up steps the Q cell by 0.1 (Shift x10 of 0.01)
    u.click("textinput:Band 3 width (Q)");
    u.key("Shift+Up");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["bands"][2]["q"].as_f64().is_some_and(|q| q > 2.05));
    assert!(near(&main_bands()[2]["q"], 2.1, 0.011), "{:?}", main_bands()[2]);
    u.click("textinput:Preamp");
    u.key("Ctrl+a");
    u.type_text("-2");
    wait_setting("channels", 5000, |c| c["main"]["preset"]["preampDb"].as_f64().is_some_and(|p| (p + 2.0).abs() < 0.01));
    u.shot("typed");
}

#[test]
fn eq_bypass_and_loud_reach_the_daemon() {
    let _g = serial();
    let mut u = eq_page("eqbypass", &THREE);
    u.shot("eq-on");
    u.click("radiobutton:Bypass");
    wait_setting("bypass", 5000, |v| *v == json!(true));
    u.shot("bypassed");
    u.click("radiobutton:EQ on");
    wait_setting("bypass", 5000, |v| *v == json!(false));
    u.click("radiobutton:Loud");
    wait_setting("loud", 5000, |v| *v == json!(true));
    u.shot("loud");
    u.click("radiobutton:Headroom");
    wait_setting("loud", 5000, |v| *v == json!(false));
    // a change made behind the window's back shows too
    ctl("settings_patch", json!({"patch": {"bypass": true}}));
    u.wait("Bypass selected", 5000, |u| u.checked("radiobutton:Bypass"));
    ctl("settings_patch", json!({"patch": {"bypass": false}}));
}

/// (CPU clock ticks, context switches) of every thread of a process.
fn eq_proc_cost(pid: u32) -> (u64, u64) {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let rest = stat.rsplit_once(')').map(|x| x.1.to_string()).unwrap_or_default();
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ticks = f.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    let mut sw = 0;
    for t in std::fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        let s = std::fs::read_to_string(t.path().join("sched")).unwrap_or_default();
        sw += s.lines().find(|l| l.starts_with("nr_switches")).and_then(|l| l.rsplit(':').next()).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    }
    (ticks, sw)
}

fn daemon_pid() -> u32 {
    let out = std::process::Command::new("pgrep").args(["-u", &std::env::var("UID").unwrap_or_else(|_| "1000".into()), "-x", "freeseriesd"]).output().expect("pgrep");
    String::from_utf8_lossy(&out.stdout).lines().filter_map(|l| l.parse().ok()).find(|p| std::fs::read_to_string(format!("/proc/{p}/environ")).is_ok_and(|e| e.contains(&format!("XDG_RUNTIME_DIR={}", std::env::var("XDG_RUNTIME_DIR").unwrap_or_default())))).unwrap_or(0)
}

/// Prints what the EQ page costs the window and the daemon: silence, a tone, a tone while a band is dragged. Opt-in:
/// `tools/linux/slint-uitest.sh eq_cost -- --ignored --nocapture`. The numbers go in docs/linux-port-status.md.
#[test]
#[ignore = "measures for 30 s: tools/linux/slint-uitest.sh eq_cost -- --ignored --nocapture"]
fn eq_cost_silence_tone_drag() {
    let _g = serial();
    let mut u = eq_page("eqcost", &THREE);
    let (win, dmn) = (u.pid(), daemon_pid());
    let secs = 10.0;
    let hz = 100.0; // CLK_TCK
    let measure = |label: &str, run: &mut dyn FnMut()| {
        let (w0, d0, t0) = (eq_proc_cost(win), eq_proc_cost(dmn), std::time::Instant::now());
        run();
        let s = t0.elapsed().as_secs_f64();
        let (w1, d1) = (eq_proc_cost(win), eq_proc_cost(dmn));
        println!(
            "COST {label}: window cpu {:.2} %  {:.0} switches/s | daemon cpu {:.2} %  {:.0} switches/s",
            (w1.0 - w0.0) as f64 / hz / s * 100.0, (w1.1 - w0.1) as f64 / s, (d1.0 - d0.0) as f64 / hz / s * 100.0, (d1.1 - d0.1) as f64 / s
        );
    };
    pause(3000);
    measure("silence", &mut || pause((secs * 1000.0) as u64));
    let tone = std::process::Command::new("sh")
        .args(["-c", "python3 -I -c 'import array,math,sys\nb=array.array(\"f\")\nfor n in range(4800):\n s=0.1*math.sin(math.tau*440*n/48000); b.append(s); b.append(s)\nd=b.tobytes()\nwhile True:\n sys.stdout.buffer.write(d); sys.stdout.buffer.flush()' | pw-cat -p --raw --target freeseries.main --latency 1024 --rate 48000 --channels 2 --format f32 - >/dev/null 2>&1"])
        .spawn();
    let mut tone = tone.expect("tone");
    pause(3000);
    u.shot("tone");
    measure("tone", &mut || pause((secs * 1000.0) as u64));
    let (a, b) = (at(&mut u, 1000.0, -4.0), at(&mut u, 1600.0, 4.0));
    measure("tone + dragging a band", &mut || {
        let t = std::time::Instant::now();
        // a pointer at about 60 moves a second: short drags of 8 px around the band, each one press, move, release
        let mut i = 0u32;
        while t.elapsed().as_secs_f64() < secs {
            let ph = f64::from(i) * 0.15;
            let p = (a.0 + (ph.sin() * 30.0) as f32, a.1 + (ph.cos() * 20.0) as f32);
            u.drag_xy(p, (p.0 + 8.0, p.1));
            pause(10);
            i += 1;
        }
        let _ = b;
    });
    u.shot("dragged");
    let _ = std::process::Command::new("pkill").args(["-P", &tone.id().to_string()]).status();
    let _ = tone.kill();
    let _ = tone.wait();
}

#[test]
fn eq_analyser_runs_only_while_the_graph_is_shown() {
    let _g = serial();
    let mut u = eq_page("eqanalyser", &THREE);
    let on = || ctl("spectrum", json!({"bands": 96})).is_array();
    u.wait("the analyser to start with the graph", 5000, |_| on());
    // leaving the page switches it off (the window unsubscribes; no timer, no polling)
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.wait("the analyser to stop on the Mixer page", 5000, |_| !on());
    u.click("button:has:Everything");
    u.wait_page("channel");
    u.wait("the analyser to come back", 5000, |_| on());
    // minimised: off as well (the window hears it from the compositor)
    u.click("button:Minimize");
    u.wait("the analyser to stop while minimised", 8000, |_| !on());
    // closing the window leaves nothing running in the daemon
    u.click("button:Close");
    assert_eq!(u.wait_exit(5000), Some(0));
    pause(500);
    assert!(!on(), "the daemon kept the analyser on after the window closed");
}
