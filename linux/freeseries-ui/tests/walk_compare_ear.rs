//! PARITY walk (rows BL-01..BL-12, EA-01..EA-10): the Blind A/B page and the Ear test page with real input.
//! Run: UITEST_TEST=walk_compare_ear tools/linux/slint-uitest.sh. Rows without a test here are listed in docs/linux-slint-parity.md.
mod common;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;

fn pause(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

/// First-run flow through the window (as tests/ui.rs): fake output, FreeSeries devices, Start; waits for the engine.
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

fn channel_key() -> String {
    let sh = ctl("ui_shell", json!({}));
    sh["channels"].as_array().and_then(|a| a.last()).and_then(|c| c["key"].as_str()).unwrap_or("main").to_string()
}

fn begin(ch: &str) -> Value {
    let a = json!({ "name": "Peaky", "preset": { "preampDb": 0.0, "bands": [{ "kind": "peak", "fc": 1000.0, "gainDb": 6.0, "q": 1.0 }] } });
    let b = json!({ "name": "Plain", "preset": { "preampDb": 0.0, "bands": [] } });
    ctl("begin_comparison", json!({ "channel": ch, "a": a, "b": b, "random": 0.0 }))
}

fn playing() -> i64 {
    ctl("comparison", json!({}))["playing"].as_i64().unwrap_or(-1)
}

#[test]
fn blind_ab_walk() {
    let _g = serial();
    let _ = ctl_try("finish_comparison", json!({ "keep": null }));
    let mut u = Ui::start("walk-cmp", None);
    start_audio(&mut u);
    let ch = channel_key();
    u.click("button:Mixer");
    u.wait_page("mixer");

    // BL-01 an agent's test opens the page on its channel, BL-06 the payload carries the match, BL-02 chrome
    begin(&ch);
    u.wait("the blind page", 6000, |u| u.page()["comparing"] == json!(true));
    assert_eq!(u.page()["page"], "channel");
    assert_eq!(u.page()["channel"], json!(ch));
    let st = ctl("compare_state", json!({}));
    assert_eq!(st["matchDb"].as_array().map(Vec::len), Some(2), "BL-06: {st}");
    assert!(u.exists("has:Blind comparison"), "BL-02: panel label; labels {:?}", u.labels());
    u.shot("blind-playing");

    // BL-04 two choice cards, the playing one says so, nothing is revealed yet
    assert!(u.checked("radiobutton:1") && !u.checked("radiobutton:2"));
    assert!(u.exists("text:Playing"));
    assert!(!u.exists("text:Peaky") && !u.exists("has:to match") && !u.exists("text:at its own level"), "BL-04: names hidden before the reveal");
    u.click("radiobutton:2");
    u.wait("daemon playing 2", 4000, |_| playing() == 1);
    assert!(u.checked("radiobutton:2"));
    u.click("radiobutton:1");
    u.wait("daemon playing 1", 4000, |_| playing() == 0);

    // BL-05 Swap button and the Space key
    assert!(u.exists("button:Swap to 2"));
    u.click("button:Swap to 2");
    u.wait("swap to 2 at the daemon", 4000, |_| playing() == 1);
    u.wait_for("button:Swap to 1");
    u.key(" ");
    u.wait("Space swaps back", 4000, |_| playing() == 0);

    // BL-07 / BL-09 hints, BL-08 buttons before the reveal
    assert!(u.exists("has:Both play at the same loudness"));
    assert!(u.exists("has:Ending puts your sound back"));
    assert!(u.exists("button:Reveal") && u.exists("button:End") && !u.exists("button:Keep 1"));

    // BL-03 the toolbar of the channel stays (Compare / Level segmented) while the test runs
    assert!(u.exists("has:Level") || u.exists("has:Loud"), "BL-03 toolbar; labels {:?}", u.labels());

    // BL-08 reveal: names, detail lines, Keep buttons
    u.click("button:Reveal");
    u.wait_for("button:Keep 1");
    assert_eq!(ctl("comparison", json!({}))["revealed"], json!(true));
    assert!(u.exists("button:Keep 2") && u.exists("button:Keep neither") && !u.exists("button:Reveal"));
    assert!(u.exists("text:Peaky") && u.exists("text:Plain"), "names shown after the reveal; labels {:?}", u.labels());
    assert!(u.exists("has:to match") || u.exists("text:at its own level"), "BL-04 detail");
    assert!(u.exists("has:Keeping one loads it at its own level"), "BL-09 revealed hint");
    u.shot("blind-revealed");
    // keep 2 (position as heard): the test is over, the page goes back to the editor, the kept preset is loaded
    u.click("button:Keep 2");
    u.wait("no comparison at the daemon", 5000, |_| ctl("comparison", json!({})).is_null());
    u.wait("editor back", 5000, |u| u.page()["comparing"] == json!(false));

    // End without reveal
    begin(&ch);
    u.wait("the blind page", 6000, |u| u.page()["comparing"] == json!(true));
    u.click("button:End");
    u.wait("ended", 5000, |_| ctl("comparison", json!({})).is_null());
    u.wait("editor back", 5000, |u| u.page()["comparing"] == json!(false));

    // BL-10 leaving the page ends the test; a null event from outside clears it
    begin(&ch);
    u.wait("the blind page", 6000, |u| u.page()["comparing"] == json!(true));
    u.click("button:Devices");
    u.wait_page("devices");
    u.wait("leaving ended it", 5000, |_| ctl("comparison", json!({})).is_null());
    begin(&ch);
    u.wait("the blind page again", 6000, |u| u.page()["comparing"] == json!(true));
    ctl("finish_comparison", json!({ "keep": null }));
    u.wait("cleared by the daemon", 5000, |u| u.page()["comparing"] == json!(false));

    // BL-01 a reopened window resumes a running test, and `--page compare` selects its channel
    begin(&ch);
    drop(u);
    pause(500);
    assert!(!ctl("comparison", json!({})).is_null(), "an agent's test survives the window");
    let mut u2 = Ui::start("walk-cmp2", Some("compare"));
    u2.wait("the blind page on --page compare", 8000, |u| u.page()["comparing"] == json!(true));
    assert_eq!(u2.page()["page"], "channel");
    assert_eq!(u2.page()["channel"], json!(ch), "--page compare selects the comparison's channel");
    u2.shot("blind-resumed");
    ctl("finish_comparison", json!({ "keep": null }));
}

fn local_date() -> String {
    let o = std::process::Command::new("date").arg("+%F").output().unwrap();
    String::from_utf8_lossy(&o.stdout).trim().to_string()
}

#[test]
fn ear_test_walk() {
    let _g = serial();
    let mut u = Ui::start("walk-ear", None);
    start_audio(&mut u);
    // EA-01 entry from Devices (row "Ear test"), page title, Devices stays current
    u.click("button:Devices");
    u.wait_page("devices");
    pause(600);
    u.reveal("text:Ear test");
    u.reveal("text:Start");
    u.click("text:Start");
    u.wait_page("ear");
    u.wait_for("button:Start the test");
    // EA-02 / EA-03 idle texts
    assert!(u.exists("has:The headset plays two bursts of noise"), "EA-02");
    assert!(u.exists("has:Everything else goes quiet while it runs"), "EA-03 playing hint");
    assert!(u.exists("has:stays on, so this measures what is left after it") || u.exists("has:No headphone correction is on"), "EA-03 correction line");
    assert!(u.exists("button:Back to Devices"));
    u.shot("ear-idle");
    // EA-04 start; EA-05 run view
    u.click("button:Start the test");
    u.wait_for("has:Band 1 of 8 · 63 Hz");
    assert!(u.exists("has:Was the second sound quieter, the same, or louder than the first?"));
    assert!(u.exists("button:Second was quieter") && u.exists("button:About the same") && u.exists("button:Second was louder") && u.exists("button:Stop"));
    assert!(u.exists("has:The pair repeats every two seconds"));
    assert_eq!(ctl("ear_state", json!({}))["running"], json!(true), "the daemon runs the staircase");
    u.shot("ear-run");
    // keys 1 / 2 / 3: "louder" and "quieter" stay on the band, "same" goes on
    u.key("3");
    u.key("1");
    pause(500);
    assert!(u.exists("has:Band 1 of 8"), "answers 3 and 1 stay on band 1");
    u.key("2");
    u.wait_for("has:Band 2 of 8");
    // EA-10 Stop discards the partial points and shows the last stored run (none yet)
    u.click("button:Stop");
    u.wait_for("button:Start the test");
    assert_eq!(ctl("ear_state", json!({}))["running"], json!(false));
    assert!(!u.exists("text:What it found"), "EA-10 no partial result");
    // a full run, every answer "same": 8 bands
    u.click("button:Start the test");
    for n in 1..=8 {
        u.wait_for(&format!("has:Band {n} of 8"));
        u.click("button:About the same");
    }
    u.wait_for("text:What it found");
    // EA-07 rows: 8 bands, deviation 0 reads "as expected"
    assert!(u.exists("text:63 Hz") && u.exists("text:10 kHz") && u.exists("text:6.3 kHz"), "formatHz; labels {:?}", u.labels());
    assert!(u.exists("text:as expected#7"), "eight rows say as expected");
    assert!(u.exists("button:Run again") && u.exists("has:Weak: you needed more of that band"));
    // EA-09 stored on the output with the local date
    let outs = setting("outputs");
    let et = &outs[0]["earTest"];
    assert_eq!(et["date"], json!(local_date()), "EA-09 local date; {et}");
    assert_eq!(et["points"].as_array().map(Vec::len), Some(8));
    // EA-08 save as a preset
    u.reveal("button:Save as a preset");
    u.click("button:Save as a preset");
    u.wait_for("button:Saved");
    assert!(u.exists("has:Saved as \"Ear test, "), "EA-08 hint; labels {:?}", u.labels());
    assert!(ctl("state_get", json!({})).to_string().contains("Ear test, "), "preset in the library");
    u.shot("ear-saved");
    // a fresh window shows the stored run as "Last run, <date>" (EA-07)
    drop(u);
    let mut u2 = Ui::start("walk-ear2", Some("ear"));
    u2.wait_for(&format!("text:Last run, {}", local_date()));
    // EA-10 with a stored run: Start, then Stop returns to "Last run, <date>"
    u2.click("button:Start the test");
    u2.wait_for("has:Band 1 of 8");
    u2.click("button:Stop");
    u2.wait_for(&format!("text:Last run, {}", local_date()));
    // EA-01 "Back to Devices"
    u2.click("button:Back to Devices");
    u2.wait_page("devices");
}
