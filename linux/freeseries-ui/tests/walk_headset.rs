//! PARITY walk (rows HS-01..HS-19): the Headset page ("Plugins") with real input against the simulated headset
//! (tools/linux/hsproxy.py between the window and the sandbox daemon; there is no headset in the sandbox).
//! Run: UITEST_TEST=walk_headset tools/linux/slint-uitest.sh. Rows without a test here are listed in docs/linux-slint-parity.md.
mod common;
use common::*;
use serde_json::{Value, json};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const MODEL: &str = "SteelSeries Arctis Nova Pro Wireless";

struct Rig {
    ctl: std::path::PathBuf,
    log: std::path::PathBuf,
    proxy: Child,
}
impl Rig {
    fn start() -> Rig {
        let w = work_dir();
        let (ctl, log, sock) = (w.join("hs-ctl.json"), w.join("hs-proxy.log"), w.join("hs-walk.sock"));
        let _ = std::fs::remove_file(&sock);
        std::fs::write(&ctl, r#"{"state":null,"access":"absent","features":null,"asm":null}"#).unwrap();
        std::fs::write(&log, "").unwrap();
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tools/linux/hsproxy.py");
        let proxy = Command::new("python3").args(["-I", script]).arg(&ctl).arg(&log).arg(&sock).stdin(Stdio::null()).spawn().expect("hsproxy");
        for _ in 0..100 {
            if sock.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // the window (a child of the test) connects to the proxy instead of the daemon
        unsafe { std::env::set_var("FREESERIES_SOCK", &sock) };
        Rig { ctl, log, proxy }
    }
    fn set(&self, v: Value) {
        let tmp = self.ctl.with_extension("tmp");
        std::fs::write(&tmp, v.to_string()).unwrap();
        std::fs::rename(&tmp, &self.ctl).unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }
    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }
    fn count(&self, needle: &str) -> usize {
        self.log().lines().filter(|l| l.contains(needle)).count()
    }
}
impl Drop for Rig {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("FREESERIES_SOCK") };
        let _ = self.proxy.kill();
        let _ = self.proxy.wait();
    }
}

fn features() -> Value {
    json!({"model": MODEL, "dial": true, "display": [128, 64], "settings": [
        {"key": "sidetone", "label": "Sidetone (hear your own voice)", "min": 0, "max": 3, "names": ["Off", "Low", "Medium", "High"]},
        {"key": "anc", "label": "Noise cancelling", "min": 0, "max": 2, "names": ["Off", "Transparent", "On"]}]})
}
fn state(online: bool, battery: Value, muted: bool) -> Value {
    json!({"model": MODEL, "online": online, "battery": battery, "micMuted": muted, "volume": 0.6, "dial": [0.9, 0.8], "activity": 0})
}
fn world(state: Value, access: &str, feats: Value, asm: Value) -> Value {
    json!({"state": state, "access": access, "features": feats, "asm": asm})
}

