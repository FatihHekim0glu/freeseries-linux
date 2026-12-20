//! owned by WP22: Placement: which channel a new app stream goes to; debounced bursts.
//!
//! The `placement` area (plan §15, §7): the user drags an app onto a channel in the Mixer; FreeSeries
//! remembers it by app name (`assignments`, the main channel is never stored) and pins every process of
//! that app to the channel's device. Pins outlive FreeSeries (WirePlumber's per-app `target.object`
//! restore), stopping hands every app back to the default (`pw::routing::release_ours`), and this policy
//! puts them back whenever audio runs: apps that were there before the stop, and apps that start later.
//! Pins found on a channel that FreeSeries did not make are taken over once per process lifetime
//! ("adopted").
//!
//! Adopted from the verified pre-work `policy-placement-dial` (ported from App.tsx's `place()` and
//! `onAssign`, views.tsx's Mixer, proven against the TypeScript by `tests/policy_placement_dial.rs`).
//! [`Placer::round`] is one run of App's `place()`. The TS runs it every 5 s; the daemon runs it from
//! [`PlaceSchedule`] instead (it pins `wanted_pins()`, not `Round::moves`, which only the parity tests use), event driven: a new stream, a changed target, a changed `assignments` or
//! channel set, audio starting. With nothing pending no timer is armed (§13: main loop at most one
//! wakeup per 10 s). Deviations from §7 and the pre-work are listed on [`RepinGuard`] and [`PlaceSchedule`].
//! Main loop only, never the audio thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use freeseries::engine::Status;
use freeseries::routing::{AppRouting, AudioApp};

use super::ordmap::OrdMap;
use super::plan::VirtualChannel;
use super::settings::{self, Json};
use crate::daemon::{Daemon, try_cx};
use crate::pw::metadata::{Change, Which};
use crate::pw::registry::{Entry, Kind, lock};
use crate::pw::routing::{PwRouting, streams_of_pid};
use crate::pw::{Event, loopguard};

/// This area runs in the daemon (`hello.owns`, plan §15). Stage 2: the window only shows and edits settings.
pub const OWNED: bool = true;

/// Inert test hook: the area runs in the daemon because [`OWNED`] is true; setting this changes nothing (sandbox tests;
/// `hello.owns` is not changed by it).
pub const FORCE_ENV: &str = "FREESERIES_PLACEMENT_FORCE";

pub(crate) fn enabled() -> bool {
    OWNED || std::env::var_os(FORCE_ENV).is_some()
}

/// The state App keeps in `placing.current`: whether pins were adopted yet (once per lifetime of
/// the process that owns placement, like the ref lives as long as the window process on Windows).
#[derive(Debug, Default, Clone)]
pub struct Placer {
    adopted: bool,
}

/// What one round decided.
#[derive(Debug, Clone, PartialEq)]
pub struct Round<'a> {
    /// `Some`: the new `assignments` after adoption, `{ ...adopted, ...old }` (pins found on an
    /// extra channel, for apps that had no assignment, ahead of the old entries).
    pub assignments: Option<OrdMap<String>>,
    /// `p.apps.assign(pid, device)` calls, in order. A failed one is simply tried again at the next
    /// round ("not ready yet"). Kept for the TypeScript parity tests: the daemon discards it and pins
    /// `wanted_pins()` instead (which also covers an app on its plain channel while the surround is on).
    pub moves: Vec<(u32, &'a str)>,
}

impl Placer {
    pub fn adopted(&self) -> bool {
        self.adopted
    }

