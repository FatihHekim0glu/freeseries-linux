//! The registry snapshot against real graphs (plan §6.3, §6.7; WP06 acceptance).
//!
//! The fixtures are `pw-dump` output, fed to the snapshot the way the registry delivers it: the
//! announcement's keys first (`GLOBAL_*`, as PipeWire 1.6 announces nodes and devices), then, for the
//! globals the daemon binds, the full info props; then the `default` and `settings` metadata.
//!
//! - `pw-dump-live.json`: a laptop (PipeWire 1.6.x, WirePlumber): ALSA sinks and sources, HeSuVi's
//!   7.1 virtual surround (an 8-channel `Audio/Sink` plus its stereo `Stream/Output/Audio` half,
//!   linked into the speakers).
//! - `pw-dump-sandbox.json`: `tools/pw-sandbox` with the pre-work daemon prototype (`freeseries.main`,
//!   `.media`, `.chat`, `.mic`, the engine and voice filters, their links) and a filter-chain stand-in
//!   for HeSuVi (builtin mixers, 8 channels in, 2 out) whose output is linked into `freeseries.main`.
//! - `pw-dump-bluetooth.json`: an A2DP headset sink as BlueZ presents it (no `audio.channels`, two
//!   playback and two monitor ports, `device.bus=bluetooth`, `device.vendor.id=bluetooth:1038`) with
//!   the graph at 44.1 kHz. Written by hand in pw-dump's format: no Bluetooth headset was connected
//!   when the fixtures were captured.
//!
//! Scrubbing: only Audio/Stream nodes (plus our filters), their ports, links between them, their
//! `Audio/Device` devices and clients, and the `default.*`/`target.*` and `clock.*` metadata keys are
//! kept; every object keeps only whitelisted property keys (names, classes, ids, serials, channels,
//! link groups, bus and vendor ids); params are dropped; client pids are replaced by 10000 + id; MAC
//! addresses are `XX`. No user, host, session, path or media title survives (`fixtures_are_scrubbed`).
#![cfg(target_os = "linux")]

use freeseries::engine::{DeviceInfo, DeviceRole};
use freeseriesd::pw::metadata::{self, Which};
use freeseriesd::pw::registry::{Entry, Kind, Snapshot, Target, wants_info};
use serde_json::Value;

/// What PipeWire 1.6 puts in a node's registry announcement (`pw-cli ls Node`).
const GLOBAL_NODE: &[&str] = &[
    "object.serial",
    "object.path",
    "factory.id",
    "client.id",
    "device.id",
    "priority.session",
    "priority.driver",
    "node.description",
    "node.name",
    "node.nick",
    "node.session",
    "media.class",
    "media.type",
    "media.category",
    "media.role",
    "application.name",
];
/// ...and in a device's (`pw-cli ls Device`): no bus, no vendor or product id.
const GLOBAL_DEVICE: &[&str] = &[
    "object.serial",
    "factory.id",
    "client.id",
    "device.api",
    "device.description",
    "device.name",
    "device.nick",
    "media.class",
    "object.path",
];

fn fixture(name: &str) -> Vec<Value> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// pw-dump turns property strings into JSON numbers and booleans; the registry has strings.
fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn props(o: &Value) -> Vec<(String, String)> {
    o["info"]["props"]
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), text(v))).collect())
        .unwrap_or_default()
}

fn pairs(p: &[(String, String)]) -> impl Iterator<Item = (&str, &str)> {
    p.iter().map(|(k, v)| (k.as_str(), v.as_str()))
}

/// Feeds a dump to a snapshot of instance `prefix` the way `pw/mod.rs` does.
fn load_as(name: &str, prefix: &str) -> Snapshot {
    let mut s = Snapshot::new(prefix);
    for o in fixture(name) {
        let id = o["id"].as_u64().unwrap() as u32;
        let Some(kind) = Kind::from_type(o["type"].as_str().unwrap()) else {
            continue;
        };
        if kind == Kind::Metadata {
            let Some(which) = o["props"]["metadata.name"]
                .as_str()
                .and_then(Which::from_name)
            else {
                continue;
            };
            if which == Which::Default {
                s.defaults.bound = true;
            }
            for e in o["metadata"].as_array().unwrap() {
                let subject = e["subject"].as_u64().unwrap() as u32;
                metadata::apply(
                    &mut s,
                    which,
                    subject,
                    e["key"].as_str(),
                    Some(&text(&e["value"])),
                );
            }
            continue;
        }
        let all = props(&o);
        let global: Vec<(String, String)> = match kind {
            Kind::Node => all
                .iter()
                .filter(|(k, _)| GLOBAL_NODE.contains(&k.as_str()))
                .cloned()
                .collect(),
            Kind::Device => all
                .iter()
                .filter(|(k, _)| GLOBAL_DEVICE.contains(&k.as_str()))
                .cloned()
                .collect(),
            _ => all.clone(),
        };
        assert!(s.add(kind, id, pairs(&global)));
        if wants_info(kind, pairs(&global)) {
            s.info(kind, id, pairs(&all));
        }
    }
    s.synced = true;
    s
}

