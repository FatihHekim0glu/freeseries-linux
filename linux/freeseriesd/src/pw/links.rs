//! owned by WP08: the link reconciler: the links the daemon wants, made and remade as nodes come and go.
//!
//! Adopted from the verified pre-work `pw-filter/proto/src/graph.rs` (with the verifier's F1 fix), on top
//! of WP06's registry snapshot instead of a cache of its own.
//!
//! Contract (plan §6.2). A *want* is (out node name, out port name, in node name, in port name). A
//! `LinkSet` is a group of wants with one lifetime (an engine session, the voice chain, "hear yourself").
//! The reconciler creates a want's link through `link-factory` with `object.linger=false` once both port
//! globals exist; it destroys it (the proxy is dropped) when either port global disappears or is replaced,
//! and creates it again when the ports are back. A link of ours that someone else destroys (`pw-link -d`,
//! a patchbay) is noticed through its registry `global_remove` and created again on the same pass. Dropping
//! a `LinkSet` destroys its links. It is driven by registry events only: no timers, no polling.
//!
//! A link of ours that disappears is not made again at once: PipeWire removes a dying node's links before
//! its ports (and a dead client's too), so the slot is held until a core sync has delivered the rest of
//! the batch. Then it counts as `lost` if its ports are still there (someone destroyed the link) or as
//! `dropped` if they are gone, and is made again only if the ports exist.
//!
//! A want names each end by `node.name` (`End::Name`) or by the node's global id (`End::Id`). Two
//! nodes may share a name for a while (the engine opens its new session's `freeseries.engine` filter
//! before it drops the old one, §6.3): a session binds its links to its own filter with
//! `Want::on_nodes` and `Filter::node_id()`. An `Id` end resolves only while that node is in the
//! snapshot, so make the set after the filter has a node id (`u32::MAX` before).
//!
//! A refusal by the server (EEXIST, unknown port) reaches the set as `LinkStatus::Error`
//! (`any_error()`); it is not retried: the owner reopens its session.
//!
//! Main loop only; nothing here touches the RT thread. Relink only what changed (pre-work C6: pipewire's
//! memory grows with link churn): `LinkSet::relink` exists for the passive toggle (C2), nothing else
//! should call it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pipewire as pw;
use pw::link::{Link, LinkListener, LinkState};
use pw::properties::properties;
use pw::proxy::ProxyT;

use crate::daemon::Daemon;
use crate::pw::registry::{Entry, Shared, Snapshot, lock};
use crate::pw::{Event, Pw};

/// One end of a want: a node by `node.name` (the first match) or by its global id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    Name(String),
    Id(u32),
}

impl std::fmt::Display for End {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            End::Name(n) => f.write_str(n),
            End::Id(id) => write!(f, "#{id}"),
        }
    }
}

/// One desired link: (node, port name) out, (node, port name) in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub out_node: End,
    pub out_port: String,
    pub in_node: End,
    pub in_port: String,
}

impl Want {
    /// Both nodes by name.
    pub fn new(out_node: &str, out_port: &str, in_node: &str, in_port: &str) -> Self {
        Want::on_nodes(
            End::Name(out_node.into()),
            out_port,
            End::Name(in_node.into()),
            in_port,
        )
    }

    /// Each node by name or by global id.
    pub fn on_nodes(out_node: End, out_port: &str, in_node: End, in_port: &str) -> Self {
        Want {
            out_node,
            out_port: out_port.into(),
            in_node,
            in_port: in_port.into(),
        }
    }

    fn label(&self) -> String {
        format!(
            "{}:{} -> {}:{}",
            self.out_node, self.out_port, self.in_node, self.in_port
        )
    }
}

/// (node id, port id) of `port` of the node `end` names, in the given direction.
fn resolve(g: &Snapshot, end: &End, port: &str, out: bool) -> Option<(u32, u32)> {
    match end {
        End::Name(n) => g.find_port(n, port, out),
        End::Id(id) => {
            g.nodes.get(id)?;
            g.ports_of(*id)
                .find(|p| p.out == out && p.name == port)
                .map(|p| (*id, p.id))
        }
    }
}

/// A link's state as the link info reports it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LinkStatus {
    /// Created; the first info event has not arrived.
    New,
    Error,
    Unlinked,
    Init,
    Negotiating,
    Allocating,
    Paused,
    Active,
}

