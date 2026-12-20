//! owned by WP12: The mic path: capture, `mic::Voice` on the data thread, `freeseries.mic` as the virtual source.
//!
//! Adopted from the verified pre-work `mic/src/bin/fs-mic.rs` (plan §9, with the verifier's fixes), on
//! top of WP08's `Filter` and `Links` and WP06's registry snapshot.
//!
//! - **The voice filter** `freeseries.voice` has two F32 mono ports, `in_MONO` and `out_MONO`, and
//!   `node.passive=true` unless the mic meters, the analyser or "hear yourself" need it (D7). Its `process`
//!   hands whatever quantum the graph runs at to `mic::Voice::process` (a fixed FIFO, 480 samples of
//!   constant delay, plus RNNoise's own 480 at strength > 0). No allocation, lock, log or syscall there.
//! - **The links** (§6.2): the source's first output port (by the node-local `port.id`, monitor ports
//!   included, because the capture ports of an `Audio/Source/Virtual` are monitor-flagged) to `in_MONO`,
//!   `out_MONO` to `freeseries.mic:input_MONO`, and with "hear yourself" `out_MONO` to the first two
//!   playback ports of the chosen sink. When `from` is a sink (measurement mode, `o<n>` on Windows) its
//!   first output port is `monitor_FL`, so the same rule gives `<sink>:monitor_FL -> in_MONO`.
//! - **Passive toggle** (pre-work C2): `node.passive` is read by the server when a link is created, so
//!   after `set_passive` the links are dropped, a core sync waits for the server to destroy them, and
//!   they are made again.
//! - **RNNoise lifecycle**: the state exists only while the strength is above 0. It is allocated on the
//!   main loop, swapped in on the data loop (`Filter::invoke`), and freed on the main loop with a
//!   `malloc_trim`. Before the first state goes in, the data thread runs `mic::warm_up` once on a
//!   throwaway state (nnnoiseless plans its FFTs in thread-local caches; the first frame on a thread
//!   allocates, pre-work correction 4).
//! - **Loss** (`on_lost`): the source node going away, the voice filter erroring, or a rate change makes
//!   the session end. A source that is not there returns `NotPresent` ("the microphone isn't plugged in"),
//!   and the open waits for a node or port to appear (no timer). Any other failure is retried on a timer
//!   that doubles from `RETRY` (2 s) to `RETRY_MAX` (60 s). One loop timer serves the retry and the
//!   meter lease; it is armed only while one of them is due.
//! - **Hold at unity**: a Props listener on `freeseries.mic` puts `channelVolumes` (and `volume`) back to
//!   1.0 when an app's automatic gain control lowers them, and logs that once. Mute is respected.
//!
//! Main loop only, except the `Dsp` and the `Stats` atomics (data thread).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};

use freeseries::engine::{DeviceInfo, DeviceRole};
use freeseries::mic::{Denoiser, RNNOISE_RATE, Settings, Voice, warm_up};
use libspa::pod::serialize::PodSerializer;
use libspa::pod::{Object, Property, Value, ValueArray};
use pipewire as pw;
use pw::properties::properties;
use pw::spa::param::ParamType;
use pw::spa::sys::spa_io_position;

use super::filter::{Dir, Dsp, Filter, PortSpec, Ports, State, mxcsr};
use super::links::{End, LinkSet, Links, Want};
use super::metadata::{Change, Which};
use super::props;
use super::registry::{Entry, ID_PREFIX, Kind, Node, Shared, Snapshot, lock};
use super::{Event, Pw};
use crate::daemon::{Daemon, ExitReason, ExitStage, Waker};
use crate::paths::Instance;

/// RNNoise's state type, named through `Denoiser`: the daemon does not depend on nnnoiseless itself.
type DenoiseState = <Denoiser as std::ops::Deref>::Target;

/// Test-only negative control: skip the data thread's RNNoise warm-up, so that a test can show the first
/// frame then allocates there. Never set in the daemon.
#[doc(hidden)]
pub static SKIP_WARM_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How long a failed open waits before it tries again.
pub const RETRY: Duration = Duration::from_secs(2);
/// The longest wait of the backed-off retry.
pub const RETRY_MAX: Duration = Duration::from_secs(60);
/// A `mic_level` or `mic_spectrum` call keeps the voice active (meters) for this long.
pub const METER_LEASE: Duration = Duration::from_secs(3);
/// After a node or port appears while the mic waits for its source, the open is tried this soon.
const POKE: Duration = Duration::from_millis(50);

/// What the UI shows when RNNoise is asked for but the graph does not run at 48 kHz (§6.6).
pub const NEEDS_48K: &str = "Noise reduction needs 48 kHz";

/// The text the UI shows for a source that is not there. The Windows HRESULT matching at lib.rs:362
/// is replaced by `MicError::NotPresent`.
pub const NOT_PRESENT: &str = "the microphone isn't plugged in";

/// Why the mic path could not open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicError {
    /// The source node (or its ports) is not in the graph.
    NotPresent,
    Other(String),
}

impl std::fmt::Display for MicError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            MicError::NotPresent => f.write_str(NOT_PRESENT),
            MicError::Other(e) => f.write_str(e),
        }
    }
}

/// What the data thread counts. Plain atomics: no syscall, no allocation.
#[derive(Default)]
pub struct Stats {
    pub cycles: AtomicU64,
    /// Cycles at a graph rate other than the session's (they pass the input through).
    pub rate_mismatch: AtomicU64,
    /// Cycles with no input buffer (an unlinked or silent source).
    pub null_in: AtomicU64,
    pub quantum: AtomicU32,
    /// The graph rate of the last cycle.
    pub rate: AtomicU32,
    /// MXCSR as seen inside `process` on the first cycle (FTZ and DAZ, plan §6.1).
    pub mxcsr: AtomicU32,
    /// The data thread has asked the main loop to reopen at the rate it saw (once per session).
    pub signalled: AtomicBool,
}

