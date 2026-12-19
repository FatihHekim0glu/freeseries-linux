//! PipeWire (plan §6): one core connection for everything, the registry snapshot, the `default` and
//! `settings` metadata, and the start-up roundtrips. WP06 owns this file and the module list; the
//! modules below fill in the graph work.
//!
//! - One `connect_rc` (pre-work pw-filter): nodes, filters, links, metadata writes all share this core.
//! - The context carries `cpu.zero.denormals=true`, so the data thread runs with FTZ/DAZ.
//! - A core error with `-EPIPE` means the server is gone: the daemon exits 75 (D15).
//! - The registry fills `registry::Snapshot`; `Audio/Sink` and `Stream/Output/Audio` nodes and
//!   `Audio/Device` devices are bound for their info, the two metadata objects for their properties.
//! - Start-up waits for two roundtrips: the first returns every global of the moment (and sends the binds),
//!   the second every bound object's info and properties. Then `Event::Synced`.
//!
//! Observers (`Pw::observe`) hear every change on the main loop, after the snapshot has it.

pub mod backend;
pub mod defaults;
pub mod filter;
pub mod links;
pub mod loopguard;
pub mod metadata;
pub mod mic;
pub mod nodes;
pub mod props;
pub mod registry;
pub mod routing;
pub mod spatial;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::properties::properties;
use pw::spa::utils::result::AsyncSeq;

use crate::daemon::{CONNECT_PATIENCE, ExitReason};
use crate::paths::Instance;
use metadata::{Change, Which};
use registry::{Entry, Kind, Shared, Snapshot, lock};

/// What changed in the graph. Observers run on the main loop after the snapshot is updated; they may
/// lock it, but must not hold the lock across PipeWire calls.
#[derive(Debug)]
pub enum Event<'a> {
    /// A global the snapshot keeps was announced.
    Added { kind: Kind, id: u32 },
    /// A bound node's or device's info changed something the snapshot keeps.
    Info { kind: Kind, id: u32 },
    /// A global went away; this is what the snapshot knew of it.
    Removed(&'a Entry),
    /// The `default` or `settings` metadata changed.
    Metadata { which: Which, change: Change },
    /// The `default` or `settings` metadata object appeared (WirePlumber started)...
    MetadataBound(Which),
    /// ...or went away (WirePlumber stopped). Everything it said is forgotten.
    MetadataGone(Which),
    /// The start-up roundtrips are done (once).
    Synced,
    /// The server reported an error on one of our proxies (`id`), or on the core (`id` 0).
    Error { id: u32, seq: i32, res: i32, message: &'a str },
}

/// A proxy we hold for a global, and its listener. Dropping it unbinds.
enum Bound {
    Node { _proxy: pw::node::Node, _listener: pw::node::NodeListener },
    Device { _proxy: pw::device::Device, _listener: pw::device::DeviceListener },
    Metadata { which: Which, proxy: pw::metadata::Metadata, _listener: pw::metadata::MetadataListener },
}

type Observer = Rc<dyn Fn(&Event)>;
type SyncWaiter = (AsyncSeq, Box<dyn FnOnce()>);

#[derive(Default)]
struct State {
    observers: RefCell<Vec<Observer>>,
    bound: RefCell<HashMap<u32, Bound>>,
    syncs: RefCell<Vec<SyncWaiter>>,
    core_listener: RefCell<Option<pw::core::Listener>>,
    registry_listener: RefCell<Option<pw::registry::Listener>>,
}

impl State {
    fn notify(&self, ev: &Event) {
        let observers: Vec<Observer> = self.observers.borrow().clone();
        for o in observers {
            o(ev);
        }
    }
}

/// The daemon's PipeWire connection. Fields drop in order: the bound proxies and listeners before the
/// registry, the registry before the core, the core before the context.
pub struct Pw {
    state: Rc<State>,
    /// The registry snapshot, shared with the engine thread.
    pub graph: Shared,
    pub registry: pw::registry::RegistryRc,
    pub core: pw::core::CoreRc,
    pub context: pw::context::ContextRc,
    pub lp: &'static pw::loop_::Loop,
}

/// The client name PipeWire tools show for us.
fn app_name(instance: Instance) -> &'static str {
    match instance {
        Instance::Release => "FreeSeries",
        Instance::Dev => "FreeSeries (dev)",
    }
}

