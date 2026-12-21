//! Parity walk of the Shell (docs/linux-slint-parity.md, "Shell, Settings, Log, Switch"): one test per group of rows of
//! PARITY.md, real input through the window's own event queue, the daemon's state read back through `freeseriesd ctl`.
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

const NAV: [(&str, &str); 4] = [("Mixer", "mixer"), ("Mic", "mic"), ("Devices", "devices"), ("Settings", "settings")];

/// NAV-01,05,06,07,09,11,12 CH-08: the nav list, every item opens its view and the toolbar says so.
#[test]
fn nav_items_open_their_views_and_the_toolbar_titles_them() {
    let _g = serial();
    let mut u = Ui::start("w-nav", None);
    u.wait_for("button:Settings");
    let labels = u.labels();
    println!("shell labels: {}", labels.join(" | "));
    for no in ["Setup", "Log", "Ear test", "Presets"] {
        assert!(!labels.iter().any(|l| l == no), "NAV-12: no nav item '{no}'");
    }
    // NAV-06: one channel -> "Everything"
    let shell = ctl("ui_shell", json!({}));
    let chs = shell["channels"].as_array().unwrap().clone();
    println!("channels {chs:?}");
    if chs.len() == 1 {
        assert!(u.exists("button:Everything"), "NAV-06: the only channel is called Everything");
    }
    // NAV-10: Plugins only when the daemon says so
    assert_eq!(u.exists("button:Plugins"), shell["hasPlugins"] == json!(true), "NAV-10");
    // NAV-07: Mic is always listed, with the daemon's detail
    assert!(u.exists("button:Mic"));
    for (label, page) in NAV {
        u.click(&format!("button:{label}"));
        u.wait_page(page);
        assert!(u.exists(&format!("text:{label}")), "CH-08: toolbar title {label}");
    }
    // channel view: toolbar title = channel label (CH-08), NAV channel current
    if let Some(first) = chs.first().and_then(|c| c["label"].as_str()) {
        u.click(&format!("button:{first}"));
        u.wait_page("channel");
        assert!(u.exists(&format!("text:{first}")));
    } else {
        println!("no channels yet (fresh daemon): CH-05 shows the one main pill, no nav item");
    }
    // the window offers the three window buttons, Close with its fixed wording (CH-09/10)
    assert!(u.exists("button:Minimize") && u.exists("button:Maximize") && u.exists("button:Close"));
}

/// CH-10 TT-01: hover shows the exact Close tooltip; the status line has one too (TT-01); leaving hides it.
#[test]
fn tooltips_show_on_hover() {
    let _g = serial();
    let mut u = Ui::start("w-tt", Some("mixer"));
    u.wait_for("button:Close");
    assert!(!u.exists("text:Close. Audio keeps running."));
    u.hover("button:Close");
    u.wait_for("text:Close. Audio keeps running.");
    u.hover("button:Settings");
    u.wait_gone("text:Close. Audio keeps running.");
    // status block: the line is its own tooltip
    let st = ctl("ui_shell", json!({}))["status"].clone();
    let (head, line) = (st["head"].as_str().unwrap().to_string(), st["line"].as_str().unwrap_or("").to_string());
    if !line.is_empty() {
        u.wait("only the status block's own line before the hover", 3000, |u| u.list().iter().filter(|e| e["label"] == line.as_str()).count() == 1);
        u.hover(&format!("button:has:{head}"));
        u.wait("the status tooltip", 3000, |u| u.list().iter().filter(|e| e["label"] == line.as_str()).count() >= 2);
        u.hover("button:Settings");
        u.wait("the status tooltip to go", 3000, |u| u.list().iter().filter(|e| e["label"] == line.as_str()).count() == 1);
    }
}