/// The voice filter's real-time state.
struct VoiceDsp {
    voice: Box<Voice>,
    settings: Arc<Settings>,
    rate: u32,
    stats: Arc<Stats>,
    /// One eventfd write to the main loop (no allocation, no lock).
    waker: Arc<Waker>,
}

impl Dsp for VoiceDsp {
    fn process(&mut self, ports: &Ports<'_>, n: u32, pos: &spa_io_position) {
        let s = &*self.stats;
        if s.cycles.fetch_add(1, Relaxed) == 0 {
            s.mxcsr.store(mxcsr(), Relaxed);
        }
        s.quantum.store(n, Relaxed);
        s.rate.store(pos.clock.rate.denom, Relaxed);
        let input = ports.input(0);
        if input.is_none() {
            s.null_in.fetch_add(1, Relaxed);
        }
        let out = ports.output(0);
        if pos.clock.rate.denom != self.rate {
            // The graph rate changed under us: ask the main loop (once) to reopen at the new one. Until
            // then the output is silent: the gain, EQ and limiter are built for the old rate, and a raw
            // pass-through would leak the unprocessed voice.
            s.rate_mismatch.fetch_add(1, Relaxed);
            if !s.signalled.swap(true, Relaxed) {
                self.waker.wake();
            }
            if let Some(out) = out {
                out.fill(0.0);
            }
            return;
        }
        match out {
            Some(out) => self.voice.process(&self.settings, input, out),
            None => {
                // Nobody takes the output (only the meter or the analyser): still run, in blocks.
                let mut scratch = [0f32; 256];
                let mut at = 0;
                while at < n as usize {
                    let c = (n as usize - at).min(scratch.len());
                    self.voice.process(
                        &self.settings,
                        input.map(|i| &i[at..at + c]),
                        &mut scratch[..c],
                    );
                    at += c;
                }
            }
        }
    }
}

/// The route the user set: `from` and `monitor` are `pw:<node.name>` ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub from: String,
    pub monitor: Option<String>,
}

/// A live voice filter and its links.
struct Session {
    filter: Filter<VoiceDsp>,
    /// `None` between a passive toggle and the sync that lets them be made again, and before the
    /// filter has a node id.
    links: Option<LinkSet>,
    wants: Vec<Want>,
    /// The source node's global id.
    source_id: u32,
    rate: u32,
    passive: bool,
    warmed: bool,
    has_denoiser: bool,
    /// The filter has been PAUSED or STREAMING: an UNCONNECTED after that is a loss.
    up: bool,
    stats: Arc<Stats>,
    /// Bumped by every session: a sync from an older one does nothing.
    id: u64,
}

impl Session {
    /// Makes the links once the filter has a node id: the placeholder in the wants becomes it.
    fn make_links(&mut self, links: &Rc<Links>) {
        let id = self.filter.node_id();
        if id == u32::MAX {
            return;
        }
        self.wants = self.wants.iter().map(|w| bind_voice(w, id)).collect();
        self.links = Some(links.add(self.wants.clone(), None));
    }
}

/// The bound `freeseries.mic` node whose Props we watch.
struct MicNode {
    id: u32,
    proxy: pw::node::Node,
    _listener: pw::node::NodeListener,
}

#[derive(Default)]
struct Inner {
    route: Option<Route>,
    session: Option<Session>,
    error: Option<String>,
    analysing: bool,
    next_session: u64,
    mic_node: Option<MicNode>,
}

/// The mic path. One per daemon (`get()`).
pub struct MicPath {
    me: Weak<MicPath>,
    instance: Instance,
    core: pw::core::CoreRc,
    registry: pw::registry::RegistryRc,
    graph: Shared,
    links: Rc<Links>,
    lp: &'static pw::loop_::Loop,
    settings: Arc<Settings>,
    inner: RefCell<Inner>,
    /// The next open attempt, if one is due.
    retry_at: Cell<Option<Instant>>,
    /// The wait before the next timed retry of a failure that is not "source absent": 2 s, doubling to
    /// `RETRY_MAX`; back to `RETRY` when the route is set, when the source is absent, or when a session
    /// that was lost had been up for `RETRY_MAX` (an open alone proves nothing: a node that is destroyed
    /// as soon as it appears must not be reopened every 2 s).
    backoff: Cell<Duration>,
    /// When the current session opened.
    opened_at: Cell<Option<Instant>>,
    /// While set and in the future, a meter user keeps the voice active.
    meter_until: Cell<Option<Instant>>,
    /// The voice filter reported an error (set from its state callback, handled on the timer).
    /// `(session, why)` of a filter failure to handle on the next timer tick.
    failed: RefCell<Option<(u64, String)>>,
    waker: Arc<Waker>,
    timer: RefCell<Option<pw::loop_::TimerSource<'static>>>,
    /// Sync seqs waiting to remake a session's links: (seq, session id).
    syncs: RefCell<Vec<(pw::spa::utils::result::AsyncSeq, u64)>>,
    props_state: Cell<props::State>,
    said_hold: Cell<bool>,
    /// How many times `open` ran (the retries of a source that is not there).
    attempts: Cell<u32>,
    /// The rate the next open should use, when the data thread has seen one the metadata does not say.
    rate_hint: Cell<Option<u32>>,
    _core_listener: RefCell<Option<pw::core::Listener>>,
}

thread_local! {
    static MIC: RefCell<Option<Rc<MicPath>>> = const { RefCell::new(None) };
}

/// The daemon's mic path (main thread), once `start` has run.
pub fn get() -> Option<Rc<MicPath>> {
    MIC.with(|m| m.borrow().clone())
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
/// Needs `pw::links::start` to have run. Opens nothing: the UI's `set_mic` does.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let links = super::links::get().ok_or("the link reconciler is not running")?;
    let mic = MicPath::new(&cx.pw, links, cx.instance);
    MIC.with(|m| *m.borrow_mut() = Some(mic));
    // The voice filter and its links go before the connection does. After a lost server there is
    // nothing to say to it.
    cx.on_exit(ExitStage::Headset, |reason| {
        if reason != ExitReason::PipeWireGone
            && let Some(mic) = MIC.with(|m| m.borrow_mut().take())
        {
            mic.shutdown();
        }
    });
    Ok(())
}

