//! owned by WP08: the `pw_filter` wrapper (pipewire-sys; pipewire-rs has none): ports, process callback, RT flags.
//!
//! Adopted from the verified pre-work `pw-filter/proto/src/filter.rs` (with the verifier's F2 fix).
//!
//! Rules this wrapper enforces (plan §6.1, §6.4, D4, D7, D8):
//! - The filter is created with `pw_filter_new(core, ..)` on the daemon's SHARED core, never
//!   `pw_filter_new_simple`, which makes a second context and a second client (and the context's
//!   `cpu.zero.denormals` does not reach it). One client per daemon.
//! - `PW_FILTER_FLAG_RT_PROCESS`: `process()` runs on the context's data loop (`data-loop.0`).
//! - Ports are F32 DSP mono (`format.dsp = "32 bit float mono audio"`), fixed at creation: a new port
//!   set means a new filter (an engine "session").
//! - `node.passive` is set at creation. `set_passive()` (`pw_filter_update_properties`, NULL port data =
//!   node properties) changes the property `pw-dump` shows, but the server fixes `link.passive` when each
//!   link is created, so it only affects links made afterwards (pre-work C2): re-create this filter's
//!   links after calling it (`links::LinkSet::relink`).
//! - No `node.latency` and no `node.always-process` are ever set here.
//!
//! RT contract for `Dsp::process`: no allocation, no locks, no logging, no syscalls. The wrapper itself
//! does none of these on the RT path: `pw_filter_get_dsp_buffer` is RT-safe.
//!
//! `pw_filter_get_dsp_buffer` dequeues AND re-queues a buffer, so it must run at most once per port per
//! cycle: a second call returns NULL for an input and another buffer for an output (pre-work F2: both
//! give silence). `Ports` memoises the pointer per cycle, so its accessors may be called any number of
//! times (once per 256-frame block, plan §6.4). A port whose accessor is never called in a cycle gets no
//! buffer queued (the peer reads silence).

use std::cell::{Cell, RefCell, UnsafeCell};
use std::ffi::{CStr, CString, c_char, c_void};
use std::pin::Pin;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use pipewire as pw;
use pw::properties::PropertiesBox;
use pw::sys as pw_sys;
use spa_sys::{spa_dict, spa_dict_item, spa_io_position};

/// Frames the port buffers of this process's context hold: libpipewire sizes them for the context's
/// `default.clock.quantum-limit` (8192 unless a client.conf says otherwise), not for the graph's quantum. Set
/// once by `Pw::connect`; a cycle longer than this (a forced quantum above the limit) is cut to it, so the
/// slices below never reach past a buffer.
static BUFFER_FRAMES: AtomicU32 = AtomicU32::new(u32::MAX);

/// Records the buffer size of the context (frames).
pub fn set_buffer_frames(frames: u32) {
    BUFFER_FRAMES.store(frames.max(1), Ordering::Relaxed);
}

/// The frames of a cycle of `n` that fit a port buffer of `limit` frames.
#[inline]
pub fn clamp_frames(n: u32, limit: u32) -> u32 {
    n.min(limit)
}

/// Ports per direction. The engine has 2 per channel (3 channels) in and at most 2 out.
pub const MAX_PORTS: usize = 16;

/// Implemented by the RT DSP state. Runs on the data loop thread.
pub trait Dsp: Send + 'static {
    /// `n_samples` is `min(position.clock.duration, BUFFER_FRAMES)` for this cycle: the frames the port buffers can hold.
    /// Slice by it, never by `position.clock.duration`.
    fn process(&mut self, ports: &Ports<'_>, n_samples: u32, position: &spa_io_position);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    In,
    Out,
}

/// One port to add: direction, `port.name` and `audio.channel` (FL, FR, MONO, AUX0, ...).
pub struct PortSpec<'a> {
    pub dir: Dir,
    pub name: &'a str,
    pub channel: &'a str,
}

/// `enum pw_filter_state`, as the daemon cares about it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Error,
    Unconnected,
    Connecting,
    Paused,
    Streaming,
}

impl State {
    fn from_raw(s: pw_sys::pw_filter_state) -> State {
        match s {
            pw_sys::pw_filter_state_PW_FILTER_STATE_ERROR => State::Error,
            pw_sys::pw_filter_state_PW_FILTER_STATE_CONNECTING => State::Connecting,
            pw_sys::pw_filter_state_PW_FILTER_STATE_PAUSED => State::Paused,
            pw_sys::pw_filter_state_PW_FILTER_STATE_STREAMING => State::Streaming,
            _ => State::Unconnected,
        }
    }
}

