//! WP07 acceptance against the PipeWire sandbox: the virtual devices, their Props gains and Setup.
//! Ignored by default; one test per sandbox, because the daemon's state.json lives in the sandbox:
//!
//! ```sh
//! for t in install_creates_the_nodes_and_they_die_with_the_daemon gains_follow_wpctl_and_survive_a_restart \
//!          mic_mute_silences_the_capture dev_instance_has_its_own_names \
//!          a_same_named_foreign_node_does_not_take_ours_down setup_recreates_a_destroyed_node; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_nodes -- --ignored --exact $t
//! done
//! ```
#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use freeseriesd::ipc::client::Client;
use serde_json::{Value, json};

fn runtime() -> PathBuf {
    let run = PathBuf::from(
        std::env::var_os("XDG_RUNTIME_DIR").expect("run inside tools/pw-sandbox/run.sh"),
    );
    assert!(
        !run.starts_with("/run/user"),
        "refusing to run against the live session"
    );
    run
}

fn sandbox() -> PathBuf {
    PathBuf::from(std::env::var_os("SANDBOX_DIR").expect("run inside tools/pw-sandbox/run.sh"))
}

struct Daemon {
    child: Child,
    dir: &'static str,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

impl Daemon {
    fn socket(&self) -> PathBuf {
        runtime().join(self.dir).join("daemon.sock")
    }
    fn ctl(&self, cmd: &str, args: Value) -> Result<Value, String> {
        let (mut c, _) = Client::connect(&self.socket()).map_err(|e| e.text().to_string())?;
        c.call(cmd, args).map_err(|e| e.text().to_string())
    }
    fn state_file(&self) -> PathBuf {
        PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap())
            .join(self.dir)
            .join("state.json")
    }
    fn kill9(mut self) {
        unsafe { libc::kill(self.child.id() as i32, libc::SIGKILL) };
        let _ = self.child.wait();
    }
}