/// The first output port of a node, by the node-local `port.id` (the global id breaks ties): the
/// capture port of channel 0, which is Windows' `f[0]`. Monitor ports count (see the module doc).
pub fn first_out_port(g: &Snapshot, node: u32) -> Option<String> {
    g.ports_of(node)
        .filter(|p| p.out)
        .min_by_key(|p| (p.local_id.unwrap_or(u32::MAX), p.id))
        .map(|p| p.name.clone())
}

/// The first two playback ports of a sink, by `port.id`: where "hear yourself" plays (FL and FR, or
/// whatever the sink calls its first two).
pub fn first_playback_ports(g: &Snapshot, node: u32) -> Vec<String> {
    let mut v: Vec<_> = g.ports_of(node).filter(|p| !p.out && !p.monitor).collect();
    v.sort_by_key(|p| (p.local_id.unwrap_or(u32::MAX), p.id));
    v.into_iter().take(2).map(|p| p.name.clone()).collect()
}

/// The microphones of the graph (§9): `Audio/Source` and other `Audio/Source/Virtual` nodes that are
/// not FreeSeries'. Ids are `pw:<node.name>`. Monitors are ports here, not nodes, so none appear.
pub fn mics_in(g: &Snapshot) -> Vec<DeviceInfo> {
    g.nodes
        .values()
        .filter(|n| {
            matches!(
                n.media_class.as_deref(),
                Some("Audio/Source" | "Audio/Source/Virtual")
            ) && !n.name.is_empty()
                && !Snapshot::is_freeseries(n)
        })
        .filter_map(|n| {
            let channels = g.ports_of(n.id).filter(|p| p.out).count();
            (channels > 0).then(|| DeviceInfo {
                id: format!("{ID_PREFIX}{}", n.name),
                name: n.label().to_string(),
                channels: channels.min(u16::MAX as usize) as u16,
                sample_rate: g.rate(),
                ..Default::default()
            })
        })
        .collect()
}

/// `freeseries.mic` as `list_mics` shows it (`role: "mic"`, which the UI's `isCable` hides), if it exists.
pub fn own_mic_in(g: &Snapshot, instance: Instance) -> Option<DeviceInfo> {
    let n = g.node_by_name(&instance.node_name("mic"))?;
    Some(DeviceInfo {
        id: format!("{ID_PREFIX}{}", n.name),
        name: n.label().to_string(),
        channels: 1,
        sample_rate: g.rate(),
        role: Some(DeviceRole::Mic),
        ..Default::default()
    })
}

/// Does this Props state need putting back to unity? Mute never does.
pub fn needs_unity(s: &props::State) -> bool {
    (s.volume - 1.0).abs() > 1e-4 || (s.channel_volume - 1.0).abs() > 1e-4
}

/// The Props pod that sets volume and channelVolumes of the mono mic to 1.0.
fn unity_pod() -> Result<Vec<u8>, String> {
    let list = vec![
        Property::new(libspa_sys::SPA_PROP_volume, Value::Float(1.0)),
        Property::new(
            libspa_sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(vec![1.0])),
        ),
    ];
    let object = Value::Object(Object {
        type_: libspa_sys::SPA_TYPE_OBJECT_Props,
        id: libspa_sys::SPA_PARAM_Props,
        properties: list,
    });
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &object)
        .map(|(c, _)| c.into_inner())
        .map_err(|e| format!("{e:?}"))
}

impl MicPath {
    /// Creates the mic path and subscribes it to the graph. It opens nothing.
    pub fn new(pw: &Pw, links: Rc<Links>, instance: Instance) -> Rc<MicPath> {
        let mic = Rc::new_cyclic(|me: &Weak<MicPath>| {
            let signal_weak = me.clone();
            MicPath {
                me: me.clone(),
                instance,
                core: pw.core.clone(),
                registry: pw.registry.clone(),
                graph: pw.graph.clone(),
                links,
                lp: pw.lp,
                settings: Arc::new(Settings::default()),
                inner: RefCell::default(),
                retry_at: Cell::new(None),
                backoff: Cell::new(RETRY),
                opened_at: Cell::new(None),
                meter_until: Cell::new(None),
                failed: RefCell::new(None),
                waker: Arc::new(Waker::new(
                    pw.lp,
                    Box::new(move || {
                        if let Some(mic) = signal_weak.upgrade() {
                            mic.check_rate();
                        }
                    }),
                )),
                timer: RefCell::new(None),
                syncs: RefCell::default(),
                props_state: Cell::new(props::State::default()),
                said_hold: Cell::new(false),
                attempts: Cell::new(0),
                rate_hint: Cell::new(None),
                _core_listener: RefCell::new(None),
            }
        });
        // The daemon starts the mic at strength 0: no RNNoise state or warm-up until the UI says so.
        mic.settings.set_strength(0.0);
        let weak = mic.me.clone();
        let listener = pw
            .core
            .add_listener_local()
            .done({
                let weak = weak.clone();
                move |id, seq| {
                    if id != pw::core::PW_ID_CORE {
                        return;
                    }
                    if let Some(mic) = weak.upgrade() {
                        mic.synced(seq);
                    }
                }
            })
            .register();
        *mic._core_listener.borrow_mut() = Some(listener);
        pw.observe(move |ev| {
            if let Some(mic) = weak.upgrade() {
                mic.on_event(ev);
            }
        });
        mic.watch_own_node();
        mic
    }

    /// How many times the open was tried (a retry counts).
    pub fn open_attempts(&self) -> u32 {
        self.attempts.get()
    }

    pub fn settings(&self) -> &Arc<Settings> {
        &self.settings
    }

    /// The data thread's counters of the live session.
    pub fn stats(&self) -> Option<Arc<Stats>> {
        self.inner
            .borrow()
            .session
            .as_ref()
            .map(|s| s.stats.clone())
    }

    /// `(running, error)` for `mic_snapshot`: a live session, and what went wrong last.
    pub fn snapshot(&self) -> (bool, Option<String>) {
        // The UI asks every now and then: the cheap moment to notice that the graph runs at another rate.
        self.check_rate();
        let i = self.inner.borrow();
        (i.session.is_some(), i.error.clone())
    }