impl LinkStatus {
    /// Negotiated: the engine's `open` accepts `Paused` (sleep mode) and `Active`.
    pub fn is_ok(self) -> bool {
        matches!(self, LinkStatus::Paused | LinkStatus::Active)
    }
}

struct Made {
    /// The link proxy's id: server errors on it arrive as `Event::Error`.
    proxy_id: u32,
    out_port: u32,
    in_port: u32,
    /// Global id of the link, from its first info event (`u32::MAX` until then).
    gid: Rc<Cell<u32>>,
    state: Rc<Cell<LinkStatus>>,
    // Field order matters: the listener must go (hook removed) before the proxy.
    _listener: LinkListener,
    _proxy: Link,
}

/// Counters, for the log and the tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub created: u32,
    /// Destroyed by us: a port went away, or `relink`.
    pub dropped: u32,
    /// Destroyed by someone else (then created again).
    pub lost: u32,
}

struct SetInner {
    wants: Vec<Want>,
    made: RefCell<Vec<Option<Made>>>,
    /// Slots whose link vanished: the ports it had, until the next core sync decides lost or dropped.
    held: RefCell<Vec<Option<(u32, u32)>>>,
    stats: Cell<Stats>,
    /// Called (main loop) when a link's state changes. It must not drop the `LinkSet`.
    notify: Option<Rc<dyn Fn()>>,
}

impl SetInner {
    fn bump(&self, f: impl FnOnce(&mut Stats)) {
        let mut s = self.stats.get();
        f(&mut s);
        self.stats.set(s);
    }

    /// Registry `global_remove(id)`: if `id` is one of our links, it is held until the next sync. True if so.
    fn link_removed(&self, id: u32) -> bool {
        let mut made = self.made.borrow_mut();
        let mut held = self.held.borrow_mut();
        let mut any = false;
        for (m, h) in made.iter_mut().zip(held.iter_mut()) {
            if m.as_ref().is_some_and(|m| m.gid.get() == id) {
                *h = m.take().map(|m| (m.out_port, m.in_port));
                any = true;
            }
        }
        any
    }

    /// Core error on proxy `id`: the server refused or failed one of our links.
    fn proxy_error(&self, id: u32, message: &str) {
        let mut hit = false;
        for (m, w) in self.made.borrow().iter().zip(&self.wants) {
            if let Some(m) = m
                && m.proxy_id == id
                && m.state.get() != LinkStatus::Error
            {
                log::warn!("link {}: refused: {message}", w.label());
                m.state.set(LinkStatus::Error);
                hit = true;
            }
        }
        if hit && let Some(n) = &self.notify {
            n();
        }
    }
}

/// The reconciler: every `LinkSet` is reconciled against the registry snapshot on each port or node
/// change.
pub struct Links {
    core: pw::core::CoreRc,
    graph: Shared,
    sets: RefCell<Vec<Weak<SetInner>>>,
    /// Syncs sent after a link of ours vanished.
    pending: RefCell<Vec<pw::spa::utils::result::AsyncSeq>>,
    _core_listener: RefCell<Option<pw::core::Listener>>,
}

thread_local! {
    static LINKS: RefCell<Option<Rc<Links>>> = const { RefCell::new(None) };
}

/// The daemon's reconciler (main thread), once `start` has run.
pub fn get() -> Option<Rc<Links>> {
    LINKS.with(|l| l.borrow().clone())
}

/// Start-up (plan §4): `daemon::startup` calls it once, after the registry roundtrips.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let links = Links::new(&cx.pw);
    LINKS.with(|l| *l.borrow_mut() = Some(links));
    Ok(())
}