fn start(instance: Option<&str>) -> Daemon {
    let log = std::fs::File::create(sandbox().join("freeseriesd.log")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("JOURNAL_STREAM")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    match instance {
        Some(i) => cmd.env("FREESERIES_INSTANCE", i),
        None => cmd.env_remove("FREESERIES_INSTANCE"),
    };
    let d = Daemon {
        child: cmd.spawn().unwrap(),
        dir: if instance == Some("dev") {
            "freeseries-dev"
        } else {
            "freeseries"
        },
    };
    let until = Instant::now() + Duration::from_secs(10);
    while Instant::now() < until {
        if Client::connect(&d.socket()).is_ok() {
            return d;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the daemon did not answer within 10 s");
}

fn run(prog: &str, args: &[&str]) -> String {
    let out = Command::new(prog)
        .args(args)
        .stderr(Stdio::null())
        .output()
        .unwrap_or_else(|e| panic!("{prog}: {e}"));
    assert!(out.status.success(), "{prog} {args:?} failed");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn dump() -> Vec<Value> {
    serde_json::from_str(&run("pw-dump", &[])).unwrap()
}

/// The node object named `name`, and the names of its ports (`direction:name`).
fn node(name: &str) -> Option<(Value, Vec<String>)> {
    let all = dump();
    let n = all
        .iter()
        .find(|o| {
            o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name
        })?
        .clone();
    let id = n["id"].as_u64().unwrap();
    let mut ports: Vec<String> = all
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Port" && o["info"]["props"]["node.id"] == id)
        .map(|o| {
            format!(
                "{}:{}",
                o["info"]["direction"].as_str().unwrap(),
                o["info"]["props"]["port.name"].as_str().unwrap()
            )
        })
        .collect();
    ports.sort();
    Some((n, ports))
}

fn wait_for(what: &str, limit: Duration, mut f: impl FnMut() -> bool) {
    let until = Instant::now() + limit;
    while Instant::now() < until {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out: {what}");
}

/// pw-dump prints "true" and "false" properties as JSON booleans.
fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect()
}

#[test]
#[ignore]
fn install_creates_the_nodes_and_they_die_with_the_daemon() {
    let d = start(None);
    // Nothing exists before setup.
    assert!(node("freeseries.main").is_none() && node("freeseries.mic").is_none());
    assert_eq!(d.ctl("name_device", json!({})).unwrap(), json!([]));

    let lines = names(&d.ctl("install_device", json!({})).unwrap());
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].starts_with("Created FreeSeries (freeseries.main)")
            && lines[1].starts_with("Created FreeSeries Mic"),
        "{lines:?}"
    );

    let (main, ports) = node("freeseries.main").expect("freeseries.main");
    let p = &main["info"]["props"];
    assert_eq!(p["media.class"], "Audio/Sink");
    assert_eq!(
        (p["node.description"].as_str(), p["node.nick"].as_str()),
        (Some("FreeSeries"), Some("FreeSeries"))
    );
    assert_eq!(p["priority.driver"], 0);
    assert_eq!(p["priority.session"], 0);
    assert_eq!(text(&p["monitor.channel-volumes"]), "false");
    assert_eq!(p["freeseries.role"], "main");
    assert_eq!(text(&p["object.linger"]), "false");
    assert_eq!(p["node.virtual"], true);
    assert_eq!(p["device.icon-name"], "dev.freeseries.app");
    assert_eq!(
        ports,
        [
            "input:playback_FL",
            "input:playback_FR",
            "output:monitor_FL",
            "output:monitor_FR"
        ],
        "ports are there right after the reply"
    );

    let (mic, ports) = node("freeseries.mic").expect("freeseries.mic");
    let p = &mic["info"]["props"];
    assert_eq!(p["media.class"], "Audio/Source/Virtual");
    assert_eq!(p["node.description"], "FreeSeries Mic");
    assert_eq!(text(&p["monitor.channel-volumes"]), "true");
    assert_eq!(
        (
            p["priority.driver"].as_u64(),
            p["priority.session"].as_u64()
        ),
        (Some(0), Some(0))
    );
    assert_eq!(p["freeseries.role"], "mic");
    assert_eq!(ports, ["input:input_MONO", "output:capture_MONO"]);

    // Idempotent: a second call creates nothing (same node ids).
    let (main_id, mic_id) = (main["id"].clone(), mic["id"].clone());
    let again = names(&d.ctl("install_device", json!({})).unwrap());
    assert!(
        again.iter().all(|l| l.ends_with("already exists")),
        "{again:?}"
    );
    assert_eq!(node("freeseries.main").unwrap().0["id"], main_id);
    assert_eq!(node("freeseries.mic").unwrap().0["id"], mic_id);

    // add_channel_device: media, then chat, then no more.
    let l = names(&d.ctl("add_channel_device", json!({})).unwrap());
    assert!(
        l[0].starts_with("Created FreeSeries Media (freeseries.media)"),
        "{l:?}"
    );
    assert!(node("freeseries.media").is_some() && node("freeseries.chat").is_none());
    let l = names(&d.ctl("add_channel_device", json!({})).unwrap());
    assert!(
        l[0].starts_with("Created FreeSeries Chat (freeseries.chat)"),
        "{l:?}"
    );
    assert_eq!(
        node("freeseries.chat").unwrap().0["info"]["props"]["node.description"],
        "FreeSeries Chat"
    );
    assert!(
        d.ctl("add_channel_device", json!({}))
            .unwrap_err()
            .contains("already exist")
    );

    // list_outputs sees the channels with their roles.
    let outs = d.ctl("list_outputs", json!({})).unwrap();
    let roles: Vec<&str> = outs
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["role"].as_str())
        .collect();
    assert_eq!(roles, ["main", "media", "chat", "micFeed"], "{outs:#}");

    // state.json records it.
    let state: Value = serde_json::from_slice(&std::fs::read(d.state_file()).unwrap()).unwrap();
    assert_eq!(
        (state["channels"].clone(), state["mic"].clone()),
        (json!(["main", "media", "chat"]), json!(true))
    );

    // kill -9: the nodes are gone within 1 s (object.linger=false).
    d.kill9();
    wait_for("the nodes to vanish", Duration::from_secs(1), || {
        ["main", "media", "chat", "mic"]
            .iter()
            .all(|r| node(&format!("freeseries.{r}")).is_none())
    });

    // A restart creates them again from state.json, with no UI call.
    let d = start(None);
    wait_for("the nodes to come back", Duration::from_secs(3), || {
        ["main", "media", "chat", "mic"]
            .iter()
            .all(|r| node(&format!("freeseries.{r}")).is_some())
    });
    drop(d);
}

fn node_id(name: &str) -> String {
    node(name).unwrap().0["id"].as_u64().unwrap().to_string()
}

fn gains(d: &Daemon) -> Value {
    d.ctl("gains", json!({})).unwrap()
}

fn close(a: &Value, b: f64) -> bool {
    a.as_f64().is_some_and(|a| (a - b).abs() < 1e-3)
}

#[test]
#[ignore]
fn gains_follow_wpctl_and_survive_a_restart() {
    let d = start(None);
    d.ctl("install_device", json!({})).unwrap();
    d.ctl("add_channel_device", json!({})).unwrap();
    let (main, media) = (node_id("freeseries.main"), node_id("freeseries.media"));

    let g = gains(&d);
    assert!(
        close(&g["master"], 1.0) && close(&g["channels"]["media"]["gain"], 1.0),
        "{g}"
    );
    assert!(
        g["channels"].get("chat").is_none(),
        "only the channels that exist: {g}"
    );

    // wpctl 0.5 is a cubic slider: media's gain is 0.5^3 = 0.125 and `volume` reports the slider back.
    run("wpctl", &["set-volume", &media, "0.5"]);
    wait_for("media at 0.5", Duration::from_secs(2), || {
        close(&gains(&d)["channels"]["media"]["volume"], 0.5)
    });
    let g = gains(&d);
    assert!(
        close(&g["channels"]["media"]["own"], 0.125)
            && close(&g["channels"]["media"]["gain"], 0.125),
        "{g}"
    );
    assert!(
        close(&g["channels"]["main"]["gain"], 1.0),
        "main is untouched: {g}"
    );

    // Main is the master: the media channel's gain is own x main.
    run("wpctl", &["set-volume", &main, "0.5"]);
    wait_for("main at 0.5", Duration::from_secs(2), || {
        close(&gains(&d)["master"], 0.125)
    });
    let g = gains(&d);
    assert!(close(&g["channels"]["media"]["gain"], 0.125 * 0.125), "{g}");
    assert!(close(&g["channels"]["media"]["own"], 0.125), "{g}");

    // Mute gives 0 and keeps the slider.
    run("wpctl", &["set-mute", &media, "1"]);
    wait_for("media muted", Duration::from_secs(2), || {
        gains(&d)["channels"]["media"]["mute"] == true
    });
    let g = gains(&d);
    assert!(
        close(&g["channels"]["media"]["gain"], 0.0)
            && close(&g["channels"]["media"]["volume"], 0.5),
        "{g}"
    );
    run("wpctl", &["set-mute", &media, "0"]);
    wait_for("media unmuted", Duration::from_secs(2), || {
        gains(&d)["channels"]["media"]["mute"] == false
    });
    // Muting main silences everything.
    run("wpctl", &["set-mute", &main, "1"]);
    wait_for("main muted", Duration::from_secs(2), || {
        close(&gains(&d)["channels"]["media"]["gain"], 0.0)
    });
    run("wpctl", &["set-mute", &main, "0"]);
    wait_for("main unmuted", Duration::from_secs(2), || {
        !close(&gains(&d)["channels"]["media"]["gain"], 0.0)
    });

    // The volume survives a daemon restart with no store of our own: WirePlumber restores the Props.
    std::thread::sleep(Duration::from_millis(1500)); // WirePlumber saves its state-stream lazily
    d.kill9();
    wait_for("the nodes to vanish", Duration::from_secs(1), || {
        node("freeseries.media").is_none()
    });
    let d = start(None);
    wait_for("the volume to come back", Duration::from_secs(5), || {
        let g = gains(&d);
        close(&g["channels"]["media"]["volume"], 0.5) && close(&g["master"], 0.125)
    });
    drop(d);
}

/// A WAV file of a 1 kHz tone at -20 dBFS, mono, 48 kHz, 16-bit.
fn write_tone(path: &std::path::Path, secs: u32) {
    let n = 48_000 * secs;
    let mut data = Vec::with_capacity(n as usize * 2);
    for i in 0..n {
        let s = (0.1 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 48_000.0).sin() * 32767.0)
            as i16;
        data.extend_from_slice(&s.to_le_bytes());
    }
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    for v in [16u32, 0x0001_0001, 48_000, 96_000, 0x0010_0002] {
        w.extend_from_slice(&v.to_le_bytes());
    }
    w.extend_from_slice(b"data");
    w.extend_from_slice(&(data.len() as u32).to_le_bytes());
    w.extend_from_slice(&data);
    std::fs::write(path, w).unwrap();
}

