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