/// Port handles (the `port_data` pointers `pw_filter_add_port` returns), fixed before connect.
struct Handles {
    inputs: [*mut c_void; MAX_PORTS],
    outputs: [*mut c_void; MAX_PORTS],
    n_in: usize,
    n_out: usize,
}

// SAFETY: the pointers are opaque handles owned by the pw_filter; they are written only on the main
// thread before pw_filter_connect and read only by the data loop afterwards.
unsafe impl Send for Handles {}
unsafe impl Sync for Handles {}

/// This cycle's port buffers (built on the RT thread's stack by `on_process`). Each port's
/// `pw_filter_get_dsp_buffer` runs on first access only; later accesses return the same buffer.
pub struct Ports<'a> {
    h: &'a Handles,
    n: u32,
    /// bit i = input i fetched, bit MAX_PORTS + i = output i fetched
    fetched: Cell<u32>,
    bufs: [Cell<*mut f32>; 2 * MAX_PORTS],
}

impl Ports<'_> {
    #[inline]
    fn buf(&self, slot: usize, handle: *mut c_void) -> *mut f32 {
        let bit = 1u32 << slot;
        if self.fetched.get() & bit == 0 {
            // SAFETY: `handle` came from pw_filter_add_port of the filter whose process runs now.
            self.bufs[slot]
                .set(unsafe { pw_sys::pw_filter_get_dsp_buffer(handle, self.n) } as *mut f32);
            self.fetched.set(self.fetched.get() | bit);
        }
        self.bufs[slot].get()
    }

    #[inline]
    pub fn n_in(&self) -> usize {
        self.h.n_in
    }

    #[inline]
    pub fn n_out(&self) -> usize {
        self.h.n_out
    }

    /// Input samples of port `i` (this cycle's `n`), or None when the port has no buffer (unlinked =
    /// silence).
    #[inline]
    pub fn input(&self, i: usize) -> Option<&[f32]> {
        if i >= self.h.n_in {
            return None;
        }
        let p = self.buf(i, self.h.inputs[i]);
        // SAFETY: the server's buffer holds at least `n` samples for this cycle.
        if p.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts(p, self.n as usize) })
        }
    }

    /// Output samples of port `i`, or None when the port has no buffer. Do not hold two results for the
    /// same port at once (they alias).
    #[inline]
    #[allow(clippy::mut_from_ref)]
    pub fn output(&self, i: usize) -> Option<&mut [f32]> {
        if i >= self.h.n_out {
            return None;
        }
        let p = self.buf(MAX_PORTS + i, self.h.outputs[i]);
        // SAFETY: as in `input`; the output buffer is ours to write for this cycle.
        if p.is_null() {
            None
        } else {
            Some(unsafe { std::slice::from_raw_parts_mut(p, self.n as usize) })
        }
    }
}

type StateCb = Box<dyn Fn(State, &str)>;

struct Shared<D: Dsp> {
    ports: Handles,
    dsp: UnsafeCell<D>,
    /// enum pw_filter_state, written by state_changed on the main loop.
    state: AtomicI32,
    name: CString,
    /// Main loop only (state_changed runs there; the RT thread never reads this).
    on_state: RefCell<Option<StateCb>>,
}

pub struct Filter<D: Dsp> {
    raw: NonNull<pw_sys::pw_filter>,
    // Must outlive `raw`; freed after pw_filter_destroy in Drop.
    _hook: Pin<Box<spa_sys::spa_hook>>,
    _events: Pin<Box<pw_sys::pw_filter_events>>,
    shared: Box<Shared<D>>,
}