#[test]
fn headset_access_notices_and_list() {
    let _g = serial();
    let rig = Rig::start();
    let mut u = Ui::start("walk-hs-list", Some("headset"));
    u.wait_page("plugins");
    // HS-01 title; HS-06/07 absent: no notice, the empty hint
    u.wait_for("has:Nothing FreeSeries has a plugin for is plugged in right now.");
    assert!(u.exists("text:Plugins"), "HS-01 title; labels {:?}", u.labels());
    assert!(!u.exists("has:udev rule") && !u.exists("has:Arctis Sound Manager holds"));
    // HS-02 / HS-03 notices (no hint under a notice's access)
    rig.set(world(Value::Null, "noPermission", Value::Null, Value::Null));
    u.wait_for("has:the udev rule that grants access is missing. Reinstall the freeseries package, then unplug and plug the headset in again.");
    assert!(!u.exists("has:Nothing FreeSeries has a plugin"), "HS-07: not while a notice shows");
    rig.set(world(Value::Null, "monitor", Value::Null, Value::Null));
    u.wait_for("has:This development build only listens to the headset; the installed FreeSeries drives it.");
    rig.set(world(Value::Null, "owner", Value::Null, Value::Null));
    u.wait_for("has:Nothing FreeSeries has a plugin");
    // HS-08 / HS-09 list and the four status strings
    for (st, want) in [
        (state(true, json!(0.72), false), "Connected, battery 72%"),
        (state(true, json!(0.05), false), "Connected, battery 5%"),
        (state(true, json!(0.72), true), "Connected, battery 72%, mic muted"),
        (state(false, Value::Null, false), "Headset switched off"),
    ] {
        rig.set(world(st, "owner", features(), Value::Null));
        u.wait_for(&format!("text:{want}"));
        u.wait_for(&format!("button:{MODEL}"));
    }
    assert!(u.exists("has:Extras for the hardware you have plugged in. A plugin appears by itself when its device does."));
    assert!(u.exists("has:Each plugin is a small table describing a device"));
    u.shot("list");
    // HS-19 each read once on this connection
    assert_eq!(rig.count("cmd headset_state"), 1, "headset_state once; log:\n{}", rig.log());
    assert_eq!(rig.count("cmd headset_access"), 1);
    assert!(rig.count("cmd headset_features") <= 2, "features once per model, log:\n{}", rig.log());

    // HS-10 detail, "All plugins", survives an unplug and reopens with the same model
    rig.set(world(state(true, json!(0.72), false), "owner", features(), Value::Null));
    u.click(&format!("button:{MODEL}"));
    u.wait_for("text:Controls");
    assert!(u.exists("button:All plugins") || u.exists("has:All plugins"));
    rig.set(world(Value::Null, "owner", Value::Null, Value::Null));
    u.wait_for("has:Nothing FreeSeries has a plugin");
    rig.set(world(state(true, json!(0.72), false), "owner", features(), Value::Null));
    u.wait_for("text:Controls");
    u.click("has:All plugins");
    u.wait_for(&format!("button:{MODEL}"));
}

#[test]
fn headset_asm_takeover_and_give_back() {
    let _g = serial();
    let rig = Rig::start();
    let mut u = Ui::start("walk-hs-asm", Some("headset"));
    u.wait_page("plugins");
    // HS-04 readOnly notice + Take over: busy text, the command, the notice goes when the daemon says owner
    rig.set(world(state(true, json!(0.72), false), "readOnly", features(), json!({"takenOver": false, "delay": 1.0, "err": null})));
    u.wait_for("has:Arctis Sound Manager holds the headset, so FreeSeries can only watch it: no dial, display or settings from here.");
    u.shot("readonly");
    u.click("button:Take over");
    u.wait_for("button:Taking over…");
    u.click("button:Taking over…");   // busy: a second click must not send a second command
    u.wait_gone("has:Arctis Sound Manager holds");
    assert_eq!(rig.count("cmd asm_takeover"), 1, "the busy button is disabled; log:\n{}", rig.log());
    // HS-05 Give back
    u.wait_for("has:Arctis Sound Manager is stopped by FreeSeries.");
    u.click("button:Give back");
    u.wait_for("has:Arctis Sound Manager holds the headset");
    assert!(rig.count("cmd asm_giveback") >= 1);
    // a refused Take over shows the daemon's text under the button
    rig.set(world(state(true, json!(0.72), false), "readOnly", features(), json!({"takenOver": false, "delay": 0.2, "err": "another asm_takeover or asm_giveback is still running"})));
    u.wait_for("button:Take over");
    u.click("button:Take over");
    u.wait_for("has:another asm_takeover or asm_giveback is still running");
    assert!(u.exists("button:Take over"), "the button is back after the refusal");
}

/// Opens the select showing `current` (n-th of that text) and clicks its option number `idx` in the popup
/// (popup: 4 px below the select, 4 px padding, items 30 px high with 1 px between).
fn pick(u: &mut Ui, current: &str, nth: usize, idx: usize) {
    let sel = format!("combobox:{current}#{nth}");
    u.click(&sel);
    pause(300);
    let g = u.get(&sel).unwrap();
    let (x, y, h) = (g["x"].as_f64().unwrap() as f32, g["y"].as_f64().unwrap() as f32, g["h"].as_f64().unwrap() as f32);
    u.click_xy(x + 30.0, y + h + 4.0 + 4.0 + idx as f32 * 31.0 + 15.0);
}
fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