    /// The route, if the mic is on.
    pub fn route(&self) -> Option<Route> {
        self.inner.borrow().route.clone()
    }

    /// Does the voice filter run its own `node.passive=false` now?
    pub fn is_active(&self) -> bool {
        self.inner
            .borrow()
            .session
            .as_ref()
            .is_some_and(|s| !s.passive)
    }

    /// The graph node id of the voice filter, once it has one.
    pub fn voice_node_id(&self) -> Option<u32> {
        self.inner
            .borrow()
            .session
            .as_ref()
            .map(|s| s.filter.node_id())
            .filter(|id| *id != u32::MAX)
    }

    /// `(links made, links negotiated, links wanted)`, if a session exists.
    pub fn link_summary(&self) -> Option<(usize, usize, usize)> {
        self.inner
            .borrow()
            .session
            .as_ref()
            .and_then(|s| s.links.as_ref().map(|l| l.summary()))
    }

    pub fn has_denoiser(&self) -> bool {
        self.inner
            .borrow()
            .session
            .as_ref()
            .is_some_and(|s| s.has_denoiser)
    }

    pub fn mics(&self) -> Vec<DeviceInfo> {
        mics_in(&lock(&self.graph))
    }

    /// `list_mics`: the microphones, then `freeseries.mic` itself if it exists.
    pub fn list_mics(&self) -> Vec<DeviceInfo> {
        let g = lock(&self.graph);
        let mut v = mics_in(&g);
        v.extend(own_mic_in(&g, self.instance));
        v
    }

    /// `set_mic`: `from` a microphone (or a sink, for measurement mode) and, to hear yourself,
    /// `monitor` a sink. `None` stops the path. `Err(NotPresent)` when the source is not there; the
    /// route stays and the open is tried again when a node or port appears (no timer).
    pub fn set_route(&self, route: Option<Route>) -> Result<(), MicError> {
        self.close();
        self.opened_at.set(None);
        self.retry_at.set(None);
        self.backoff.set(RETRY);
        let on = route.is_some();
        {
            let mut i = self.inner.borrow_mut();
            i.route = route;
            i.error = None;
        }
        if !on {
            self.rearm();
            return Ok(());
        }
        let r = self.try_open();
        self.rearm();
        r
    }

    /// RNNoise's share (0 off, 1 all), with the state's lifecycle (module doc).
    pub fn set_strength(&self, strength: f32) {
        let strength = strength.clamp(0.0, 1.0);
        let enable = strength > 0.0;
        if enable {
            self.ensure_denoiser();
            self.settings.set_strength(strength);
        } else {
            self.settings.set_strength(0.0);
            self.drop_denoiser();
        }
    }

    pub fn set_volume_db(&self, db: f32) {
        self.settings.set_volume_db(db);
    }

    pub fn set_analysing(&self, on: bool) {
        self.inner.borrow_mut().analysing = on;
        self.settings.set_analysing(on);
        self.sync_active();
    }

    /// `mic_level`: the peak since the last call. Also says a meter is looking, which keeps the voice
    /// (and so the real mic) running for `METER_LEASE`.
    pub fn level(&self) -> f32 {
        self.lease_meter();
        self.settings.meter.take()
    }

    /// `mic_spectrum`: also a meter use.
    pub fn spectrum(&self, bands: usize) -> Option<Vec<f32>> {
        self.lease_meter();
        self.settings.spectrum(bands.clamp(8, 256))
    }

    fn lease_meter(&self) {
        let was = self.meter_until.get().is_some_and(|t| t > Instant::now());
        self.meter_until.set(Some(Instant::now() + METER_LEASE));
        if !was {
            self.sync_active();
        }
        self.rearm();
    }

    /// Whether the voice must be scheduled without a consumer: "hear yourself", the analyser, a meter.
    fn wants_active(&self) -> bool {
        let i = self.inner.borrow();
        i.analysing
            || i.route.as_ref().is_some_and(|r| r.monitor.is_some())
            || self.meter_until.get().is_some_and(|t| t > Instant::now())
    }

    /// Makes the filter's passivity match `wants_active`, relinking when it changes (pre-work C2).
    fn sync_active(&self) {
        let passive = !self.wants_active();
        let sync = {
            let mut i = self.inner.borrow_mut();
            let Some(s) = i.session.as_mut() else { return };
            if s.passive == passive {
                return;
            }
            s.passive = passive;
            s.filter.set_passive(passive);
            s.links = None; // dropped: the server destroys the links
            log::debug!("mic: voice {}", if passive { "passive" } else { "active" });
            s.id
        };
        match self.core.sync(0) {
            Ok(seq) => self.syncs.borrow_mut().push((seq, sync)),
            Err(e) => {
                log::warn!("core sync failed: {e}");
                self.remake_links(sync);
            }
        }
    }

    fn synced(&self, seq: pw::spa::utils::result::AsyncSeq) {
        let id = {
            let mut s = self.syncs.borrow_mut();
            let Some(i) = s.iter().position(|(q, _)| *q == seq) else {
                return;
            };
            s.remove(i).1
        };
        self.remake_links(id);
    }

    /// Makes the session's links again, if it is still the session `id`.
    fn remake_links(&self, id: u64) {
        let mut i = self.inner.borrow_mut();
        let Some(s) = i.session.as_mut().filter(|s| s.id == id) else {
            return;
        };
        if s.links.is_none() {
            s.make_links(&self.links);
        }
    }

    /// Tears the session down (filter, links). Keeps the route.
    fn close(&self) {
        self.opened_at.set(None);
        let s = self.inner.borrow_mut().session.take();
        if let Some(s) = s {
            // Links first (their proxies), then the filter; both destroy their objects.
            let Session { filter, links, .. } = s;
            drop(links);
            drop(filter);
            unsafe { libc::malloc_trim(0) };
        }
    }