impl Links {
    /// Creates the reconciler and subscribes it to the graph events of `pw`.
    pub fn new(pw: &Pw) -> Rc<Links> {
        let links = Rc::new(Links {
            core: pw.core.clone(),
            graph: pw.graph.clone(),
            sets: RefCell::default(),
            pending: RefCell::default(),
            _core_listener: RefCell::new(None),
        });
        let weak = Rc::downgrade(&links);
        let listener = pw
            .core
            .add_listener_local()
            .done({
                let weak = weak.clone();
                move |id, seq| {
                    let Some(links) = weak.upgrade() else { return };
                    if id != pw::core::PW_ID_CORE {
                        return;
                    }
                    let known = {
                        let mut p = links.pending.borrow_mut();
                        let n = p.len();
                        p.retain(|s| *s != seq);
                        p.len() != n
                    };
                    if known {
                        links.settle();
                    }
                }
            })
            .register();
        *links._core_listener.borrow_mut() = Some(listener);
        pw.observe(move |ev| {
            let Some(links) = weak.upgrade() else { return };
            match ev {
                Event::Added {
                    kind: crate::pw::registry::Kind::Node | crate::pw::registry::Kind::Port,
                    ..
                } => links.reconcile(),
                Event::Removed(Entry::Node(_) | Entry::Port(_)) => links.reconcile(),
                Event::Removed(Entry::Link(l)) => {
                    let mut any = false;
                    links.for_each_set(|s| any |= s.link_removed(l.id));
                    if any {
                        links.sync_then_settle();
                    }
                    links.reconcile();
                }
                Event::Error { id, message, .. } => {
                    links.for_each_set(|s| s.proxy_error(*id, message))
                }
                _ => {}
            }
        });
        links
    }

    /// Waits for the rest of the server's batch (the port and node removals that follow a link's), then settles.
    fn sync_then_settle(&self) {
        match self.core.sync(0) {
            Ok(seq) => self.pending.borrow_mut().push(seq),
            Err(e) => {
                log::warn!("core sync failed: {e}");
                self.settle();
            }
        }
    }

    /// Held slots: `lost` if their ports are all still there, `dropped` if not; then reconcile makes the links again.
    fn settle(&self) {
        self.for_each_set(|s| {
            let held: Vec<(usize, (u32, u32))> = s
                .held
                .borrow()
                .iter()
                .enumerate()
                .filter_map(|(i, h)| h.map(|h| (i, h)))
                .collect();
            if held.is_empty() {
                return;
            }
            let found: Vec<_> = {
                let g = lock(&self.graph);
                held.iter()
                    .map(|(i, _)| {
                        (
                            resolve(&g, &s.wants[*i].out_node, &s.wants[*i].out_port, true),
                            resolve(&g, &s.wants[*i].in_node, &s.wants[*i].in_port, false),
                        )
                    })
                    .collect()
            };
            let mut h = s.held.borrow_mut();
            for ((i, (op, ip)), (o, n)) in held.into_iter().zip(found) {
                h[i] = None;
                let same = matches!((o, n), (Some(o), Some(n)) if o.1 == op && n.1 == ip);
                s.bump(|st| if same { st.lost += 1 } else { st.dropped += 1 });
            }
        });
        self.reconcile();
    }

    /// Starts wanting `wants`: the links are made as soon as their ports exist (possibly right now).
    /// They stay until the returned set is dropped.
    pub fn add(self: &Rc<Self>, wants: Vec<Want>, notify: Option<Rc<dyn Fn()>>) -> LinkSet {
        let made = (0..wants.len()).map(|_| None).collect();
        let held = vec![None; wants.len()];
        let inner = Rc::new(SetInner {
            wants,
            made: RefCell::new(made),
            held: RefCell::new(held),
            stats: Cell::default(),
            notify,
        });
        self.sets.borrow_mut().push(Rc::downgrade(&inner));
        self.reconcile();
        LinkSet {
            inner,
            links: self.clone(),
        }
    }

    fn for_each_set(&self, mut f: impl FnMut(&SetInner)) {
        let sets: Vec<Rc<SetInner>> = self
            .sets
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for s in &sets {
            f(s);
        }
    }

    /// Makes every set's links match the registry: creates what can be created, drops what cannot stand.
    pub fn reconcile(&self) {
        self.sets.borrow_mut().retain(|w| w.strong_count() > 0);
        self.for_each_set(|s| self.reconcile_set(s));
    }

