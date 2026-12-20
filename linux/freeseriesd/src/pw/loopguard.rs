//! owned by WP09: keeps the engine from choosing an output that feeds back into a FreeSeries channel (plan §6.2, D9).
//!
//! A feedback loop forms when what the engine plays on an output comes back into one of our `freeseries.*`
//! nodes: the engine plays into the output, the output's audio is picked up again and played into a
//! channel sink, the engine mixes it. The usual cause is a filter-chain such as HeSuVi's virtual surround:
//! its input (`effect_input`, an `Audio/Sink`) and its output stream (`effect_output`, a
//! `Stream/Output/Audio`) share a `node.link-group`, and the output stream, with no target of its own,
//! follows the default sink. While FreeSeries Main is the default, `effect_output` plays into Main, so
//! `effect_input` is a loop target (verified on the user's machine).
//!
//! A target is a loop when it is one of ours, or when a sibling stream in its `node.link-group` (the
//! filter-chain's output, loopback's output) either is linked into one of ours, or would be routed there:
//! by an explicit target in the `default` metadata or in its own properties, or, with no target, by the
//! default sink being ours. The check follows chains of filter-chains a few hops deep.
//!
//! Pure functions over the registry snapshot, so the engine thread can call them under the snapshot lock
//! and the tests can feed them `pw-dump` fixtures. The guard is evaluated again by `backend` on every
//! change of the default metadata, a link or a link-group node, so a loop that forms during a session
//! fires `on_lost`.

use freeseries::engine::{DeviceInfo, DeviceRole};

use super::registry::{ID_PREFIX, Node, Snapshot, Target};
use crate::paths::Instance;

/// How many filter-chains in a row the guard follows.
const MAX_HOPS: u32 = 4;

/// Whether playing into `target` would come back into a FreeSeries node.
pub fn feeds_back(g: &Snapshot, target: &Node) -> bool {
    Snapshot::is_freeseries(target) || comes_back(g, target, 0)
}

/// Where does the audio that leaves `node` go: through its link-group siblings (a filter-chain's or
/// loopback's output half), into a FreeSeries node?
fn comes_back(g: &Snapshot, node: &Node, hops: u32) -> bool {
    if hops >= MAX_HOPS {
        return false;
    }
    let Some(group) = node.link_group.as_deref() else {
        return false;
    };
    g.nodes
        .values()
        .filter(|o| {
            o.id != node.id && o.link_group.as_deref() == Some(group) && o.is_playback_stream()
        })
        .any(|stream| stream_reaches_ours(g, stream, hops))
}

/// Does the stream `s` play into a FreeSeries node, now or once its target is applied?
fn stream_reaches_ours(g: &Snapshot, s: &Node, hops: u32) -> bool {
    // Linked right now.
    for l in g.links.values().filter(|l| l.out_node == s.id) {
        match g.nodes.get(&l.in_node) {
            Some(n) if Snapshot::is_freeseries(n) => return true,
            Some(n) if comes_back(g, n, hops + 1) => return true,
            // A link whose sink is unknown yet is not evidence.
            _ => {}
        }
    }
    // Routed there: an explicit target wins, otherwise the stream follows the default sink.
    let routed = match explicit_target(g, s) {
        Some(Some(n)) => Some(n),
        // Pinned to something that does not exist (yet): it plays nowhere we can tell.
        Some(None) => None,
        None => default_sink(g),
    };
    match routed {
        Some(n) => Snapshot::is_freeseries(n) || comes_back(g, n, hops + 1),
        None => false,
    }
}

/// The stream's explicit target: `Some(Some(node))`, `Some(None)` for a target that names no node, `None`
/// when it has none (or follows the default, "-1").
fn explicit_target<'a>(g: &'a Snapshot, s: &Node) -> Option<Option<&'a Node>> {
    let meta = g.defaults.targets.get(&s.id);
    let candidates = [
        meta.and_then(|t| t.object.clone()),
        meta.and_then(|t| t.node.clone()),
        s.target_object
            .as_deref()
            .map(|v| Target::parse("target.object", v)),
    ];
    for t in candidates.into_iter().flatten() {
        let found = match t {
            Target::FollowDefault => continue,
            Target::Serial(serial) => g.node_by_serial(serial),
            Target::NodeId(id) => g.nodes.get(&id),
            Target::Name(name) => g.node_by_name(&name),
        };
        return Some(found);
    }
    None
}

/// What the streams without a target play into: the effective default sink, else the configured one.
fn default_sink(g: &Snapshot) -> Option<&Node> {
    let name = g
        .defaults
        .sink
        .as_deref()
        .or(g.defaults.configured_sink.as_deref())?;
    g.node_by_name(name)
}

