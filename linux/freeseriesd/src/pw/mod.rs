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

use crate::daemon::{CONNECT_PATIENCE, ExitReason, STOP_SIGNALS};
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
    Error {
        id: u32,
        seq: i32,
        res: i32,
        message: &'a str,
    },
}

/// A proxy we hold for a global, and its listener. Dropping it unbinds.
enum Bound {
    Node {
        _proxy: pw::node::Node,
        _listener: pw::node::NodeListener,
    },
    Device {
        _proxy: pw::device::Device,
        _listener: pw::device::DeviceListener,
    },
    Metadata {
        which: Which,
        proxy: pw::metadata::Metadata,
        _listener: pw::metadata::MetadataListener,
    },
}

type Observer = Rc<dyn Fn(&Event)>;
type SyncWaiter = (AsyncSeq, Box<dyn FnOnce()>);

#[derive(Default)]
struct State {
    /// The core reported EPIPE: the server is gone and nothing more can be sent.
    gone: std::cell::Cell<bool>,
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
/// The context's `default.clock.quantum-limit` (client.conf merged into its properties): what libpipewire
/// sizes the port buffers for. libpipewire's own default is 8192.
fn quantum_limit(context: &pw::context::ContextRc) -> u32 {
    // SAFETY: the context is alive; the properties it returns live as long as it does, and the string
    // is copied out here.
    let v = unsafe {
        let props = pw::sys::pw_context_get_properties(context.as_raw_ptr());
        if props.is_null() {
            return 8192;
        }
        let key = c"default.clock.quantum-limit";
        let p = pw::sys::pw_properties_get(props, key.as_ptr());
        if p.is_null() {
            return 8192;
        }
        std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned()
    };
    v.trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(8192)
}

fn app_name(instance: Instance) -> &'static str {
    match instance {
        Instance::Release => "FreeSeries",
        Instance::Dev => "FreeSeries (dev)",
    }
}

/// Why `Pw::connect` gave up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    /// No server within `CONNECT_PATIENCE`, or no context: exit 75.
    Unavailable(String),
    /// SIGTERM, SIGINT or SIGHUP arrived while waiting: session end, exit 0 (§4).
    Stopped(libc::c_int),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            ConnectError::Unavailable(e) => f.write_str(e),
            ConnectError::Stopped(sig) => {
                write!(f, "stopped by signal {sig} while waiting for PipeWire")
            }
        }
    }
}

/// Waits up to `d` for one of `STOP_SIGNALS` and takes it. The daemon blocks them for every thread
/// (`daemon::block_signals`) and handles them with signalfds once the loop runs; before that, while the
/// connect retry waits, they would stay pending and stop nothing. `None` after the timeout (or another
/// signal's interruption).
fn take_stop_signal(d: Duration) -> Option<libc::c_int> {
    // SAFETY: plain libc calls on a local sigset and timespec.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for s in STOP_SIGNALS {
            libc::sigaddset(&mut set, s);
        }
        let ts = libc::timespec {
            tv_sec: d.as_secs() as libc::time_t,
            tv_nsec: d.subsec_nanos() as libc::c_long,
        };
        let sig = libc::sigtimedwait(&set, std::ptr::null_mut(), &ts);
        (sig > 0).then_some(sig)
    }
}