    /// The mic path ends with the daemon.
    fn shutdown(&self) {
        self.retry_at.set(None);
        self.close();
        let mut i = self.inner.borrow_mut();
        i.route = None;
        i.mic_node = None;
        *self.timer.borrow_mut() = None;
    }

    /// Opens the session for the stored route. Not for the data thread.
    fn try_open(&self) -> Result<(), MicError> {
        self.attempts.set(self.attempts.get() + 1);
        let result = self.open();
        let route = self.inner.borrow().route.is_some();
        match &result {
            Ok(()) => {
                self.inner.borrow_mut().error = None;
                self.retry_at.set(None);
                if self.inner.borrow().session.is_some() && self.opened_at.get().is_none() {
                    self.opened_at.set(Some(Instant::now()));
                }
            }
            Err(e) => {
                let text = e.to_string();
                let mut i = self.inner.borrow_mut();
                if i.error.as_ref() != Some(&text) {
                    log::warn!("mic: {text} (said once)");
                }
                i.error = Some(text);
                drop(i);
                self.schedule_retry(route, *e == MicError::NotPresent);
            }
        }
        result
    }

    fn open(&self) -> Result<(), MicError> {
        let Some(route) = self.inner.borrow().route.clone() else {
            return Ok(());
        };
        if self.inner.borrow().session.is_some() {
            return Ok(());
        }
        let name = |id: &str| {
            id.strip_prefix(ID_PREFIX)
                .map(str::to_string)
                .ok_or_else(|| MicError::Other(format!("not a device id: {id}")))
        };
        let source = name(&route.from)?;
        let (source_id, first, rate, mic_name, monitor_wants) = {
            let g = lock(&self.graph);
            let n = g.node_by_name(&source).ok_or(MicError::NotPresent)?;
            let first = first_out_port(&g, n.id).ok_or(MicError::NotPresent)?;
            let monitor_wants = match &route.monitor {
                None => Vec::new(),
                Some(m) => {
                    let m = name(m)?;
                    let ports = g
                        .node_by_name(&m)
                        .map(|n| first_playback_ports(&g, n.id))
                        .filter(|p| !p.is_empty())
                        .unwrap_or_else(|| vec!["playback_FL".into(), "playback_FR".into()]);
                    ports.into_iter().map(|p| (m.clone(), p)).collect()
                }
            };
            (
                n.id,
                first,
                self.rate_hint.take().unwrap_or_else(|| g.rate()),
                self.instance.node_name("mic"),
                monitor_wants,
            )
        };
        let voice_name = self.instance.node_name("voice");
        let want_denoiser = self.settings.strength() > 0.0 && rate == RNNOISE_RATE;
        let denoiser: Option<Denoiser> = want_denoiser.then(DenoiseState::new);
        let has_denoiser = denoiser.is_some();
        let voice = Voice::new(&self.settings, rate, denoiser);
        let stats = Arc::new(Stats::default());
        let passive = !self.wants_active();
        let (session_id, weak) = {
            let mut i = self.inner.borrow_mut();
            i.next_session += 1;
            (i.next_session, self.me.clone())
        };
        let props = properties! {
            "node.name" => voice_name.as_str(),
            "node.description" => "FreeSeries Voice",
            "media.type" => "Audio",
            "media.category" => "Filter",
            "media.role" => "DSP",
            "node.autoconnect" => "false",
            "node.passive" => if passive { "true" } else { "false" },
            "freeseries.role" => "voice",
        };
        let ports = [
            PortSpec {
                dir: Dir::In,
                name: "in_MONO",
                channel: "MONO",
            },
            PortSpec {
                dir: Dir::Out,
                name: "out_MONO",
                channel: "MONO",
            },
        ];
        let dsp = VoiceDsp {
            voice,
            settings: self.settings.clone(),
            rate,
            stats: stats.clone(),
            waker: self.waker.clone(),
        };
        let filter = Filter::new(
            &self.core,
            &voice_name,
            props,
            &ports,
            dsp,
            Some(Box::new(move |state, err| {
                if let Some(mic) = weak.upgrade() {
                    mic.on_filter_state(session_id, state, err);
                }
            })),
        )
        .map_err(MicError::Other)?;
        let mut wants = vec![
            Want::on_nodes(End::Name(source), &first, End::Id(u32::MAX), "in_MONO"),
            Want::on_nodes(
                End::Id(u32::MAX),
                "out_MONO",
                End::Name(mic_name),
                "input_MONO",
            ),
        ];
        for (sink, port) in monitor_wants {
            wants.push(Want::on_nodes(
                End::Id(u32::MAX),
                "out_MONO",
                End::Name(sink),
                &port,
            ));
        }
        let warmed = false;
        self.inner.borrow_mut().session = Some(Session {
            filter,
            links: None,
            wants,
            source_id,
            rate,
            passive,
            warmed,
            has_denoiser,
            up: false,
            stats,
            id: session_id,
        });
        if has_denoiser {
            self.warm();
        }
        log::info!(
            "mic: voice open from {} ({} Hz, {})",
            route.from,
            rate,
            if passive { "passive" } else { "active" }
        );
        Ok(())
    }

    /// Runs `warm_up` on the data thread, once per session, before the first RNNoise frame.
    fn warm(&self) {
        let mut i = self.inner.borrow_mut();
        let Some(s) = i.session.as_mut() else { return };
        if s.warmed {
            return;
        }
        if SKIP_WARM_UP.load(std::sync::atomic::Ordering::Relaxed) {
            s.warmed = true;
            return;
        }
        let mut scratch = DenoiseState::new();
        // Allocated here, run on the data thread, freed here.
        let ran = s.filter.invoke(|_| warm_up(&mut scratch));
        drop(scratch);
        s.warmed = ran;
        if !ran {
            log::warn!("mic: the data loop was not there for the RNNoise warm-up");
        }
    }