fn load(name: &str) -> Snapshot {
    load_as(name, "freeseries")
}

fn find<'a>(list: &'a [DeviceInfo], id: &str) -> &'a DeviceInfo {
    list.iter().find(|d| d.id == id).unwrap_or_else(|| {
        panic!(
            "{id} not in {:#?}",
            list.iter().map(|d| &d.id).collect::<Vec<_>>()
        )
    })
}

const BT: &str = "pw:bluez_output.XX_XX_XX_XX_XX_XX.1";

#[test]
fn a_bluetooth_sink_has_the_channels_of_its_ports() {
    let s = load("pw-dump-bluetooth.json");
    let outputs = s.outputs();
    assert_eq!(outputs.len(), 1);
    let bt = find(&outputs, BT);
    // No audio.channels anywhere: two playback ports (the two monitor ports do not count).
    assert_eq!(bt.channels, 2);
    assert_eq!(bt.name, "Arctis Nova Pro Wireless");
    assert_eq!(
        bt.sample_rate, 44_100,
        "the graph rate from the settings metadata"
    );
    assert!(!bt.spatial);
    assert_eq!(bt.role, None);
    // "bluetooth:1038" is SteelSeries' id, but not USB: the base station's state must never apply.
    assert_eq!(bt.usb, Some((0, 0)));
    assert_eq!(
        s.defaults.sink.as_deref(),
        Some("bluez_output.XX_XX_XX_XX_XX_XX.1")
    );
    assert_eq!(
        s.defaults.configured_sink.as_deref(),
        Some("bluez_output.XX_XX_XX_XX_XX_XX.1")
    );
}

#[test]
fn the_channel_count_follows_the_ports() {
    let mut s = load("pw-dump-bluetooth.json");
    s.take_dirty();
    let fr = s
        .ports
        .values()
        .find(|p| p.name == "playback_FR")
        .unwrap()
        .id;
    assert!(matches!(s.remove(fr), Some(Entry::Port(_))));
    assert_eq!(find(&s.outputs(), BT).channels, 1);
    assert_eq!(s.take_dirty(), (true, false), "the UI hears about it");
    // A sink with no playback port yet (announced before its ports) is not an output.
    let node = s
        .node_by_name("bluez_output.XX_XX_XX_XX_XX_XX.1")
        .unwrap()
        .id;
    let fl = s
        .ports
        .values()
        .find(|p| p.node == node && p.name == "playback_FL")
        .unwrap()
        .id;
    s.remove(fl);
    assert!(s.outputs().is_empty());
}

#[test]
fn hesuvi_is_a_spatializer_and_the_speakers_are_not() {
    let s = load("pw-dump-live.json");
    let outputs = s.outputs();
    let hesuvi = find(&outputs, "pw:effect_input.virtual-surround-7.1-hesuvi");
    assert!(
        hesuvi.spatial,
        "an 8-channel sink whose link-group partner is a stereo stream"
    );
    assert_eq!(hesuvi.channels, 8);
    assert_eq!(hesuvi.name, "Virtual Surround Sink");
    // Its stereo half is a stream, not an output.
    assert!(outputs.iter().all(|d| !d.id.contains("effect_output")));
    // HeSuVi plays into the speakers, but they are not one of our channels: no "EQ after spatial".
    let speakers = find(
        &outputs,
        "pw:alsa_output.pci-0000_00_1f.3-platform-sof_sdw.HiFi__Speaker__sink",
    );
    assert!(!speakers.spatial);
    assert_eq!((speakers.channels, speakers.sample_rate), (2, 48_000));
    assert_eq!(speakers.name, "sof-soundwire Speaker");
    assert_eq!(
        speakers.usb,
        Some((0, 0)),
        "a PCI card is known not to be USB"
    );
    assert_eq!(speakers.role, None);
    // Every playback sink of the laptop, no sources.
    assert_eq!(outputs.len(), 6, "{outputs:#?}");
    assert!(
        outputs
            .iter()
            .all(|d| d.id.starts_with("pw:alsa_output.") || d.id.starts_with("pw:effect_input."))
    );
    assert_eq!(
        s.defaults.sink.as_deref(),
        Some("alsa_output.pci-0000_00_1f.3-platform-sof_sdw.HiFi__Speaker__sink")
    );
}