    /// One `place()`: `found` is `p.apps.list()` (empty when listing failed), `channels` App's
    /// current channels, `assignments` the stored ones.
    ///
    /// The moves are decided on `assignments` as they were **before** this round's adoption, as in
    /// the TS (it reads `placing.current`, which only the next render updates). Every adopted app is
    /// already on its channel's device, so this only delays another process of the same app that sits
    /// elsewhere by one round.
    pub fn round<'a>(
        &mut self,
        found: &[AudioApp],
        channels: &'a [VirtualChannel],
        assignments: &OrdMap<String>,
    ) -> Round<'a> {
        let extra = channels.get(1..).unwrap_or(&[]);
        let mut adopted = OrdMap::new();
        if !self.adopted && !found.is_empty() {
            self.adopted = true;
            for a in found {
                // `extra.find((c) => c.device.id === a.device) && !now.assignments[a.name]`
                let Some(c) = extra
                    .iter()
                    .find(|c| a.device.as_deref() == Some(c.device.id.as_str()))
                else {
                    continue;
                };
                if assignments.get(&a.name).is_some_and(|k| !k.is_empty()) {
                    continue;
                }
                adopted.insert(a.name.clone(), c.key.clone()); // Object.fromEntries: a repeat keeps its place, takes the last value
            }
        }
        let assignments_after = (!adopted.is_empty()).then(|| {
            for (k, v) in assignments.iter() {
                adopted.insert(k.to_owned(), v.clone());
            }
            adopted
        });
        let mut moves = Vec::new();
        for app in found {
            // `extra.find((c) => c.key === now.assignments[app.name])?.device.id`
            let Some(key) = assignments.get(&app.name) else {
                continue;
            };
            let Some(c) = extra.iter().find(|c| c.key == *key) else {
                continue;
            };
            let target = c.device.id.as_str();
            if !target.is_empty() && app.device.as_deref() != Some(target) {
                moves.push((app.pid, target));
            }
        }
        Round {
            assignments: assignments_after,
            moves,
        }
    }
}

/// App's `onAssign(name, key)`:
/// `setAssignments(({ [name]: _, ...rest }) => (key === "main" ? rest : { ...rest, [name]: key }))`.
/// The entry moves to the end (JS order: integer-like names stay first, ascending).
pub fn assign(assignments: &mut OrdMap<String>, name: &str, key: &str) {
    assignments.remove(name);
    if key != "main" {
        assignments.insert(name.to_owned(), key.to_owned());
    }
}

/// The Mixer's `[...new Set(apps.map((a) => a.name))]`: an app is several processes, shown once,
/// in the order first seen.
pub fn app_names(apps: &[AudioApp]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for a in apps {
        if !names.contains(&a.name.as_str()) {
            names.push(&a.name);
        }
    }
    names
}

/// The Mixer's `stripOf(name)`: the channel the app's first pinned process is pinned to, or the
/// main channel (index 0) when it is unpinned or pinned somewhere that is not a channel.
pub fn strip_of(apps: &[AudioApp], channels: &[VirtualChannel], name: &str) -> usize {
    apps.iter()
        .find(|a| a.name == name && a.device.as_deref().is_some_and(|d| !d.is_empty()))
        .and_then(|a| a.device.as_deref())
        .and_then(|pinned| channels.iter().position(|c| c.device.id == pinned))
        .unwrap_or(0)
}

/// The Mixer's strips: per channel, the app names it shows (`names.filter((name) => stripOf(name) === strip)`).
pub fn strip_apps<'a>(apps: &'a [AudioApp], channels: &[VirtualChannel]) -> Vec<Vec<&'a str>> {
    let mut strips = vec![Vec::new(); channels.len()];
    for name in app_names(apps) {
        if let Some(strip) = strips.get_mut(strip_of(apps, channels, name)) {
            strip.push(name);
        }
    }
    strips
}