/// KB-01 NAV-22: Tab walks the sidebar in visual order, Enter and Space activate a focused nav button.
#[test]
fn keyboard_reaches_and_activates_nav_buttons() {
    let _g = serial();
    let mut u = Ui::start("w-kb", Some("settings"));
    u.wait_page("settings");
    u.wait_for("button:Mixer");
    u.tab_to("button:Mixer", 3);
    u.key("Enter");
    u.wait_page("mixer");
    // the first Tab target is the first nav item; the next one is the next item
    u.key("Tab");
    u.key("Space");
    u.wait("the second nav item to open", 3000, |u| u.page()["page"] != "mixer");
    u.shot("kb-nav");
}

/// Maximize toggles (window size command), Minimize is accepted; the window keeps answering.
#[test]
fn window_buttons_work() {
    let _g = serial();
    let mut u = Ui::start("w-win", None);
    u.wait_for("button:Maximize");
    // TK-06: the window opens at 1040x700
    u.wait("the window at 1040x700", 5000, |u| u.json("size")["w"] == 1040 && u.json("size")["h"] == 700);
    u.click("button:Maximize");
    u.wait("maximized (bigger than 1040 wide)", 5000, |u| u.json("size")["w"].as_f64().unwrap() > 1040.0);
    u.shot("maximized");
    u.click("button:Maximize");
    u.wait("restored to 1040x700", 5000, |u| u.json("size")["w"] == 1040 && u.json("size")["h"] == 700);
    assert!(u.exists("button:Close"));
}

/// ST-01..04: the status block shows the daemon's head and line; the click opens Devices. Running: the engine starts
/// from the first-run flow (devices page) and the sidebar says "Playing on".
#[test]
fn status_block_follows_the_daemon_and_opens_devices() {
    let _g = serial();
    let mut u = Ui::start("w-status", Some("mixer"));
    u.wait_for("button:Mixer");
    let st = ctl("ui_shell", json!({}))["status"].clone();
    let head = st["head"].as_str().unwrap().to_string();
    u.wait_for(&format!("button:has:{head}"));
    u.click(&format!("button:has:{head}"));
    u.wait_page("devices");
    // the daemon pushes a status event and the sidebar follows: start the engine through ctl
    println!("status {st}");
    // ST-02,03,04 NAV-06: the engine runs on the fake output; the sidebar says so with the short name; "Everything" appears
    start_audio(&mut u);
    u.wait_for("button:has:Playing on");
    let st = ctl("ui_shell", json!({}))["status"].clone();
    assert_eq!(st["head"], "Playing on");
    let line = st["line"].as_str().unwrap().to_string();
    assert!(!line.contains('(') && !line.is_empty(), "ST-04 short name: {line}");
    u.wait_for(&format!("text:{line}"));
    u.wait("a channel in the sidebar", 5000, |u| u.exists("button:Everything"));
    u.shot("status-running");
    // the daemon stops the engine behind the window's back: the sidebar follows through the `status` event (ST-02)
    ctl("settings_patch", json!({"patch": {"running": false}}));
    u.wait_for("button:has:Stopped");
    ctl("settings_patch", json!({"patch": {"running": true}}));
    u.wait_for("button:has:Playing on");
    // ST-01 from any page: the status block opens Devices
    u.click("button:Settings");
    u.wait_page("settings");
    u.click("button:has:Playing on");
    u.wait_page("devices");
}

/// PX-16 PX-25: launch pages. `--page ear` lands on the ear view; no page = the daemon's rule.
#[test]
fn launch_pages() {
    let _g = serial();
    let mut u = Ui::start("w-ear", Some("ear"));
    u.wait_page("ear");
    drop(u);
    let first = ctl("ui_shell", json!({}))["firstPage"].as_str().unwrap().to_string();
    let mut u = Ui::start("w-first", None);
    u.wait_page(&first);
    drop(u);
    // an unknown page name is stored and ignored (PX-02)
    let mut u = Ui::start("w-unk", Some("nonsense"));
    u.wait_for("button:Settings");
    u.wait_page(&first);
}