/// The engine's outputs and the UI's `list_outputs` (§6.3): every sink that is not ours and cannot feed
/// back, plus this instance's own channel sinks with their role. In id order.
pub fn outputs(g: &Snapshot) -> Vec<DeviceInfo> {
    g.sinks()
        .into_iter()
        .filter(|d| {
            g.node_by_device_id(&d.id)
                .is_none_or(|n| g.is_ours(n) || !feeds_back(g, n))
        })
        .collect()
}

/// [`outputs`] and, once the virtual mic's node exists, `freeseries.mic` seen again as the cable's input (role
/// `micFeed`, plan §9): what `list_outputs` returns and what the plan round derives the mic route from. The UI
/// keeps `micFeed` out of its output pickers (`isCable`), and `set_mic` ignores which node `into` names.
pub fn outputs_with_mic_feed(g: &Snapshot, instance: Instance) -> Vec<DeviceInfo> {
    let mut d = outputs(g);
    d.extend(super::mic::own_mic_in(g, instance).map(|mut m| {
        m.role = Some(DeviceRole::MicFeed);
        m
    }));
    d
}

/// Whether the device `id` (`pw:<node.name>`) may be opened: it exists and cannot feed back.
pub fn check_target<'a>(g: &'a Snapshot, id: &str) -> Result<&'a Node, String> {
    let name = id
        .strip_prefix(ID_PREFIX)
        .ok_or_else(|| format!("{id} is not a PipeWire device"))?;
    let node = g
        .node_by_name(name)
        .filter(|n| n.is_sink())
        .ok_or_else(|| format!("the output {name} is not there"))?;
    if feeds_back(g, node) {
        return Err(format!("{} would feed back into FreeSeries", node.label()));
    }
    Ok(node)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pw::metadata::{self, Which};
    use crate::pw::registry::{Kind, wants_info};
    use serde_json::Value;

    fn fixture(text: &str) -> Vec<Value> {
        serde_json::from_str(text).unwrap()
    }

    fn text(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }

    /// The dump as the registry and the bound infos deliver it (what `tests/registry.rs` does).
    fn load(dump: &str) -> Snapshot {
        let mut s = Snapshot::new("freeseries");
        for o in fixture(dump) {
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
                for e in o["metadata"].as_array().unwrap() {
                    metadata::apply(
                        &mut s,
                        which,
                        e["subject"].as_u64().unwrap() as u32,
                        e["key"].as_str(),
                        Some(&text(&e["value"])),
                    );
                }
                continue;
            }
            let all: Vec<(String, String)> = o["info"]["props"]
                .as_object()
                .map(|m| m.iter().map(|(k, v)| (k.clone(), text(v))).collect())
                .unwrap_or_default();
            let it = || all.iter().map(|(k, v)| (k.as_str(), v.as_str()));
            s.add(kind, id, it());
            if wants_info(kind, it()) {
                s.info(kind, id, it());
            }
        }
        s
    }

    const LIVE: &str = include_str!("../../tests/fixtures/pw-dump-live.json");
    const SANDBOX: &str = include_str!("../../tests/fixtures/pw-dump-sandbox.json");

    fn ids(list: &[DeviceInfo]) -> Vec<&str> {
        list.iter().map(|d| d.id.as_str()).collect()
    }

    fn node<'a>(g: &'a Snapshot, name: &str) -> &'a Node {
        g.node_by_name(name)
            .unwrap_or_else(|| panic!("no node {name}"))
    }

    const HESUVI_IN: &str = "effect_input.virtual-surround-7.1-hesuvi";

    #[test]
    fn a_surround_filter_chain_is_a_fine_output_while_the_default_is_a_real_sink() {
        let g = load(LIVE);
        assert!(
            !feeds_back(&g, node(&g, HESUVI_IN)),
            "its output plays into the speakers"
        );
        assert!(ids(&outputs(&g)).contains(&format!("pw:{HESUVI_IN}").as_str()));
    }

    #[test]
    fn it_is_a_loop_once_the_default_is_ours_and_the_output_follows_it() {
        let mut g = load(LIVE);
        // The user's HeSuVi output has no target; unlink it as WirePlumber would when the default moves.
        let out = node(&g, "effect_output.virtual-surround-7.1-hesuvi").id;
        g.links.retain(|_, l| l.out_node != out);
        g.nodes.insert(
            9000,
            Node {
                id: 9000,
                serial: 9000,
                name: "freeseries.main".into(),
                media_class: Some("Audio/Sink".into()),
                freeseries_role: Some("main".into()),
                ..Node::default()
            },
        );
        g.defaults.sink = Some("freeseries.main".into());
        assert!(feeds_back(&g, node(&g, HESUVI_IN)));
        let list = outputs(&g);
        assert!(
            !ids(&list).contains(&format!("pw:{HESUVI_IN}").as_str()),
            "left out of the list: {:?}",
            ids(&list)
        );
        assert!(
            check_target(&g, &format!("pw:{HESUVI_IN}"))
                .unwrap_err()
                .contains("feed back")
        );
        // The real sinks stay.
        assert!(ids(&list).iter().any(|i| i.contains("Speaker")));
        // A target of its own breaks the loop again.
        let speaker = node(
            &g,
            "alsa_output.pci-0000_00_1f.3-platform-sof_sdw.HiFi__Speaker__sink",
        )
        .serial;
        g.defaults.targets.entry(out).or_default().object = Some(Target::Serial(speaker));
        assert!(!feeds_back(&g, node(&g, HESUVI_IN)));
        // ...and one that names us makes it a loop whatever the default is.
        g.defaults.sink =
            Some("alsa_output.pci-0000_00_1f.3-platform-sof_sdw.HiFi__Speaker__sink".into());
        g.defaults.targets.entry(out).or_default().object = Some(Target::Serial(9000));
        assert!(feeds_back(&g, node(&g, HESUVI_IN)));
    }

    #[test]
    fn a_link_into_one_of_ours_is_a_loop_even_with_a_target_elsewhere() {
        // The sandbox graph has a surround stand-in whose output is linked into freeseries.main (the
        // spatial channel of §6.7, which is fine) - as an OUTPUT candidate its input is a loop.
        let g = load(SANDBOX);
        let groups: Vec<&Node> = g
            .nodes
            .values()
            .filter(|n| n.link_group.is_some() && n.is_sink() && !Snapshot::is_freeseries(n))
            .collect();
        assert!(!groups.is_empty(), "the stand-in is in the fixture");
        for n in groups {
            assert!(
                feeds_back(&g, n),
                "{} is linked into freeseries.main",
                n.name
            );
        }
    }

    #[test]
    fn our_own_nodes_and_unknown_ids_are_refused() {
        let g = load(SANDBOX);
        assert!(check_target(&g, "pw:freeseries.main").is_err());
        assert!(
            check_target(&g, "pw:no.such.sink")
                .unwrap_err()
                .contains("not there")
        );
        assert!(check_target(&g, "wasapi:x").is_err());
        assert!(check_target(&g, "pw:test.speakers").is_ok());
        // Our channel sinks stay in the list with their role: the UI finds the channels there.
        let list = outputs(&g);
        assert!(
            list.iter()
                .any(|d| d.id == "pw:freeseries.main" && d.role.is_some()),
            "{:?}",
            ids(&list)
        );
    }

    #[test]
    fn chains_of_filter_chains_are_followed_a_few_hops() {
        let mut g = Snapshot::new("freeseries");
        let mut node = |id: u32, name: &str, class: &str, group: Option<&str>| {
            g.nodes.insert(
                id,
                Node {
                    id,
                    serial: id as u64,
                    name: name.into(),
                    media_class: Some(class.into()),
                    link_group: group.map(str::to_string),
                    ..Node::default()
                },
            );
        };
        node(1, "a.in", "Audio/Sink", Some("a"));
        node(2, "a.out", "Stream/Output/Audio", Some("a"));
        node(3, "b.in", "Audio/Sink", Some("b"));
        node(4, "b.out", "Stream/Output/Audio", Some("b"));
        node(5, "freeseries.main", "Audio/Sink", None);
        // a.out plays into b.in; b.out plays into freeseries.main.
        g.defaults.targets.entry(2).or_default().object = Some(Target::Serial(3));
        g.defaults.targets.entry(4).or_default().object = Some(Target::Serial(5));
        assert!(feeds_back(&g, &g.nodes[&1]), "two hops");
        assert!(feeds_back(&g, &g.nodes[&3]), "one hop");
        g.defaults.targets.entry(4).or_default().object = Some(Target::FollowDefault);
        assert!(
            !feeds_back(&g, &g.nodes[&1]),
            "no default: plays nowhere we can tell"
        );
        // A cycle between two chains does not hang the check.
        g.defaults.targets.entry(2).or_default().object = Some(Target::Serial(3));
        g.defaults.targets.entry(4).or_default().object = Some(Target::Serial(1));
        assert!(!feeds_back(&g, &g.nodes[&1]));
    }
}