/// The Mixer's `move(name, to)` pins (after [`assign`] with `channels[to].key`): every process of
/// the app goes to that channel's device; the main channel means "follow the default" (`None`).
pub fn move_pins<'a>(
    apps: &'a [AudioApp],
    channels: &'a [VirtualChannel],
    name: &'a str,
    to: usize,
) -> impl Iterator<Item = (u32, Option<&'a str>)> + 'a {
    let device = if to == 0 {
        None
    } else {
        channels.get(to).map(|c| c.device.id.as_str())
    };
    apps.iter()
        .filter(move |a| a.name == name)
        .map(move |a| (a.pid, device))
}

/// When the daemon runs a [`Placer::round`] (Stage 2, not in the TS): instead of App's 5 s poll, a round
/// runs at once when audio starts, `SETTLE_MS` after the first of a burst of app events (new stream, a
/// stream's target changed, assignments or channels changed), and later when a pin failed or was held
/// back by the [`RepinGuard`]. With nothing pending it asks for no timer at all. Times are milliseconds
/// of a monotonic clock.
///
/// Deviation from plan §7 ("debounced 200 ms per app name for browsers"): one global 100 ms settle
/// after the first event of a burst. A burst of 20 streams is one or two rounds, and no stream waits
/// longer than the settle, which meets "pinned within 300 ms" with less state than a per-name timer.
#[derive(Debug, Default, Clone)]
pub struct PlaceSchedule {
    audio: bool,
    due: Option<u64>,
}

impl PlaceSchedule {
    /// A burst of streams (a browser opening 20) is one round after this long.
    pub const SETTLE_MS: u64 = 100;
    /// What the TS's 5 s poll gave a pin that failed ("not ready yet").
    pub const RETRY_MS: u64 = 5000;

    /// Audio started (`Status::Running`): run a round now.
    pub fn audio_started(&mut self, now: u64) {
        self.audio = true;
        self.due = Some(now);
    }

    /// Audio stopped: no rounds until it starts again (the TS clears its interval).
    pub fn audio_stopped(&mut self) {
        self.audio = false;
        self.due = None;
    }

    pub fn audio(&self) -> bool {
        self.audio
    }

    /// Something about the apps changed. Ignored while audio is off.
    pub fn poke(&mut self, now: u64) {
        self.at(now + Self::SETTLE_MS);
    }

    /// A pin from the last round failed: try again later (unless a round is due sooner).
    pub fn failed(&mut self, now: u64) {
        self.at(now + Self::RETRY_MS);
    }

    /// A round at `at` (unless one is due sooner). Ignored while audio is off.
    pub fn at(&mut self, at: u64) {
        if self.audio {
            self.due = Some(self.due.map_or(at, |d| d.min(at)));
        }
    }

    /// When to wake up for the next round; `None`: no timer needed.
    pub fn deadline(&self) -> Option<u64> {
        self.due
    }

    /// `true`: run a round now (and the schedule is cleared until the next poke or failure).
    pub fn take_due(&mut self, now: u64) -> bool {
        match self.due {
            Some(d) if d <= now => {
                self.due = None;
                true
            }
            _ => false,
        }
    }
}

/// Plan §7: "Re-pinning is limited to once per stream per minute, so FreeSeries never fights another
/// tool (§12)". `Placer::round` (the TS's rule, golden-tested) wants every misplaced app on its channel
/// at every round; event-driven, that would undo a move made in pavucontrol or KDE within 100 ms, and
/// two tools that both re-pin would ping-pong.
///
/// The guard works per stream (told by `object.serial`, because PipeWire reuses node ids at once,
/// routing-defaults correction 4) and guards what FreeSeries did **not** do: a stream whose
/// `target.object` was set to a live sink by someone else (a tool's move, or WirePlumber restoring the
/// choice of another tool) is left alone for [`RepinGuard::WINDOW_MS`] from that change. What FreeSeries
/// itself wrote is remembered per stream (`wrote`), so its own pins, and a stream FreeSeries pinned
/// long ago, are never held. The first pin of a new stream is never delayed. Audio starting or
/// stopping and a changed `assignments` clear it (`clear`): FreeSeries' own release at Stop leaves
/// nothing to guard, and a user's explicit choice in FreeSeries wins.
#[derive(Debug, Default)]
pub struct RepinGuard {
    /// Per stream serial: the sink serial FreeSeries last pinned it to.
    ours: HashMap<u64, u64>,
    /// Per stream serial: when someone else's move stops being respected (ms).
    held: HashMap<u64, u64>,
}

impl RepinGuard {
    pub const WINDOW_MS: u64 = 60_000;

    /// FreeSeries pinned `stream` to `sink`.
    pub fn wrote(&mut self, stream: u64, sink: u64) {
        self.ours.insert(stream, sink);
    }

    /// `stream`'s `target.object` now names the live sink `sink`. If FreeSeries did not put it there,
    /// somebody else did: hold the stream.
    pub fn seen(&mut self, stream: u64, sink: u64, now: u64) {
        if self.ours.get(&stream) != Some(&sink) {
            self.held.insert(stream, now + Self::WINDOW_MS);
        }
    }

    /// `Some(at)`: do not pin `stream` before `at`.
    pub fn held_until(&mut self, stream: u64, now: u64) -> Option<u64> {
        match self.held.get(&stream) {
            Some(&at) if at > now => Some(at),
            Some(_) => {
                self.held.remove(&stream);
                None
            }
            None => None,
        }
    }

    /// The stream went away.
    pub fn forget(&mut self, stream: u64) {
        self.ours.remove(&stream);
        self.held.remove(&stream);
    }

    /// Hold nothing (audio started or stopped, `assignments` changed). What FreeSeries wrote stays known.
    pub fn clear(&mut self) {
        self.held.clear();
    }
}

// ---------------------------------------------------------------------------------------------------
// The daemon side.

struct Runtime {
    base: Instant,
    placer: Placer,
    schedule: PlaceSchedule,
    guard: RepinGuard,
    /// What the settings said when last looked at, to tell a change that matters.
    assignments: OrdMap<String>,
    source: Option<String>,
}

impl Runtime {
    fn now(&self) -> u64 {
        self.base.elapsed().as_millis() as u64
    }
}

thread_local! {
    static RT: RefCell<Option<Runtime>> = const { RefCell::new(None) };
}

fn with_rt<R>(f: impl FnOnce(&mut Runtime) -> R) -> Option<R> {
    RT.with(|r| r.borrow_mut().as_mut().map(f))
}

fn poke() {
    with_rt(|rt| {
        let now = rt.now();
        rt.schedule.poke(now);
    });
}

/// Start-up (plan §4 step 6, called by `policy::start`): from now on new streams are placed by the
/// daemon while the engine plays.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    let (assignments, source) =
        settings::with(|s| (s.assignments.clone(), s.source.clone())).unwrap_or_default();
    RT.with(|r| {
        *r.borrow_mut() = Some(Runtime {
            base: Instant::now(),
            placer: Placer::default(),
            schedule: PlaceSchedule::default(),
            guard: RepinGuard::default(),
            assignments,
            source,
        })
    });
    if let Some(engine) = cx.engine() {
        let main = cx.main.clone();
        let note = move |s: &Status| {
            let running = matches!(s, Status::Running { .. });
            main.post(move || {
                with_rt(|rt| {
                    let now = rt.now();
                    // Stop releases our pins (follow.rs): nothing of it is somebody else's move.
                    rt.guard.clear();
                    if running {
                        rt.schedule.audio_started(now);
                    } else {
                        rt.schedule.audio_stopped();
                    }
                });
            });
        };
        // Register first, then read: a change between the two is seen by the callback (engine.rs).
        let first = note.clone();
        engine.on_status(Box::new(move |s| note(s)));
        first(&engine.status());
    }
    settings::on_change(|s| {
        with_rt(|rt| {
            if rt.assignments != s.assignments || rt.source != s.source {
                rt.assignments = s.assignments.clone();
                rt.source = s.source.clone();
                rt.guard.clear(); // the user chose in FreeSeries
                let now = rt.now();
                rt.schedule.poke(now);
            }
        });
    });
    let graph = cx.pw.graph.clone();
    cx.pw.observe(move |ev| {
        let relevant = match ev {
            Event::Added {
                kind: Kind::Node,
                id,
            }
            | Event::Info {
                kind: Kind::Node,
                id,
            } => lock(&graph).nodes.get(id).is_some_and(|n| {
                n.is_playback_stream() || crate::pw::registry::Snapshot::is_freeseries(n)
            }),
            Event::Removed(Entry::Node(n)) => {
                with_rt(|rt| rt.guard.forget(n.serial));
                crate::pw::registry::Snapshot::is_freeseries(n)
            }
            Event::Metadata {
                which: Which::Default,
                change: Change::Target(id),
            } => {
                // Someone (or WirePlumber) set a stream's target: note it unless it is our own write.
                let seen = {
                    let g = lock(&graph);
                    g.nodes
                        .get(id)
                        .filter(|n| n.is_playback_stream())
                        .and_then(|n| target_sink(&g, *id).map(|sink| (n.serial, sink)))
                };
                if let Some((stream, sink)) = seen {
                    with_rt(|rt| {
                        if rt.schedule.audio() {
                            let now = rt.now();
                            rt.guard.seen(stream, sink, now);
                        }
                    });
                }
                true
            }
            Event::MetadataBound(Which::Default) | Event::Synced => true,
            _ => false,
        };
        if relevant {
            poke();
        }
    });
    cx.on_iteration(|| {
        let cx = try_cx()?;
        tick(&cx)
    });
    Ok(())
}