unsafe extern "C" fn on_process<D: Dsp>(data: *mut c_void, position: *mut spa_io_position) {
    // SAFETY: data is the Box<Shared<D>> pointer registered in Filter::new; it outlives the filter.
    let sh = unsafe { &*(data as *const Shared<D>) };
    if position.is_null() {
        return;
    }
    // SAFETY: the server passes a valid position for the cycle.
    let pos = unsafe { &*position };
    let n = clamp_frames(
        pos.clock.duration as u32,
        BUFFER_FRAMES.load(Ordering::Relaxed),
    );
    let ports = Ports {
        h: &sh.ports,
        n,
        fetched: Cell::new(0),
        bufs: [const { Cell::new(ptr::null_mut()) }; 2 * MAX_PORTS],
    };
    // SAFETY: only the data loop touches dsp after connect (single RT thread per filter).
    let dsp = unsafe { &mut *sh.dsp.get() };
    dsp.process(&ports, n, pos);
}

unsafe extern "C" fn on_state_changed<D: Dsp>(
    data: *mut c_void,
    old: pw_sys::pw_filter_state,
    state: pw_sys::pw_filter_state,
    error: *const c_char,
) {
    // SAFETY: as in on_process.
    let sh = unsafe { &*(data as *const Shared<D>) };
    sh.state.store(state, Ordering::Release);
    let name = |st| {
        // SAFETY: pw_filter_state_as_string returns a static string.
        unsafe { CStr::from_ptr(pw_sys::pw_filter_state_as_string(st)) }.to_string_lossy()
    };
    let err = if error.is_null() {
        String::new()
    } else {
        // SAFETY: a NUL-terminated string valid for this call.
        unsafe { CStr::from_ptr(error) }
            .to_string_lossy()
            .into_owned()
    };
    log::debug!(
        "filter {}: {} -> {} {err}",
        sh.name.to_string_lossy(),
        name(old),
        name(state)
    );
    if let Ok(cb) = sh.on_state.try_borrow()
        && let Some(cb) = cb.as_ref()
    {
        cb(State::from_raw(state), &err);
    }
}

impl<D: Dsp> Filter<D> {
    /// Creates the filter, adds its ports, registers the events and connects with
    /// `PW_FILTER_FLAG_RT_PROCESS`. `core` is the daemon's single shared core (`Pw::core`).
    /// Main loop only. `on_state` runs on the main loop on every state change, but not for the
    /// teardown in `Drop`. It must not drop this Filter (the callback runs inside the filter's own
    /// event dispatch) and must not borrow what owns the session being dropped.
    pub fn new(
        core: &pw::core::Core,
        name: &str,
        props: PropertiesBox,
        ports: &[PortSpec],
        dsp: D,
        on_state: Option<StateCb>,
    ) -> Result<Self, String> {
        if ports.iter().filter(|p| p.dir == Dir::In).count() > MAX_PORTS
            || ports.iter().filter(|p| p.dir == Dir::Out).count() > MAX_PORTS
        {
            return Err(format!(
                "filter {name}: more than {MAX_PORTS} ports in one direction"
            ));
        }
        let cname = CString::new(name).map_err(|e| e.to_string())?;
        let mut shared = Box::new(Shared {
            ports: Handles {
                inputs: [ptr::null_mut(); MAX_PORTS],
                outputs: [ptr::null_mut(); MAX_PORTS],
                n_in: 0,
                n_out: 0,
            },
            dsp: UnsafeCell::new(dsp),
            state: AtomicI32::new(pw_sys::pw_filter_state_PW_FILTER_STATE_UNCONNECTED),
            name: cname,
            on_state: RefCell::new(on_state),
        });
        // SAFETY: both are plain C structs for which all-zero is the empty value.
        let mut events: Pin<Box<pw_sys::pw_filter_events>> =
            Box::pin(unsafe { std::mem::zeroed() });
        events.version = pw_sys::PW_VERSION_FILTER_EVENTS;
        events.process = Some(on_process::<D>);
        events.state_changed = Some(on_state_changed::<D>);
        // SAFETY: as above.
        let mut hook: Pin<Box<spa_sys::spa_hook>> = Box::pin(unsafe { std::mem::zeroed() });
        let data = &*shared as *const Shared<D> as *mut c_void;

        // SAFETY: pw_filter_new takes ownership of props; `core` is the live shared core.
        let raw = unsafe {
            pw_sys::pw_filter_new(core.as_raw_ptr(), shared.name.as_ptr(), props.into_raw())
        };
        let raw = NonNull::new(raw).ok_or_else(|| format!("pw_filter_new({name}) failed"))?;
        // SAFETY: hook and events are pinned boxes owned by the Filter, which outlives the registration
        // (pw_filter_destroy removes the hook).
        unsafe {
            pw_sys::pw_filter_add_listener(
                raw.as_ptr(),
                hook.as_mut().get_unchecked_mut(),
                events.as_ref().get_ref(),
                data,
            )
        };

        for spec in ports {
            let mut pp = PropertiesBox::new();
            pp.insert("format.dsp", "32 bit float mono audio");
            pp.insert("port.name", spec.name);
            pp.insert("audio.channel", spec.channel);
            let dir = match spec.dir {
                Dir::In => spa_sys::SPA_DIRECTION_INPUT,
                Dir::Out => spa_sys::SPA_DIRECTION_OUTPUT,
            };
            // SAFETY: the filter is live; the properties' ownership passes to the port. The per-port user
            // data is unused (8 bytes); the returned pointer is the handle for get_dsp_buffer.
            let pd = unsafe {
                pw_sys::pw_filter_add_port(
                    raw.as_ptr(),
                    dir,
                    pw_sys::pw_filter_port_flags_PW_FILTER_PORT_FLAG_MAP_BUFFERS,
                    8,
                    pp.into_raw(),
                    ptr::null_mut(),
                    0,
                )
            };
            if pd.is_null() {
                // SAFETY: nothing is connected yet.
                unsafe { pw_sys::pw_filter_destroy(raw.as_ptr()) };
                return Err(format!("pw_filter_add_port({}) failed", spec.name));
            }
            let p = &mut shared.ports;
            match spec.dir {
                Dir::In => {
                    p.inputs[p.n_in] = pd;
                    p.n_in += 1;
                }
                Dir::Out => {
                    p.outputs[p.n_out] = pd;
                    p.n_out += 1;
                }
            }
        }

        // SAFETY: the filter is live and has its ports.
        let res = unsafe {
            pw_sys::pw_filter_connect(
                raw.as_ptr(),
                pw_sys::pw_filter_flags_PW_FILTER_FLAG_RT_PROCESS,
                ptr::null_mut(),
                0,
            )
        };
        // From here Drop destroys the filter, also on the error path.
        let f = Filter {
            raw,
            _hook: hook,
            _events: events,
            shared,
        };
        if res < 0 {
            return Err(format!("pw_filter_connect({name}) = {res}"));
        }
        Ok(f)
    }

