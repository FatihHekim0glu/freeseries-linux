//! owned by WP07: The channel sinks and `freeseries.mic` (`support.null-audio-sink` adapters, plan §6.1), created from state.
//!
//! All nodes are created by the daemon's one client with `object.linger=false`, so they vanish with the
//! process (verified: gone within 1 s of `kill -9`). Dropping a node proxy destroys the node, so the
//! proxies are kept here for the life of the daemon. Each channel sink also gets a Props listener
//! (`pw::props`) that feeds the engine's gains.
//!
//! `monitor.channel-volumes=false` on the sinks: the monitor carries the raw signal, as WASAPI loopback
//! does, and the engine applies the gains itself (D5). The mic is `Audio/Source/Virtual` with
//! `monitor.channel-volumes=true`, so its `capture_MONO` honours the source's volume and mute. A plain
//! `Audio/Source` null node stalls WirePlumber (status notes), so never create one.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use freeseries::engine::DeviceRole;
use pipewire as pw;
use pw::properties::{PropertiesBox, properties};
use pw::spa::param::ParamType;

use super::props::{self, GAINS};
use super::{Event, registry};
use crate::daemon::Daemon;
use crate::paths::Instance;
use crate::state;

struct Created {
    role: DeviceRole,
    node: pw::node::Node,
    /// The server's global id of this node, set by the proxy's `bound` event (0 until then). The removal
    /// observer matches on it, never on the name: a same-named foreign node must not take ours down.
    global_id: Rc<Cell<u32>>,
    _bound: pw::proxy::ProxyListener,
    _listener: Option<pw::node::NodeListener>,
}

thread_local! {
    static NODES: RefCell<Vec<Created>> = const { RefCell::new(Vec::new()) };
}

/// The user-visible name: "FreeSeries", "FreeSeries Media", "FreeSeries Chat", "FreeSeries Mic".
pub fn description(role: DeviceRole) -> &'static str {
    match role {
        DeviceRole::Media => "FreeSeries Media",
        DeviceRole::Chat => "FreeSeries Chat",
        DeviceRole::Mic => "FreeSeries Mic",
        DeviceRole::Main | DeviceRole::MicFeed => "FreeSeries",
    }
}

/// The adapter properties of one node (§6.1). `None` for roles that are not nodes of ours.
pub fn node_props(instance: Instance, role: DeviceRole) -> Option<PropertiesBox> {
    let name = instance.node_name(role.as_str());
    let desc = if instance.is_dev() {
        format!("{} (dev)", description(role))
    } else {
        description(role).to_string()
    };
    let mic = match role {
        DeviceRole::Main | DeviceRole::Media | DeviceRole::Chat => false,
        DeviceRole::Mic => true,
        DeviceRole::MicFeed => return None,
    };
    Some(properties! {
        "factory.name" => "support.null-audio-sink",
        "media.class" => if mic { "Audio/Source/Virtual" } else { "Audio/Sink" },
        "audio.position" => if mic { "[ MONO ]" } else { "[ FL FR ]" },
        "node.name" => name.as_str(),
        "node.description" => desc.as_str(),
        "node.nick" => desc.as_str(),
        "freeseries.role" => role.as_str(),
        "device.icon-name" => "dev.freeseries.app",
        "node.virtual" => "true",
        "monitor.channel-volumes" => if mic { "true" } else { "false" },
        // Never the default, never the driver: the real sink drives, and the engine follows it.
        "priority.session" => "0",
        "priority.driver" => "0",
        "object.linger" => "false",
    })
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips. Creates
/// what the state says exists: the channels in order, then the mic.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let (channels, mic) = state::with(|d| (d.channels.clone(), d.mic));
    // A node of ours the server removes (someone ran `pw-cli destroy`): forget it, so a later setup call
    // can create it again.
    cx.pw.observe(|ev| {
        if let Event::Removed(registry::Entry::Node(n)) = ev {
            let gone = NODES.with(|nodes| {
                let mut nodes = nodes.borrow_mut();
                nodes
                    .iter()
                    .position(|c| c.global_id.get() == n.id)
                    .map(|i| nodes.remove(i).role)
            });
            if let Some(role) = gone {
                log::warn!("{} was removed from the graph by someone else", n.name);
                GAINS.set_present(role, false);
            }
        }
    });
    let mut failed = Vec::new();
    for role in channels.into_iter().chain(mic.then_some(DeviceRole::Mic)) {
        if let Err(e) = create(cx, role) {
            log::error!("{e}");
            failed.push(role.as_str());
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("could not create: {}", failed.join(", ")))
    }
}

/// Is the node of `role` ours and alive?
pub fn exists(role: DeviceRole) -> bool {
    NODES.with(|n| n.borrow().iter().any(|c| c.role == role))
}