/// ST-07 NAV-10 and friends need a mic error or a headset: shown when the daemon says so (ui_shell fields), never faked.
#[test]
fn mic_alert_only_when_the_daemon_says_so() {
    let _g = serial();
    let mut u = Ui::start("w-mic", None);
    u.wait_for("button:Mic");
    let alert = ctl("ui_shell", json!({}))["micAlert"].as_str().unwrap_or("").to_string();
    assert_eq!(u.exists("button:has:Mic off"), !alert.is_empty(), "ST-07: alert block iff micAlert ({alert})");
    if !alert.is_empty() {
        u.click("button:has:Mic off");
        u.wait_page("mic");
    }
}

/// MSG-02: no dialog roles in the tree on the normal pages (the preset popover is the only overlay).
#[test]
fn no_dialogs_or_toasts() {
    let _g = serial();
    let mut u = Ui::start("w-msg", None);
    u.wait_for("button:Settings");
    for (label, page) in NAV {
        u.click(&format!("button:{label}"));
        u.wait_page(page);
        let l = u.list();
        assert!(!l.iter().any(|e| e["role"].as_str().is_some_and(|r| r.to_ascii_lowercase().contains("dialog"))), "dialog on {page}");
    }
}

/// AX-01: the shell's controls are all found by label (nav, window buttons, status).
#[test]
fn shell_controls_have_accessible_labels() {
    let _g = serial();
    let mut u = Ui::start("w-ax", None);
    u.wait_for("button:Settings");
    for l in ["button:Mixer", "button:Mic", "button:Devices", "button:Settings", "button:Minimize", "button:Maximize", "button:Close"] {
        assert!(u.exists(l), "AX-01: {l}");
    }
}

/// TB-02,03,07 and the toolbar of the channel page: Compare (EQ on / Bypass) and Level (Headroom / Loud) segments write
/// `bypass` and `loud` (the daemon applies them), the picker trigger shows, a change from outside flips the segment.
#[test]
fn toolbar_compare_and_level_segments() {
    let _g = serial();
    let mut u = Ui::start("w-tb", None);
    start_audio(&mut u);
    u.wait("a channel in the sidebar", 5000, |u| u.exists("button:Everything"));
    u.click("button:Everything");
    u.wait_page("channel");
    u.wait_for("radiobutton:Bypass");
    println!("channel labels: {}", u.labels().join(" | "));
    let bypass0 = setting("bypass") == json!(true);
    assert_eq!(u.checked("radiobutton:Bypass"), bypass0, "TB-02: segment shows the daemon's state");
    u.click(if bypass0 { "radiobutton:EQ on" } else { "radiobutton:Bypass" });
    wait_setting("bypass", 5000, |v| *v == json!(!bypass0));
    u.wait("segment follows", 3000, |u| u.checked("radiobutton:Bypass") == !bypass0);
    // a change behind the window's back (hotkey, tray, agent) flips the segment (EQ-04)
    ctl("settings_patch", json!({"patch": {"bypass": bypass0}}));
    u.wait("segment follows the daemon", 5000, |u| u.checked("radiobutton:Bypass") == bypass0);
    let loud0 = setting("loud") == json!(true);
    u.click(if loud0 { "radiobutton:Headroom" } else { "radiobutton:Loud" });
    wait_setting("loud", 5000, |v| *v == json!(!loud0));
    u.click(if loud0 { "radiobutton:Loud" } else { "radiobutton:Headroom" });
    wait_setting("loud", 5000, |v| *v == json!(loud0));
    // TB-01: the preset picker trigger is in the toolbar on the channel page
    assert!(u.labels().iter().any(|l| l.to_ascii_lowercase().contains("preset")), "TB-01 picker trigger");
    // the Mic page has its own toolbar switch (TB-05) with the fixed wording
    u.click("button:Mic");
    u.wait_page("mic");
    u.wait("Mic toolbar switch", 5000, |u| u.labels().iter().any(|l| l == "Mic off" || l.starts_with("Live in FreeSeries Mic") || l == "Mic failed"));
    println!("mic labels: {}", u.labels().join(" | "));
}