impl Pw {
    /// Connects to the PipeWire server, retrying for `CONNECT_PATIENCE` (at login the daemon may start
    /// before the server is up). Between tries it waits for a stop signal, not in a plain sleep, so
    /// `systemctl --user stop` ends the wait at once.
    pub fn connect(
        ml: &'static pw::main_loop::MainLoopRc,
        instance: Instance,
    ) -> Result<Pw, ConnectError> {
        let props = properties! {
            "application.name" => app_name(instance),
            "application.id" => "dev.freeseries.app",
            // FTZ/DAZ on the data thread: denormals in IIR tails cost 100x per sample.
            "cpu.zero.denormals" => "true",
            // The default client.conf loads modules this daemon never uses: no devices, no endpoints
            // and no node factory of its own (nodes are made by the server's `adapter`).
            "module.client-device" => "false",
            "module.session-manager" => "false",
            "module.adapter" => "false",
            // Do not mlock the mapped port buffers: the server sizes them for clock.quantum-limit
            // (2 x 32 KiB per port) and mlock makes every page resident, while a 1024-frame cycle
            // touches 4 KiB of each.
            "mem.allow-mlock" => "false",
        };
        let context = pw::context::ContextRc::new(ml, Some(props)).map_err(|e| {
            ConnectError::Unavailable(format!("cannot create the PipeWire context: {e}"))
        })?;
        filter::set_buffer_frames(quantum_limit(&context));
        let give_up = Instant::now() + CONNECT_PATIENCE;
        let mut said = false;
        let core = loop {
            match context.connect_rc(None) {
                Ok(core) => break core,
                Err(e) if Instant::now() < give_up => {
                    if !said {
                        log::warn!(
                            "PipeWire is not there yet ({e}); retrying for {CONNECT_PATIENCE:?}"
                        );
                        said = true;
                    }
                    let pause = give_up
                        .saturating_duration_since(Instant::now())
                        .min(Duration::from_millis(250));
                    if let Some(sig) = take_stop_signal(pause) {
                        return Err(ConnectError::Stopped(sig));
                    }
                }
                Err(e) => {
                    return Err(ConnectError::Unavailable(format!(
                        "cannot connect to PipeWire within {CONNECT_PATIENCE:?}: {e}"
                    )));
                }
            }
        };
        let registry = core.get_registry_rc().map_err(|e| {
            ConnectError::Unavailable(format!("cannot get the PipeWire registry: {e}"))
        })?;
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
    /// False when the sync could not be sent (then `f` never runs).
    pub fn sync(&self, f: impl FnOnce() + 'static) -> bool {
        if self.is_gone() {
            return false;
        }
        match self.core.sync(0) {
            Ok(seq) => {
                self.state.syncs.borrow_mut().push((seq, Box::new(f)));
                true
            }
            Err(e) => {
                log::warn!("core sync failed: {e}");
                false
            }
        }
    }

    /// The server went away (the core reported EPIPE): nothing sent from now on arrives.
    pub fn is_gone(&self) -> bool {
        self.state.gone.get()
    }

    /// The bound `default` or `settings` metadata, for writes (`set_property`, WP10, WP11).
    pub fn with_metadata<R>(
        &self,
        which: Which,
        f: impl FnOnce(&pw::metadata::Metadata) -> R,
    ) -> Option<R> {
        let bound = self.state.bound.borrow();
        bound
            .values()
            .find_map(|b| match b {
                Bound::Metadata {
                    which: w, proxy, ..
                } if *w == which => Some(proxy),
                _ => None,
            })
            .map(f)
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
                    let state = state.upgrade();
                    if id == pw::core::PW_ID_CORE && res == -libc::EPIPE {
                        log::error!("the PipeWire server went away ({message})");
                        if let Some(state) = &state {
                            state.gone.set(true);
                        }
                        if let Some(cx) = crate::daemon::try_cx() {
                            cx.exit(ExitReason::PipeWireGone);
                        }
                    } else {
                        log::warn!("PipeWire error on {id} (seq {seq}): {message} ({res})");
                    }
                    if let Some(state) = state {
                        state.notify(&Event::Error {
                            id,
                            seq,
                            res,
                            message,
                        });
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
                        let Some(i) = syncs.iter().position(|(s, _)| *s == seq) else {
                            return;
                        };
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
                    let (Some(state), Some(registry)) = (state.upgrade(), registry.upgrade())
                    else {
                        return;
                    };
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
        let _ = self.sync(move || {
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

fn props_iter<'a>(
    props: Option<&'a pw::spa::utils::dict::DictRef>,
) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
    props.into_iter().flat_map(|d| d.iter())
}

fn on_global(
    state: &Rc<State>,
    registry: &pw::registry::RegistryRc,
    graph: &Shared,
    g: &pw::registry::GlobalObject<&pw::spa::utils::dict::DictRef>,
) {
    let Some(kind) = Kind::from_type(g.type_.to_str()) else {
        return;
    };
    let id = g.id;
    if kind == Kind::Metadata {
        let Some(which) = g
            .props
            .and_then(|p| p.get("metadata.name"))
            .and_then(Which::from_name)
        else {
            return;
        };
        if state
            .bound
            .borrow()
            .values()
            .any(|b| matches!(b, Bound::Metadata { which: w, .. } if *w == which))
        {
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
        state.bound.borrow_mut().insert(
            id,
            Bound::Metadata {
                which,
                proxy: md,
                _listener: listener,
            },
        );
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
                            let changed =
                                lock(&graph).info(Kind::Node, id, props_iter(info.props()));
                            if changed && let Some(state) = state.upgrade() {
                                state.notify(&Event::Info {
                                    kind: Kind::Node,
                                    id,
                                });
                            }
                        }
                    })
                    .register();
                Bound::Node {
                    _proxy: node,
                    _listener: listener,
                }
            }),
            Kind::Device => registry.bind::<pw::device::Device, _>(g).map(|device| {
                let listener = device
                    .add_listener_local()
                    .info({
                        let state = Rc::downgrade(state);
                        let graph = graph.clone();
                        move |info| {
                            if !info
                                .change_mask()
                                .contains(pw::device::DeviceChangeMask::PROPS)
                            {
                                return;
                            }
                            let changed =
                                lock(&graph).info(Kind::Device, id, props_iter(info.props()));
                            if changed && let Some(state) = state.upgrade() {
                                state.notify(&Event::Info {
                                    kind: Kind::Device,
                                    id,
                                });
                            }
                        }
                    })
                    .register();
                Bound::Device {
                    _proxy: device,
                    _listener: listener,
                }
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
