//! Parity walk of Devices + Setup (docs/linux-slint-parity.md). Run: UITEST_TEST=walk_devices tools/linux/slint-uitest.sh
mod common;
use common::*;
use serde_json::json;
use std::time::Duration;
fn pause(ms: u64) { std::thread::sleep(Duration::from_millis(ms)); }

#[test]
fn su_setup_steps() {
    let _g = serial();
    let mut u = Ui::start("wd-setup", Some("setup"));
    u.wait_page("setup");
    u.wait_for("button:Create");
    assert!(u.exists("text:Make it your default output") && u.exists("text:Choose what you listen on"));
    u.click("button:Create");
    u.wait_for("text:Installed as FreeSeries");
    u.click("button:Open Devices");
    u.wait_page("devices");
}

#[test]
fn dv_outputs_add_order_play_remove() {
    let _g = serial();
    let mut u = Ui::start("wd-dev", Some("devices"));
    u.wait_page("devices");
    u.wait_for("text:Your system output");
    assert!(u.exists("text:Add the headphones and speakers you use."), "DV-13 empty hint");
    u.click("text:Add#0");
    wait_setting("outputs", 5000, |v| v.as_array().is_some_and(|a| a.len() == 1));
    u.wait_for("text:Add");
    u.click("text:Add#0");
    wait_setting("outputs", 5000, |v| v.as_array().is_some_and(|a| a.len() == 2));
    pause(500);
    assert!(u.exists("text:Switch outputs automatically"), "DV-15 shown with two outputs");
    let ids = |v: serde_json::Value| v.as_array().unwrap().iter().map(|o| o["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let first = ids(setting("outputs"));
    // DV-11: Down on row 1 swaps
    let n1 = setting("outputs")[0]["name"].as_str().unwrap().to_string();
    u.click(&format!("button:Move {n1} down"));
    wait_setting("outputs", 5000, |v| ids(v.clone()) != first);
    // DV-08: Play here sets chosen
    u.wait_for("text:Play here");
    u.click("text:Play here#0");
    wait_setting("chosen", 5000, |v| !v.is_null());
    u.wait_for("text:Unpin");
    u.click("text:Unpin");
    wait_setting("chosen", 5000, |v| v.is_null());
    // DV-15: auto switch toggle
    let was = setting("autoSwitch");
    u.click("switch:Switch outputs automatically");
    wait_setting("autoSwitch", 5000, |v| v != &was);
    // DV-12: remove
    let n = setting("outputs")[0]["name"].as_str().unwrap().to_string();
    u.click(&format!("button:Remove {n}"));
    wait_setting("outputs", 5000, |v| v.as_array().is_some_and(|a| a.len() == 1));
    u.shot("devices-final");
    let _ = json!(null);
}