    /// The node's global id, once the filter is connected (`u32::MAX` before).
    pub fn node_id(&self) -> u32 {
        // SAFETY: the filter is live.
        unsafe { pw_sys::pw_filter_get_node_id(self.raw.as_ptr()) }
    }

    pub fn state(&self) -> State {
        State::from_raw(self.shared.state.load(Ordering::Acquire))
    }

    /// Updates node properties (NULL port data). Main loop only. Returns the C result (negative errno).
    pub fn update_props(&self, kv: &[(&CStr, &CStr)]) -> i32 {
        let items: Vec<spa_dict_item> = kv
            .iter()
            .map(|(k, v)| spa_dict_item {
                key: k.as_ptr(),
                value: v.as_ptr(),
            })
            .collect();
        let dict = spa_dict {
            flags: 0,
            n_items: items.len() as u32,
            items: items.as_ptr(),
        };
        // SAFETY: the filter is live; the dict and its strings outlive the call (the server copies them).
        unsafe { pw_sys::pw_filter_update_properties(self.raw.as_ptr(), ptr::null_mut(), &dict) }
    }

    /// Runs `f` on the data loop thread, between cycles, with exclusive access to the DSP state, and
    /// waits for it (a blocking `pw_loop_invoke`). Main loop only; not for the RT path. For the mic's
    /// warm-up before the first frame (redo it for every new filter) and for swapping state in and out.
    /// False when the data loop is not there (then `f` has not run).
    pub fn invoke(&self, f: impl FnOnce(&mut D) + Send) -> bool {
        struct Call<'a, D>(&'a UnsafeCell<D>, Option<&'a mut dyn FnMut(&mut D)>);
        unsafe extern "C" fn tramp<D>(
            _l: *mut spa_sys::spa_loop,
            _async: bool,
            _seq: u32,
            _d: *const c_void,
            _s: usize,
            user: *mut c_void,
        ) -> i32 {
            // SAFETY: `user` is the Call on the caller's stack, which waits for this to return.
            let call = unsafe { &mut *(user as *mut Call<D>) };
            if let Some(f) = call.1.take() {
                // SAFETY: the data loop is the only thread that touches the DSP state while the filter is
                // connected, and process() cannot run while this runs on it.
                f(unsafe { &mut *call.0.get() });
            }
            0
        }
        let mut f = Some(f);
        let mut run = |d: &mut D| {
            if let Some(f) = f.take() {
                f(d);
            }
        };
        let mut call = Call(&self.shared.dsp, Some(&mut run));
        // SAFETY: the filter is live; the loop and its methods belong to it. The call is blocking, so
        // `call` outlives the trampoline.
        unsafe {
            let l = pw_sys::pw_filter_get_data_loop(self.raw.as_ptr());
            if l.is_null() {
                return false;
            }
            let iface = &mut (*(*l).loop_).iface;
            let m = iface.cb.funcs as *const spa_sys::spa_loop_methods;
            let Some(invoke) = (*m).invoke else {
                return false;
            };
            invoke(
                iface.cb.data,
                Some(tramp::<D>),
                0,
                ptr::null(),
                0,
                true,
                &mut call as *mut Call<D> as *mut c_void,
            ) >= 0
        }
    }