#[test]
fn our_nodes_are_never_outputs_but_are_listed_as_channels() {
    let s = load("pw-dump-sandbox.json");
    let outputs = s.outputs();
    assert!(
        outputs.iter().all(|d| !d.id.starts_with("pw:freeseries")),
        "{outputs:#?}"
    );
    let ids: Vec<&str> = outputs.iter().map(|d| d.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "pw:test.speakers",
            "pw:test.headphones",
            "pw:effect_input.virtual-surround-7.1-test"
        ]
    );
    assert!(outputs.iter().all(|d| d.role.is_none()));
    assert_eq!(
        find(&outputs, "pw:test.headphones").name,
        "Arctis Nova Pro Wireless"
    );
    assert!(find(&outputs, "pw:effect_input.virtual-surround-7.1-test").spatial);

    let channels = s.channels();
    let roles: Vec<_> = channels.iter().map(|d| (d.id.as_str(), d.role)).collect();
    assert_eq!(
        roles,
        [
            ("pw:freeseries.main", Some(DeviceRole::Main)),
            ("pw:freeseries.media", Some(DeviceRole::Media)),
            ("pw:freeseries.chat", Some(DeviceRole::Chat))
        ]
    );
    assert_eq!(find(&channels, "pw:freeseries.main").name, "FreeSeries");
    // The spatializer's output is linked into Main only.
    assert!(find(&channels, "pw:freeseries.main").spatial);
    assert!(
        !find(&channels, "pw:freeseries.media").spatial
            && !find(&channels, "pw:freeseries.chat").spatial
    );
    assert!(
        channels
            .iter()
            .all(|d| d.channels == 2 && d.usb == Some((0, 0)))
    );

    // list_outputs (until WP09): both, in id order.
    let all: Vec<String> = s.sinks().into_iter().map(|d| d.id).collect();
    assert_eq!(
        all,
        [
            "pw:test.speakers",
            "pw:test.headphones",
            "pw:freeseries.main",
            "pw:freeseries.media",
            "pw:freeseries.chat",
            "pw:effect_input.virtual-surround-7.1-test"
        ]
    );
}

#[test]
fn the_other_instance_s_nodes_are_neither_outputs_nor_channels() {
    let dev = load_as("pw-dump-sandbox.json", "freeseries-dev");
    assert!(
        dev.outputs()
            .iter()
            .all(|d| !d.id.starts_with("pw:freeseries"))
    );
    assert!(dev.channels().is_empty());
    assert!(
        dev.sinks()
            .iter()
            .all(|d| !d.id.starts_with("pw:freeseries"))
    );
}

/// Adds a link global as the registry announces it.
fn link(s: &mut Snapshot, id: u32, out_node: u32, in_node: u32) {
    let (o, i) = (out_node.to_string(), in_node.to_string());
    assert!(
        s.add(
            Kind::Link,
            id,
            [
                ("link.output.node", o.as_str()),
                ("link.output.port", "0"),
                ("link.input.node", i.as_str()),
                ("link.input.port", "0")
            ]
            .into_iter()
        )
    );
}

#[test]
fn an_app_starting_or_stopping_is_apps_not_devices() {
    let mut s = load("pw-dump-sandbox.json");
    s.take_dirty();
    let headphones = s.node_by_name("test.headphones").unwrap().id;
    let main = s.node_by_name("freeseries.main").unwrap().id;
    let app = [
        ("node.name", "pw-cat"),
        ("media.class", "Stream/Output/Audio"),
        ("object.serial", "9000"),
    ];
    assert!(s.add(Kind::Node, 900, app.into_iter()));
    for (id, ch) in [(901, "FL"), (902, "FR")] {
        let name = format!("output_{ch}");
        assert!(
            s.add(
                Kind::Port,
                id,
                [
                    ("node.id", "900"),
                    ("port.name", name.as_str()),
                    ("port.direction", "out"),
                    ("audio.channel", ch)
                ]
                .into_iter()
            )
        );
    }
    link(&mut s, 903, 900, headphones);
    link(&mut s, 904, 900, main); // an app placed on FreeSeries: still not a spatializer
    assert_eq!(
        s.take_dirty(),
        (false, true),
        "a stream came with its ports and links: apps only"
    );
    for id in [903, 904, 901, 902] {
        s.remove(id);
    }
    assert_eq!(s.take_dirty(), (false, false), "its links and ports went");
    s.remove(900);
    assert_eq!(s.take_dirty(), (false, true), "the stream went");
}