#[test]
fn headset_detail_controls() {
    let _g = serial();
    let rig = Rig::start();
    let mut u = Ui::start("walk-hs-detail", Some("headset"));
    u.wait_page("plugins");
    rig.set(world(state(true, json!(0.72), false), "owner", features(), Value::Null));
    u.wait_for(&format!("button:{MODEL}"));
    u.click(&format!("button:{MODEL}"));
    u.wait_for("text:Controls");
    u.shot("detail");
    // HS-11 switches: the dial reaches the daemon, the display row follows
    assert!(u.checked("switch:ChatMix dial"));
    u.click("switch:ChatMix dial");
    wait_setting("dial", 5000, |v| v == &json!(false));
    // with the dial off the display row is disabled: a click changes nothing
    u.click("switch:Show the balance on the display");
    std::thread::sleep(Duration::from_millis(700));
    assert_ne!(setting("display"), json!(false), "HS-11: the display switch is disabled while the dial is off");
    u.click("switch:ChatMix dial");
    wait_setting("dial", 5000, |v| v == &json!(true));
    u.click("switch:Show the balance on the display");
    wait_setting("display", 5000, |v| v == &json!(false));
    u.click("switch:Show the balance on the display");
    wait_setting("display", 5000, |v| v == &json!(true));
    // HS-13 hint
    assert!(u.exists("has:The dial needs a second channel (Mixer, Add a media channel). SteelSeries GG wants the dial for itself, so close it if the dial doesn't respond."));
    // HS-12 selects: stored and sent in one call, the new value is what the select shows (ANC "Transparent")
    assert!(u.exists("text:Sidetone (hear your own voice)") && u.exists("text:Noise cancelling"));
    pick(&mut u, "As it is", 1, 2);
    u.wait("headset_setting anc 1 sent", 4000, |_| rig.log().contains(r#"cmd headset_setting {"key": "anc", "value": 1}"#));
    u.wait_for("combobox:Transparent");
    assert!(!u.exists("combobox:Off"), "the ANC select shows Transparent, not Off");
    assert_eq!(rig.count("cmd headset_setting"), 1, "one call per pick");
    pick(&mut u, "As it is", 0, 3);
    u.wait("headset_setting sidetone 2 sent", 4000, |_| rig.log().contains(r#"cmd headset_setting {"key": "sidetone", "value": 2}"#));
    u.wait_for("combobox:Medium");
    u.shot("selects");
    // HS-14 display radios: texts, pick, row height 51 as in React
    assert!(u.exists("has:The headset's own screen") && u.exists("has:FreeSeries screen") && u.exists("text:Dark"));
    u.reveal("radiobutton:FreeSeries screen");
    let h = u.get("radiobutton:FreeSeries screen").unwrap()["h"].as_f64().unwrap();
    assert!((h - 51.0).abs() < 0.6, "display radio rows are 51 px high in React, got {h}");
    assert!(u.checked("radiobutton:The headset's own screen"));
    u.click("radiobutton:FreeSeries screen");
    wait_setting("screen", 5000, |v| v["mode"] == json!("ours"));
    u.wait("the radio follows", 4000, |u| u.checked("radiobutton:FreeSeries screen") && !u.checked("radiobutton:The headset's own screen"));
    u.click("radiobutton:Dark");
    wait_setting("screen", 5000, |v| v["mode"] == json!("off"));
    u.click("radiobutton:FreeSeries screen");
    wait_setting("screen", 5000, |v| v["mode"] == json!("ours"));
    // HS-15 burn-in: the switch and the idle select
    u.reveal("switch:Move the screen by a pixel");
    u.click("switch:Move the screen by a pixel");
    wait_setting("screen", 5000, |v| v["shift"] == json!(false));
    u.click("switch:Move the screen by a pixel");
    wait_setting("screen", 5000, |v| v["shift"] == json!(true));
    u.reveal("combobox:After 5 min");
    for _ in 0..6 {
        u.wheel("switch:Move the screen by a pixel", 0.0, -200.0);   // as far down as the page goes: the popup needs room below
    }
    pick(&mut u, "After 5 min", 0, 3);
    // the popup of a select near the window's bottom edge is moved up by Slint, so which option the click hit is not
    // predictable here: the pick must reach the daemon and the select must show what the daemon now holds
    let v = wait_setting("screen", 5000, |v| v["idleMinutes"] != json!(5));
    let label = match v["idleMinutes"].as_i64().unwrap() { 0 => "Never".to_string(), m => format!("After {m} min") };
    u.wait_for(&format!("combobox:{label}"));
    // HS-16 paragraph
    u.reveal("has:An OLED keeps a ghost of whatever sits still on it for months.");
    u.shot("display");
}