    /// D7: `node.passive=true` on the engine in "Let the output sleep" mode; the voice is passive unless
    /// meters, the analyser or "hear yourself" need it. Existing links keep their old passivity (C2):
    /// re-create them afterwards (`LinkSet::relink`).
    pub fn set_passive(&self, on: bool) -> i32 {
        self.update_props(&[(c"node.passive", if on { c"true" } else { c"false" })])
    }

    /// Current value of a node property as the filter sees it.
    pub fn prop(&self, key: &str) -> Option<String> {
        // SAFETY: the filter is live; the returned properties belong to it.
        let props = unsafe { pw_sys::pw_filter_get_properties(self.raw.as_ptr(), ptr::null_mut()) };
        if props.is_null() {
            return None;
        }
        let k = CString::new(key).ok()?;
        // SAFETY: `props` is valid and `k` is NUL-terminated.
        let v = unsafe { pw_sys::pw_properties_get(props, k.as_ptr()) };
        // SAFETY: a NUL-terminated string owned by the properties.
        if v.is_null() {
            None
        } else {
            Some(unsafe { CStr::from_ptr(v) }.to_string_lossy().into_owned())
        }
    }
}

impl<D: Dsp> Drop for Filter<D> {
    fn drop(&mut self) {
        // Disconnects, removes the node from the data loop (synchronised), frees the ports. After this
        // returns process() can no longer run, so `shared` is freed safely afterwards.
        // pw_filter_destroy emits Unconnected synchronously: a deliberate drop is not a loss, and the
        // callback may borrow what is dropping us.
        self.shared.on_state.borrow_mut().take();
        // SAFETY: the filter is live and destroyed exactly once.
        unsafe { pw_sys::pw_filter_destroy(self.raw.as_ptr()) };
    }
}

/// MXCSR for the FTZ/DAZ probe (bit 15 = FTZ, bit 6 = DAZ): one instruction, RT-safe.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub fn mxcsr() -> u32 {
    let mut v: u32 = 0;
    // SAFETY: stmxcsr stores the 32-bit control register to the given address.
    unsafe {
        std::arch::asm!("stmxcsr [{0}]", in(reg) &mut v as *mut u32, options(nostack, preserves_flags))
    };
    v
}

#[cfg(not(target_arch = "x86_64"))]
pub fn mxcsr() -> u32 {
    0
}

/// FTZ (bit 15) and DAZ (bit 6) both set in an MXCSR value.
pub fn ftz_daz(mxcsr: u32) -> bool {
    mxcsr & (1 << 15) != 0 && mxcsr & (1 << 6) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cycle_longer_than_the_buffers_is_cut_to_them() {
        assert_eq!(clamp_frames(1024, 2048), 1024);
        assert_eq!(clamp_frames(2048, 2048), 2048);
        assert_eq!(clamp_frames(4096, 2048), 2048);
        assert_eq!(clamp_frames(4096, u32::MAX), 4096);
    }

    #[test]
    fn ftz_daz_bits() {
        assert!(ftz_daz(0x9fc0));
        assert!(!ftz_daz(0x1f80));
        assert!(!ftz_daz(0x8000));
        assert!(!ftz_daz(0x0040));
    }
}
