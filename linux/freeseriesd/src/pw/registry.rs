//! The registry snapshot: the PipeWire globals the daemon needs, kept small (plan §6.3, §6.7, §7, §8).
//!
//! `pw/mod.rs` feeds it from the registry and from the info events of the few objects it binds; the
//! tests feed it from scrubbed `pw-dump` fixtures. Everything here is pure data, so it is shared as
//! `Arc<Mutex<Snapshot>>` (`Shared`): the engine thread reads `outputs()` without asking the main loop.
//! Only the main loop writes it. Hold the lock briefly and never across a PipeWire call.
//!
//! Facts it relies on (verified, pre-work `routing-defaults` E1 and the sandbox):
//! - The registry announcement of a node carries `object.serial`, `client.id`, `device.id`,
//!   `node.name`, `node.description`, `node.nick`, `media.class`, `media.role`, `application.name`
//!   and the priorities. `node.link-group`, `freeseries.role`, `target.object` and the
//!   `application.*` details are only in the node's info, so `Audio/Sink` and
//!   `Stream/Output/Audio` nodes are bound (`wants_info`).
//! - A device's bus and USB ids are only in its info, so `Audio/Device` devices are bound.
//! - Ports and links carry everything in their announcement.
//! - Bluetooth sinks have no `audio.channels`: channels are counted from the ports.
//! - Node ids are reused at once; serials never are.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use freeseries::engine::{DeviceInfo, DeviceRole};

/// Device ids are `pw:<node.name>` (D16): stable across restarts and replugs.
pub const ID_PREFIX: &str = "pw:";
/// The graph rate when the `settings` metadata says nothing (plan §6.6).
pub const DEFAULT_RATE: u32 = 48_000;

/// The snapshot as the daemon shares it.
pub type Shared = Arc<Mutex<Snapshot>>;

/// Locks the snapshot, ignoring poisoning (a panicking reader must not take the daemon down with it;
/// `panic=abort` in the packaged build makes this moot anyway).
pub fn lock(shared: &Shared) -> MutexGuard<'_, Snapshot> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// The kinds of global the snapshot keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    Node,
    Port,
    Link,
    Device,
    Client,
    Metadata,
}