#[test]
fn a_spatializer_linked_into_a_channel_is_a_devices_change() {
    let mut s = load("pw-dump-sandbox.json");
    s.take_dirty();
    let spatial = s
        .node_by_name("effect_output.virtual-surround-7.1-test")
        .unwrap()
        .id;
    let media = s.node_by_name("freeseries.media").unwrap().id;
    let speakers = s.node_by_name("test.speakers").unwrap().id;
    link(&mut s, 950, spatial, speakers);
    assert_eq!(
        s.take_dirty(),
        (false, false),
        "into a sink that is not ours: no channel changes"
    );
    link(&mut s, 951, spatial, media);
    assert_eq!(s.take_dirty(), (true, false));
    assert!(find(&s.channels(), "pw:freeseries.media").spatial);
    s.remove(951);
    assert_eq!(s.take_dirty(), (true, false));
    assert!(!find(&s.channels(), "pw:freeseries.media").spatial);
    // The spatializer's halves themselves: their link group arrives with the info, so any change to one
    // is a devices change (the sink's `spatial`, and Main's).
    s.remove(spatial);
    assert_eq!(s.take_dirty(), (true, true));
}

#[test]
fn a_spatializer_stops_being_one_when_its_stereo_half_goes() {
    let mut s = load("pw-dump-sandbox.json");
    let out = s
        .node_by_name("effect_output.virtual-surround-7.1-test")
        .unwrap()
        .id;
    let removed = s.remove(out);
    assert!(
        matches!(removed, Some(Entry::Node(ref n)) if n.name == "effect_output.virtual-surround-7.1-test")
    );
    assert_eq!(s.take_dirty(), (true, true), "a stream went: apps changed");
    assert!(!find(&s.outputs(), "pw:effect_input.virtual-surround-7.1-test").spatial);
    assert!(!find(&s.channels(), "pw:freeseries.main").spatial);
}

#[test]
fn usb_ids_only_for_usb_devices() {
    let mut s = Snapshot::new("freeseries");
    let dev = [
        ("device.api", "alsa"),
        ("media.class", "Audio/Device"),
        ("device.name", "alsa_card.usb-SteelSeries"),
    ];
    s.add(Kind::Device, 50, dev.into_iter());
    let node = [
        ("node.name", "alsa_output.usb-SteelSeries"),
        ("media.class", "Audio/Sink"),
        ("device.id", "50"),
    ];
    s.add(Kind::Node, 51, node.into_iter());
    for (id, name) in [(52, "playback_FL"), (53, "playback_FR")] {
        s.add(
            Kind::Port,
            id,
            [
                ("node.id", "51"),
                ("port.name", name),
                ("port.direction", "in"),
            ]
            .into_iter(),
        );
    }
    // Until the device's info arrives the bus is unknown, and so is the answer.
    assert_eq!(s.outputs()[0].usb, None);
    let info = [
        ("device.bus", "usb"),
        ("device.vendor.id", "0x1038"),
        ("device.product.id", "0x12e0"),
    ];
    assert!(s.info(Kind::Device, 50, info.into_iter()));
    assert_eq!(s.outputs()[0].usb, Some((0x1038, 0x12e0)));
    assert_eq!(s.outputs()[0].id, "pw:alsa_output.usb-SteelSeries");
    assert_eq!(
        s.node_by_device_id("pw:alsa_output.usb-SteelSeries")
            .map(|n| n.id),
        Some(51)
    );
}

#[test]
fn stream_targets_and_the_loss_of_the_default_metadata() {
    let mut s = load("pw-dump-sandbox.json");
    let main_serial = s.node_by_name("freeseries.main").unwrap().serial;
    metadata::apply(
        &mut s,
        Which::Default,
        70,
        Some("target.object"),
        Some(&main_serial.to_string()),
    );
    assert_eq!(
        s.defaults.targets[&70].object,
        Some(Target::Serial(main_serial))
    );
    assert_eq!(
        s.node_by_serial(main_serial).unwrap().name,
        "freeseries.main"
    );
    // The stream goes: its target goes with it.
    s.remove(70);
    assert!(!s.defaults.targets.contains_key(&70));
    // WirePlumber restarts: the defaults are unknown until the new metadata object speaks.
    metadata::removed(&mut s, Which::Default);
    assert!(!s.defaults.bound);
    assert_eq!(s.defaults.sink, None);
}

#[test]
fn fixtures_are_scrubbed() {
    let mac = |s: &str| {
        s.as_bytes().windows(17).any(|w| {
            w.iter().enumerate().all(|(i, &b)| {
                if i % 3 == 2 {
                    b == b':' || b == b'_'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
        })
    };
    assert!(
        mac("x 00:1a:2B:3c:4D:5e y")
            && mac("bluez_output.00_1A_2B_3C_4D_5E.1")
            && !mac("XX:XX:XX:XX:XX:XX")
    );
    for name in [
        "pw-dump-live.json",
        "pw-dump-sandbox.json",
        "pw-dump-bluetooth.json",
    ] {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!mac(&text), "{name}: a MAC address");
        for word in [
            "/home/",
            "/run/user",
            "/tmp/",
            "application.process.user",
            "application.process.host",
            "machine-id",
            "media.name",
            "media.title",
            "\"params\"",
        ] {
            assert!(!text.contains(word), "{name}: {word}");
        }
    }
}
