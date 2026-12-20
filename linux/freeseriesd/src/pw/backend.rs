//! owned by WP09: `AudioBackend` for PipeWire: `outputs()` from the registry snapshot, `open()` with the engine filter.
//!
//! The engine (`freeseries::engine::Engine`) runs on its own thread and calls `PwBackend::outputs` and
//! `PwBackend::open` from there. `outputs` reads the shared registry snapshot under its lock, so it needs no
//! round trip. `open` posts to the main loop and waits up to `OPEN_PATIENCE` for the answer (plan §6.3):
//!
//! 1. Create the engine filter (`pw_filter_new` on the shared core, `RT_PROCESS`, §6.1) with one stereo pair
//!    of input ports per source channel and the output ports the target's positions map to (D10).
//! 2. Once the filter has a node id, hand the reconciler the wants: each source sink's `monitor_FL/FR` into
//!    the filter's `<channel>_FL/FR`, and the filter's outputs into the target's `playback_*`. Every end is
//!    bound to a node id, so two sessions that overlap for a moment (the engine opens the better output
//!    before it drops the old one) never mix up their `freeseries.engine` filters.
//! 3. Answer Ok when the filter is STREAMING (PAUSED in sleep mode) and every link has negotiated. Answer Err
//!    when the filter errors, the server refuses a link, or the time runs out; the session is then destroyed.
//!
//! Everything about a session lives on the main loop (`Live`, in a thread-local list). The engine thread only
//! holds a `Session` handle, whose drop destroys the session synchronously on the main loop (links first,
//! then the filter: that synchronises with the data loop before the state is freed).
//!
//! `on_lost` fires once per session, from the main loop, when the target, a source sink or the filter
//! vanishes, the filter goes to ERROR or UNCONNECTED, a loop forms (`loopguard`), a link is refused, or the
//! audio thread saw the graph's rate change (`rt.rs`, which the engine then reopens at the new rate).
//! A link of ours that someone else destroys is made again by the reconciler (WP08, F1) and is not a loss.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freeseries::engine::{AudioBackend, DeviceInfo, Dsp, Mix};
use pipewire::properties::properties;

use super::filter::{Dir, Filter, PortSpec, State};
use super::links::{self, End, LinkSet, Want};
use super::loopguard;
use super::registry::{Entry, Shared, Snapshot, lock};
use super::{Event, metadata::Which};
use crate::daemon::{Daemon, Main, try_cx};
use crate::paths::Instance;
use crate::rt::{self, EngineDsp, OutMap};

type OnState = Box<dyn Fn(State, &str)>;

/// How long `open` waits for the filter and its links (plan §6.3).
pub const OPEN_PATIENCE: Duration = Duration::from_secs(2);
/// The ports the engine filter can have per direction (`filter::MAX_PORTS`): two per source.
pub const MAX_SOURCES: usize = 8;
/// Glitch lines are logged at most this often.
const GLITCH_LOG_EVERY: Duration = Duration::from_secs(1);

/// "Let the output sleep when nothing plays" (D7, §6.5): new sessions are opened with `node.passive=true`,
/// except while the ear test plays (`passive_now`). `engine_host::set_sleep` changes it and reopens the live
/// session.
pub static SLEEP: AtomicBool = AtomicBool::new(false);

