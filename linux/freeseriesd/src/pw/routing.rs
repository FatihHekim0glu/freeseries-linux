//! owned by WP10: Per-app routing: `audio_apps`, `assign_app` through `target.object`, `release_apps` at Quit.
//!
//! Adopted from the verified pre-work `routing-defaults` (model.rs, handles.rs), on top of WP06's snapshot
//! (`registry.rs`). Facts it relies on (sandbox-verified there):
//! - A stream's `application.process.id`, binary, app id and icon name are only in the node's info, so
//!   stream nodes are bound (`registry::wants_info`); `has_info` says the info is in.
//! - Native PipeWire apps carry no `application.process.id`: their pid is the client's
//!   `pipewire.sec.pid`, except for pipewire-pulse streams, whose client is pipewire-pulse itself.
//! - A pin is `target.object` = the sink's `object.serial` (`Spa:Id`); WirePlumber moves the stream live
//!   and stores the choice per app (D13). Unpinning deletes `target.object` AND `target.node`, because KDE
//!   and pavucontrol move streams through pipewire-pulse, which writes both.
//! - Saved assignments are keyed by `AudioApp.name` (what the UI saves), not by WirePlumber's form key.
//!
//! Writes go to the `default` metadata on the main loop (the only thread that may touch proxies): on the
//! main thread they happen at once (also during the exit hooks, when `Main::post` is already closed),
//! elsewhere they are posted.
//!
//! `AudioApp.pid` is an opaque handle for the UI. Native streams: the real pid. pipewire-pulse streams:
//! `PULSE_HANDLE | client id` (pipewire-pulse gives every Pulse connection its own client), because
//! `application.process.id` collides for pid-namespaced (Flatpak) apps; the UI groups rows by name.
//!
//! Deviations from §7 (to be recorded in §14): (1) `AudioApp.name` has no `.desktop Name` fallback
//! (application.name, binary, node.name); (2) the icon key has the portal app id only
//! for pipewire-pulse streams (it copies `pipewire.access.portal.app_id` onto the node); a native Flatpak
//! client has it only in its client info, which is not bound, so it falls back to the binary or name; (3) notification and event streams are not listed (Windows skips pid 0 as well).

use std::collections::BTreeMap;
use std::rc::Rc;

use freeseries::routing::{AppRouting, AudioApp, Icon};

use super::metadata::Which;
use super::registry::{ID_PREFIX, Node, Shared, Snapshot, StreamTargets, Target, lock};
use crate::daemon::{Daemon, ExitReason, ExitStage, Main, cx, try_cx};

/// Marks the handle of a pipewire-pulse stream: this | the PipeWire client id.
pub const PULSE_HANDLE: u32 = 0x8000_0000;

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
/// Registers the Quit hook that gives every app pinned to one of our channels back to the default
/// (§4 exit paths). Stop and a long outage release through `follow.rs` (WP11), which calls `release_ours`.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    cx.on_exit(ExitStage::Apps, |reason| {
        if reason == ExitReason::Quit {
            let _ = release_ours();
        }
    });
    Ok(())
}

/// Hands every stream pinned to one of this instance's channel sinks back to the default and names
/// their apps. Per stream (an app with several streams keeps the pins of the others, e.g. a user pin to
/// a real device). Main thread. Logs what it did.
pub fn release_ours() -> Result<Vec<String>, String> {
    let Some(cx) = try_cx() else {
        return Err("no daemon".into());
    };
    if cx.pw.is_gone() {
        return Err("PipeWire is gone".into());
    }
    let ours: Vec<String> = our_sinks(&lock(&cx.pw.graph));
    let routing = PwRouting::new();
    let (writes, released) = {
        let s = lock(&routing.graph);
        release_writes(&s, routing.own_pid, &ours)
    };
    let result = routing.write(writes).map(|()| released);
    match &result {
        Ok(released) if !released.is_empty() => log::info!(
            "audio stopped: handed back to the default: {}",
            released.join(", ")
        ),
        Ok(_) => {}
        Err(e) => log::warn!("audio stopped: could not hand apps back to the default: {e}"),
    }
    result
}

