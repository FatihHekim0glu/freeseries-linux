//! WP10 acceptance against the PipeWire sandbox: per-app routing through `target.object`.
//! Ignored by default; one test per sandbox (the daemon's state.json and WirePlumber's stored targets
//! live in it):
//!
//! ```sh
//! for t in apps_are_listed_pinned_unpinned_and_restored release_at_quit_frees_only_our_pins \
//!          release_is_per_stream_user_pin_on_the_lower_id release_is_per_stream_user_pin_on_the_higher_id \
//!          app_icon_returns_a_data_url; do
//!   tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_routing -- --ignored --exact $t
//! done
//! SANDBOX_PULSE=1 tools/pw-sandbox/run.sh cargo test --release -p freeseriesd --test sandbox_routing -- --ignored --exact pulse_apps_with_one_process_id_stay_separate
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
        runtime().join("freeseries").join("daemon.sock")
    }
    fn ctl(&self, cmd: &str, args: Value) -> Result<Value, String> {
        let (mut c, _) = Client::connect(&self.socket()).map_err(|e| e.text().to_string())?;
        c.call(cmd, args).map_err(|e| e.text().to_string())
    }
}

fn start(data_dirs: Option<&std::path::Path>) -> Daemon {
    let log = std::fs::File::create(sandbox().join("freeseriesd.log")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_freeseriesd"));
    cmd.arg("run")
        .env_remove("JOURNAL_STREAM")
        .env_remove("FREESERIES_INSTANCE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    if let Some(d) = data_dirs {
        cmd.env("XDG_DATA_DIRS", d);
    }
    let d = Daemon {
        child: cmd.spawn().unwrap(),
    };
    wait_for("the daemon's socket", Duration::from_secs(10), || {
        Client::connect(&d.socket()).is_ok()
    });
    d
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

fn dump() -> Vec<Value> {
    let out = Command::new("pw-dump")
        .stderr(Stdio::null())
        .output()
        .expect("pw-dump");
    assert!(out.status.success());
    serde_json::from_slice(&out.stdout).unwrap()
}

/// pw-dump prints numbers as JSON numbers and strings as strings.
fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

/// An endless silent playback stream of app `app`, like a fake client (pre-work `player.sh`). A small
/// latency, or pw-cat's default one forces quantum 2048 (pre-work pw-filter C7).
fn player(app: &str) -> Child {
    player_with(app, app, "")
}

/// `player` with its own `node.name` and extra properties (`application.process.id=4242`).
fn player_with(app: &str, node: &str, extra: &str) -> Child {
    Command::new("pw-cat")
        .args(["--playback", "--raw", "--format", "s16", "--rate", "48000", "--channels", "2", "--latency", "1024", "-P"])
        .arg(format!("{{ application.name=\"{app}\" application.process.binary=\"{app}\" node.name=\"{node}\" {extra} }}"))
        .arg("-")
        .stdin(std::fs::File::open("/dev/zero").unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("pw-cat")
}

fn kill(mut c: Child) {
    let _ = c.kill();
    let _ = c.wait();
}

fn node_id(all: &[Value], name: &str, stream: bool) -> Option<u64> {
    all.iter()
        .find(|o| {
            let p = &o["info"]["props"];
            o["type"] == "PipeWire:Interface:Node"
                && (p["node.name"] == name || (stream && p["application.name"] == name))
                && p["media.class"]
                    .as_str()
                    .is_some_and(|c| c.starts_with("Stream/") == stream)
        })
        .and_then(|o| o["id"].as_u64())
}

fn serial(all: &[Value], name: &str) -> u64 {
    let id = node_id(all, name, false).unwrap_or_else(|| panic!("no node {name}"));
    all.iter().find(|o| o["id"] == id).unwrap()["info"]["props"]["object.serial"]
        .as_u64()
        .unwrap()
}

/// The `node.name` the stream `app` plays into right now.
fn routed_to(app: &str) -> Option<String> {
    let all = dump();
    let stream = node_id(&all, app, true)?;
    let link = all.iter().find(|o| {
        o["type"] == "PipeWire:Interface:Link" && o["info"]["output-node-id"] == stream
    })?;
    let sink = link["info"]["input-node-id"].as_u64()?;
    all.iter().find(|o| o["id"] == sink)?["info"]["props"]["node.name"]
        .as_str()
        .map(str::to_string)
}

fn wait_route(app: &str, sink: &str) {
    wait_for(
        &format!("{app} routed to {sink} (now {:?})", routed_to(app)),
        Duration::from_secs(5),
        || routed_to(app).as_deref() == Some(sink),
    );
}

/// The value of `key` for the stream `app` in the `default` metadata.
fn pin_of(app: &str, key: &str) -> Option<String> {
    let all = dump();
    let stream = node_id(&all, app, true)?;
    let md = all.iter().find(|o| {
        o["type"] == "PipeWire:Interface:Metadata" && o["props"]["metadata.name"] == "default"
    })?;
    md["metadata"]
        .as_array()?
        .iter()
        .find(|e| e["subject"] == stream && e["key"] == key)
        .map(|e| text(&e["value"]))
}

fn apps(d: &Daemon) -> Vec<Value> {
    d.ctl("audio_apps", Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

fn app<'a>(list: &'a [Value], name: &str) -> Option<&'a Value> {
    list.iter().find(|a| a["name"] == name)
}

fn setup(d: &Daemon) {
    d.ctl("install_device", json!({})).unwrap();
    d.ctl("add_channel_device", json!({})).unwrap();
    wait_for("freeseries.media", Duration::from_secs(5), || {
        node_id(&dump(), "freeseries.media", false).is_some()
    });
}

#[test]
#[ignore]
fn apps_are_listed_pinned_unpinned_and_restored() {
    let d = start(None);
    setup(&d);

    // `pw-cat --properties application.name=Foo` appears in audio_apps, with the pw-cat pid (the client's
    // sec.pid: native PipeWire streams carry no application.process.id).
    let foo = player("Foo");
    wait_for("Foo in audio_apps", Duration::from_secs(5), || {
        app(&apps(&d), "Foo").is_some()
    });
    let listed = apps(&d);
    let a = app(&listed, "Foo").unwrap();
    assert_eq!(a["pid"], foo.id(), "{a}");
    assert_eq!(a["device"], Value::Null);
    assert_eq!(a["path"], "Foo", "the icon key falls back to the binary");
    wait_route("Foo", "test.headphones");

    // assign_app: target.object is the sink's object.serial (Spa:Id), not its node id, and the stream moves live.
    let media = serial(&dump(), "freeseries.media");
    assert_eq!(
        d.ctl(
            "assign_app",
            json!({ "pid": foo.id(), "device": "pw:freeseries.media" })
        )
        .unwrap(),
        Value::Null
    );
    wait_for("the pin", Duration::from_secs(3), || {
        pin_of("Foo", "target.object").is_some()
    });
    assert_eq!(pin_of("Foo", "target.object"), Some(media.to_string()));
    let all = dump();
    let md = all
        .iter()
        .find(|o| {
            o["type"] == "PipeWire:Interface:Metadata" && o["props"]["metadata.name"] == "default"
        })
        .unwrap();
    let entry = md["metadata"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"] == "target.object")
        .unwrap();
    assert_eq!(entry["type"], "Spa:Id");
    wait_route("Foo", "freeseries.media");
    wait_for("audio_apps shows the pin", Duration::from_secs(3), || {
        app(&apps(&d), "Foo").is_some_and(|a| a["device"] == "pw:freeseries.media")
    });

    // After a stream restart WirePlumber restores it to Media (its state-stream stores the target per app;
    // it saves about a second after the change, later under load: wait for the file).
    wait_for(
        "WirePlumber to save Foo's target",
        Duration::from_secs(20),
        || {
            let file = PathBuf::from(std::env::var_os("XDG_STATE_HOME").unwrap())
                .join("wireplumber/stream-properties");
            std::fs::read_to_string(file).is_ok_and(|t| {
                t.lines()
                    .any(|l| l.contains("Foo") && l.contains("\"target\":\"freeseries.media\""))
            })
        },
    );
    kill(foo);
    wait_for("Foo gone", Duration::from_secs(5), || {
        app(&apps(&d), "Foo").is_none()
    });
    let foo = player("Foo");
    wait_route("Foo", "freeseries.media");

    // None deletes the key (both keys) and the stream follows the default again.
    wait_for("Foo listed again", Duration::from_secs(5), || {
        app(&apps(&d), "Foo").is_some()
    });
    assert_eq!(
        d.ctl("assign_app", json!({ "pid": foo.id(), "device": null }))
            .unwrap(),
        Value::Null
    );
    wait_for("the pin is gone", Duration::from_secs(3), || {
        pin_of("Foo", "target.object").is_none()
    });
    assert_eq!(pin_of("Foo", "target.node"), None);
    wait_route("Foo", "test.headphones");

    // Errors reach the caller.
    assert!(
        d.ctl(
            "assign_app",
            json!({ "pid": 1, "device": "pw:freeseries.media" })
        )
        .unwrap_err()
        .contains("no playback stream")
    );
    assert!(
        d.ctl(
            "assign_app",
            json!({ "pid": foo.id(), "device": "pw:no.such.sink" })
        )
        .unwrap_err()
        .contains("no output named")
    );
    assert!(
        d.ctl(
            "assign_app",
            json!({ "pid": foo.id(), "device": "wasapi:x" })
        )
        .unwrap_err()
        .contains("not a PipeWire output")
    );
    kill(foo);
}

#[test]
#[ignore]
fn release_at_quit_frees_only_our_pins() {
    let mut d = start(None);
    setup(&d);
    let (foo, bar) = (player("Foo"), player("Bar"));
    wait_for("both listed", Duration::from_secs(5), || {
        app(&apps(&d), "Foo").is_some() && app(&apps(&d), "Bar").is_some()
    });
    d.ctl(
        "assign_app",
        json!({ "pid": foo.id(), "device": "pw:freeseries.media" }),
    )
    .unwrap();
    d.ctl(
        "assign_app",
        json!({ "pid": bar.id(), "device": "pw:test.speakers" }),
    )
    .unwrap();
    wait_route("Foo", "freeseries.media");
    wait_route("Bar", "test.speakers");
    let speakers = serial(&dump(), "test.speakers");

    // Quit is the Windows quit sequence: release_apps first.
    d.ctl("quit", Value::Null).unwrap();
    wait_for("the daemon to exit", Duration::from_secs(10), || {
        d.child.try_wait().unwrap().is_some()
    });
    assert!(d.child.try_wait().unwrap().unwrap().success());
    wait_for("Foo released", Duration::from_secs(3), || {
        pin_of("Foo", "target.object").is_none()
    });
    assert_eq!(
        pin_of("Bar", "target.object"),
        Some(speakers.to_string()),
        "a pin to a real device is kept"
    );
    wait_route("Foo", "test.headphones");
    wait_route("Bar", "test.speakers");
    kill(foo);
    kill(bar);
}

#[test]
#[ignore]
fn app_icon_returns_a_data_url() {
    let share = sandbox().join("share");
    let apps_dir = share.join("applications");
    let icons = share.join("icons/hicolor/32x32/apps");
    std::fs::create_dir_all(&apps_dir).unwrap();
    std::fs::create_dir_all(&icons).unwrap();
    std::fs::write(
        apps_dir.join("org.example.Foo.desktop"),
        "[Desktop Entry]\nType=Application\nIcon=foo-icon\n",
    )
    .unwrap();
    std::fs::write(icons.join("foo-icon.png"), b"\x89PNG\r\n\x1a\nbytes").unwrap();
    let d = start(Some(&share));
    let url = d
        .ctl("app_icon", json!({ "path": "org.example.Foo" }))
        .unwrap();
    assert!(
        url["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/png;base64,")),
        "{url}"
    );
    assert_eq!(
        d.ctl("app_icon", json!({ "path": "no-such-app" })).unwrap(),
        Value::Null
    );
}

/// Pins `stream` (a node id) to `serial` the way a user's move does.
fn user_pin(stream: u64, serial: u64) {
    let ok = Command::new("pw-metadata")
        .args([
            "-n",
            "default",
            &stream.to_string(),
            "target.object",
            &serial.to_string(),
            "Spa:Id",
        ])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(ok.success());
}

/// One process (the same `application.process.id`) with two streams: Quit must unpin only the stream
/// that is pinned to our sink, whichever of the two has the lower node id.
fn release_is_per_stream(user_on_lower: bool) {
    let mut d = start(None);
    setup(&d);
    let a = player_with("Shared", "SharedA", "application.process.id=4242");
    wait_for("SharedA", Duration::from_secs(5), || {
        node_id(&dump(), "SharedA", true).is_some()
    });
    let b = player_with("Shared", "SharedB", "application.process.id=4242");
    wait_for("SharedB", Duration::from_secs(5), || {
        node_id(&dump(), "SharedB", true).is_some()
    });
    let all = dump();
    let (lower, higher) = ("SharedA", "SharedB");
    assert!(node_id(&all, lower, true) < node_id(&all, higher, true));
    let (user, ours) = if user_on_lower {
        (lower, higher)
    } else {
        (higher, lower)
    };
    let (speakers, media) = (
        serial(&all, "test.speakers"),
        serial(&all, "freeseries.media"),
    );
    user_pin(node_id(&all, user, true).unwrap(), speakers);
    user_pin(node_id(&all, ours, true).unwrap(), media);
    wait_route(user, "test.speakers");
    wait_route(ours, "freeseries.media");
    let listed = apps(&d);
    assert_eq!(
        listed.iter().filter(|a| a["name"] == "Shared").count(),
        1,
        "{listed:?}"
    );

    d.ctl("quit", Value::Null).unwrap();
    wait_for("the daemon to exit", Duration::from_secs(10), || {
        d.child.try_wait().unwrap().is_some()
    });
    assert!(d.child.try_wait().unwrap().unwrap().success());
    wait_for("our pin released", Duration::from_secs(3), || {
        pin_of(ours, "target.object").is_none()
    });
    assert_eq!(
        pin_of(user, "target.object"),
        Some(speakers.to_string()),
        "the user's pin on the same process is kept"
    );
    wait_route(user, "test.speakers");
    wait_route(ours, "test.headphones");
    kill(a);
    kill(b);
}

#[test]
#[ignore]
fn release_is_per_stream_user_pin_on_the_lower_id() {
    release_is_per_stream(true);
}

#[test]
#[ignore]
fn release_is_per_stream_user_pin_on_the_higher_id() {
    release_is_per_stream(false);
}

/// Pulse apps that report the same `application.process.id` (Flatpak's in-sandbox pids): two entries,
/// and assigning one leaves the other alone (pre-work probe-pulse-pid.sh). Needs SANDBOX_PULSE=1.
#[test]
#[ignore]
fn pulse_apps_with_one_process_id_stay_separate() {
    assert!(
        std::env::var_os("SANDBOX_PULSE").is_some_and(|v| !v.is_empty()),
        "run with SANDBOX_PULSE=1"
    );
    let d = start(None);
    setup(&d);
    let pa: Vec<Child> = ["FlatA", "FlatB"]
        .iter()
        .map(|a| {
            Command::new("pacat")
                .args([
                    "--playback",
                    "--raw",
                    "--format=s16le",
                    "--rate=48000",
                    "--channels=2",
                ])
                .arg(format!("--client-name={a}"))
                .arg(format!("--property=application.name={a}"))
                .arg("--property=application.process.id=2")
                .arg(format!(
                    "--property=application.process.binary={}",
                    a.to_lowercase()
                ))
                .stdin(std::fs::File::open("/dev/zero").unwrap())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("pacat")
        })
        .collect();
    wait_for("both Pulse apps listed", Duration::from_secs(8), || {
        app(&apps(&d), "FlatA").is_some() && app(&apps(&d), "FlatB").is_some()
    });
    let listed = apps(&d);
    let (a, b) = (
        app(&listed, "FlatA").unwrap(),
        app(&listed, "FlatB").unwrap(),
    );
    assert_ne!(a["pid"], b["pid"], "{listed:?}");
    d.ctl(
        "assign_app",
        json!({ "pid": a["pid"], "device": "pw:freeseries.media" }),
    )
    .unwrap();
    wait_route("FlatA", "freeseries.media");
    wait_for("the pin shows", Duration::from_secs(3), || {
        app(&apps(&d), "FlatA").is_some_and(|a| a["device"] == "pw:freeseries.media")
    });
    assert_eq!(pin_of("FlatB", "target.object"), None);
    assert_eq!(app(&apps(&d), "FlatB").unwrap()["device"], Value::Null);
    assert_ne!(routed_to("FlatB").as_deref(), Some("freeseries.media"));
    pa.into_iter().for_each(kill);
}

/// A Pulse app inside Flatpak (a `/.flatpak-info` file makes pipewire-pulse record the portal app id on its
/// stream): `audio_apps` gives that id as the icon key. Needs SANDBOX_PULSE=1 and bwrap.
#[test]
#[ignore]
fn a_flatpak_pulse_app_has_the_portal_app_id_as_its_icon_key() {
    assert!(
        std::env::var_os("SANDBOX_PULSE").is_some_and(|v| !v.is_empty()),
        "run with SANDBOX_PULSE=1"
    );
    let d = start(None);
    setup(&d);
    let info = sandbox().join("flatpak-info");
    std::fs::write(&info, "[Application]\nname=org.example.FlatApp\n").unwrap();
    let pa = Command::new("bwrap")
        // A small root of its own (the real one is read-only, so `/.flatpak-info` could not be made on it).
        .args(["--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin"])
        .args([
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            "usr/lib",
            "/lib64",
        ])
        .args([
            "--ro-bind",
            "/etc",
            "/etc",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
        ])
        .arg("--bind")
        .args([runtime(), runtime()])
        .arg("--ro-bind")
        .arg(&info)
        .args([
            "/.flatpak-info",
            "pacat",
            "--playback",
            "--raw",
            "--format=s16le",
        ])
        .args(["--rate=48000", "--channels=2", "--client-name=FlatPortal"])
        .arg("--property=application.name=FlatPortal")
        .stdin(std::fs::File::open("/dev/zero").unwrap())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("bwrap");
    wait_for("the Flatpak app is listed", Duration::from_secs(8), || {
        app(&apps(&d), "FlatPortal").is_some_and(|a| a["path"] == "org.example.FlatApp")
    });
    kill(pa);
    let _ = std::fs::remove_file(&info);
}