    fn ensure_denoiser(&self) {
        let have = {
            let i = self.inner.borrow();
            match i.session.as_ref() {
                None => return,
                Some(s) => s.has_denoiser || s.rate != RNNOISE_RATE,
            }
        };
        if have {
            return;
        }
        self.warm();
        let mut i = self.inner.borrow_mut();
        let Some(s) = i.session.as_mut() else { return };
        let mut slot: Option<Denoiser> = Some(DenoiseState::new());
        if s.filter.invoke(|d| d.voice.swap_denoiser(&mut slot)) {
            s.has_denoiser = slot.is_none();
        }
    }

    fn drop_denoiser(&self) {
        let mut slot: Option<Denoiser> = None;
        {
            let mut i = self.inner.borrow_mut();
            let Some(s) = i.session.as_mut().filter(|s| s.has_denoiser) else {
                return;
            };
            if s.filter.invoke(|d| d.voice.swap_denoiser(&mut slot)) {
                s.has_denoiser = false;
            }
        }
        drop(slot);
        // Gives the state's memory back (pre-work: 64 kB RSS).
        unsafe { libc::malloc_trim(0) };
    }

    /// The voice filter's state, on the main loop.
    fn on_filter_state(&self, session: u64, state: State, err: &str) {
        match state {
            State::Error => {
                log::warn!("mic: the voice filter failed: {err}");
                self.filter_lost(session, format!("the voice filter failed: {err}"));
            }
            State::Unconnected => {
                let up = self
                    .inner
                    .try_borrow()
                    .is_ok_and(|i| i.session.as_ref().is_some_and(|s| s.id == session && s.up));
                if up {
                    self.filter_lost(session, "the voice filter was disconnected".to_string());
                }
            }
            State::Paused | State::Streaming => {
                // The node id is known now: make the links (once).
                if let Ok(mut i) = self.inner.try_borrow_mut()
                    && let Some(s) = i.session.as_mut().filter(|s| s.id == session)
                    && {
                        s.up = true;
                        s.links.is_none()
                    }
                    && !self.syncs.borrow().iter().any(|(_, id)| *id == session)
                {
                    s.make_links(&self.links);
                }
            }
            _ => {}
        }
    }

    /// The filter failed or was disconnected (inside its own callback: handled on the next tick).
    fn filter_lost(&self, session: u64, why: String) {
        *self.failed.borrow_mut() = Some((session, why));
        self.retry_at.set(Some(Instant::now()));
        self.rearm();
    }

    /// The next attempt after a failure. A source that is not there waits for a node or port to appear
    /// (`poke`), with no timer; any other failure retries on a timer with a doubling wait.
    fn schedule_retry(&self, route: bool, not_present: bool) {
        if !route || not_present {
            self.retry_at.set(None);
            self.backoff.set(RETRY);
            return;
        }
        let wait = self.backoff.get();
        self.retry_at.set(Some(Instant::now() + wait));
        self.backoff.set((wait * 2).min(RETRY_MAX));
    }

    /// The source went away, or the filter failed: the session ends and the open is tried again.
    /// `error` is what `mic_snapshot` tells the user.
    fn on_lost(&self, why: &str, error: &str) {
        let had = self.inner.borrow().session.is_some();
        if self
            .opened_at
            .take()
            .is_some_and(|t| t.elapsed() >= RETRY_MAX)
        {
            self.backoff.set(RETRY);
        }
        self.close();
        let mut i = self.inner.borrow_mut();
        if i.route.is_none() {
            return;
        }
        if had {
            log::warn!("mic: {why}: the path is closed");
        }
        i.error = Some(error.to_string());
        drop(i);
        self.schedule_retry(true, error == NOT_PRESENT);
        self.rearm();
    }

    fn on_event(&self, ev: &Event) {
        match ev {
            Event::Removed(Entry::Node(n)) => {
                let lost = {
                    let i = self.inner.borrow();
                    i.session.as_ref().is_some_and(|s| s.source_id == n.id)
                };
                let own = {
                    let i = self.inner.borrow();
                    i.session
                        .as_ref()
                        .is_some_and(|s| s.filter.node_id() == n.id)
                };
                if lost {
                    self.on_lost(&format!("the source {} is gone", n.name), NOT_PRESENT);
                } else if own {
                    self.on_lost(
                        "the voice filter's node was destroyed",
                        "the voice filter was removed",
                    );
                }
                self.unwatch_own_node(n.id);
            }
            Event::Added {
                kind: Kind::Node,
                id,
            } => {
                self.watch_if_own(*id);
                self.poke();
            }
            Event::Added {
                kind: Kind::Port, ..
            } => self.poke(),
            Event::Metadata {
                which: Which::Settings,
                change: Change::Rate,
            } => self.check_rate(),
            _ => {}
        }
    }

    /// A node or port appeared while the mic waits for its source: try soon.
    fn poke(&self) {
        let soon = Instant::now() + POKE;
        match self.retry_at.get() {
            Some(due) if due > soon => {}
            Some(_) => return,
            None => {
                let i = self.inner.borrow();
                if i.route.is_none() || i.session.is_some() {
                    return;
                }
            }
        }
        self.retry_at.set(Some(soon));
        self.rearm();
    }

    /// The data thread saw another graph rate than the session was opened at (it signals once through
    /// the `Waker`; `mic_snapshot` checks too): the session reopens at that rate, because RNNoise needs
    /// 48 kHz (§6.6). Only what the data thread actually runs at counts. The settings metadata is not
    /// consulted: before the first cycle at the new rate it still holds the old one, and a forced rate
    /// the server cannot honour must not leave the voice bypassed.
    fn check_rate(&self) {
        let (session_rate, observed) = {
            let i = self.inner.borrow();
            let Some(s) = i.session.as_ref() else { return };
            (s.rate, s.stats.rate.load(Relaxed))
        };
        let Some(rate) = rate_change(session_rate, observed) else {
            return;
        };
        log::info!(
            "mic: the graph rate is {rate} Hz, the voice ran at {session_rate} Hz: reopening"
        );
        self.rate_hint.set(Some(rate));
        self.close();
        self.retry_at.set(Some(Instant::now()));
        self.rearm();
    }