/// Whether a session opened now is passive: asked for, and no ear test. A passive engine is scheduled only
/// when something else runs the graph, and the ear test has no other player (§3: the probe is never skipped).
pub fn passive_now() -> bool {
    SLEEP.load(Ordering::Relaxed) && !rt::probing()
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Sessions that reached STREAMING (or PAUSED when sleeping) since the daemon started.
static OPENED_TOTAL: AtomicU64 = AtomicU64::new(0);

/// The PipeWire audio backend: what `Engine::start_with` is given.
pub struct PwBackend {
    graph: Shared,
    main: Main,
    instance: Instance,
}

impl PwBackend {
    pub fn new(cx: &Daemon) -> PwBackend {
        PwBackend {
            graph: cx.pw.graph.clone(),
            main: cx.main.clone(),
            instance: cx.instance,
        }
    }
}

/// The engine's handle on a session. Dropping it destroys the session and waits for it (§6.3).
pub struct Session {
    id: u64,
    main: Main,
}

impl Drop for Session {
    fn drop(&mut self) {
        let id = self.id;
        if self.main.is_main_thread() {
            release(id);
        } else {
            // Gone: the daemon is exiting and the process ends without unwinding PipeWire (daemon.rs).
            let _ = self.main.call(Duration::from_secs(2), move || release(id));
        }
    }
}

impl AudioBackend for PwBackend {
    type Session = Session;

    fn outputs(&self) -> Result<Vec<DeviceInfo>, String> {
        Ok(loopguard::outputs(&lock(&self.graph)))
    }

    fn open(
        &self,
        mix: &Mix,
        dsp: Arc<Dsp>,
        on_lost: Box<dyn Fn() + Send + Sync>,
    ) -> Result<Session, String> {
        if mix.sources.len() > MAX_SOURCES {
            return Err(format!(
                "{} channels is more than the engine's {MAX_SOURCES}",
                mix.sources.len()
            ));
        }
        // The cheap refusals first, without a round trip: a missing output, or one that would feed back.
        if let Err(e) = loopguard::check_target(&lock(&self.graph), &mix.to) {
            let _ = self.main.post(close_retired);
            return Err(e);
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = sync_channel(1);
        let (mix, instance) = (mix.clone(), self.instance);
        let on_lost: Arc<dyn Fn() + Send + Sync> = Arc::from(on_lost);
        if !self
            .main
            .post(move || open_on_main(id, &mix, dsp, on_lost, instance, tx))
        {
            return Err("FreeSeries is shutting down".into());
        }
        match rx.recv_timeout(OPEN_PATIENCE) {
            Ok(Ok(())) => Ok(Session {
                id,
                main: self.main.clone(),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                let _ = self.main.post(close_retired);
                // Nobody owns it now: let the main loop destroy it. (An answer that crossed this timeout
                // is destroyed with it.)
                let _ = self.main.post(move || close(id));
                Err(format!(
                    "the output did not become ready within {OPEN_PATIENCE:?}"
                ))
            }
        }
    }
}

// ---- the main loop's side ----------------------------------------------------------------------------

/// One session, on the main loop. Fields drop in order: the links must go before the filter.
struct Live {
    id: u64,
    links: RefCell<Option<LinkSet>>,
    filter: RefCell<Option<Filter<EngineDsp>>>,
    /// The answer `open` waits for, until it is given.
    reply: RefCell<Option<SyncSender<Result<(), String>>>>,
    opened: Cell<bool>,
    lost: Cell<bool>,
    on_lost: Arc<dyn Fn() + Send + Sync>,
    target_id: u32,
    target_label: String,
    source_ids: Vec<u32>,
    /// (channel id, source node id).
    channels: Vec<(String, u32)>,
    map: OutMap,
    passive: bool,
    /// Lost because its settings changed (`follow_passivity`): when the engine drops its handle the session
    /// is kept, `retired`, until the replacement has answered, so the swap has no gap (pre-work C2). Losses
    /// for any other reason (a loop, a vanished target, a rate change, a refused link) are closed at once.
    keep: Cell<bool>,
    retired: Cell<bool>,
    rate: u32,
    rt: Arc<rt::Shared>,
    logged_xruns: Cell<u64>,
    logged_discont: Cell<u64>,
}

thread_local! {
    static LIVE: RefCell<Vec<Rc<Live>>> = const { RefCell::new(Vec::new()) };
    /// When a glitch line is due (rate limit), if one is waiting.
    static GLITCH_DUE: Cell<Option<Instant>> = const { Cell::new(None) };
    static LAST_GLITCH_LOG: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn sessions() -> Vec<Rc<Live>> {
    LIVE.with(|l| l.borrow().clone())
}

/// Position names of a node's playback ports (`audio.channel`, else the port name after `playback_`).
fn positions(g: &Snapshot, node: u32) -> Vec<String> {
    g.ports_of(node)
        .filter(|p| !p.out && !p.monitor)
        .filter_map(|p| {
            p.channel
                .clone()
                .or_else(|| p.name.strip_prefix("playback_").map(str::to_string))
        })
        .collect()
}

fn open_on_main(
    id: u64,
    mix: &Mix,
    dsp: Arc<Dsp>,
    on_lost: Arc<dyn Fn() + Send + Sync>,
    instance: Instance,
    tx: SyncSender<Result<(), String>>,
) {
    let Some(cx) = try_cx() else {
        return drop(tx.send(Err("the daemon is not running".into())));
    };
    if cx.pw.is_gone() {
        return drop(tx.send(Err("PipeWire is gone".into())));
    }
    // Read here, on the loop that also runs `set_sleep` and `follow_passivity`, so a toggle is either seen by
    // this session or finds it in `LIVE` (the post that runs this function pushes it before anything else runs).
    let sleep = passive_now();
    match build(&cx, id, mix, dsp, on_lost, instance, sleep, tx.clone()) {
        Ok(live) => {
            LIVE.with(|l| l.borrow_mut().push(live.clone()));
            live.check();
        }
        Err(e) => {
            close_retired();
            let _ = tx.send(Err(e));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build(
    cx: &Rc<Daemon>,
    id: u64,
    mix: &Mix,
    dsp: Arc<Dsp>,
    on_lost: Arc<dyn Fn() + Send + Sync>,
    instance: Instance,
    sleep: bool,
    tx: SyncSender<Result<(), String>>,
) -> Result<Rc<Live>, String> {
    let (target_id, target_label, map, source_ids, rate) = {
        let g = lock(&cx.pw.graph);
        let target = loopguard::check_target(&g, &mix.to)?;
        let map = OutMap::for_positions(positions(&g, target.id).iter().map(String::as_str))
            .ok_or_else(|| {
                format!(
                    "{} has no output positions FreeSeries can use (FL FR, MONO or AUX0 AUX1)",
                    target.label()
                )
            })?;
        let mut source_ids = Vec::new();
        for s in &mix.sources {
            let node = g
                .node_by_device_id(&s.from)
                .filter(|n| n.is_sink())
                .ok_or_else(|| format!("the channel device {} is not there", s.from))?;
            source_ids.push(node.id);
        }
        let rate = match rt::take_observed_rate() {
            0 => g.rate(),
            seen => seen,
        };
        (target.id, target.label().to_string(), map, source_ids, rate)
    };

    let shared = Arc::new(rt::Shared::default());
    let engine = EngineDsp::new(dsp, &mix.sources, rate, map, shared.clone());
    let live = Rc::new(Live {
        id,
        links: RefCell::new(None),
        filter: RefCell::new(None),
        reply: RefCell::new(Some(tx)),
        opened: Cell::new(false),
        lost: Cell::new(false),
        on_lost,
        target_id,
        target_label,
        channels: mix
            .sources
            .iter()
            .zip(&source_ids)
            .map(|(s, id)| (s.channel.clone(), *id))
            .collect(),
        map,
        source_ids,
        passive: sleep,
        keep: Cell::new(false),
        retired: Cell::new(false),
        rate,
        rt: shared,
        logged_xruns: Cell::new(0),
        logged_discont: Cell::new(0),
    });

    let name = instance.node_name("engine");
    // §6.1: no node.latency, no node.always-process; passive only in sleep mode (D7).
    let props = properties! {
        "node.name" => name.as_str(),
        "node.description" => "FreeSeries Engine",
        "media.type" => "Audio",
        "media.category" => "Filter",
        "media.role" => "DSP",
        "node.autoconnect" => "false",
        "node.passive" => if sleep { "true" } else { "false" },
        "freeseries.role" => "engine",
    };
    let mut names = Vec::new();
    for s in &mix.sources {
        for pos in ["FL", "FR"] {
            names.push((format!("{}_{pos}", s.channel), pos));
        }
    }
    let mut ports: Vec<PortSpec> = names
        .iter()
        .map(|(n, pos)| PortSpec {
            dir: Dir::In,
            name: n,
            channel: pos,
        })
        .collect();
    ports.extend(map.ports().iter().map(|(n, pos)| PortSpec {
        dir: Dir::Out,
        name: n,
        channel: pos,
    }));

    let weak = Rc::downgrade(&live);
    let on_state: OnState = Box::new(move |_, _| {
        if let Some(l) = weak.upgrade() {
            l.check();
        }
    });
    let filter = Filter::new(&cx.pw.core, &name, props, &ports, engine, Some(on_state))
        .map_err(|e| format!("cannot open the engine filter: {e}"))?;
    *live.filter.borrow_mut() = Some(filter);
    log::info!(
        "engine session {id}: {} source(s) -> {} ({:?}, {rate} Hz{})",
        mix.sources.len(),
        live.target_label,
        map,
        if sleep { ", sleeping" } else { "" }
    );
    Ok(live)
}

impl Live {
    /// Looks at the filter and the links and moves the session on: makes the links once the filter has a
    /// node id, answers `open`, or notices that a running session has failed.
    fn check(self: &Rc<Self>) {
        if self.lost.get() {
            return;
        }
        let (state, node_id) = match self.filter.try_borrow() {
            Ok(f) => match f.as_ref() {
                Some(f) => (f.state(), f.node_id()),
                None => return,
            },
            Err(_) => return,
        };
        if node_id != u32::MAX && matches!(self.links.try_borrow(), Ok(l) if l.is_none()) {
            self.make_links(node_id);
        }
        let (all_ok, any_error) = match self.links.try_borrow() {
            Ok(l) => l
                .as_ref()
                .map_or((false, false), |l| (l.all_ok(), l.any_error())),
            Err(_) => return,
        };
        if self.opened.get() {
            if matches!(state, State::Error | State::Unconnected) {
                self.lose("the engine filter stopped");
            } else if any_error {
                self.lose("the server refused one of the engine's links");
            }
            return;
        }
        if state == State::Error {
            self.refuse("the engine filter failed".into());
        } else if any_error {
            self.refuse("the server refused one of the engine's links".into());
        } else if all_ok && (state == State::Streaming || (self.passive && state == State::Paused))
        {
            self.opened.set(true);
            OPENED_TOTAL.fetch_add(1, Ordering::Relaxed);
            if let Some(tx) = self.reply.borrow_mut().take() {
                let _ = tx.send(Ok(()));
            }
            // The replacement is up: a session kept for the swap has done its job.
            if let Some(cx) = try_cx() {
                cx.main.post(close_retired);
            }
        }
    }

    fn make_links(self: &Rc<Self>, node_id: u32) {
        let Some(reconciler) = links::get() else {
            return;
        };
        let mut wants = Vec::new();
        for (channel, src) in &self.channels {
            for pos in ["FL", "FR"] {
                wants.push(Want::on_nodes(
                    End::Id(*src),
                    &format!("monitor_{pos}"),
                    End::Id(node_id),
                    &format!("{channel}_{pos}"),
                ));
            }
        }
        for ((out, _), into) in self.map.ports().iter().zip(self.map.target_ports()) {
            wants.push(Want::on_nodes(
                End::Id(node_id),
                out,
                End::Id(self.target_id),
                into,
            ));
        }
        let weak = Rc::downgrade(self);
        let notify: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(l) = weak.upgrade() {
                l.check();
            }
        });
        *self.links.borrow_mut() = Some(reconciler.add(wants, Some(notify)));
    }

    /// The session cannot open: answer `open` with the reason, and tear it down once nothing runs inside it.
    fn refuse(&self, why: String) {
        self.lost.set(true);
        if let Some(tx) = self.reply.borrow_mut().take() {
            log::warn!("engine session {}: {why}", self.id);
            let _ = tx.send(Err(why));
        }
        if let Some(cx) = try_cx() {
            let id = self.id;
            cx.main.post(move || {
                close(id);
                close_retired();
            });
        }
    }

    /// The session is gone or cannot go on: `on_lost` once (or the open's answer, if it is still waiting).
    fn lose(&self, why: &str) {
        if self.lost.replace(true) {
            return;
        }
        if self.reply.borrow().is_some() {
            self.lost.set(false);
            return self.refuse(why.to_string());
        }
        log::info!("engine session {} lost: {why}", self.id);
        (self.on_lost)();
    }
}

/// The engine dropped its handle on `id`. A session lost for a settings change stays up (retired) until its
/// replacement answers; any other is destroyed. Main loop only.
fn release(id: u64) {
    let kept = sessions()
        .iter()
        .any(|s| s.id == id && s.keep.get() && !s.retired.replace(true));
    if !kept {
        close(id);
    }
}

/// Destroys the sessions kept for a swap. Main loop only.
fn close_retired() {
    let gone: Vec<Rc<Live>> = LIVE.with(|l| {
        let mut l = l.borrow_mut();
        let (gone, keep) = l.drain(..).partition(|s| s.retired.get());
        *l = keep;
        gone
    });
    drop(gone);
}

/// Destroys the session `id`, links first. Main loop only.
fn close(id: u64) {
    let gone: Vec<Rc<Live>> = LIVE.with(|l| {
        let mut l = l.borrow_mut();
        let (gone, keep) = l.drain(..).partition(|s| s.id == id);
        *l = keep;
        gone
    });
    drop(gone);
}

// ---- what the engine host feeds in -----------------------------------------------------------------

/// Graph changes (registry events), after the snapshot has them: sessions that wait for their filter move
/// on, and a session whose target, source or filter went away is lost.
pub fn on_event(ev: &Event) {
    let live = sessions();
    if live.is_empty() {
        return;
    }
    match ev {
        Event::Added { .. } | Event::Info { .. } => {
            for s in live.iter().filter(|s| !s.opened.get()) {
                s.check();
            }
            if matches!(
                ev,
                Event::Info { .. }
                    | Event::Added {
                        kind: super::registry::Kind::Link,
                        ..
                    }
            ) {
                recheck_loops(&live);
            }
        }
        Event::Removed(Entry::Node(n)) => {
            for s in &live {
                let filter = s
                    .filter
                    .try_borrow()
                    .ok()
                    .and_then(|f| f.as_ref().map(|f| f.node_id()));
                if n.id == s.target_id {
                    s.lose(&format!("{} went away", s.target_label));
                } else if s.source_ids.contains(&n.id) {
                    s.lose(&format!("the channel device {} went away", n.name));
                } else if filter == Some(n.id) {
                    s.lose("the engine filter went away");
                }
            }
            // A session kept for a swap whose ends vanished has nothing left to carry.
            for s in live.iter().filter(|s| s.retired.get()) {
                if n.id == s.target_id || s.source_ids.contains(&n.id) {
                    close(s.id);
                }
            }
        }
        Event::Metadata {
            which: Which::Default,
            ..
        }
        | Event::MetadataGone(Which::Default) => recheck_loops(&live),
        _ => {}
    }
}

/// A loop may have formed (the default moved, a link appeared, a spatializer's group arrived).
fn recheck_loops(live: &[Rc<Live>]) {
    let Some(cx) = try_cx() else { return };
    for s in live.iter().filter(|s| !s.lost.get()) {
        let loops = {
            let g = lock(&cx.pw.graph);
            g.nodes
                .get(&s.target_id)
                .is_some_and(|t| loopguard::feeds_back(&g, t))
        };
        if loops {
            s.lose(&format!(
                "{} would now feed back into FreeSeries",
                s.target_label
            ));
        }
    }
}

/// The audio thread woke the main loop: a session saw the rate change, or counted a glitch.
pub fn on_wake() {
    let now = Instant::now();
    let mut glitch = false;
    for s in sessions() {
        if s.rt.rate_changed.load(Ordering::Relaxed) && !s.lost.get() {
            s.lose("the graph's sample rate changed");
        }
        glitch |= s.rt.xruns.load(Ordering::Relaxed) != s.logged_xruns.get()
            || s.rt.discontinuities.load(Ordering::Relaxed) != s.logged_discont.get();
    }
    if glitch {
        let due = LAST_GLITCH_LOG
            .with(|l| l.get())
            .map_or(now, |t| t + GLITCH_LOG_EVERY);
        GLITCH_DUE.with(|d| d.set(Some(due.max(now))));
    }
    glitch_tick();
}

/// The per-iteration hook: writes the glitch line once it is due. The returned instant is the only timer
/// the engine ever causes, and only while a line is waiting.
pub fn glitch_tick() -> Option<Instant> {
    let due = GLITCH_DUE.with(|d| d.get())?;
    if Instant::now() < due {
        return Some(due);
    }
    GLITCH_DUE.with(|d| d.set(None));
    LAST_GLITCH_LOG.with(|l| l.set(Some(Instant::now())));
    for s in sessions() {
        let (x, d) = (
            s.rt.xruns.load(Ordering::Relaxed),
            s.rt.discontinuities.load(Ordering::Relaxed),
        );
        if x != s.logged_xruns.get() || d != s.logged_discont.get() {
            log::warn!(
                "audio glitches on {}: {} xruns and {} clock jumps since the session opened (+{} and +{} since the last line)",
                s.target_label,
                x,
                d,
                x - s.logged_xruns.get(),
                d - s.logged_discont.get()
            );
            s.logged_xruns.set(x);
            s.logged_discont.set(d);
        }
    }
    None
}

/// Reopens every live session whose passivity is not `passive_now()` (their `on_lost` fires): the engine
/// opens a new one with the current settings. A node's passivity reaches its links only when they are made
/// (pre-work C2). Main loop only; called when "Let the output sleep" or the ear test changes.
pub fn follow_passivity() {
    let want = passive_now();
    for s in sessions() {
        if s.passive != want {
            if !s.lost.get() {
                s.keep.set(true);
            }
            s.lose("its settings changed");
        }
    }
}

/// What a session has done, for `engine_stats` and the tests.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub sessions: usize,
    pub opened: usize,
    /// Sessions opened since the daemon started (a reopen adds one).
    pub opened_total: u64,
    pub passive: bool,
    /// The rate of the newest session.
    pub rate: u32,
    pub cycles: u64,
    pub xruns: u64,
    pub discontinuities: u64,
    pub links_made: u32,
    pub links_lost: u32,
    pub rt_allocs: u64,
    /// Built with `rt-alloc-guard`: `rt_allocs` is counted (and the first one aborts the daemon).
    pub rt_guard: bool,
}

pub fn stats() -> Stats {
    let mut s = Stats {
        rt_guard: cfg!(feature = "rt-alloc-guard"),
        rt_allocs: rt::rt_allocs(),
        opened_total: OPENED_TOTAL.load(Ordering::Relaxed),
        ..Stats::default()
    };
    for l in sessions() {
        s.sessions += 1;
        s.opened += usize::from(l.opened.get());
        s.passive = l.passive;
        s.rate = l.rate;
        s.cycles += l.rt.cycles.load(Ordering::Relaxed);
        s.xruns += l.rt.xruns.load(Ordering::Relaxed);
        s.discontinuities += l.rt.discontinuities.load(Ordering::Relaxed);
        if let Ok(links) = l.links.try_borrow()
            && let Some(links) = links.as_ref()
        {
            let st = links.stats();
            s.links_made += st.created;
            s.links_lost += st.lost;
        }
    }
    s
}

/// Pokes the engine when the graph changed in a way that can change which outputs are usable: a sink or
/// a link-group node came, went or changed, a sink's ports arrived, the default moved, or a link of a
/// link-group stream changed.
pub fn outputs_may_have_changed(ev: &Event, g: &Mutex<Snapshot>) -> bool {
    use super::registry::Kind;
    let relevant_node = |id: u32| {
        let g = g.lock().unwrap_or_else(|e| e.into_inner());
        g.nodes
            .get(&id)
            .is_some_and(|n| n.is_sink() || n.link_group.is_some())
    };
    match ev {
        Event::Added {
            kind: Kind::Node | Kind::Device,
            id,
        }
        | Event::Info {
            kind: Kind::Node | Kind::Device,
            id,
        } => {
            relevant_node(*id)
                || matches!(
                    ev,
                    Event::Info {
                        kind: Kind::Device,
                        ..
                    }
                )
        }
        Event::Added {
            kind: Kind::Port,
            id,
        } => {
            let g = g.lock().unwrap_or_else(|e| e.into_inner());
            g.ports
                .get(id)
                .and_then(|p| g.nodes.get(&p.node))
                .is_some_and(|n| n.is_sink() || n.link_group.is_some())
        }
        Event::Added {
            kind: Kind::Link,
            id,
        } => {
            let g = g.lock().unwrap_or_else(|e| e.into_inner());
            g.links
                .get(id)
                .and_then(|l| g.nodes.get(&l.out_node))
                .is_some_and(|n| n.link_group.is_some())
        }
        Event::Removed(Entry::Node(n)) => n.is_sink() || n.link_group.is_some(),
        Event::Removed(Entry::Port(p)) => {
            let g = g.lock().unwrap_or_else(|e| e.into_inner());
            g.nodes.get(&p.node).is_some_and(|n| n.is_sink())
        }
        Event::Removed(Entry::Link(l)) => {
            let g = g.lock().unwrap_or_else(|e| e.into_inner());
            g.nodes
                .get(&l.out_node)
                .is_none_or(|n| n.link_group.is_some())
        }
        Event::Metadata {
            which: Which::Default,
            ..
        }
        | Event::MetadataGone(Which::Default)
        | Event::MetadataBound(Which::Default) => true,
        Event::Metadata {
            which: Which::Settings,
            change: super::metadata::Change::Rate,
        } => true,
        _ => false,
    }
}
