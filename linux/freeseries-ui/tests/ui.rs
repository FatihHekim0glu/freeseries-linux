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

/// A fake playback client in the sandbox PipeWire (a `pw-cat` of silence) with its own application name.
struct Player(std::process::Child);
impl Player {
    fn start(app: &str) -> Player {
        Player::with(app, "/dev/zero")
    }
    fn with(app: &str, src: &str) -> Player {
        use std::process::{Command, Stdio};
        Player(
            Command::new("pw-cat")
                .args(["--playback", "--raw", "--format", "s16", "--rate", "48000", "--channels", "2", "--latency", "1024", "-P"])
                .arg(format!("{{ application.name=\"{app}\" application.process.binary=\"{app}\" node.name=\"fake-{app}\" }}"))
                .arg("-")
                .stdin(std::fs::File::open(src).unwrap())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("pw-cat"),
        )
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn app_device(name: &str) -> Option<serde_json::Value> {
    ctl("audio_apps", json!({})).as_array()?.iter().find(|a| a["name"] == name).map(|a| a["device"].clone())
}

#[test]
fn mixer_drag_an_app_between_channels_pins_and_restores() {
    let _g = serial();
    let mut u = Ui::start("mixer-drag", None);
    start_audio(&mut u);
    if setting("channels").as_object().is_none_or(|c| !c.contains_key("media")) || ctl("list_outputs", json!({})).to_string().matches("FreeSeries Media").count() == 0 {
        let _ = ctl_try("add_channel_device", json!({}));
    }
    let alpha = Player::start("alpha");
    let _beta = Player::start("beta");
    let t = std::time::Instant::now();
    while (app_device("alpha").is_none() || app_device("beta").is_none()) && t.elapsed() < Duration::from_secs(10) {
        pause(200);
    }
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.wait_for("has:alpha, in");
    u.wait_for("has:beta, in");
    u.shot("mixer-before");
    println!("{:?}", u.labels());
    // drag alpha onto the Media strip
    let a = u.get("has:alpha, in").unwrap();
    let m = u.get("groupbox:Media channel").or_else(|| u.get("has:Media channel")).expect("media strip");
    let (ax, ay) = (a["x"].as_f64().unwrap() as f32 + a["w"].as_f64().unwrap() as f32 / 2.0, a["y"].as_f64().unwrap() as f32 + a["h"].as_f64().unwrap() as f32 / 2.0);
    let (mx, my) = (m["x"].as_f64().unwrap() as f32 + m["w"].as_f64().unwrap() as f32 / 2.0, m["y"].as_f64().unwrap() as f32 + m["h"].as_f64().unwrap() as f32 / 2.0);
    u.drag_xy((ax, ay), (mx, my));
    wait_setting("assignments", 5000, |v| v["alpha"] == json!("media"));
    u.wait("alpha to be pinned in the daemon", 8000, |_| app_device("alpha").is_some_and(|d| d.as_str().is_some_and(|s| s.contains("media") || s.contains("Media"))));
    u.shot("mixer-after-drag");
    assert!(app_device("beta").is_some_and(|d| d.is_null()), "beta untouched");
    // the app leaves and a new stream of it starts: the daemon pins it again with no help from the window
    drop(alpha);
    pause(800);
    let _alpha2 = Player::start("alpha");
    let t = std::time::Instant::now();
    while !app_device("alpha").is_some_and(|d| d.as_str().is_some()) && t.elapsed() < Duration::from_secs(8) {
        pause(200);
    }
    assert!(app_device("alpha").is_some_and(|d| d.as_str().is_some()), "restored pin: {:?}", app_device("alpha"));
    // keyboard: back to main with the arrow
    u.wait_for("has:alpha, in");
    u.click("has:alpha, in");
    u.key("Left");
    wait_setting("assignments", 5000, |v| v.get("alpha").is_none());
}

/// Test notes go to a file in the run directory (stdout of a passing test is captured).
fn note(s: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(work_dir().join("notes.txt")).unwrap();
    writeln!(f, "{s}").unwrap();
}

/// (context switches, cpu ticks) of every thread of the window process.
fn proc_cost(pid: u32) -> (u64, u64) {
    let (mut cs, mut cpu) = (0, 0);
    for t in std::fs::read_dir(format!("/proc/{pid}/task")).unwrap().flatten() {
        let st = std::fs::read_to_string(t.path().join("status")).unwrap_or_default();
        for l in st.lines() {
            if let Some(v) = l.strip_prefix("voluntary_ctxt_switches:").or_else(|| l.strip_prefix("nonvoluntary_ctxt_switches:")) {
                cs += v.trim().parse::<u64>().unwrap_or(0);
            }
        }
        let stat = std::fs::read_to_string(t.path().join("stat")).unwrap_or_default();
        let f: Vec<&str> = stat.rsplit_once(')').map(|x| x.1).unwrap_or("").split_whitespace().collect();
        cpu += f.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    }
    (cs, cpu)
}

#[test]
fn mixer_meters_cost_nothing_when_silent_or_hidden() {
    let _g = serial();
    let mut u = Ui::start("mixer-cost", None);
    start_audio(&mut u);
    let pid = u.pid();
    let measure = |label: &str| -> (u64, u64) {
        pause(1500);
        let a = proc_cost(pid);
        pause(6000);
        let b = proc_cost(pid);
        let d = (b.0 - a.0, b.1 - a.1);
        note(&format!("COST {label}: {} context switches, {} cpu ticks in 6 s", d.0, d.1));
        d
    };
    u.click("button:Mixer");
    u.wait_page("mixer");
    // no app has a stream: the meter timer ends after about a second
    let none = measure("mixer, no streams");
    assert!(none.0 <= 6, "no wakeups without streams: {none:?}");
    // a silent stream: the slow poll (500 ms)
    let silent = Player::start("quiet");
    pause(1500);
    let quiet = measure("mixer, one silent stream (500 ms poll)");
    // loud: 50 ms poll, the meters move
    drop(silent);
    let _loud = Player::with("loud", "/dev/urandom");
    pause(500);
    let main_dev = ctl("list_outputs", json!({})).as_array().unwrap().iter().find(|d| d["name"].as_str().is_some_and(|n| n.starts_with("FreeSeries") && !n.contains("Media") && !n.contains("Chat"))).map(|d| d["id"].clone());
    note(&format!("MAIN {main_dev:?}"));
    let pid = ctl("audio_apps", json!({})).as_array().unwrap().iter().find(|a| a["name"] == "loud").unwrap()["pid"].clone();
    note(&format!("ASSIGN {:?}", ctl_try("assign_app", json!({"pid": pid, "device": main_dev}))));
    pause(1500);
    let loud = measure("mixer, one loud stream (50 ms poll)");
    note(&format!("LEVELS {}", ctl("levels", json!({}))));
    println!("labels {:?}", u.labels().into_iter().filter(|l| l.contains("dB") || l.contains("level")).collect::<Vec<_>>());
    u.shot("mixer-loud");
    // hidden: another page, streams still playing
    u.click("button:Settings");
    u.wait_page("settings");
    let hidden = measure("settings page, loud stream running");
    assert!(hidden.0 <= 6, "a hidden mixer costs nothing: {hidden:?}");
    assert!(loud.0 > quiet.0, "loud polls faster than silent");
}

#[test]
fn mixer_mute_volume_and_the_output_correction_link() {
    let _g = serial();
    let mut u = Ui::start("mixer-mute", None);
    start_audio(&mut u);
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.wait_for("button:has:Mute");
    let muted = |v: &serde_json::Value| v["main"]["muted"] == json!(true);
    u.click("button:has:Mute");
    wait_setting("channels", 5000, muted);
    u.click("button:has:Mute");
    wait_setting("channels", 5000, |v| v["main"]["muted"] == json!(false));
    // a drag on the fader lowers the volume in the daemon
    let f = u.get("slider:has:volume").expect("fader");
    let (x, y, h) = (f["x"].as_f64().unwrap() as f32, f["y"].as_f64().unwrap() as f32, f["h"].as_f64().unwrap() as f32);
    let w = f["w"].as_f64().unwrap() as f32;
    u.drag_xy((x + w / 2.0, y + h * 0.1), (x + w / 2.0, y + h * 0.6));
    wait_setting("channels", 5000, |v| v["main"]["volume"].as_f64().is_some_and(|v| v < 0.9));
    // the output strip's correction thumb opens Devices
    u.click("button:Headphone correction");
    u.wait_page("devices");
}

#[test]
fn mixer_preset_button_opens_the_picker_on_the_channel_page() {
    let _g = serial();
    let mut u = Ui::start("mixer-picker", None);
    start_audio(&mut u);
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.wait_for("button:has:Preset for");
    u.click("button:has:Preset for");
    u.wait_page("channel");
    // the popover lists the built-in presets
    u.wait_for("button:has:Flat");
}

/// Elements of a PopupWindow report positions relative to the popup, and the popup is placed once, when it opens:
/// at the trigger's x then, 6 px under it. `open_popover` clicks the trigger and returns that origin.
fn open_popover(u: &mut Ui) -> (f32, f32) {
    let t = u.get("button:has:Preset ").expect("trigger");
    let f = |k: &str| t[k].as_f64().unwrap() as f32;
    let o = (0.0, 0.0); // the popover is drawn at window level: its elements report window coordinates
    u.click_xy(f("x") + f("w") / 2.0, f("y") + f("h") / 2.0);
    o
}

fn pclick(u: &mut Ui, o: (f32, f32), sel: &str) {
    let e = u.get(sel).unwrap_or_else(|| panic!("no popup element {sel}"));
    let f = |k: &str| e[k].as_f64().unwrap() as f32;
    u.click_xy(o.0 + f("x") + f("w") / 2.0, o.1 + f("y") + f("h") / 2.0);
}

fn open_channel_page(u: &mut Ui) {
    u.wait_for("button:Mixer");
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.click("button:has:Everything");
    u.wait_page("channel");
}

fn preset_name() -> String {
    ctl("ui_shell", json!({}))["channels"][0]["presetName"].as_str().unwrap_or("").to_string()
}

#[test]
fn presets_pick_save_import_and_delete() {
    let _g = serial();
    let mut u = Ui::start("presets", None);
    open_channel_page(&mut u);
    u.wait_for("button:has:Preset ");
    let o = open_popover(&mut u);
    u.wait_for("has:Bass boost");
    u.shot("popover");
    // built-ins come from the daemon, in its order
    for n in ["Flat", "Footsteps", "Bass boost", "Voice clarity"] {
        assert!(u.exists(&format!("listitem:{n}")), "built-in {n} missing");
    }
    // pick: the daemon's settings follow, the popover closes
    pclick(&mut u, o, "listitem:Bass boost");
    wait_setting("channels", 5000, |v| v["main"]["presetName"] == "Bass boost");
    u.wait_gone("listitem:Footsteps");
    // save under a name; the channel takes the name, the library has it
    let o = open_popover(&mut u);
    u.wait_for("textinput:has:Name the current");
    pclick(&mut u, o, "textinput:has:Name the current");
    u.type_text("P2 mine");
    u.key("Enter");
    wait_setting("library", 5000, |v| v.as_array().is_some_and(|a| a.iter().any(|p| p["name"] == "P2 mine")));
    wait_setting("channels", 5000, |v| v["main"]["presetName"] == "P2 mine");
    // a built-in name is refused with a visible notice and no library entry
    u.wait_for("text:P2 mine");
    pclick(&mut u, o, "textinput:has:Name the current");
    u.type_text("Flat");
    u.key("Enter");
    u.wait_for("has:built-in names are taken");
    // no portal here: a typed full path imports a preset file (PK-08); the channel takes the file's name
    let dir = std::env::temp_dir().join(format!("p2-preset-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("P2 imported.txt");
    std::fs::write(&file, "Preamp: -3 dB\nFilter 1: ON PK Fc 100 Hz Gain 3 dB Q 1.0\n").unwrap();
    // PK-08: the path row is hidden until "Import file" finds no portal
    assert!(!u.exists("textinput:has:Full path"), "the path row shows before any portal failure");
    pclick(&mut u, o, "button:Import file");
    u.wait_for("textinput:has:Full path");
    pclick(&mut u, o, "textinput:has:Full path");
    u.type_text(&file.to_string_lossy());
    u.key("Enter");
    wait_setting("channels", 5000, |v| v["main"]["presetName"] == "P2 imported");
    std::fs::remove_dir_all(&dir).ok();
    let o = open_popover(&mut u);
    u.wait_for("button:Delete P2 mine");
    // delete from "Yours"
    u.shot("before-delete");
    pclick(&mut u, o, "button:Delete P2 mine");
    wait_setting("library", 5000, |v| v.as_array().is_none_or(|a| a.iter().all(|p| p["name"] != "P2 mine")));
    // Escape closes the popover
    u.key("Escape");
    u.wait_gone("listitem:Footsteps");
    ctl("preset_use", json!({"channel": "main", "name": "Flat"}));
}

#[test]
fn presets_device_rule_and_blind_compare_start() {
    let _g = serial();
    let mut u = Ui::start("presets2", None);
    start_audio(&mut u);
    open_channel_page(&mut u);
    ctl("preset_use", json!({"channel": "main", "name": "Footsteps"}));
    u.wait_for("button:has:Preset Footsteps");
    let o = open_popover(&mut u);
    // the per-device rule: a switch "Load Footsteps whenever <device> plays"
    u.wait_for("switch:has:Load Footsteps whenever");
    let sw = "switch:has:Load Footsteps whenever";
    assert!(!u.checked(sw));
    u.shot("rule-before");
    pclick(&mut u, o, sw);
    pause(500);
    let rule_on = |v: &serde_json::Value| v.as_array().is_some_and(|a| a.iter().any(|o| o["presets"]["main"] == "Footsteps"));
    wait_setting("outputs", 5000, rule_on);
    u.wait("the switch to be on", 3000, |u| u.checked(sw));
    u.shot("rule-on");
    pclick(&mut u, o, sw);
    wait_setting("outputs", 5000, |v| !rule_on(v));
    u.wait("the switch to be off", 3000, |u| !u.checked(sw));
    // (the "(edited)" rule that disables the switch is covered by the daemon unit test in ui_presets.rs)
    // blind compare from the picker: Start sends both names, the daemon begins a test, the window shows it
    pclick(&mut u, o, "button:Start");
    u.wait_for("button:Reveal");
    let c = ctl("compare_state", json!({}));
    println!("{c}");
    assert!(c.to_string().contains("Footsteps"), "no comparison in the daemon: {c}");
    u.shot("compare");
    ctl("finish_comparison", json!({"keep": null}));
    ctl("preset_use", json!({"channel": "main", "name": "Flat"}));
}