    /// For `mic_snapshot`: a note when the voice runs but noise reduction cannot (not 48 kHz).
    pub fn notice(&self) -> Option<&'static str> {
        let i = self.inner.borrow();
        let s = i.session.as_ref()?;
        (s.rate != RNNOISE_RATE && self.settings.strength() > 0.0).then_some(NEEDS_48K)
    }

    // ---- hold at unity -------------------------------------------------------------------------------

    fn watch_own_node(&self) {
        let id = lock(&self.graph)
            .node_by_name(&self.instance.node_name("mic"))
            .map(|n| n.id);
        if let Some(id) = id {
            self.watch_if_own(id);
        }
    }

    fn watch_if_own(&self, id: u32) {
        let is_ours = lock(&self.graph)
            .nodes
            .get(&id)
            .is_some_and(|n: &Node| n.name == self.instance.node_name("mic"));
        if !is_ours
            || self
                .inner
                .borrow()
                .mic_node
                .as_ref()
                .is_some_and(|m| m.id == id)
        {
            return;
        }
        let global = pw::registry::GlobalObject {
            id,
            permissions: pw::permissions::PermissionFlags::R
                | pw::permissions::PermissionFlags::W
                | pw::permissions::PermissionFlags::X,
            type_: pw::types::ObjectType::Node,
            version: 3,
            props: None::<&pw::spa::utils::dict::DictRef>,
        };
        let proxy: pw::node::Node = match self.registry.bind(&global) {
            Ok(p) => p,
            Err(e) => return log::warn!("mic: cannot watch freeseries.mic: {e}"),
        };
        self.props_state.set(props::State::default());
        let weak = self.me.clone();
        let listener = proxy
            .add_listener_local()
            .param(move |_seq, pid, _index, _next, pod| {
                if pid != ParamType::Props {
                    return;
                }
                let Some(update) = pod.and_then(|p| props::parse(p.as_bytes())) else {
                    return;
                };
                if let Some(mic) = weak.upgrade() {
                    mic.on_mic_props(update);
                }
            })
            .register();
        proxy.subscribe_params(&[ParamType::Props]);
        self.inner.borrow_mut().mic_node = Some(MicNode {
            id,
            proxy,
            _listener: listener,
        });
    }

    fn unwatch_own_node(&self, id: u32) {
        let mut i = self.inner.borrow_mut();
        if i.mic_node.as_ref().is_some_and(|m| m.id == id) {
            i.mic_node = None;
        }
    }

    /// An app's automatic gain control (or `wpctl`) changed the mic's volume: put it back (Windows'
    /// `hold_at_unity`). Mute is the user's and stays.
    fn on_mic_props(&self, update: props::Update) {
        let mut s = self.props_state.get();
        s.apply(update);
        self.props_state.set(s);
        if !needs_unity(&s) {
            return;
        }
        let Ok(bytes) = unity_pod() else { return };
        let Some(pod) = libspa::pod::Pod::from_bytes(&bytes) else {
            return;
        };
        let Ok(i) = self.inner.try_borrow() else {
            return;
        };
        if let Some(m) = i.mic_node.as_ref() {
            m.proxy.set_param(ParamType::Props, 0, pod);
            if !self.said_hold.replace(true) {
                log::info!(
                    "mic: something lowered FreeSeries Mic's volume to {:.2}: held at 100 % (mute is left alone)",
                    s.volume * s.channel_volume
                );
            }
        }
    }

    // ---- the timer ---------------------------------------------------------------------------------

    /// Arms the loop timer for the earliest of the retry and the end of the meter lease, or disarms it.
    fn rearm(&self) {
        let now = Instant::now();
        let lease = self.meter_until.get().filter(|t| *t > now);
        let next = [self.retry_at.get(), lease].into_iter().flatten().min();
        let mut timer = self.timer.borrow_mut();
        let Some(due) = next else {
            if let Some(t) = timer.as_ref() {
                let _ = t.update_timer(None, None);
            }
            return;
        };
        let weak = self.me.clone();
        let t = timer.get_or_insert_with(|| {
            self.lp.add_timer(move |_| {
                if let Some(mic) = weak.upgrade() {
                    mic.on_timer();
                }
            })
        });
        let _ = t.update_timer(
            Some(
                due.saturating_duration_since(now)
                    .max(Duration::from_millis(1)),
            ),
            None,
        );
    }

    fn on_timer(&self) {
        let now = Instant::now();
        let failed = self.failed.borrow_mut().take();
        if let Some((session, why)) = failed
            && self
                .inner
                .borrow()
                .session
                .as_ref()
                .is_some_and(|s| s.id == session)
        {
            self.on_lost(&why, &why);
        }
        if self.retry_at.get().is_some_and(|t| t <= now) {
            self.retry_at.set(None);
            let _ = self.try_open();
        }
        if self.meter_until.get().is_some_and(|t| t <= now) {
            self.meter_until.set(None);
            self.sync_active();
        }
        self.rearm();
    }
}

/// The rate to reopen at, when the data thread runs at another one than the session was opened at.
pub fn rate_change(session: u32, observed: u32) -> Option<u32> {
    (observed != 0 && observed != session).then_some(observed)
}