    fn reconcile_set(&self, set: &SetInner) {
        // Resolve every want under one short lock; PipeWire calls come after it is released.
        let found: Vec<_> = {
            let g = lock(&self.graph);
            set.wants
                .iter()
                .map(|w| {
                    (
                        resolve(&g, &w.out_node, &w.out_port, true),
                        resolve(&g, &w.in_node, &w.in_port, false),
                    )
                })
                .collect()
        };
        let mut made = set.made.borrow_mut();
        let held = set.held.borrow();
        for (i, (o, n)) in found.into_iter().enumerate() {
            if held[i].is_some() {
                continue; // its link just vanished: wait for the sync
            }
            if let Some(m) = &made[i] {
                if matches!((o, n), (Some(o), Some(n)) if o.1 == m.out_port && n.1 == m.in_port) {
                    continue;
                }
                made[i] = None; // a port is gone or was replaced: destroy our link
                set.bump(|s| s.dropped += 1);
            }
            let (Some(o), Some(n)) = (o, n) else { continue };
            let w = &set.wants[i];
            let props = properties! {
                "link.output.node" => o.0.to_string(),
                "link.output.port" => o.1.to_string(),
                "link.input.node" => n.0.to_string(),
                "link.input.port" => n.1.to_string(),
                "object.linger" => "false",
            };
            match self.core.create_object::<Link>("link-factory", &props) {
                Ok(link) => {
                    let proxy_id = link.upcast_ref().id();
                    let state = Rc::new(Cell::new(LinkStatus::New));
                    let gid = Rc::new(Cell::new(u32::MAX));
                    let listener = link
                        .add_listener_local()
                        .info({
                            let (state, gid, notify, label) =
                                (state.clone(), gid.clone(), set.notify.clone(), w.label());
                            move |info| {
                                gid.set(info.id());
                                let s = match info.state() {
                                    LinkState::Error(e) => {
                                        log::warn!("link {label}: error: {e}");
                                        LinkStatus::Error
                                    }
                                    LinkState::Unlinked => LinkStatus::Unlinked,
                                    LinkState::Init => LinkStatus::Init,
                                    LinkState::Negotiating => LinkStatus::Negotiating,
                                    LinkState::Allocating => LinkStatus::Allocating,
                                    LinkState::Paused => LinkStatus::Paused,
                                    LinkState::Active => LinkStatus::Active,
                                };
                                if s != state.get() {
                                    state.set(s);
                                    log::debug!("link {label}: {s:?}");
                                    if let Some(n) = &notify {
                                        n();
                                    }
                                }
                            }
                        })
                        .register();
                    made[i] = Some(Made {
                        proxy_id,
                        out_port: o.1,
                        in_port: n.1,
                        gid,
                        state,
                        _listener: listener,
                        _proxy: link,
                    });
                    set.bump(|s| s.created += 1);
                }
                Err(e) => log::warn!("link-factory failed for {}: {e}", w.label()),
            }
        }
    }
}

/// A group of wanted links. Dropping it destroys its links.
pub struct LinkSet {
    inner: Rc<SetInner>,
    links: Rc<Links>,
}

impl LinkSet {
    /// `(made, negotiated, wanted)`. "Made" has a proxy; "negotiated" is Paused or Active.
    pub fn summary(&self) -> (usize, usize, usize) {
        let made = self.inner.made.borrow();
        let n_made = made.iter().flatten().count();
        let n_ok = made
            .iter()
            .flatten()
            .filter(|m| m.state.get().is_ok())
            .count();
        (n_made, n_ok, self.inner.wants.len())
    }

    /// Every wanted link exists and has negotiated (the engine's `open` waits for this).
    pub fn all_ok(&self) -> bool {
        let (_, ok, total) = self.summary();
        ok == total
    }

    /// A link of the set is in the error state (not retried here: the engine reopens the session).
    pub fn any_error(&self) -> bool {
        self.inner
            .made
            .borrow()
            .iter()
            .flatten()
            .any(|m| m.state.get() == LinkStatus::Error)
    }

    pub fn stats(&self) -> Stats {
        self.inner.stats.get()
    }

    /// The state of the link for want `i`, if it exists.
    pub fn status(&self, i: usize) -> Option<LinkStatus> {
        self.inner
            .made
            .borrow()
            .get(i)?
            .as_ref()
            .map(|m| m.state.get())
    }

    /// Destroys the set's links and makes them again. Only for the passive toggle (pre-work C2): the
    /// server fixes `link.passive` when a link is created.
    pub fn relink(&self) {
        {
            let mut made = self.inner.made.borrow_mut();
            for m in made.iter_mut() {
                if m.take().is_some() {
                    self.inner.bump(|s| s.dropped += 1);
                }
            }
        }
        self.links.reconcile();
    }

    /// One line per want with its state, for the log.
    pub fn describe(&self) -> String {
        let made = self.inner.made.borrow();
        let mut s = String::new();
        for (w, m) in self.inner.wants.iter().zip(made.iter()) {
            let st = m
                .as_ref()
                .map_or("absent".to_string(), |m| format!("{:?}", m.state.get()));
            s.push_str(&format!("  {} [{st}]\n", w.label()));
        }
        s
    }
}