fn tick(cx: &Rc<Daemon>) -> Option<Instant> {
    let due = with_rt(|rt| {
        let now = rt.now();
        rt.schedule.take_due(now)
    })?;
    if due {
        round(cx);
    }
    with_rt(|rt| {
        rt.schedule
            .deadline()
            .map(|ms| rt.base + Duration::from_millis(ms))
    })
    .flatten()
}

/// The serial of the live sink a stream's target names (`target.object`, else `target.node`, as
/// WirePlumber and `pinned_sink` read it). `None`: follows the default, or names nothing alive.
fn target_sink(g: &crate::pw::registry::Snapshot, stream: u32) -> Option<u64> {
    use crate::pw::registry::Target;
    let t = g.defaults.targets.get(&stream)?;
    let node = match t.object.as_ref().or(t.node.as_ref())? {
        Target::Serial(s) => g.node_by_serial(*s),
        Target::NodeId(id) => g.nodes.get(id),
        Target::Name(name) => g.node_by_name(name),
        Target::FollowDefault => None,
    }?;
    node.is_sink().then_some(node.serial)
}

/// The channel a node name belongs to (`freeseries-dev.media` of prefix `freeseries-dev`).
fn role_of_channel(prefix: &str, name: &str) -> Option<freeseries::engine::DeviceRole> {
    name.strip_prefix(prefix)?.strip_prefix('.')?.parse().ok()
}