/// RMS of the last second of a mono s16 WAV, in dBFS (-180 for silence).
fn rms_db(path: &std::path::Path) -> f64 {
    let b = std::fs::read(path).unwrap();
    let at = b.windows(4).position(|w| w == b"data").expect("data chunk") + 8;
    let s: Vec<f64> = b[at..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c) as f64 / 32768.0)
        .collect();
    let tail = &s[s.len().saturating_sub(48_000)..];
    assert!(tail.len() > 24_000, "recorded too little: {}", s.len());
    let rms = (tail.iter().map(|x| x * x).sum::<f64>() / tail.len() as f64).sqrt();
    if rms < 1e-9 {
        -180.0
    } else {
        20.0 * rms.log10()
    }
}

#[test]
#[ignore]
fn mic_mute_silences_the_capture() {
    let d = start(None);
    d.ctl("install_device", json!({})).unwrap();
    let mic = node_id("freeseries.mic");
    let wav = sandbox().join("tone.wav");
    write_tone(&wav, 30);
    // Inject a tone into input_MONO: pw-cat must not autoconnect (WirePlumber does not route into a virtual source).
    let mut feed = Command::new("pw-cat")
        .args([
            "-p",
            "--latency",
            "1024",
            "-P",
            "{ node.name=fs.feed node.autoconnect=false }",
            wav.to_str().unwrap(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the feed's ports", Duration::from_secs(5), || {
        run("pw-link", &["-o"])
            .lines()
            .any(|l| l.starts_with("fs.feed:"))
    });
    let out_port = run("pw-link", &["-o"])
        .lines()
        .find(|l| l.starts_with("fs.feed:"))
        .unwrap()
        .to_string();
    run("pw-link", &[&out_port, "freeseries.mic:input_MONO"]);

    let record = |tag: &str| -> f64 {
        let path = sandbox().join(format!("rec-{tag}.wav"));
        let _ = Command::new("timeout")
            .args([
                "3",
                "pw-record",
                "--target",
                "freeseries.mic",
                "--channels",
                "1",
                "--format",
                "s16",
                "--latency",
                "1024",
                path.to_str().unwrap(),
            ])
            .stderr(Stdio::null())
            .status();
        rms_db(&path)
    };
    let before = record("before");
    assert!(
        (before - -23.0).abs() < 1.0,
        "a -20 dBFS peak (-23 dB rms) tone reaches the capture: {before}"
    );
    run("wpctl", &["set-mute", &mic, "1"]);
    let muted = record("muted");
    assert!(
        muted < -90.0,
        "wpctl set-mute silences capture_MONO: {muted}"
    );
    run("wpctl", &["set-mute", &mic, "0"]);
    let after = record("after");
    assert!((after - before).abs() < 0.5, "{after} vs {before}");
    let _ = feed.kill();
    let _ = feed.wait();
    drop(d);
}

#[test]
#[ignore]
fn dev_instance_has_its_own_names() {
    let d = start(Some("dev"));
    d.ctl("install_device", json!({})).unwrap();
    for (n, desc) in [
        ("freeseries-dev.main", "FreeSeries (dev)"),
        ("freeseries-dev.mic", "FreeSeries Mic (dev)"),
    ] {
        let (node, _) = node(n).unwrap_or_else(|| panic!("{n}"));
        assert_eq!(node["info"]["props"]["node.description"], desc);
    }
    assert!(node("freeseries.main").is_none() && node("freeseries.mic").is_none());
    drop(d);
}

fn node_global_id(name: &str) -> u64 {
    node(name).unwrap_or_else(|| panic!("{name} missing")).0["id"]
        .as_u64()
        .unwrap()
}

fn count_named(name: &str) -> usize {
    dump()
        .iter()
        .filter(|o| {
            o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name
        })
        .count()
}

#[test]
#[ignore]
fn a_same_named_foreign_node_does_not_take_ours_down() {
    let d = start(None);
    d.ctl("install_device", json!({})).unwrap();
    d.ctl("add_channel_device", json!({})).unwrap();
    let ours = node_global_id("freeseries.media");
    // A foreign sink with the same node.name comes and goes.
    let mut foreign = Command::new("pw-loopback")
        .args([
            "--capture-props=media.class=Audio/Sink node.name=freeseries.media",
            "--playback-props=node.passive=true",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for("the foreign node", Duration::from_secs(5), || {
        count_named("freeseries.media") == 2
    });
    let _ = foreign.kill();
    let _ = foreign.wait();
    wait_for("the foreign node to go", Duration::from_secs(5), || {
        count_named("freeseries.media") == 1
    });
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        node_global_id("freeseries.media"),
        ours,
        "our node survived"
    );
    assert!(
        gains(&d)["channels"].get("media").is_some(),
        "still present: {}",
        gains(&d)
    );
    drop(d);
}

#[test]
#[ignore]
fn setup_recreates_a_destroyed_node() {
    let d = start(None);
    assert!(
        d.ctl("add_channel_device", json!({}))
            .unwrap_err()
            .contains("install_device"),
        "main must come from install_device"
    );
    d.ctl("install_device", json!({})).unwrap();
    d.ctl("add_channel_device", json!({})).unwrap();
    d.ctl("add_channel_device", json!({})).unwrap();
    for (role, call) in [
        ("chat", "add_channel_device"),
        ("media", "add_channel_device"),
        ("main", "install_device"),
    ] {
        let name = format!("freeseries.{role}");
        run("pw-cli", &["destroy", &node_global_id(&name).to_string()]);
        wait_for("the node to go", Duration::from_secs(3), || {
            node(&name).is_none()
        });
        std::thread::sleep(Duration::from_millis(200));
        let l = names(&d.ctl(call, json!({})).unwrap());
        assert!(
            l.iter()
                .any(|l| l.starts_with("Created") && l.contains(&name)),
            "{l:?}"
        );
        assert!(node(&name).is_some(), "{name} is back");
    }
    drop(d);
}

/// G1.1: after `install_device`, `list_outputs` has the cable's input (`freeseries-dev.mic` as role `micFeed`),
/// which is what lets the window (and the plan area) derive the mic route; `set_mic` with it runs the path.
#[test]
#[ignore]
fn list_outputs_has_the_mic_feed_and_set_mic_runs() {
    let d = start(Some("dev"));
    let feeds = |d: &Daemon| -> Vec<String> {
        d.ctl("list_outputs", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["role"] == "micFeed")
            .map(|o| o["id"].as_str().unwrap().to_string())
            .collect()
    };
    assert!(feeds(&d).is_empty(), "no mic node yet");
    d.ctl("install_device", json!({})).unwrap();
    wait_for("the micFeed output", Duration::from_secs(5), || {
        feeds(&d).len() == 1
    });
    let feed = feeds(&d);
    assert_eq!(feed, ["pw:freeseries-dev.mic"], "exactly one micFeed");
    let outputs = d.ctl("list_outputs", json!({})).unwrap();
    let ids: Vec<&str> = outputs
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap())
        .collect();
    assert!(
        ids.contains(&"pw:test.speakers") && ids.contains(&"pw:test.headphones"),
        "{ids:?}"
    );
    d.ctl("set_mic", json!({ "from": "pw:test.mic", "into": feed[0] }))
        .unwrap();
    wait_for("the mic path running", Duration::from_secs(8), || {
        d.ctl("mic_snapshot", json!({}))
            .is_ok_and(|s| s["running"] == true)
    });
    drop(d);
}