impl Kind {
    /// `PipeWire:Interface:Node` and so on, as the registry and `pw-dump` spell them.
    pub fn from_type(type_: &str) -> Option<Kind> {
        Some(match type_.strip_prefix("PipeWire:Interface:")? {
            "Node" => Kind::Node,
            "Port" => Kind::Port,
            "Link" => Kind::Link,
            "Device" => Kind::Device,
            "Client" => Kind::Client,
            "Metadata" => Kind::Metadata,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    pub id: u32,
    pub serial: u64,
    pub client_id: Option<u32>,
    pub device_id: Option<u32>,
    pub name: String,
    pub description: Option<String>,
    pub nick: Option<String>,
    pub media_class: Option<String>,
    pub media_role: Option<String>,
    /// Filter-chain and loopback halves share one (spatializers, §6.7; apps() skips them, §7).
    pub link_group: Option<String>,
    /// Set on the nodes FreeSeries creates (§6.1).
    pub freeseries_role: Option<String>,
    /// A target in the node's own properties (`target.object`, else the old `node.target`).
    pub target_object: Option<String>,
    pub app_name: Option<String>,
    pub app_id: Option<String>,
    pub app_icon: Option<String>,
    pub app_binary: Option<String>,
    /// `pipewire.access.portal.app_id`: the Flatpak app id the portal vouches for (the icon key, §7).
    /// pipewire-pulse copies it from the client onto its stream nodes; native clients have it only in
    /// their client info, which is not bound.
    pub portal_app_id: Option<String>,
    pub app_pid: Option<u32>,
    pub client_api: Option<String>,
    /// The info of the bound proxy has arrived (only `wants_info` nodes are bound).
    pub has_info: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Port {
    pub id: u32,
    pub node: u32,
    pub name: String,
    /// Direction "out".
    pub out: bool,
    /// `port.monitor=true`: a sink's monitor_* ports, and the capture_* ports of a virtual source.
    pub monitor: bool,
    /// The node-local `port.id`: stable order within a node, unlike global ids.
    pub local_id: Option<u32>,
    /// `audio.channel`: FL, FR, MONO, AUX0, ...
    pub channel: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Link {
    pub id: u32,
    pub out_node: u32,
    pub out_port: u32,
    pub in_node: u32,
    pub in_port: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Device {
    pub id: u32,
    pub name: Option<String>,
    pub api: Option<String>,
    pub media_class: Option<String>,
    /// `usb`, `pci`, `bluetooth`, ...
    pub bus: Option<String>,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    pub has_info: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Client {
    pub id: u32,
    /// `pipewire.sec.pid`: the socket peer, which is pipewire-pulse itself for Pulse apps.
    pub pid: Option<u32>,
    pub app_name: Option<String>,
    pub api: Option<String>,
}

/// A `target.object` / `target.node` value in the `default` metadata (pre-work routing-defaults).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Serial(u64),
    NodeId(u32),
    Name(String),
    /// "-1": follow the default.
    FollowDefault,
}

impl Target {
    /// `key` is "target.object" or "target.node". Mirrors WirePlumber's find-defined-target.lua: numbers
    /// are serials (target.object) or ids (target.node); anything else is a node.name or object.path.
    pub fn parse(key: &str, value: &str) -> Target {
        let v = value.trim().trim_matches('"');
        if v == "-1" {
            return Target::FollowDefault;
        }
        match (key, v.parse::<u64>()) {
            ("target.node", Ok(id)) => Target::NodeId(id as u32),
            (_, Ok(serial)) => Target::Serial(serial),
            _ => Target::Name(v.to_string()),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreamTargets {
    pub object: Option<Target>,
    pub node: Option<Target>,
}

/// What the `default` metadata says (filled by `metadata.rs`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Defaults {
    /// The `default` metadata is bound. False until WirePlumber has created it, and again after it went away.
    pub bound: bool,
    /// `default.audio.sink`: what WirePlumber uses now (node.name).
    pub sink: Option<String>,
    /// `default.configured.audio.sink`: what a user or tool asked for.
    pub configured_sink: Option<String>,
    pub source: Option<String>,
    pub configured_source: Option<String>,
    /// Per stream node id.
    pub targets: BTreeMap<u32, StreamTargets>,
    /// A `default.configured.audio.sink` we wrote and have not seen echoed yet (WP11 dedup).
    pub pending_sink: Option<String>,
}

/// A global that went away, as it was.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    Node(Box<Node>),
    Port(Port),
    Link(Link),
    Device(Device),
    Client(Client),
}

impl Entry {
    pub fn kind(&self) -> Kind {
        match self {
            Entry::Node(_) => Kind::Node,
            Entry::Port(_) => Kind::Port,
            Entry::Link(_) => Kind::Link,
            Entry::Device(_) => Kind::Device,
            Entry::Client(_) => Kind::Client,
        }
    }
}

/// The node-name prefixes of every FreeSeries instance. A node of the other instance is never an
/// output either: playing into it would feed it back into us.
const OUR_PREFIXES: [&str; 2] = ["freeseries.", "freeseries-dev."];

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    /// This instance's node-name prefix, `freeseries` or `freeseries-dev`.
    pub prefix: String,
    pub nodes: BTreeMap<u32, Node>,
    pub ports: BTreeMap<u32, Port>,
    pub links: BTreeMap<u32, Link>,
    pub devices: BTreeMap<u32, Device>,
    pub clients: BTreeMap<u32, Client>,
    pub defaults: Defaults,
    /// `clock.rate` and `clock.force-rate` from the `settings` metadata.
    pub clock_rate: Option<u32>,
    pub clock_force_rate: Option<u32>,
    /// The start-up roundtrips are done: every global of that moment, and the info of every bound one, is in.
    pub synced: bool,
    /// Sinks or sources came, went or were renamed since the last `take_dirty` (the `devices` UI event).
    pub dirty_devices: bool,
    /// Playback streams came, went or changed (the `apps` UI event).
    pub dirty_apps: bool,
}

fn parse_u32(v: &str) -> Option<u32> {
    v.trim().parse().ok()
}

/// "0x1038" or "1038": USB ids are hex.
fn parse_hex16(v: &str) -> Option<u16> {
    let v = v.trim();
    u16::from_str_radix(
        v.strip_prefix("0x")
            .or_else(|| v.strip_prefix("0X"))
            .unwrap_or(v),
        16,
    )
    .ok()
}

fn is_device_class(class: Option<&str>) -> bool {
    matches!(
        class,
        Some("Audio/Sink" | "Audio/Source" | "Audio/Source/Virtual" | "Audio/Duplex")
    )
}

fn is_app_class(class: Option<&str>) -> bool {
    class == Some("Stream/Output/Audio")
}

impl Node {
    /// Merges one property. Unknown keys are dropped: the snapshot never keeps whole dicts.
    pub fn set(&mut self, key: &str, value: &str) {
        let v = || Some(value.to_string());
        match key {
            "object.serial" => self.serial = value.trim().parse().unwrap_or(self.serial),
            "client.id" => self.client_id = parse_u32(value),
            "device.id" => self.device_id = parse_u32(value),
            "node.name" => self.name = value.to_string(),
            "node.description" => self.description = v(),
            "node.nick" => self.nick = v(),
            "media.class" => self.media_class = v(),
            "media.role" => self.media_role = v(),
            "node.link-group" => self.link_group = v(),
            "freeseries.role" => self.freeseries_role = v(),
            "target.object" => self.target_object = v(),
            "node.target" if self.target_object.is_none() => self.target_object = v(),
            "application.name" => self.app_name = v(),
            "application.id" => self.app_id = v(),
            "application.icon-name" => self.app_icon = v(),
            "application.process.binary" => self.app_binary = v(),
            "pipewire.access.portal.app_id" if !value.is_empty() => self.portal_app_id = v(),
            "application.process.id" => self.app_pid = parse_u32(value),
            "client.api" => self.client_api = v(),
            _ => {}
        }
    }

    pub fn is_sink(&self) -> bool {
        self.media_class.as_deref() == Some("Audio/Sink")
    }

    pub fn is_playback_stream(&self) -> bool {
        is_app_class(self.media_class.as_deref())
    }

    /// What the UI shows: the description, else the nick, else the name.
    pub fn label(&self) -> &str {
        self.description
            .as_deref()
            .or(self.nick.as_deref())
            .unwrap_or(&self.name)
    }
}

impl Port {
    pub fn set(&mut self, key: &str, value: &str) {
        match key {
            "node.id" => self.node = parse_u32(value).unwrap_or(self.node),
            "port.name" => self.name = value.to_string(),
            "port.direction" => self.out = value == "out",
            "port.monitor" => self.monitor = value == "true",
            "port.id" => self.local_id = parse_u32(value),
            "audio.channel" => self.channel = Some(value.to_string()),
            _ => {}
        }
    }
}

impl Link {
    pub fn set(&mut self, key: &str, value: &str) {
        let Some(n) = parse_u32(value) else { return };
        match key {
            "link.output.node" => self.out_node = n,
            "link.output.port" => self.out_port = n,
            "link.input.node" => self.in_node = n,
            "link.input.port" => self.in_port = n,
            _ => {}
        }
    }
}

impl Device {
    pub fn set(&mut self, key: &str, value: &str) {
        let v = || Some(value.to_string());
        match key {
            "device.name" => self.name = v(),
            "device.api" => self.api = v(),
            "media.class" => self.media_class = v(),
            "device.bus" => self.bus = v(),
            "device.vendor.id" => self.vendor_id = parse_hex16(value),
            "device.product.id" => self.product_id = parse_hex16(value),
            _ => {}
        }
    }
}

impl Client {
    pub fn set(&mut self, key: &str, value: &str) {
        let v = || Some(value.to_string());
        match key {
            "pipewire.sec.pid" => self.pid = parse_u32(value),
            "application.name" => self.app_name = v(),
            "client.api" => self.api = v(),
            _ => {}
        }
    }
}

/// Which globals get bound for their info (see the module doc). `props` are the announcement's.
pub fn wants_info<'a>(kind: Kind, mut props: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
    let class = props.find(|(k, _)| *k == "media.class").map(|(_, v)| v);
    match kind {
        Kind::Node => matches!(class, Some("Audio/Sink" | "Stream/Output/Audio")),
        Kind::Device => class == Some("Audio/Device"),
        _ => false,
    }
}

impl Snapshot {
    /// An empty snapshot for one instance (`freeseries` or `freeseries-dev`).
    pub fn new(prefix: &str) -> Snapshot {
        Snapshot {
            prefix: prefix.to_string(),
            ..Snapshot::default()
        }
    }

    /// A global was announced. Returns false for kinds the snapshot does not keep (and for metadata,
    /// which `metadata.rs` handles).
    pub fn add<'a>(
        &mut self,
        kind: Kind,
        id: u32,
        props: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> bool {
        match kind {
            Kind::Node => {
                let mut n = Node {
                    id,
                    ..Node::default()
                };
                props.for_each(|(k, v)| n.set(k, v));
                self.touch_node(&n);
                self.nodes.insert(id, n);
            }
            Kind::Port => {
                let mut p = Port {
                    id,
                    ..Port::default()
                };
                props.for_each(|(k, v)| p.set(k, v));
                self.touch_port(&p);
                self.ports.insert(id, p);
            }
            Kind::Link => {
                let mut l = Link {
                    id,
                    ..Link::default()
                };
                props.for_each(|(k, v)| l.set(k, v));
                self.touch_link(&l);
                self.links.insert(id, l);
            }
            Kind::Device => {
                let mut d = Device {
                    id,
                    ..Device::default()
                };
                props.for_each(|(k, v)| d.set(k, v));
                self.devices.insert(id, d);
            }
            Kind::Client => {
                let mut c = Client {
                    id,
                    ..Client::default()
                };
                props.for_each(|(k, v)| c.set(k, v));
                self.clients.insert(id, c);
            }
            Kind::Metadata => return false,
        }
        true
    }

    /// The info of a bound node or device arrived (its full props). Returns whether anything the
    /// snapshot keeps changed.
    pub fn info<'a>(
        &mut self,
        kind: Kind,
        id: u32,
        props: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> bool {
        match kind {
            Kind::Node => {
                let Some(n) = self.nodes.get_mut(&id) else {
                    return false;
                };
                let before = n.clone();
                props.for_each(|(k, v)| n.set(k, v));
                n.has_info = true;
                let changed = *n != before;
                if changed {
                    let n = n.clone();
                    self.touch_node(&n);
                }
                changed
            }
            Kind::Device => {
                let Some(d) = self.devices.get_mut(&id) else {
                    return false;
                };
                let before = d.clone();
                props.for_each(|(k, v)| d.set(k, v));
                d.has_info = true;
                *d != before
            }
            _ => false,
        }
    }

    /// A global went away.
    pub fn remove(&mut self, id: u32) -> Option<Entry> {
        if let Some(n) = self.nodes.remove(&id) {
            self.defaults.targets.remove(&id);
            self.touch_node(&n);
            return Some(Entry::Node(Box::new(n)));
        }
        if let Some(p) = self.ports.remove(&id) {
            self.touch_port(&p);
            return Some(Entry::Port(p));
        }
        if let Some(l) = self.links.remove(&id) {
            self.touch_link(&l);
            return Some(Entry::Link(l));
        }
        if let Some(d) = self.devices.remove(&id) {
            return Some(Entry::Device(d));
        }
        self.clients.remove(&id).map(Entry::Client)
    }

    fn touch_node(&mut self, n: &Node) {
        let class = n.media_class.as_deref();
        // A link-group half (a spatializer's sink or its stereo stream, §6.7) decides `spatial` on the
        // outputs and on our channels; its `node.link-group` arrives with the info, after its links.
        self.dirty_devices |= is_device_class(class) || n.link_group.is_some();
        self.dirty_apps |= is_app_class(class);
    }

    /// A device's ports are its channel count.
    fn touch_port(&mut self, p: &Port) {
        if self
            .nodes
            .get(&p.node)
            .is_some_and(|n| is_device_class(n.media_class.as_deref()))
        {
            self.dirty_devices = true;
        }
    }

    /// A spatializer's output linked into one of our channel sinks makes that channel spatial (§6.7);
    /// no other link changes what `list_outputs` says, so an app starting or stopping is only `apps`.
    /// A link whose source is no longer known counts, to be safe (PipeWire removes links before nodes).
    fn touch_link(&mut self, l: &Link) {
        let into_ours = self
            .nodes
            .get(&l.in_node)
            .is_some_and(|n| n.is_sink() && self.is_ours(n));
        if into_ours
            && self
                .nodes
                .get(&l.out_node)
                .is_none_or(|src| self.is_spatializer_output(src))
        {
            self.dirty_devices = true;
        }
    }

    /// Takes the (devices, apps) change flags.
    pub fn take_dirty(&mut self) -> (bool, bool) {
        (
            std::mem::take(&mut self.dirty_devices),
            std::mem::take(&mut self.dirty_apps),
        )
    }

    /// The graph rate (§6.3 `sample_rate`): a forced rate wins, else `clock.rate`, else 48 kHz.
    pub fn rate(&self) -> u32 {
        self.clock_force_rate
            .filter(|r| *r > 0)
            .or(self.clock_rate.filter(|r| *r > 0))
            .unwrap_or(DEFAULT_RATE)
    }

    pub fn node_by_name(&self, name: &str) -> Option<&Node> {
        self.nodes.values().find(|n| n.name == name)
    }

    pub fn node_by_serial(&self, serial: u64) -> Option<&Node> {
        self.nodes.values().find(|n| n.serial == serial)
    }

    /// The node a `pw:<node.name>` device id names.
    pub fn node_by_device_id(&self, id: &str) -> Option<&Node> {
        self.node_by_name(id.strip_prefix(ID_PREFIX)?)
    }

    pub fn ports_of(&self, node: u32) -> impl Iterator<Item = &Port> {
        self.ports.values().filter(move |p| p.node == node)
    }

    /// (node id, port id) of `node_name:port_name` in the given direction.
    pub fn find_port(&self, node_name: &str, port_name: &str, out: bool) -> Option<(u32, u32)> {
        let n = self.node_by_name(node_name)?;
        self.ports_of(n.id)
            .find(|p| p.out == out && p.name == port_name)
            .map(|p| (n.id, p.id))
    }

    /// Input ports that are not monitors: what a sink can play (§6.3 `channels`).
    pub fn playback_ports(&self, node: u32) -> usize {
        self.ports_of(node).filter(|p| !p.out && !p.monitor).count()
    }

    /// Output ports that are not monitors: what a stream plays out.
    pub fn output_ports(&self, node: u32) -> usize {
        self.ports_of(node).filter(|p| p.out && !p.monitor).count()
    }

    /// A node of any FreeSeries instance: never an output, never an app.
    pub fn is_freeseries(n: &Node) -> bool {
        n.freeseries_role.is_some() || OUR_PREFIXES.iter().any(|p| n.name.starts_with(p))
    }

    /// A node of this instance.
    pub fn is_ours(&self, n: &Node) -> bool {
        n.name
            .strip_prefix(self.prefix.as_str())
            .is_some_and(|rest| rest.starts_with('.'))
    }

    /// What one of this instance's nodes is for: `freeseries.role`, else the name after the prefix.
    pub fn role_of(&self, n: &Node) -> Option<DeviceRole> {
        if !self.is_ours(n) {
            return None;
        }
        let name_role = || n.name[self.prefix.len() + 1..].to_string();
        n.freeseries_role
            .clone()
            .unwrap_or_else(name_role)
            .parse()
            .ok()
    }

    /// A filter-chain spatializer's input (§6.7): an `Audio/Sink` taking more than two channels whose
    /// `node.link-group` partner is a stereo `Stream/Output/Audio`, as HeSuVi's 7.1 virtual surround.
    pub fn is_spatializer_input(&self, n: &Node) -> bool {
        let Some(group) = n.link_group.as_deref() else {
            return false;
        };
        n.is_sink()
            && self.playback_ports(n.id) > 2
            && self.nodes.values().any(|o| {
                o.link_group.as_deref() == Some(group)
                    && o.is_playback_stream()
                    && self.output_ports(o.id) == 2
            })
    }

    /// A spatializer's output stream: the stereo half of a spatializer pair.
    pub fn is_spatializer_output(&self, n: &Node) -> bool {
        let Some(group) = n.link_group.as_deref() else {
            return false;
        };
        n.is_playback_stream()
            && self.output_ports(n.id) == 2
            && self
                .nodes
                .values()
                .any(|i| i.link_group.as_deref() == Some(group) && self.is_spatializer_input(i))
    }

    /// A spatializer's output is linked into `node` (§6.7: "EQ after spatial" is in effect for that channel).
    pub fn spatial_into(&self, node: u32) -> bool {
        self.links.values().filter(|l| l.in_node == node).any(|l| {
            self.nodes
                .get(&l.out_node)
                .is_some_and(|src| self.is_spatializer_output(src))
        })
    }

    /// `Presence`'s USB ids (D16): `Some(ids)` for a USB device, `Some((0, 0))` for anything known not
    /// to be USB (Bluetooth, PCI, virtual), `None` while the device's info is not in yet.
    pub fn usb_of(&self, n: &Node) -> Option<(u16, u16)> {
        let Some(dev) = n.device_id else {
            return Some((0, 0));
        };
        let d = self.devices.get(&dev).filter(|d| d.has_info)?;
        match (d.bus.as_deref(), d.vendor_id, d.product_id) {
            (Some("usb"), Some(vendor), Some(product)) => Some((vendor, product)),
            (Some("usb"), _, _) => None,
            _ => Some((0, 0)),
        }
    }

    /// One sink as the engine and the UI see it (§6.3).
    pub fn device_info(&self, n: &Node) -> DeviceInfo {
        let role = self.role_of(n);
        DeviceInfo {
            id: format!("{ID_PREFIX}{}", n.name),
            name: n.label().to_string(),
            channels: self.playback_ports(n.id).min(u16::MAX as usize) as u16,
            sample_rate: self.rate(),
            spatial: if role.is_some() {
                self.spatial_into(n.id)
            } else {
                self.is_spatializer_input(n)
            },
            role,
            usb: self.usb_of(n),
        }
    }

    fn usable_sinks(&self) -> impl Iterator<Item = &Node> {
        self.nodes
            .values()
            .filter(|n| n.is_sink() && !n.name.is_empty() && self.playback_ports(n.id) > 0)
    }

    /// The engine's outputs (§6.3, before WP09's loop guard): every sink with ports that belongs to no
    /// FreeSeries instance, in id order.
    pub fn outputs(&self) -> Vec<DeviceInfo> {
        self.usable_sinks()
            .filter(|n| !Self::is_freeseries(n))
            .map(|n| self.device_info(n))
            .collect()
    }

    /// This instance's channel sinks, with their role (they are what the UI finds channels by).
    pub fn channels(&self) -> Vec<DeviceInfo> {
        self.usable_sinks()
            .filter(|n| self.is_ours(n))
            .map(|n| self.device_info(n))
            .filter(|d| d.role.is_some())
            .collect()
    }

    /// What `list_outputs` shows until WP09 adds its loop guard: the outputs and this instance's own
    /// sinks with their role, in id order, as Windows lists its endpoints with the FreeSeries ones among
    /// them (the UI finds the channels by role).
    pub fn sinks(&self) -> Vec<DeviceInfo> {
        self.usable_sinks()
            .filter(|n| !Self::is_freeseries(n) || self.is_ours(n))
            .map(|n| self.device_info(n))
            .collect()
    }
}