/// Every app with a saved assignment to a channel that exists, with that channel's device id: what each
/// round makes true. Not only the apps `Placer::round` finds off their channel: an app on the plain
/// channel while its Virtual surround is on is off too, and `apps()` shows both as on the channel. Streams
/// that already sit where they should cost no write (`pin_writes`).
fn wanted_pins(
    apps: &[AudioApp],
    channels: &[VirtualChannel],
    assignments: &OrdMap<String>,
) -> Vec<(u32, String)> {
    let extra = channels.get(1..).unwrap_or(&[]);
    apps.iter()
        .filter_map(|a| {
            let key = assignments.get(&a.name)?;
            let c = extra.iter().find(|c| c.key == *key)?;
            (!c.device.id.is_empty()).then(|| (a.pid, c.device.id.clone()))
        })
        .collect()
}

/// One `place()`: list the apps, work out the moves, pin the streams the guard lets through, remember
/// an adoption.
fn round(cx: &Rc<Daemon>) {
    use crate::pw::registry::ID_PREFIX;
    use crate::pw::routing::{MetaWrite, pin_writes};
    let routing = PwRouting::new();
    let Ok(apps) = routing.apps() else { return };
    let devices = loopguard::outputs(&lock(&cx.pw.graph));
    let (assignments, source) =
        settings::with(|s| (s.assignments.clone(), s.source.clone())).unwrap_or_default();
    let channels = super::plan::channels(&devices, source.as_deref());
    let Some((adopted, moves)) = with_rt(|rt| {
        let r = rt.placer.round(&apps, &channels, &assignments);
        (r.assignments, wanted_pins(&apps, &channels, &assignments))
    }) else {
        return;
    };
    if let Some(map) = adopted {
        let mut o = OrdMap::new();
        for (k, v) in map.iter() {
            o.insert(k.to_owned(), Json::Str(v.clone()));
        }
        let mut patch = OrdMap::new();
        patch.insert("assignments".to_owned(), Json::Obj(o));
        match patch_and_announce(&Json::Obj(patch)) {
            Ok(_) => log::info!("placement: adopted the pins already on our channels"),
            Err(e) => log::warn!("placement: {e}"),
        }
    }
    // Per stream: the writes of the streams that are not held, and when the held ones may be pinned.
    let mut writes: Vec<MetaWrite> = Vec::new();
    let mut wrote: Vec<(u64, u64)> = Vec::new();
    let mut streams_pinned = 0usize;
    let mut failed = false;
    let mut retry: Option<u64> = None;
    {
        let g = lock(&cx.pw.graph);
        let own = std::process::id();
        for (pid, device) in &moves {
            let mut name = device.strip_prefix(ID_PREFIX).map(str::to_owned);
            // While the channel's Virtual surround is on, its apps play into the 7.1 sink instead. That
            // sink appears a moment after the helper starts: its node event runs the round again, so
            // nothing is retried (and the app stays where it is until then).
            if let Some(role) = name.as_deref().and_then(|n| role_of_channel(&g.prefix, n))
                && let Some(surround) = crate::pw::spatial::sink_name(role)
            {
                if g.node_by_name(&surround).is_some_and(|n| n.is_sink()) {
                    name = Some(surround);
                } else {
                    continue;
                }
            }
            let sink = name.and_then(|name| {
                g.node_by_name(&name)
                    .filter(|n| n.is_sink())
                    .map(|n| n.serial)
            });
            let ids = streams_of_pid(&g, own, *pid);
            let (Some(sink), false) = (sink, ids.is_empty()) else {
                log::debug!("placement: pid {pid}: no stream or no output yet");
                failed = true;
                continue;
            };
            for id in ids {
                let Some(stream) = g.nodes.get(&id).map(|n| n.serial) else {
                    continue;
                };
                // A stream that already sits right needs no write, so it is neither held nor retried.
                let w = pin_writes(&g, id, sink);
                if w.is_empty() {
                    continue;
                }
                let held = with_rt(|rt| {
                    let now = rt.now();
                    rt.guard.held_until(stream, now)
                })
                .flatten();
                if let Some(at) = held {
                    retry = Some(retry.map_or(at, |t| t.min(at)));
                    continue;
                }
                writes.extend(w);
                wrote.push((stream, sink));
                streams_pinned += 1;
            }
        }
    }
    if !writes.is_empty() {
        let applied = cx
            .pw
            .with_metadata(Which::Default, |md| {
                for w in &writes {
                    md.set_property(w.subject, w.key, w.type_, w.value.as_deref());
                }
            })
            .is_some();
        if applied {
            log::info!("placement: pinned {streams_pinned} stream(s) to their channels");
        } else {
            log::debug!("placement: the default metadata is not there");
            failed = true;
            wrote.clear();
        }
    }
    with_rt(|rt| {
        let now = rt.now();
        for (stream, sink) in wrote {
            rt.guard.wrote(stream, sink);
        }
        if failed {
            rt.schedule.failed(now);
        }
        if let Some(at) = retry {
            rt.schedule.at(at);
        }
    });
}