/// Creates the node of `role` unless it exists. True if it was created now.
pub fn create(cx: &Rc<Daemon>, role: DeviceRole) -> Result<bool, String> {
    if exists(role) {
        return Ok(false);
    }
    let props =
        node_props(cx.instance, role).ok_or_else(|| format!("{} is not a node", role.as_str()))?;
    let name = cx.instance.node_name(role.as_str());
    if cx.pw.is_gone() {
        return Err("PipeWire is gone".into());
    }
    if registry::lock(&cx.pw.graph).node_by_name(&name).is_some() {
        // A leftover of a daemon that died a moment ago: the server drops it when it notices.
        log::warn!("a node named {name} already exists; creating ours next to it");
    }
    let node: pw::node::Node = cx
        .pw
        .core
        .create_object("adapter", &props)
        .map_err(|e| format!("cannot create {name}: {e}"))?;
    let listener = matches!(
        role,
        DeviceRole::Main | DeviceRole::Media | DeviceRole::Chat
    )
    .then(|| watch_props(&node, role));
    let global_id = Rc::new(Cell::new(0u32));
    let bound = {
        let id = global_id.clone();
        pw::proxy::ProxyT::upcast_ref(&node)
            .add_listener_local()
            .bound(move |g| id.set(g))
            .register()
    };
    NODES.with(|n| {
        n.borrow_mut().push(Created {
            role,
            node,
            global_id,
            _bound: bound,
            _listener: listener,
        })
    });
    GAINS.set_present(role, true);
    log::info!("created {name} ({})", description(role));
    Ok(true)
}

/// Subscribes to the sink's Props: every update recomputes the channel's gain.
fn watch_props(node: &pw::node::Node, role: DeviceRole) -> pw::node::NodeListener {
    let state = Cell::new(props::State::default());
    let listener = node
        .add_listener_local()
        .param(move |_seq, id, _index, _next, pod| {
            if id != ParamType::Props {
                return;
            }
            let Some(update) = pod.and_then(|p| props::parse(p.as_bytes())) else {
                return;
            };
            let mut s = state.get();
            s.apply(update);
            state.set(s);
            GAINS.set(role, &s);
            log::debug!(
                "{} props: volume {} mute {} channel {} -> gain {}",
                role.as_str(),
                s.volume,
                s.mute,
                s.channel_volume,
                s.own()
            );
        })
        .register();
    node.subscribe_params(&[ParamType::Props]);
    listener
}

/// Sets the volume or mute of one of our nodes (the Props pod `wpctl` would write). For tests and for
/// the mic's hold-at-unity (WP12). Linear `channelVolumes`; `None` leaves a field alone.
pub fn set_props(role: DeviceRole, volume: Option<f32>, mute: Option<bool>) -> Result<(), String> {
    use libspa::pod::serialize::PodSerializer;
    use libspa::pod::{Object, Property, Value, ValueArray};
    let mut list = Vec::new();
    if let Some(v) = volume {
        let n = if role == DeviceRole::Mic { 1 } else { 2 };
        list.push(Property::new(
            libspa_sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(vec![v; n])),
        ));
    }
    if let Some(m) = mute {
        list.push(Property::new(libspa_sys::SPA_PROP_mute, Value::Bool(m)));
    }
    let object = Value::Object(Object {
        type_: libspa_sys::SPA_TYPE_OBJECT_Props,
        id: libspa_sys::SPA_PARAM_Props,
        properties: list,
    });
    let bytes = PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &object)
        .map_err(|e| format!("{e:?}"))?
        .0
        .into_inner();
    let pod = libspa::pod::Pod::from_bytes(&bytes).ok_or("bad pod")?;
    NODES.with(|n| match n.borrow().iter().find(|c| c.role == role) {
        Some(c) => {
            c.node.set_param(ParamType::Props, 0, pod);
            Ok(())
        }
        None => Err(format!("{} does not exist", role.as_str())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(p: &'a PropertiesBox, k: &str) -> &'a str {
        p.get(k).unwrap_or_else(|| panic!("no {k}"))
    }

    #[test]
    fn channel_sinks_match_the_plan() {
        for (role, name, desc) in [
            (DeviceRole::Main, "freeseries.main", "FreeSeries"),
            (DeviceRole::Media, "freeseries.media", "FreeSeries Media"),
            (DeviceRole::Chat, "freeseries.chat", "FreeSeries Chat"),
        ] {
            let p = node_props(Instance::Release, role).unwrap();
            assert_eq!(get(&p, "node.name"), name);
            assert_eq!(
                (get(&p, "node.description"), get(&p, "node.nick")),
                (desc, desc)
            );
            assert_eq!(get(&p, "media.class"), "Audio/Sink");
            assert_eq!(get(&p, "audio.position"), "[ FL FR ]");
            assert_eq!(get(&p, "factory.name"), "support.null-audio-sink");
            assert_eq!(get(&p, "monitor.channel-volumes"), "false");
            assert_eq!(
                (get(&p, "priority.session"), get(&p, "priority.driver")),
                ("0", "0")
            );
            assert_eq!(get(&p, "object.linger"), "false");
            assert_eq!(get(&p, "freeseries.role"), role.as_str());
        }
    }

    #[test]
    fn the_mic_is_a_virtual_source_and_dev_has_its_own_names() {
        let p = node_props(Instance::Release, DeviceRole::Mic).unwrap();
        assert_eq!(get(&p, "media.class"), "Audio/Source/Virtual");
        assert_eq!(
            (get(&p, "node.name"), get(&p, "audio.position")),
            ("freeseries.mic", "[ MONO ]")
        );
        assert_eq!(get(&p, "monitor.channel-volumes"), "true");
        let d = node_props(Instance::Dev, DeviceRole::Media).unwrap();
        assert_eq!(
            (get(&d, "node.name"), get(&d, "node.description")),
            ("freeseries-dev.media", "FreeSeries Media (dev)")
        );
        assert!(node_props(Instance::Release, DeviceRole::MicFeed).is_none());
    }
}