/// Our channel sinks and the 7.1 sinks of the virtual surround, as device ids: where an app can be pinned
/// by FreeSeries, and what the default is handed back from.
pub fn our_sinks(s: &Snapshot) -> Vec<String> {
    let mut ours: Vec<String> = s.channels().into_iter().map(|d| d.id).collect();
    ours.extend(
        s.nodes
            .values()
            .filter(|n| is_surround_sink(s, n))
            .map(|n| format!("{ID_PREFIX}{}", n.name)),
    );
    ours
}

/// A Level 2 virtual surround's 7.1 sink of this instance (`spatial::node_names`).
pub fn is_surround_sink(s: &Snapshot, n: &Node) -> bool {
    n.is_sink() && surround_channel(s, &n.name).is_some()
}

/// `freeseries-dev.media` for `freeseries-dev-surround.media`: the channel a surround sink belongs to.
pub fn surround_channel(s: &Snapshot, name: &str) -> Option<String> {
    let role = name
        .strip_prefix(s.prefix.as_str())?
        .strip_prefix("-surround.")?;
    (!role.is_empty() && !role.contains('.')).then(|| format!("{}.{role}", s.prefix))
}

/// The unpin writes for every listed stream pinned to one of `ours` (`pw:` device ids), and the names of
/// their apps.
pub fn release_writes(
    s: &Snapshot,
    own_pid: u32,
    ours: &[String],
) -> (Vec<MetaWrite>, Vec<String>) {
    let (mut writes, mut names) = (Vec::new(), Vec::new());
    for (_, n) in app_streams(s, own_pid) {
        let Some(sink) = pinned_sink(s, n.id) else {
            continue;
        };
        if !ours.contains(&format!("{ID_PREFIX}{sink}")) {
            continue;
        }
        writes.extend(unpin_writes(s, n.id));
        let name = app_name(n);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    (writes, names)
}

// ---------------------------------------------------------------------------------------------------
// Pure decisions over the snapshot.

fn is_system_sound(n: &Node) -> bool {
    matches!(n.media_role.as_deref(), Some("Notification" | "Event"))
}

/// The handle a stream is listed and assigned by: a pipewire-pulse stream: `PULSE_HANDLE | client id`
/// (unique per Pulse connection); else the node's `application.process.id` (native apps that set it),
/// else its client's socket pid.
pub fn stream_pid(s: &Snapshot, n: &Node) -> Option<u32> {
    if n.client_api.as_deref() == Some("pipewire-pulse")
        && let Some(c) = n.client_id
    {
        return Some(PULSE_HANDLE | c);
    }
    n.app_pid.or_else(|| {
        n.client_id
            .and_then(|c| s.clients.get(&c))
            .and_then(|c| c.pid)
    })
}

/// The streams `apps()` shows, as (handle, node). Excluded: our pid and binaries, notification and event
/// streams (Windows' "System sounds", pid 0, is never listed or re-routed), `node.link-group` members
/// (filter-chain and loopback internals), and streams whose info has not arrived yet.
pub fn app_streams(s: &Snapshot, own_pid: u32) -> Vec<(u32, &Node)> {
    let mut out = Vec::new();
    for n in s.nodes.values() {
        if !n.is_playback_stream()
            || !n.has_info
            || n.link_group.is_some()
            || Snapshot::is_freeseries(n)
        {
            continue;
        }
        if n.app_binary
            .as_deref()
            .is_some_and(|b| b.starts_with("freeseries"))
        {
            continue;
        }
        if is_system_sound(n) {
            continue;
        }
        let Some(pid) = stream_pid(s, n) else {
            continue;
        };
        if pid == own_pid || n.app_pid == Some(own_pid) {
            continue;
        }
        out.push((pid, n));
    }
    out
}

/// What `AudioApp.name` is. Saved assignments are keyed by exactly this (the UI saves
/// `assignments[app.name]`; plan §3 "re-pins by saved app name").
pub fn app_name(n: &Node) -> String {
    n.app_name
        .clone()
        .or_else(|| n.app_binary.clone())
        .unwrap_or_else(|| n.name.clone())
}

/// The sink a stream is pinned to, as `node.name`. `None`: it follows the default, or its pin names a
/// node that no longer exists (a stale serial after a crash).
pub fn pinned_sink(s: &Snapshot, stream: u32) -> Option<String> {
    let t = s.defaults.targets.get(&stream)?;
    // WirePlumber's find-defined-target: target.object first, then target.node.
    match t.object.as_ref().or(t.node.as_ref())? {
        Target::Serial(serial) => s.node_by_serial(*serial).map(|n| n.name.clone()),
        Target::NodeId(id) => s.nodes.get(id).map(|n| n.name.clone()),
        Target::Name(name) => Some(name.clone()),
        Target::FollowDefault => None,
    }
}

/// The stream has a `target.object` / `target.node` that names no live node (our sinks were re-created).
pub fn has_stale_pin(s: &Snapshot, stream: u32) -> bool {
    let Some(t) = s.defaults.targets.get(&stream) else {
        return false;
    };
    match t.object.as_ref().or(t.node.as_ref()) {
        Some(Target::Serial(serial)) => s.node_by_serial(*serial).is_none(),
        Some(Target::NodeId(id)) => !s.nodes.contains_key(id),
        Some(Target::Name(name)) => s.node_by_name(name).is_none(),
        Some(Target::FollowDefault) | None => false,
    }
}

/// `AppRouting::apps()`: one entry per pid, sorted by lowercased name (as on Windows). `path` is the icon
/// key (§7): `application.icon-name`, else the portal app id (Flatpak), else `application.id`, else the
/// binary, else the application name (matched against the `.desktop` `Name` by `icons`).
pub fn apps(s: &Snapshot, own_pid: u32) -> Vec<AudioApp> {
    let mut by_pid: BTreeMap<u32, AudioApp> = BTreeMap::new();
    for (pid, n) in app_streams(s, own_pid) {
        let entry = by_pid.entry(pid).or_insert_with(|| AudioApp {
            pid,
            name: app_name(n),
            path: n
                .app_icon
                .clone()
                .or_else(|| n.portal_app_id.clone())
                .or_else(|| n.app_id.clone())
                .or_else(|| n.app_binary.clone())
                .or_else(|| n.app_name.clone())
                .unwrap_or_default(),
            device: None,
        });
        if entry.device.is_none() {
            // An app on a channel's virtual surround still sits on that channel (the Mixer's strip).
            entry.device = pinned_sink(s, n.id)
                .map(|name| format!("{ID_PREFIX}{}", surround_channel(s, &name).unwrap_or(name)));
        }
    }
    let mut apps: Vec<AudioApp> = by_pid.into_values().collect();
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// The node ids of the streams of `pid`.
pub fn streams_of_pid(s: &Snapshot, own_pid: u32, pid: u32) -> Vec<u32> {
    app_streams(s, own_pid)
        .into_iter()
        .filter(|(p, _)| *p == pid)
        .map(|(_, n)| n.id)
        .collect()
}

/// One metadata write, built on any thread and applied on the main loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaWrite {
    pub subject: u32,
    pub key: &'static str,
    pub type_: Option<&'static str>,
    pub value: Option<String>,
}

impl MetaWrite {
    pub fn pin(stream: u32, serial: u64) -> MetaWrite {
        MetaWrite {
            subject: stream,
            key: "target.object",
            type_: Some("Spa:Id"),
            value: Some(serial.to_string()),
        }
    }

    pub fn delete(stream: u32, key: &'static str) -> MetaWrite {
        MetaWrite {
            subject: stream,
            key,
            type_: None,
            value: None,
        }
    }
}

/// What pinning `stream` to the sink with `serial` takes. A leftover `target.node` (pactl and KDE moves
/// write one) is removed too, or it would resurface on the next unpin. Nothing when already pinned there.
pub fn pin_writes(s: &Snapshot, stream: u32, serial: u64) -> Vec<MetaWrite> {
    let mut w = Vec::new();
    let t = s.defaults.targets.get(&stream);
    if t.and_then(|t| t.object.as_ref()) != Some(&Target::Serial(serial)) {
        w.push(MetaWrite::pin(stream, serial));
    }
    if t.is_some_and(|t| t.node.is_some()) {
        w.push(MetaWrite::delete(stream, "target.node"));
    }
    w
}

/// What unpinning takes: BOTH keys (deleting only `target.object` leaves a pactl-moved stream on its old
/// sink through `target.node`). WirePlumber's own "follow the default" (`target.node` = -1) is left alone.
pub fn unpin_writes(s: &Snapshot, stream: u32) -> Vec<MetaWrite> {
    let mut w = Vec::new();
    if let Some(StreamTargets { object, node }) = s.defaults.targets.get(&stream) {
        if object.is_some() {
            w.push(MetaWrite::delete(stream, "target.object"));
        }
        if node.is_some() && *node != Some(Target::FollowDefault) {
            w.push(MetaWrite::delete(stream, "target.node"));
        }
    }
    w
}

// ---------------------------------------------------------------------------------------------------
// The handle.

/// Applies metadata writes. Main thread only. False when the `default` metadata is not bound.
fn apply(cx: &Daemon, writes: &[MetaWrite]) -> bool {
    cx.pw
        .with_metadata(Which::Default, |md| {
            for w in writes {
                md.set_property(w.subject, w.key, w.type_, w.value.as_deref());
            }
        })
        .is_some()
}

/// `PwRouting: AppRouting`: reads the shared snapshot, writes through the main loop. Cheap to build and
/// `Send + Sync`; build it on the main thread (`PwRouting::new`).
#[derive(Clone)]
pub struct PwRouting {
    graph: Shared,
    main: Main,
    own_pid: u32,
}

impl PwRouting {
    /// Main thread, after start-up has begun.
    pub fn new() -> PwRouting {
        let cx = cx();
        PwRouting {
            graph: cx.pw.graph.clone(),
            main: cx.main.clone(),
            own_pid: std::process::id(),
        }
    }

    fn write(&self, writes: Vec<MetaWrite>) -> Result<(), String> {
        if writes.is_empty() {
            return Ok(());
        }
        if self.main.is_main_thread() {
            // Also the only way during the exit hooks: `Main::post` is closed by then.
            return if apply(&cx(), &writes) {
                Ok(())
            } else {
                Err("WirePlumber's default metadata is not there".into())
            };
        }
        let posted = self.main.post(move || {
            if let Some(cx) = try_cx()
                && !apply(&cx, &writes)
            {
                log::warn!(
                    "per-app routing: the default metadata is not there, {} write(s) dropped",
                    writes.len()
                );
            }
        });
        if posted {
            Ok(())
        } else {
            Err("the PipeWire main loop is gone".into())
        }
    }
}

impl Default for PwRouting {
    fn default() -> PwRouting {
        PwRouting::new()
    }
}

impl AppRouting for PwRouting {
    fn apps(&self) -> Result<Vec<AudioApp>, String> {
        Ok(apps(&lock(&self.graph), self.own_pid))
    }

    fn assign(&self, pid: u32, device: Option<&str>) -> Result<(), String> {
        let writes = {
            let s = lock(&self.graph);
            if !s.defaults.bound {
                return Err(
                    "WirePlumber's default metadata is not there (is WirePlumber running?)".into(),
                );
            }
            let streams = streams_of_pid(&s, self.own_pid, pid);
            if streams.is_empty() {
                return Err(format!("pid {pid} has no playback stream"));
            }
            match device {
                Some(dev) => {
                    let name = dev
                        .strip_prefix(ID_PREFIX)
                        .ok_or_else(|| format!("{dev} is not a PipeWire output"))?;
                    let sink = s
                        .node_by_name(name)
                        .filter(|n| n.is_sink())
                        .ok_or_else(|| format!("no output named {name}"))?;
                    streams
                        .iter()
                        .flat_map(|&id| pin_writes(&s, id, sink.serial))
                        .collect::<Vec<_>>()
                }
                None => streams
                    .iter()
                    .flat_map(|&id| unpin_writes(&s, id))
                    .collect(),
            }
        };
        self.write(writes)
    }

    fn icon(&self, path: &str) -> Option<Icon> {
        // The neutral `Icon` is raw RGBA (Windows); on Linux icons are data URLs, sent by `rpc/apps.rs`.
        let _ = path;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pw::registry::Client;

    fn stream(id: u32, serial: u64, client: u32, app: &str, bin: &str) -> Node {
        Node {
            id,
            serial,
            client_id: Some(client),
            name: bin.into(),
            media_class: Some("Stream/Output/Audio".into()),
            app_name: Some(app.into()),
            app_binary: Some(bin.into()),
            has_info: true,
            ..Node::default()
        }
    }

    fn sink(id: u32, serial: u64, name: &str) -> Node {
        Node {
            id,
            serial,
            name: name.into(),
            media_class: Some("Audio/Sink".into()),
            ..Node::default()
        }
    }

    fn snap() -> Snapshot {
        let mut s = Snapshot::new("freeseries");
        s.defaults.bound = true;
        // ids differ from serials on purpose, as in the sandbox (id 42 / serial 45)
        s.nodes.insert(42, sink(42, 45, "freeseries.media"));
        s.nodes.insert(35, sink(35, 38, "test.headphones"));
        s.nodes.insert(57, stream(57, 62, 56, "Foo", "foo"));
        s.clients.insert(
            56,
            Client {
                id: 56,
                pid: Some(1234),
                app_name: Some("pw-cat".into()),
                api: None,
            },
        );
        s
    }

    fn target(s: &mut Snapshot, id: u32, object: Option<Target>, node: Option<Target>) {
        s.defaults
            .targets
            .insert(id, StreamTargets { object, node });
    }

    #[test]
    fn a_native_stream_takes_its_pid_from_the_client_and_a_pulse_one_from_the_node() {
        let mut s = snap();
        assert_eq!(apps(&s, 999)[0].pid, 1234);
        let mut pulse = stream(69, 78, 68, "Firefox", "firefox");
        pulse.client_api = Some("pipewire-pulse".into());
        s.nodes.insert(69, pulse.clone());
        s.clients.insert(
            68,
            Client {
                id: 68,
                pid: Some(777),
                ..Client::default()
            },
        ); // pipewire-pulse itself
        assert!(
            apps(&s, 999)
                .iter()
                .any(|a| a.name == "Firefox" && a.pid == PULSE_HANDLE | 68),
            "the Pulse client is the handle"
        );
        // Two Pulse apps that report the same (in-sandbox) application.process.id stay two entries.
        pulse.app_pid = Some(2);
        s.nodes.insert(69, pulse.clone());
        let mut other = stream(79, 88, 78, "Other", "other");
        other.client_api = Some("pipewire-pulse".into());
        other.app_pid = Some(2);
        s.nodes.insert(79, other);
        let list = apps(&s, 999);
        let (a, b) = (
            list.iter().find(|a| a.name == "Firefox").unwrap(),
            list.iter().find(|a| a.name == "Other").unwrap(),
        );
        assert_ne!(a.pid, b.pid);
        assert_eq!(streams_of_pid(&s, 999, a.pid), vec![69]);
    }

    #[test]
    fn the_device_follows_target_object_by_serial_and_a_dead_serial_is_stale() {
        let mut s = snap();
        assert_eq!(apps(&s, 999)[0].device, None);
        target(&mut s, 57, Some(Target::Serial(45)), None);
        assert_eq!(
            apps(&s, 999)[0].device.as_deref(),
            Some("pw:freeseries.media")
        );
        s.nodes.remove(&42); // the daemon crashed: serial 45 is gone for good
        assert_eq!(apps(&s, 999)[0].device, None);
        assert!(has_stale_pin(&s, 57));
        target(&mut s, 57, None, Some(Target::FollowDefault));
        assert!(!has_stale_pin(&s, 57) && pinned_sink(&s, 57).is_none());
    }

    #[test]
    fn unpin_deletes_both_keys_and_pin_drops_a_pactl_target_node() {
        let mut s = snap();
        target(
            &mut s,
            57,
            Some(Target::Serial(45)),
            Some(Target::NodeId(42)),
        );
        assert_eq!(
            unpin_writes(&s, 57),
            vec![
                MetaWrite::delete(57, "target.object"),
                MetaWrite::delete(57, "target.node")
            ]
        );
        assert_eq!(
            pin_writes(&s, 57, 45),
            vec![MetaWrite::delete(57, "target.node")]
        );
        assert_eq!(pin_writes(&s, 57, 38)[0], MetaWrite::pin(57, 38));
        assert_eq!(
            MetaWrite::pin(57, 38).value.as_deref(),
            Some("38"),
            "the serial, not the node id"
        );
        target(&mut s, 57, None, Some(Target::FollowDefault));
        assert!(
            unpin_writes(&s, 57).is_empty(),
            "WirePlumber's follow-the-default is not ours to delete"
        );
        s.defaults.targets.clear();
        assert!(unpin_writes(&s, 57).is_empty());
    }

    #[test]
    fn excluded_streams_and_system_sounds() {
        let mut s = snap();
        let mut fx = stream(70, 80, 56, "HeSuVi", "pipewire");
        fx.link_group = Some("filter-chain-1".into());
        s.nodes.insert(70, fx);
        let mut us = stream(71, 81, 72, "FreeSeries", "freeseriesd");
        us.app_pid = Some(999);
        s.nodes.insert(71, us);
        let mut ours = stream(74, 84, 56, "x", "x");
        ours.freeseries_role = Some("main".into());
        s.nodes.insert(74, ours);
        let mut bell = stream(73, 83, 56, "Plasma", "plasmashell");
        bell.media_role = Some("Event".into());
        s.nodes.insert(73, bell);
        let mut early = stream(75, 85, 56, "Early", "early");
        early.has_info = false;
        s.nodes.insert(75, early);
        let names: Vec<String> = apps(&s, 999).into_iter().map(|a| a.name).collect();
        assert_eq!(names, vec!["Foo".to_string()], "no System sounds entry");
        assert!(streams_of_pid(&s, 999, 0).is_empty());
    }

    #[test]
    fn names_icon_keys_and_sorting() {
        let mut s = snap();
        let mut ff = stream(69, 78, 68, "firefox", "firefox");
        ff.app_pid = Some(10);
        ff.app_id = Some("org.mozilla.firefox".into());
        ff.app_icon = Some("firefox-icon".into());
        s.nodes.insert(69, ff);
        let mut bare = stream(70, 79, 68, "x", "mpv");
        bare.app_name = None;
        bare.app_pid = Some(11);
        s.nodes.insert(70, bare);
        let list = apps(&s, 999);
        assert_eq!(
            list.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            ["firefox", "Foo", "mpv"],
            "sorted by lowercased name; no name: the binary"
        );
        assert_eq!(
            list[0].path, "firefox-icon",
            "icon-name beats application.id"
        );
        s.nodes.get_mut(&69).unwrap().app_icon = None;
        assert_eq!(apps(&s, 999)[0].path, "org.mozilla.firefox");
        assert_eq!(apps(&s, 999)[2].path, "mpv", "binary last");
        // A Flatpak app: the portal's app id beats application.id; with nothing else the name is the key.
        s.nodes.get_mut(&69).unwrap().portal_app_id = Some("org.mozilla.firefox.Flatpak".into());
        assert_eq!(
            apps(&s, 999)[0].path,
            "org.mozilla.firefox.Flatpak",
            "portal app id beats application.id"
        );
        s.nodes.get_mut(&70).unwrap().app_binary = None;
        s.nodes.get_mut(&70).unwrap().app_name = Some("Mpv Player".into());
        assert_eq!(
            apps(&s, 999).iter().find(|a| a.pid == 11).unwrap().path,
            "Mpv Player",
            "name last"
        );
    }

    #[test]
    fn one_entry_per_pid_shows_the_pin_of_any_of_its_streams() {
        let mut s = snap();
        s.nodes.insert(58, stream(58, 63, 56, "Foo", "foo"));
        target(&mut s, 58, Some(Target::Serial(45)), None);
        let list = apps(&s, 999);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].device.as_deref(), Some("pw:freeseries.media"));
        assert_eq!(streams_of_pid(&s, 999, 1234), vec![57, 58]);
    }

    #[test]
    fn release_takes_only_the_streams_pinned_to_our_sinks() {
        let mut s = snap();
        let ours = vec!["pw:freeseries.media".to_string()];
        // One process, two streams: the user's pin to a real sink on the lower id, ours on the higher one.
        s.nodes.insert(58, stream(58, 63, 56, "Foo", "foo"));
        target(&mut s, 57, Some(Target::Serial(38)), None);
        target(
            &mut s,
            58,
            Some(Target::Serial(45)),
            Some(Target::NodeId(42)),
        );
        let (w, names) = release_writes(&s, 999, &ours);
        assert_eq!(
            w,
            vec![
                MetaWrite::delete(58, "target.object"),
                MetaWrite::delete(58, "target.node")
            ]
        );
        assert_eq!(names, ["Foo"]);
        // And swapped.
        target(&mut s, 57, Some(Target::Serial(45)), None);
        target(&mut s, 58, Some(Target::Serial(38)), None);
        assert_eq!(
            release_writes(&s, 999, &ours).0,
            vec![MetaWrite::delete(57, "target.object")]
        );
        assert!(release_writes(&s, 999, &[]).0.is_empty());
    }

    #[test]
    fn an_app_on_a_surround_sink_still_sits_on_its_channel_and_is_released_from_it() {
        let mut s = snap();
        s.nodes
            .insert(43, sink(43, 46, "freeseries-surround.media"));
        s.nodes.insert(44, sink(44, 47, "freeseries.media-other"));
        target(&mut s, 57, Some(Target::Serial(46)), None);
        assert_eq!(
            surround_channel(&s, "freeseries-surround.media").as_deref(),
            Some("freeseries.media")
        );
        assert_eq!(surround_channel(&s, "freeseries.media"), None);
        assert_eq!(surround_channel(&s, "freeseries-dev-surround.media"), None);
        assert_eq!(surround_channel(&s, "freeseries-surround.media.out"), None);
        assert_eq!(
            apps(&s, 999)[0].device.as_deref(),
            Some("pw:freeseries.media")
        );
        let ours = our_sinks(&s);
        assert!(
            ours.contains(&"pw:freeseries-surround.media".to_string()),
            "{ours:?}"
        );
        let (w, names) = release_writes(&s, 999, &ours);
        assert_eq!(w, vec![MetaWrite::delete(57, "target.object")]);
        assert_eq!(names, ["Foo"]);
    }
}