/// A daemon-side settings patch, told to the window as `settings-changed` with the effective values
/// of the keys it names (what `settings_patch` does for the window's own patches), so the window's
/// store does not keep, and later send back, the old values.
pub(crate) fn patch_and_announce(patch: &Json) -> Result<bool, String> {
    let changed = settings::patch(patch)?;
    if changed
        && let Json::Obj(keys) = patch
        && let Some(ui) = crate::ipc::ui_client()
        && let Some(Json::Obj(mut now)) =
            settings::with(|s| s.to_json()).and_then(|j| Json::parse(&j))
    {
        let mut out = OrdMap::new();
        for (k, _) in keys.iter() {
            if let Some(v) = now.remove(k) {
                out.insert(k.to_owned(), v);
            }
        }
        if let Ok(raw) =
            serde_json::value::RawValue::from_string(super::jsnum::to_js_string(&Json::Obj(out)))
        {
            crate::ipc::send_event_raw(ui, "settings-changed", &raw);
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use freeseries::engine::DeviceInfo;

    const SETTLE: u64 = PlaceSchedule::SETTLE_MS;

    fn app(pid: u32, name: &str, device: Option<&str>) -> AudioApp {
        AudioApp {
            pid,
            name: name.into(),
            path: String::new(),
            device: device.map(Into::into),
        }
    }

    fn channel(key: &str, id: &str) -> VirtualChannel {
        VirtualChannel {
            key: key.into(),
            label: key.into(),
            device: DeviceInfo {
                id: id.into(),
                name: String::new(),
                channels: 2,
                sample_rate: 48000,
                spatial: false,
                role: None,
                usb: None,
            },
        }
    }

    #[test]
    fn audio_start_runs_a_round_at_once_then_asks_for_no_timer() {
        let mut s = PlaceSchedule::default();
        assert_eq!(s.deadline(), None);
        s.audio_started(1000);
        assert_eq!(s.deadline(), Some(1000));
        assert!(s.take_due(1000));
        assert_eq!(s.deadline(), None, "nothing pending: no timer, no wakeup");
        assert!(!s.take_due(5000));
    }

    #[test]
    fn nothing_runs_while_audio_is_off() {
        let mut s = PlaceSchedule::default();
        s.poke(0);
        s.failed(0);
        s.at(5);
        assert_eq!(s.deadline(), None);
        s.audio_started(10);
        s.audio_stopped();
        s.poke(20);
        assert_eq!(s.deadline(), None);
    }

    /// WP22: a new stream is pinned within 300 ms; a burst of 20 browser streams is debounced.
    #[test]
    fn a_burst_is_a_few_rounds_and_every_stream_waits_at_most_the_settle() {
        let mut s = PlaceSchedule::default();
        s.audio_started(0);
        assert!(s.take_due(0));
        let mut rounds = Vec::new();
        let mut waiting: Vec<u64> = Vec::new();
        let mut worst = 0;
        // 20 streams, one every 10 ms from t=1000; the loop wakes at each deadline (1 ms resolution).
        for t in 1000..2000u64 {
            if t < 1200 && t % 10 == 0 {
                s.poke(t);
                waiting.push(t);
            }
            if s.take_due(t) {
                rounds.push(t);
                worst = waiting.iter().map(|w| t - w).max().unwrap_or(0).max(worst);
                waiting.clear();
            }
        }
        assert!(waiting.is_empty());
        assert_eq!(
            rounds,
            [1000 + SETTLE, 1110 + SETTLE],
            "20 streams in 190 ms: two rounds"
        );
        assert!(worst <= SETTLE && SETTLE < 300, "worst wait {worst} ms");
        assert_eq!(s.deadline(), None);
    }

    #[test]
    fn a_failed_pin_is_retried_like_the_ts_poll_and_a_poke_comes_first() {
        let mut s = PlaceSchedule::default();
        s.audio_started(0);
        assert!(s.take_due(0));
        s.failed(0);
        assert_eq!(s.deadline(), Some(PlaceSchedule::RETRY_MS));
        s.poke(100);
        assert_eq!(s.deadline(), Some(100 + SETTLE));
        assert!(s.take_due(100 + SETTLE));
        s.failed(200);
        s.poke(300);
        s.failed(400);
        assert_eq!(s.deadline(), Some(300 + SETTLE), "the earliest wins");
    }

    #[test]
    fn only_what_somebody_else_did_is_held_for_a_minute_per_stream() {
        let mut g = RepinGuard::default();
        assert_eq!(g.held_until(7, 0), None, "a new stream is never delayed");
        g.wrote(7, 100);
        g.seen(7, 100, 1000); // our own pin coming back as an event
        assert_eq!(g.held_until(7, 1000), None);
        g.seen(7, 200, 2000); // someone moved it
        assert_eq!(g.held_until(7, 2001), Some(2000 + RepinGuard::WINDOW_MS));
        assert_eq!(
            g.held_until(8, 2001),
            None,
            "another stream of the app is free"
        );
        g.seen(9, 200, 3000); // WirePlumber restored a choice of another tool on a stream we never pinned
        assert_eq!(g.held_until(9, 3001), Some(3000 + RepinGuard::WINDOW_MS));
        assert_eq!(
            g.held_until(7, 2000 + RepinGuard::WINDOW_MS),
            None,
            "after the minute it may be pinned again"
        );
        g.clear();
        assert_eq!(g.held_until(9, 3001), None);
        g.seen(7, 100, 5000);
        assert_eq!(
            g.held_until(7, 5001),
            None,
            "ours stays known after a clear"
        );
        g.forget(7);
        g.seen(7, 100, 6000);
        assert!(
            g.held_until(7, 6001).is_some(),
            "a forgotten stream is a new one"
        );
    }

    #[test]
    fn the_mixer_shows_an_app_once_on_the_channel_it_is_pinned_to() {
        let channels = [channel("main", "pw:main"), channel("media", "pw:media")];
        let apps = [
            app(1, "Firefox", Some("pw:media")),
            app(2, "Firefox", None),
            app(3, "Game", None),
            app(4, "Mpv", Some("pw:elsewhere")),
        ];
        assert_eq!(app_names(&apps), ["Firefox", "Game", "Mpv"]);
        assert_eq!(strip_of(&apps, &channels, "Firefox"), 1);
        assert_eq!(
            strip_of(&apps, &channels, "Mpv"),
            0,
            "not on a channel: main"
        );
        assert_eq!(
            strip_apps(&apps, &channels),
            vec![vec!["Game", "Mpv"], vec!["Firefox"]]
        );
        let pins: Vec<_> = move_pins(&apps, &channels, "Firefox", 1).collect();
        assert_eq!(pins, [(1, Some("pw:media")), (2, Some("pw:media"))]);
        let pins: Vec<_> = move_pins(&apps, &channels, "Firefox", 0).collect();
        assert_eq!(pins, [(1, None), (2, None)], "the main channel unpins");
    }

    #[test]
    fn assigning_moves_the_entry_to_the_end_and_main_is_not_stored() {
        let mut a = OrdMap::new();
        assign(&mut a, "A", "media");
        assign(&mut a, "B", "chat");
        assign(&mut a, "A", "chat");
        assert_eq!(
            a.iter().map(|(k, v)| (k, v.as_str())).collect::<Vec<_>>(),
            [("B", "chat"), ("A", "chat")]
        );
        assign(&mut a, "B", "main");
        assert_eq!(a.len(), 1);
    }
}
