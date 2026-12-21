#![cfg(feature = "uitest")]
//! Parity walk of the Presets popover (docs/linux-slint-parity.md "Presets, Mixer").
//! Run: UITEST_TEST=walk_presets tools/linux/slint-uitest.sh
mod common;
use common::*;
use serde_json::json;
fn pause(ms: u64) { std::thread::sleep(std::time::Duration::from_millis(ms)); }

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


fn open_channel_page(u: &mut Ui) {
    u.wait_for("button:Mixer");
    u.click("button:Mixer");
    u.wait_page("mixer");
    u.click("button:has:Everything");
    u.wait_page("channel");
}

fn trigger_centre(u: &mut Ui) -> (f32, f32) {
    let t = u.get("button:has:Preset ").expect("trigger");
    let f = |k: &str| t[k].as_f64().unwrap() as f32;
    (f("x") + f("w") / 2.0, f("y") + f("h") / 2.0)
}

fn origin(u: &mut Ui) -> (f32, f32) {
    let _ = u;
    (0.0, 0.0) // the popover is drawn at window level: its elements report window coordinates
}

fn pclick(u: &mut Ui, o: (f32, f32), sel: &str) {
    let e = u.get(sel).unwrap_or_else(|| panic!("no popup element {sel}"));
    let f = |k: &str| e[k].as_f64().unwrap() as f32;
    u.click_xy(o.0 + f("x") + f("w") / 2.0, o.1 + f("y") + f("h") / 2.0);
}

fn expanded(u: &mut Ui) -> bool {
    u.get("button:has:Preset ").map(|t| t["expanded"].as_bool().unwrap_or(false)).unwrap_or(false)
}

/// PK-01/02: the trigger toggles, a press outside closes without activating what is underneath, the expanded state
/// follows; PK-08 area: no "Export file" (React has Copy as text only) and no path row while a portal may exist.
#[test]
fn pk_popover_toggles_closes_outside_and_has_import_and_copy_only() {
    let _g = serial();
    let mut u = Ui::start("wp-toggle", None);
    start_audio(&mut u);
    open_channel_page(&mut u);
    u.wait_for("button:has:Preset ");
    assert!(!expanded(&mut u));
    let c = trigger_centre(&mut u);
    u.click_xy(c.0, c.1);
    u.wait_for("listitem:Footsteps");
    assert!(expanded(&mut u), "trigger not expanded while open");
    assert!(u.exists("button:Import file") && u.exists("button:Copy as text"), "PK-08/10 buttons");
    assert!(!u.exists("button:Export file"), "no Export file button (not in React or PARITY)");
    assert!(!u.exists("textinput:has:Full path"), "path row before any portal failure");
    u.shot("pk-open");
    // the trigger again closes it
    u.click_xy(c.0, c.1);
    u.wait_gone("listitem:Footsteps");
    pause(200);
    assert!(!expanded(&mut u), "trigger still expanded after the toggle");
    // a press outside closes it and does not reach the page underneath
    u.click_xy(c.0, c.1);
    u.wait_for("listitem:Footsteps");
    let page = u.page();
    u.click("button:Mixer");
    u.wait_gone("listitem:Footsteps");
    pause(200);
    assert!(!expanded(&mut u), "trigger still expanded after a press outside");
    assert_eq!(u.page(), page, "the press outside activated what is underneath");
    u.click_xy(c.0, c.1);
    u.wait_for("listitem:Footsteps");
    u.key("Escape");
    u.wait_gone("listitem:Footsteps");
    assert!(!expanded(&mut u));
}

/// PK-10: Copy as text puts the daemon's text on the clipboard (pasted back into the name field with Ctrl+V).
#[test]
fn pk_copy_as_text_reaches_the_clipboard() {
    let _g = serial();
    let mut u = Ui::start("wp-copy", None);
    start_audio(&mut u);
    open_channel_page(&mut u);
    ctl("preset_use", json!({"channel": "main", "name": "Bass boost"}));
    u.wait_for("button:has:Preset Bass boost");
    let o = origin(&mut u);
    let c = trigger_centre(&mut u);
    u.click_xy(c.0, c.1);
    u.wait_for("button:Copy as text");
    pclick(&mut u, o, "button:Copy as text");
    u.wait_for("button:Copied");
    pclick(&mut u, o, "textinput:has:Name the current");
    u.key("Ctrl+v");
    let v = u.get("textinput:has:Name the current").map(|e| e["value"].as_str().unwrap_or("").to_string()).unwrap_or_default();
    println!("pasted: {v:?}");
    u.shot("pk-copied");
    assert!(v.contains("Preamp:") || v.contains("Filter 1: ON"), "clipboard text did not arrive: {v:?}");
    u.key("Escape");
    ctl("preset_use", json!({"channel": "main", "name": "Flat"}));
}