impl Pw {
    /// Connects to the PipeWire server, retrying for `CONNECT_PATIENCE` (at login the daemon may start
    /// before the server is up). An error means: exit 75.
    pub fn connect(ml: &'static pw::main_loop::MainLoopRc, instance: Instance) -> Result<Pw, String> {
        let props = properties! {
            "application.name" => app_name(instance),
            "application.id" => "dev.freeseries.app",
            // FTZ/DAZ on the data thread: denormals in IIR tails cost 100x per sample.
            "cpu.zero.denormals" => "true",
        };
        let context = pw::context::ContextRc::new(ml, Some(props)).map_err(|e| format!("cannot create the PipeWire context: {e}"))?;
        let give_up = Instant::now() + CONNECT_PATIENCE;
        let mut said = false;
        let core = loop {
            match context.connect_rc(None) {
                Ok(core) => break core,
                Err(e) if Instant::now() < give_up => {
                    if !said {
                        log::warn!("PipeWire is not there yet ({e}); retrying for {CONNECT_PATIENCE:?}");
                        said = true;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(e) => return Err(format!("cannot connect to PipeWire within {CONNECT_PATIENCE:?}: {e}")),
            }
        };
        let registry = core.get_registry_rc().map_err(|e| format!("cannot get the PipeWire registry: {e}"))?;
        Ok(Pw {
            state: Rc::default(),
            graph: std::sync::Arc::new(std::sync::Mutex::new(Snapshot::new(instance.dir_name()))),
            registry,
            core,
            context,
            lp: ml.loop_(),
        })
    }

    /// Calls `f` for every graph change from now on (main loop).
    pub fn observe(&self, f: impl Fn(&Event) + 'static) {
        self.state.observers.borrow_mut().push(Rc::new(f));
    }

    /// Calls `f` once the server has processed everything sent before this call (`pw_core_sync`).
    pub fn sync(&self, f: impl FnOnce() + 'static) {
        match self.core.sync(0) {
            Ok(seq) => self.state.syncs.borrow_mut().push((seq, Box::new(f))),
            Err(e) => log::warn!("core sync failed: {e}"),
        }
    }

    /// The bound `default` or `settings` metadata, for writes (`set_property`, WP10, WP11).
    pub fn with_metadata<R>(&self, which: Which, f: impl FnOnce(&pw::metadata::Metadata) -> R) -> Option<R> {
        let bound = self.state.bound.borrow();
        bound.values().find_map(|b| match b {
            Bound::Metadata { which: w, proxy, .. } if *w == which => Some(proxy),
            _ => None,
        }).map(f)
    }

    /// Registers the core and registry listeners and starts the start-up roundtrips.
    pub fn start(&self) {
        let state = self.state.clone();
        let core_listener = self
            .core
            .add_listener_local()
            .error({
                let state = Rc::downgrade(&state);
                move |id, seq, res, message| {
                    if id == pw::core::PW_ID_CORE && res == -libc::EPIPE {
                        log::error!("the PipeWire server went away ({message})");
                        if let Some(cx) = crate::daemon::try_cx() {
                            cx.exit(ExitReason::PipeWireGone);
                        }
                    } else {
                        log::warn!("PipeWire error on {id} (seq {seq}): {message} ({res})");
                    }
                    if let Some(state) = state.upgrade() {
                        state.notify(&Event::Error { id, seq, res, message });
                    }
                }
            })
            .done({
                let state = Rc::downgrade(&state);
                move |id, seq| {
                    if id != pw::core::PW_ID_CORE {
                        return;
                    }
                    let Some(state) = state.upgrade() else { return };
                    let f = {
                        let mut syncs = state.syncs.borrow_mut();
                        let Some(i) = syncs.iter().position(|(s, _)| *s == seq) else { return };
                        syncs.remove(i).1
                    };
                    f();
                }
            })
            .register();
        *state.core_listener.borrow_mut() = Some(core_listener);

        let registry_listener = self
            .registry
            .add_listener_local()
            .global({
                let state = Rc::downgrade(&state);
                let registry = self.registry.downgrade();
                let graph = self.graph.clone();
                move |g| {
                    let (Some(state), Some(registry)) = (state.upgrade(), registry.upgrade()) else { return };
                    on_global(&state, &registry, &graph, g);
                }
            })
            .global_remove({
                let state = Rc::downgrade(&state);
                let graph = self.graph.clone();
                move |id| {
                    if let Some(state) = state.upgrade() {
                        on_global_remove(&state, &graph, id);
                    }
                }
            })
            .register();
        *state.registry_listener.borrow_mut() = Some(registry_listener);

        // Two roundtrips: globals (and our binds), then the bound objects' info and properties.
        let core = self.core.clone();
        let graph = self.graph.clone();
        let weak = Rc::downgrade(&state);
        self.sync(move || {
            let Some(state) = weak.upgrade() else { return };
            let finish = {
                let weak = weak.clone();
                move || {
                    lock(&graph).synced = true;
                    if let Some(state) = weak.upgrade() {
                        state.notify(&Event::Synced);
                    }
                }
            };
            match core.sync(0) {
                Ok(seq) => state.syncs.borrow_mut().push((seq, Box::new(finish))),
                Err(e) => {
                    log::warn!("core sync failed: {e}");
                    finish();
                }
            }
        });
    }
}

fn props_iter<'a>(props: Option<&'a pw::spa::utils::dict::DictRef>) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
    props.into_iter().flat_map(|d| d.iter())
}

