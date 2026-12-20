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
//! Main loop only; nothing here touches the RT thread. Relink only what changed (pre-work C6: pipewire's
//! memory grows with link churn): `LinkSet::relink` exists for the passive toggle (C2), nothing else
//! should call it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pipewire as pw;
use pw::link::{Link, LinkListener, LinkState};
use pw::properties::properties;

use crate::daemon::Daemon;
use crate::pw::registry::{Entry, Shared, lock};
use crate::pw::{Event, Pw};

/// One desired link, by node and port names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Want {
    pub out_node: String,
    pub out_port: String,
    pub in_node: String,
    pub in_port: String,
}

impl Want {
    pub fn new(out_node: &str, out_port: &str, in_node: &str, in_port: &str) -> Self {
        Want { out_node: out_node.into(), out_port: out_port.into(), in_node: in_node.into(), in_port: in_port.into() }
    }

    fn label(&self) -> String {
        format!("{}:{} -> {}:{}", self.out_node, self.out_port, self.in_node, self.in_port)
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

    /// Registry `global_remove(id)`: if `id` is one of our links, someone else destroyed it.
    fn link_removed(&self, id: u32) {
        let mut made = self.made.borrow_mut();
        for m in made.iter_mut() {
            if m.as_ref().is_some_and(|m| m.gid.get() == id) {
                *m = None;
                self.bump(|s| s.lost += 1);
            }
        }
    }
}

/// The reconciler: every `LinkSet` is reconciled against the registry snapshot on each port or node
/// change.
pub struct Links {
    core: pw::core::CoreRc,
    graph: Shared,
    sets: RefCell<Vec<Weak<SetInner>>>,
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
        let links = Rc::new(Links { core: pw.core.clone(), graph: pw.graph.clone(), sets: RefCell::default() });
        let weak = Rc::downgrade(&links);
        pw.observe(move |ev| {
            let Some(links) = weak.upgrade() else { return };
            match ev {
                Event::Added { kind: crate::pw::registry::Kind::Node | crate::pw::registry::Kind::Port, .. } => links.reconcile(),
                Event::Removed(Entry::Node(_) | Entry::Port(_)) => links.reconcile(),
                Event::Removed(Entry::Link(l)) => {
                    links.for_each_set(|s| s.link_removed(l.id));
                    links.reconcile();
                }
                _ => {}
            }
        });
        links
    }

    /// Starts wanting `wants`: the links are made as soon as their ports exist (possibly right now).
    /// They stay until the returned set is dropped.
    pub fn add(self: &Rc<Self>, wants: Vec<Want>, notify: Option<Rc<dyn Fn()>>) -> LinkSet {
        let made = (0..wants.len()).map(|_| None).collect();
        let inner = Rc::new(SetInner { wants, made: RefCell::new(made), stats: Cell::default(), notify });
        self.sets.borrow_mut().push(Rc::downgrade(&inner));
        self.reconcile();
        LinkSet { inner, links: self.clone() }
    }

    fn for_each_set(&self, mut f: impl FnMut(&SetInner)) {
        let sets: Vec<Rc<SetInner>> = self.sets.borrow().iter().filter_map(Weak::upgrade).collect();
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
            set.wants.iter().map(|w| (g.find_port(&w.out_node, &w.out_port, true), g.find_port(&w.in_node, &w.in_port, false))).collect()
        };
        let mut made = set.made.borrow_mut();
        for (i, (o, n)) in found.into_iter().enumerate() {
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
                    let state = Rc::new(Cell::new(LinkStatus::New));
                    let gid = Rc::new(Cell::new(u32::MAX));
                    let listener = link
                        .add_listener_local()
                        .info({
                            let (state, gid, notify, label) = (state.clone(), gid.clone(), set.notify.clone(), w.label());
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
                    made[i] = Some(Made { out_port: o.1, in_port: n.1, gid, state, _listener: listener, _proxy: link });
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
        let n_ok = made.iter().flatten().filter(|m| m.state.get().is_ok()).count();
        (n_made, n_ok, self.inner.wants.len())
    }

    /// Every wanted link exists and has negotiated (the engine's `open` waits for this).
    pub fn all_ok(&self) -> bool {
        let (_, ok, total) = self.summary();
        ok == total
    }

    /// A link of the set is in the error state (not retried here: the engine reopens the session).
    pub fn any_error(&self) -> bool {
        self.inner.made.borrow().iter().flatten().any(|m| m.state.get() == LinkStatus::Error)
    }

    pub fn stats(&self) -> Stats {
        self.inner.stats.get()
    }

    /// The state of the link for want `i`, if it exists.
    pub fn status(&self, i: usize) -> Option<LinkStatus> {
        self.inner.made.borrow().get(i)?.as_ref().map(|m| m.state.get())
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
            let st = m.as_ref().map_or("absent".to_string(), |m| format!("{:?}", m.state.get()));
            s.push_str(&format!("  {} [{st}]\n", w.label()));
        }
        s
    }
}