/// A want of the voice session with its filter's node id in place of the placeholder.
fn bind_voice(w: &Want, id: u32) -> Want {
    let fix = |e: &End| {
        if *e == End::Id(u32::MAX) {
            End::Id(id)
        } else {
            e.clone()
        }
    };
    Want {
        out_node: fix(&w.out_node),
        out_port: w.out_port.clone(),
        in_node: fix(&w.in_node),
        in_port: w.in_port.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(g: &mut Snapshot, id: u32, name: &str, class: &str, extra: &[(&str, &str)]) {
        let mut p = vec![("node.name", name), ("media.class", class)];
        p.extend_from_slice(extra);
        g.add(Kind::Node, id, p.into_iter());
    }

    fn port(
        g: &mut Snapshot,
        id: u32,
        node: u32,
        name: &str,
        out: bool,
        monitor: bool,
        local: u32,
    ) {
        let (n, l) = (node.to_string(), local.to_string());
        g.add(
            Kind::Port,
            id,
            [
                ("node.id", n.as_str()),
                ("port.name", name),
                ("port.direction", if out { "out" } else { "in" }),
                ("port.monitor", if monitor { "true" } else { "false" }),
                ("port.id", l.as_str()),
            ]
            .into_iter(),
        );
    }

    #[test]
    fn the_first_port_is_the_lowest_local_id_not_the_lowest_global_id() {
        let mut g = Snapshot::new("freeseries");
        node(&mut g, 10, "alsa_input.usb", "Audio/Source", &[]);
        // Global ids are recycled: FR came back with a lower global id than FL.
        port(&mut g, 31, 10, "capture_FR", true, false, 1);
        port(&mut g, 40, 10, "capture_FL", true, false, 0);
        assert_eq!(first_out_port(&g, 10).as_deref(), Some("capture_FL"));
        // An Audio/Source/Virtual's capture port is monitor-flagged and still counts; its input does not.
        node(&mut g, 11, "test.mic", "Audio/Source/Virtual", &[]);
        port(&mut g, 50, 11, "input_MONO", false, false, 0);
        port(&mut g, 51, 11, "capture_MONO", true, true, 1);
        assert_eq!(first_out_port(&g, 11).as_deref(), Some("capture_MONO"));
        // A sink's first output is its monitor_FL: measurement mode.
        node(&mut g, 12, "speakers", "Audio/Sink", &[]);
        port(&mut g, 60, 12, "playback_FL", false, false, 0);
        port(&mut g, 61, 12, "playback_FR", false, false, 1);
        port(&mut g, 62, 12, "monitor_FR", true, true, 3);
        port(&mut g, 63, 12, "monitor_FL", true, true, 2);
        assert_eq!(first_out_port(&g, 12).as_deref(), Some("monitor_FL"));
        assert_eq!(first_playback_ports(&g, 12), ["playback_FL", "playback_FR"]);
        assert_eq!(first_out_port(&g, 99), None);
    }

    #[test]
    fn mics_lists_sources_but_not_ours_and_ids_follow_the_node_name() {
        let mut g = Snapshot::new("freeseries");
        node(
            &mut g,
            1,
            "alsa_input.usb-Arctis",
            "Audio/Source",
            &[("node.description", "Arctis Mic")],
        );
        port(&mut g, 2, 1, "capture_FL", true, false, 0);
        port(&mut g, 3, 1, "capture_FR", true, false, 1);
        node(&mut g, 4, "test.mic", "Audio/Source/Virtual", &[]);
        port(&mut g, 5, 4, "capture_MONO", true, true, 1);
        node(
            &mut g,
            6,
            "freeseries.mic",
            "Audio/Source/Virtual",
            &[("freeseries.role", "mic")],
        );
        port(&mut g, 7, 6, "input_MONO", false, false, 0);
        port(&mut g, 8, 6, "capture_MONO", true, true, 1);
        node(&mut g, 9, "freeseries-dev.mic", "Audio/Source/Virtual", &[]);
        port(&mut g, 14, 9, "capture_MONO", true, true, 1);
        node(&mut g, 10, "speakers", "Audio/Sink", &[]);
        port(&mut g, 11, 10, "monitor_FL", true, true, 2);
        node(&mut g, 12, "portless.mic", "Audio/Source", &[]);
        let list = mics_in(&g);
        let ids: Vec<_> = list
            .iter()
            .map(|d| (d.id.as_str(), d.name.as_str(), d.channels))
            .collect();
        assert_eq!(
            ids,
            [
                ("pw:alsa_input.usb-Arctis", "Arctis Mic", 2),
                ("pw:test.mic", "test.mic", 1)
            ]
        );
        assert!(list.iter().all(|d| d.role.is_none()));
        let own = own_mic_in(&g, Instance::Release).unwrap();
        assert_eq!(
            (own.id.as_str(), own.role, own.channels),
            ("pw:freeseries.mic", Some(DeviceRole::Mic), 1)
        );
        assert_eq!(
            own_mic_in(&g, Instance::Dev).unwrap().id,
            "pw:freeseries-dev.mic"
        );
        assert!(own_mic_in(&Snapshot::new("freeseries"), Instance::Release).is_none());
    }

    #[test]
    fn only_a_changed_volume_is_held_and_mute_is_not_touched() {
        let mut s = props::State::default();
        assert!(!needs_unity(&s));
        s.apply(props::Update {
            channel_volume: Some(0.3),
            ..Default::default()
        });
        assert!(needs_unity(&s));
        s.apply(props::Update {
            channel_volume: Some(1.0),
            ..Default::default()
        });
        assert!(!needs_unity(&s));
        s.apply(props::Update {
            mute: Some(true),
            ..Default::default()
        });
        assert!(!needs_unity(&s), "mute is the user's");
        s.apply(props::Update {
            volume: Some(0.5),
            ..Default::default()
        });
        assert!(needs_unity(&s));
        let pod = unity_pod().unwrap();
        let u = props::parse(&pod).unwrap();
        assert_eq!(
            (u.volume, u.channel_volume, u.mute),
            (Some(1.0), Some(1.0), None)
        );
    }

    #[test]
    fn the_voice_wants_get_their_node_id() {
        let w = Want::on_nodes(
            End::Name("src".into()),
            "capture_FL",
            End::Id(u32::MAX),
            "in_MONO",
        );
        let b = bind_voice(&w, 77);
        assert_eq!(
            (b.out_node, b.in_node),
            (End::Name("src".into()), End::Id(77))
        );
    }

    #[test]
    fn only_what_the_data_thread_saw_makes_the_voice_reopen() {
        assert_eq!(
            rate_change(48_000, 48_000),
            None,
            "a forced rate the server did not honour"
        );
        assert_eq!(rate_change(48_000, 44_100), Some(44_100));
        assert_eq!(rate_change(48_000, 0), None, "the voice has not run yet");
    }

    #[test]
    fn errors_read_like_the_windows_ones() {
        assert_eq!(
            MicError::NotPresent.to_string(),
            "the microphone isn't plugged in"
        );
        assert_eq!(MicError::Other("x".into()).to_string(), "x");
    }
}