fn on_global(state: &Rc<State>, registry: &pw::registry::RegistryRc, graph: &Shared, g: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>) {
    let Some(kind) = Kind::from_type(g.type_.to_str()) else { return };
    let id = g.id;
    if kind == Kind::Metadata {
        let Some(which) = g.props.and_then(|p| p.get("metadata.name")).and_then(Which::from_name) else { return };
        if state.bound.borrow().values().any(|b| matches!(b, Bound::Metadata { which: w, .. } if *w == which)) {
            return; // a second object of that name: keep the first
        }
        let md: pw::metadata::Metadata = match registry.bind(g) {
            Ok(md) => md,
            Err(e) => return log::warn!("cannot bind the {which:?} metadata: {e}"),
        };
        let listener = md
            .add_listener_local()
            .property({
                let state = Rc::downgrade(state);
                let graph = graph.clone();
                move |subject, key, _type, value| {
                    let change = metadata::apply(&mut lock(&graph), which, subject, key, value);
                    if change != Change::Nothing
                        && let Some(state) = state.upgrade()
                    {
                        state.notify(&Event::Metadata { which, change });
                    }
                    0
                }
            })
            .register();
        state.bound.borrow_mut().insert(id, Bound::Metadata { which, proxy: md, _listener: listener });
        if which == Which::Default {
            lock(graph).defaults.bound = true;
        }
        state.notify(&Event::MetadataBound(which));
        return;
    }
    if !lock(graph).add(kind, id, props_iter(g.props)) {
        return;
    }
    if registry::wants_info(kind, props_iter(g.props)) {
        let bound = match kind {
            Kind::Node => registry.bind::<pw::node::Node, _>(g).map(|node| {
                let listener = node
                    .add_listener_local()
                    .info({
                        let state = Rc::downgrade(state);
                        let graph = graph.clone();
                        move |info| {
                            if !info.change_mask().contains(pw::node::NodeChangeMask::PROPS) {
                                return;
                            }
                            let changed = lock(&graph).info(Kind::Node, id, props_iter(info.props()));
                            if changed && let Some(state) = state.upgrade() {
                                state.notify(&Event::Info { kind: Kind::Node, id });
                            }
                        }
                    })
                    .register();
                Bound::Node { _proxy: node, _listener: listener }
            }),
            Kind::Device => registry.bind::<pw::device::Device, _>(g).map(|device| {
                let listener = device
                    .add_listener_local()
                    .info({
                        let state = Rc::downgrade(state);
                        let graph = graph.clone();
                        move |info| {
                            if !info.change_mask().contains(pw::device::DeviceChangeMask::PROPS) {
                                return;
                            }
                            let changed = lock(&graph).info(Kind::Device, id, props_iter(info.props()));
                            if changed && let Some(state) = state.upgrade() {
                                state.notify(&Event::Info { kind: Kind::Device, id });
                            }
                        }
                    })
                    .register();
                Bound::Device { _proxy: device, _listener: listener }
            }),
            _ => return,
        };
        match bound {
            Ok(b) => drop(state.bound.borrow_mut().insert(id, b)),
            Err(e) => log::warn!("cannot bind {kind:?} {id}: {e}"),
        }
    }
    state.notify(&Event::Added { kind, id });
}

fn on_global_remove(state: &Rc<State>, graph: &Shared, id: u32) {
    // Drop our proxy first: the server has already destroyed the object.
    let bound = state.bound.borrow_mut().remove(&id);
    if let Some(Bound::Metadata { which, .. }) = bound {
        metadata::removed(&mut lock(graph), which);
        state.notify(&Event::MetadataGone(which));
        return;
    }
    drop(bound);
    let entry = lock(graph).remove(id);
    if let Some(entry) = entry {
        state.notify(&Event::Removed(&entry));
    }
}

/// One line about the graph, for the log (SIGUSR1).
pub fn summary(graph: &Shared) -> String {
    let s = lock(graph);
    format!(
        "graph: {} nodes, {} ports, {} links, {} devices, {} clients; default sink {:?} (configured {:?}); rate {}; synced {}",
        s.nodes.len(),
        s.ports.len(),
        s.links.len(),
        s.devices.len(),
        s.clients.len(),
        s.defaults.sink,
        s.defaults.configured_sink,
        s.rate(),
        s.synced
    )
}
