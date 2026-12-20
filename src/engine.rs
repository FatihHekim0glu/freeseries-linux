//! Engine control: owns the audio session on its own thread and keeps audio flowing.
//!
//! The user hands it a plan: the channels (one virtual device each: Game, Chat, ...) with their
//! own volume and EQ, and the real outputs in order of preference, each with its own EQ. The
//! engine mixes the channels and plays them on the best output that is usable right now, moving
//! when that changes (headset switched off, device unplugged, headset back on). It also reopens
//! the session when the OS invalidates it (spatial sound toggled, format changed).

use crate::eq::Preset;
use crate::probe::{Probe, Tone};
use crate::spectrum::LazyTap;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::AcqRel, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub channels: u16,
    pub sample_rate: u32,
    /// Spatial sound (Atmos, DTS, Sonic) is switched on for this endpoint in Windows.
    pub spatial: bool,
    /// What one of our own devices is for. `None` for everything else, and for every device on
    /// Windows, where the UI tells ours apart by name. Left out of the JSON when `None`, so what
    /// Windows sends the UI is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<DeviceRole>,
    /// USB (vendor, product) of the hardware behind the device, for `Presence`. `Some((0, 0))`: known
    /// not to be USB (Bluetooth, PCI), so a USB headset's state never applies to it. `None`: not
    /// known (Windows), so it is matched by name. Never sent to the UI.
    #[serde(skip)]
    pub usb: Option<(u16, u16)>,
}

/// What one of our own devices is for. The channels' roles are spelled like their keys
/// (`Channel::id`): "main", "media", "chat".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceRole {
    /// The channel apps play into by default: plain "FreeSeries".
    Main,
    Media,
    Chat,
    /// "FreeSeries Mic", what voice apps record.
    Mic,
    /// Where the mic's processed signal goes in, on its way to `Mic`.
    MicFeed,
}

impl DeviceRole {
    pub const ALL: [DeviceRole; 5] = [DeviceRole::Main, DeviceRole::Media, DeviceRole::Chat, DeviceRole::Mic, DeviceRole::MicFeed];

    /// As it is spelled in JSON, and in a channel's key.
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceRole::Main => "main",
            DeviceRole::Media => "media",
            DeviceRole::Chat => "chat",
            DeviceRole::Mic => "mic",
            DeviceRole::MicFeed => "micFeed",
        }
    }
}

impl std::str::FromStr for DeviceRole {
    type Err = ();
    fn from_str(name: &str) -> Result<Self, ()> {
        DeviceRole::ALL.into_iter().find(|r| r.as_str() == name).ok_or(())
    }
}

/// What one audio session does: capture everything played into each source, mix, play on `to`.
#[derive(Debug, Clone, PartialEq)]
pub struct Mix {
    pub sources: Vec<Source>,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// Which channel's volume and EQ apply (`Dsp::channel`).
    pub channel: String,
    /// The virtual device to capture, by device id.
    pub from: String,
}

/// One virtual device apps play into, with the volume and EQ that belong to it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    /// Stable key: "main", "chat", ...
    pub id: String,
    pub from: String,
    /// Linear gain, 0 (muted) to 1.
    pub volume: f32,
    pub preset: Preset,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Output {
    pub id: String,
    pub preset: Preset,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    /// The virtual devices apps play into. Mixed together.
    pub channels: Vec<Channel>,
    /// Real outputs, most preferred first.
    pub outputs: Vec<Output>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum Status {
    Stopped,
    Running { output: String },
    /// A plan is set but nothing is playing; holds the last error. Retried every `Timing::retry`.
    Reconnecting { error: String },
}

/// The audio I/O boundary. The real one is `wasapi::Wasapi`; tests use a fake.
pub trait AudioBackend: Send + 'static {
    /// Dropping the session stops audio.
    type Session;
    fn outputs(&self) -> Result<Vec<DeviceInfo>, String>;
    /// `on_lost` must be called when the session dies on its own and needs reopening.
    fn open(&self, mix: &Mix, dsp: Arc<Dsp>, on_lost: Box<dyn Fn() + Send + Sync>) -> Result<Self::Session, String>;
    /// Whether a lost session may keep running until its replacement is open (or failed), so a
    /// reopen that only changes settings has no gap. Off by default: Windows drops first.
    fn overlap_reopen(&self) -> bool {
        false
    }
}

/// Whether an output that Windows still lists can actually be heard. A wireless headset with a
/// base station keeps its audio endpoint while the headset itself is switched off.
pub trait Presence: Send + 'static {
    /// `false` only when the device is known to be off. Anything unknown counts as on.
    fn is_on(&self, output: &DeviceInfo) -> bool;
}

/// No extra knowledge: every listed output counts as on.
pub struct AlwaysOn;
impl Presence for AlwaysOn {
    fn is_on(&self, _: &DeviceInfo) -> bool {
        true
    }
}

#[derive(Clone, Copy)]
pub struct Timing {
    /// Between attempts while nothing is playing.
    pub retry: Duration,
    /// Between checks for a better or vanished output while playing.
    pub watch: Duration,
    /// Between attempts while none of the plan's outputs is usable (absent, or its headset is off). A host
    /// that pokes the engine whenever that can change (Linux: registry events and headset presence) sets
    /// this long; `retry` otherwise.
    pub absent: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing { retry: Duration::from_millis(500), watch: Duration::from_secs(2), absent: Duration::from_millis(500) }
    }
}

/// A preset the UI sets and an audio callback picks up, without the callback ever blocking.
#[derive(Default)]
pub struct PresetCell {
    preset: Mutex<Preset>,
    dirty: AtomicBool,
}

impl PresetCell {
    pub fn set(&self, preset: Preset) {
        *self.preset.lock().unwrap() = preset;
        self.dirty.store(true, Relaxed);
    }

    pub fn get(&self) -> Preset {
        self.preset.lock().unwrap().clone()
    }

    /// For the audio callback: the preset, if it changed since the last call. Allocates a copy of
    /// the bands; on a real-time thread use `take_changed_into`.
    pub fn take_changed(&self) -> Option<Preset> {
        let mut preset = Preset::default();
        self.take_changed_into(&mut preset).then_some(preset)
    }

    /// For the audio callback: copies the preset into `into` if it changed since the last call.
    /// Never blocks, and never allocates while `into.bands` has room for it (reserve
    /// `eq::MAX_BANDS`). `false`: nothing new, `into` is untouched.
    pub fn take_changed_into(&self, into: &mut Preset) -> bool {
        if !self.dirty.swap(false, Relaxed) {
            return false;
        }
        match self.preset.try_lock() {
            Ok(p) => {
                into.preamp_db = p.preamp_db;
                into.bands.clear();
                into.bands.extend_from_slice(&p.bands);
                true
            }
            Err(_) => {
                self.dirty.store(true, Relaxed); // UI holds the lock right now, pick it up next callback
                false
            }
        }
    }
}

/// The loudest sample since someone last looked: what a level meter shows.
#[derive(Default)]
pub struct PeakMeter(AtomicU32);

impl PeakMeter {
    /// For the audio callback. Lock-free: for non-negative floats, the larger value has the larger bit pattern.
    pub fn feed(&self, samples: &[f32]) {
        let peak = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
        self.0.fetch_max(peak.to_bits(), Relaxed);
    }

    /// The peak since the last call, linear (1.0 is full scale), and starts over.
    pub fn take(&self) -> f32 {
        f32::from_bits(self.0.swap(0, Relaxed))
    }
}

/// One channel's settings, shared with its capture callback.
pub struct ChannelDsp {
    pub eq: PresetCell,
    volume: AtomicU32,
    pub meter: PeakMeter,
    /// What the channel captured, before its EQ, and the same after it (before its volume). They
    /// hold their rings only while the analyser is on (`Dsp::set_analysing`).
    before: LazyTap,
    after: LazyTap,
}

impl Default for ChannelDsp {
    fn default() -> Self {
        ChannelDsp {
            eq: PresetCell::default(),
            volume: AtomicU32::new(1f32.to_bits()),
            meter: PeakMeter::default(),
            before: LazyTap::default(),
            after: LazyTap::default(),
        }
    }
}

impl ChannelDsp {
    pub fn set_volume(&self, volume: f32) {
        self.volume.store(volume.clamp(0.0, 1.0).to_bits(), Relaxed);
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume.load(Relaxed))
    }

    /// For the audio callback, like `Dsp::tap`: `after_eq` picks which of the two taps.
    pub fn tap(&self, after_eq: bool, interleaved: &[f32], channels: usize, sample_rate: f32) {
        (if after_eq { &self.after } else { &self.before }).push(interleaved, channels, sample_rate);
    }

    fn set_taps(&self, on: bool) {
        self.before.set_on(on);
        self.after.set_on(on);
    }
}

/// Everything the audio callbacks share with the rest of the app. `eq` is the output's EQ, applied
/// to the mix; each channel has its own on top of that.
#[derive(Default)]
pub struct Dsp {
    pub eq: PresetCell,
    bypass: AtomicBool,
    /// Presets play without their headroom cut; the limiter keeps the peaks in (see `eq::Limiter`).
    loud: AtomicBool,
    analysing: AtomicBool,
    tap: LazyTap,
    /// The finished mix, after the output EQ and the limiter.
    pub meter: PeakMeter,
    channels: Mutex<HashMap<String, Arc<ChannelDsp>>>,
    /// The ear test's signal: what is wanted, and the generator the output is playing.
    probe: Mutex<(Option<Tone>, Option<Probe>)>,
}

impl Dsp {
    /// Replaces everything that plays with the ear test's signal, or stops it with `None`.
    pub fn set_probe(&self, tone: Option<Tone>) {
        self.probe.lock().unwrap().0 = tone.map(Tone::clamped);
    }

    /// For the output callback, before the output EQ: while a tone is set, the mix is swapped for it.
    /// Never blocks; a block that arrives while the UI is changing it plays as it was.
    pub fn probe_into(&self, data: &mut [f32], channels: usize, rate: f32) {
        let Ok(mut probe) = self.probe.try_lock() else { return };
        let (want, playing) = &mut *probe;
        match want {
            None => *playing = None,
            Some(tone) => {
                if playing.as_ref().is_none_or(|p| p.tone != *tone || p.rate() != rate) {
                    *playing = Some(Probe::new(*tone, rate));
                }
                playing.as_mut().unwrap().fill(data, channels);
            }
        }
    }

    /// The settings of one channel, created on first use.
    pub fn channel(&self, id: &str) -> Arc<ChannelDsp> {
        let mut channels = self.channels.lock().unwrap();
        if let Some(channel) = channels.get(id) {
            return channel.clone();
        }
        let channel = Arc::new(ChannelDsp::default());
        if self.analysing() {
            channel.set_taps(true); // under the lock `set_analysing` takes too
        }
        channels.insert(id.to_string(), channel.clone());
        channel
    }

    /// Peak level per channel since the last call, for the mixer's meters. "out" is the finished mix.
    pub fn levels(&self) -> HashMap<String, f32> {
        let mut levels: HashMap<String, f32> = self.channels.lock().unwrap().iter().map(|(id, c)| (id.clone(), c.meter.take())).collect();
        levels.insert("out".into(), self.meter.take());
        levels
    }

    pub fn set_bypass(&self, bypass: bool) {
        self.bypass.store(bypass, Relaxed);
    }

    pub fn bypassed(&self) -> bool {
        self.bypass.load(Relaxed)
    }

    pub fn set_loud(&self, loud: bool) {
        self.loud.store(loud, Relaxed);
    }

    pub fn loud(&self) -> bool {
        self.loud.load(Relaxed)
    }

    /// The analyser only costs anything while someone is looking at it: its taps hold their rings
    /// (32 KiB each, one for the mix and two per channel) only while it is on. Not for the audio thread.
    pub fn set_analysing(&self, on: bool) {
        // Under the channel list's lock, so a channel created meanwhile gets its taps too.
        let channels = self.channels.lock().unwrap();
        if on {
            self.tap.set_on(true);
            channels.values().for_each(|c| c.set_taps(true));
        }
        self.analysing.store(on, Relaxed);
        if !on {
            self.tap.set_on(false);
            channels.values().for_each(|c| c.set_taps(false));
        }
    }

    pub fn analysing(&self) -> bool {
        self.analysing.load(Relaxed)
    }

    /// For the audio callback: hands the processed audio to the analyser. Never blocks and never
    /// allocates; a block that arrives while the UI is reading is simply skipped.
    pub fn tap(&self, interleaved: &[f32], channels: usize, sample_rate: f32) {
        if self.analysing.load(Relaxed) {
            self.tap.push(interleaved, channels, sample_rate);
        }
    }

    /// dBFS per log-spaced band of what is playing, or `None` while the analyser is off.
    pub fn spectrum(&self, bands: usize) -> Option<Vec<f32>> {
        if !self.analysing.load(Relaxed) {
            return None;
        }
        self.tap.spectrum(bands)
    }

    /// One channel's spectrum before or after its own EQ. `None` while the analyser is off or the
    /// channel has never been set up.
    pub fn channel_spectrum(&self, id: &str, after_eq: bool, bands: usize) -> Option<Vec<f32>> {
        if !self.analysing.load(Relaxed) {
            return None;
        }
        let channel = self.channels.lock().unwrap().get(id)?.clone();
        (if after_eq { &channel.after } else { &channel.before }).spectrum(bands)
    }
}

enum Cmd {
    Plan(Option<Plan>),
    Preset(Preset),
    Lost(u64),
    /// Look at the outputs now instead of at the next `Timing` tick.
    Poke,
    Quit,
}

type Listener = Box<dyn FnMut(&Status) + Send>;

/// The status, and who wants to hear when it changes.
struct Shared {
    status: Mutex<Status>,
    listeners: Mutex<Vec<Listener>>,
    /// A `Cmd::Poke` is on its way: a burst of pokes runs one tick, not one each.
    poked: AtomicBool,
}

pub struct Engine {
    cmd: mpsc::Sender<Cmd>,
    pub dsp: Arc<Dsp>,
    shared: Arc<Shared>,
}

impl Engine {
    pub fn start<B: AudioBackend, P: Presence>(backend: B, presence: P) -> Engine {
        Self::start_with(backend, presence, Timing::default())
    }

    pub fn start_with<B: AudioBackend, P: Presence>(backend: B, presence: P, timing: Timing) -> Engine {
        let (tx, rx) = mpsc::channel();
        let dsp = Arc::new(Dsp::default());
        let shared = Arc::new(Shared { status: Mutex::new(Status::Stopped), listeners: Mutex::default(), poked: AtomicBool::new(false) });
        let engine = Engine { cmd: tx.clone(), dsp: dsp.clone(), shared: shared.clone() };

        // Named, so it can be told apart in a profiler or a per-thread wakeup count.
        let spawned = std::thread::Builder::new().name("engine".into()).spawn(move || {
            let mut plan: Option<Plan> = None;
            // The live session and the id of the output it plays on.
            let mut session: Option<(B::Session, String)> = None;
            // Both streams of a session usually die together; the generation lets the second
            // "lost" of an already-replaced session be ignored instead of killing the new one.
            // A failed attempt takes a generation too, so the live session's own is kept apart:
            // without it, a failed switch made the playing session's "lost" look stale.
            let (mut generation, mut live) = (0u64, 0u64);
            // The last look found none of the plan's outputs usable: nothing to retry until a poke.
            let mut none_usable = false;
            loop {
                let wait = match (&plan, &session) {
                    (None, _) => None,
                    (Some(_), None) => Some(if none_usable { timing.absent } else { timing.retry }),
                    (Some(_), Some(_)) => Some(timing.watch),
                };
                let cmd = match wait {
                    Some(wait) => match rx.recv_timeout(wait) {
                        Ok(cmd) => Some(cmd),
                        Err(RecvTimeoutError::Timeout) => None,
                        Err(RecvTimeoutError::Disconnected) => return,
                    },
                    None => match rx.recv() {
                        Ok(cmd) => Some(cmd),
                        Err(_) => return,
                    },
                };
                // A session that was lost stays open until its replacement is up (or has failed), so a
                // change that only needs a reopen (passivity: "let the output sleep", the ear test)
                // swaps without a gap; a dead one costs nothing to keep for that long.
                let mut retiring: Option<(B::Session, String)> = None;
                match cmd {
                    Some(Cmd::Quit) => return,
                    Some(Cmd::Plan(new)) => {
                        if new.as_ref().map(sources) != plan.as_ref().map(sources) {
                            session = None; // other virtual devices: nothing of the old session survives
                        }
                        plan = new;
                        if let Some(p) = &plan {
                            // Volumes and channel EQs apply live, with or without a reopen.
                            for c in &p.channels {
                                let live = dsp.channel(&c.id);
                                live.set_volume(c.volume);
                                if c.preset != live.eq.get() {
                                    live.eq.set(c.preset.clone());
                                }
                            }
                            // The playing output may have a new preset in this plan.
                            if let Some(o) = session.as_ref().and_then(|(_, active)| p.outputs.iter().find(|o| &o.id == active)) {
                                if o.preset != dsp.eq.get() {
                                    dsp.eq.set(o.preset.clone());
                                }
                            }
                        }
                    }
                    // A live edit belongs to the output that is playing, so it is still there when
                    // audio moves away and comes back.
                    Some(Cmd::Preset(preset)) => {
                        if let (Some(p), Some((_, active))) = (&mut plan, &session) {
                            if let Some(o) = p.outputs.iter_mut().find(|o| &o.id == active) {
                                o.preset = preset.clone();
                            }
                        }
                        dsp.eq.set(preset);
                        continue;
                    }
                    Some(Cmd::Lost(g)) if g == live => retiring = if backend.overlap_reopen() {
                        session.take()
                    } else {
                        session = None;
                        None
                    },
                    Some(Cmd::Lost(_)) => continue,
                    Some(Cmd::Poke) => {
                        // Acquire: whatever changed before a poke this one stands for is seen below.
                        let _ = shared.poked.swap(false, AcqRel);
                    }
                    None => {}
                }
                let Some(p) = &plan else {
                    session = None;
                    set_status(&shared, Status::Stopped);
                    continue;
                };

                let present = backend.outputs().unwrap_or_default();
                let usable: Vec<&Output> =
                    p.outputs.iter().filter(|o| present.iter().any(|d| d.id == o.id && presence.is_on(d))).collect();
                none_usable = usable.is_empty();
                if session.as_ref().is_some_and(|(_, active)| !usable.iter().any(|o| &o.id == active)) {
                    session = None; // the playing output went away or was switched off
                }
                let mut error = "none of your outputs is available".to_string();
                for output in usable {
                    if session.as_ref().is_some_and(|(_, active)| active == &output.id) {
                        break; // already on the best output that opens
                    }
                    // Open the better output before letting go of the current one, so a failed
                    // attempt costs nothing.
                    generation += 1;
                    let (tx, g) = (tx.clone(), generation);
                    let on_lost = Box::new(move || drop(tx.send(Cmd::Lost(g))));
                    match backend.open(&Mix { sources: sources(p), to: output.id.clone() }, dsp.clone(), on_lost) {
                        Ok(s) => {
                            // Only now: a failed attempt must not touch the EQ of what is playing.
                            dsp.eq.set(output.preset.clone());
                            session = Some((s, output.id.clone()));
                            live = g;
                            break;
                        }
                        Err(e) => error = e,
                    }
                }
                drop(retiring);
                set_status(
                    &shared,
                    match &session {
                        Some((_, active)) => Status::Running { output: active.clone() },
                        None => Status::Reconnecting { error },
                    },
                );
            }
        });
        spawned.expect("failed to spawn the engine thread");
        engine
    }

    /// `None` stops audio.
    pub fn set_plan(&self, plan: Option<Plan>) {
        let _ = self.cmd.send(Cmd::Plan(plan));
    }

    /// Changes the EQ of the output that is playing, and remembers it for that output.
    pub fn set_preset(&self, preset: Preset) {
        let _ = self.cmd.send(Cmd::Preset(preset));
    }

    pub fn status(&self) -> Status {
        self.shared.status.lock().unwrap().clone()
    }

    /// Something about the outputs changed (one appeared or vanished, a headset was switched on or
    /// off): look now rather than at the next `Timing` tick. Cheap; a burst of pokes runs one look.
    pub fn poke(&self) {
        if !self.shared.poked.swap(true, AcqRel) {
            let _ = self.cmd.send(Cmd::Poke);
        }
    }

    /// Calls `listener` with the new status after every change, once per change. It runs on the
    /// engine thread once the new status is stored, so it may read `status` or send the engine
    /// commands; it must return quickly and must not call `on_status`. Read `status` after this for
    /// the current state: the listener only hears what comes next.
    pub fn on_status(&self, listener: impl FnMut(&Status) + Send + 'static) {
        self.shared.listeners.lock().unwrap().push(Box::new(listener));
    }
}

fn sources(plan: &Plan) -> Vec<Source> {
    plan.channels.iter().map(|c| Source { channel: c.id.clone(), from: c.from.clone() }).collect()
}

/// Logs and announces transitions only, so a device that stays gone doesn't write a line every retry.
fn set_status(shared: &Shared, next: Status) {
    let mut current = shared.status.lock().unwrap();
    if *current == next {
        return;
    }
    match &next {
        Status::Reconnecting { error } => log::warn!("audio is down, retrying: {error}"),
        other => log::info!("engine {other:?}"),
    }
    *current = next.clone();
    drop(current); // a listener may read the status
    for listener in shared.listeners.lock().unwrap().iter_mut() {
        listener(&next);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.cmd.send(Cmd::Quit);
    }
}

/// A test-only allocator that counts what a thread allocates, to hold the audio callbacks to their
/// contract: they never allocate or free. Counted per thread, so tests running alongside don't
/// disturb each other; nothing is counted outside `counted`.
#[cfg(test)]
pub(crate) mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub(crate) struct Counts {
        /// Allocations, reallocations included.
        pub allocs: usize,
        pub frees: usize,
        pub bytes: usize,
        pub freed_bytes: usize,
    }

    impl std::ops::AddAssign for Counts {
        fn add_assign(&mut self, other: Counts) {
            *self = Counts { allocs: self.allocs + other.allocs, frees: self.frees + other.frees, bytes: self.bytes + other.bytes, freed_bytes: self.freed_bytes + other.freed_bytes };
        }
    }

    thread_local! {
        static ARMED: Cell<bool> = const { Cell::new(false) };
        static COUNTS: Cell<Counts> = const { Cell::new(Counts { allocs: 0, frees: 0, bytes: 0, freed_bytes: 0 }) };
    }

    fn note(allocs: usize, frees: usize, bytes: usize, freed_bytes: usize) {
        if ARMED.with(Cell::get) {
            COUNTS.with(|c| {
                let n = c.get();
                c.set(Counts { allocs: n.allocs + allocs, frees: n.frees + frees, bytes: n.bytes + bytes, freed_bytes: n.freed_bytes + freed_bytes });
            });
        }
    }

    struct Counting;

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            note(1, 0, layout.size(), 0);
            unsafe { System.alloc(layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            note(1, 0, layout.size(), 0);
            unsafe { System.alloc_zeroed(layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            note(1, 0, new_size, layout.size());
            unsafe { System.realloc(ptr, layout, new_size) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            note(0, 1, 0, layout.size());
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static COUNTING: Counting = Counting;

    /// What this thread allocated and freed while running `f`.
    pub(crate) fn counted<R>(f: impl FnOnce() -> R) -> (R, Counts) {
        let before = COUNTS.with(Cell::get);
        ARMED.with(|a| a.set(true));
        let result = f();
        ARMED.with(|a| a.set(false));
        let after = COUNTS.with(Cell::get);
        (result, Counts { allocs: after.allocs - before.allocs, frees: after.frees - before.frees, bytes: after.bytes - before.bytes, freed_bytes: after.freed_bytes - before.freed_bytes })
    }
}

#[cfg(test)]
mod tests {
    use super::counting::counted;
    use super::*;
    use crate::eq::{Band, Eq, Kind, Limiter, MAX_BANDS};
    use crate::probe::Tone;

    #[test]
    fn meters_report_the_loudest_sample_once() {
        let dsp = Dsp::default();
        dsp.channel("chat").meter.feed(&[0.1, -0.7, 0.3]);
        dsp.channel("chat").meter.feed(&[0.2]);
        dsp.meter.feed(&[-0.25]);
        let levels = dsp.levels();
        assert_eq!((levels["chat"], levels["out"]), (0.7, 0.25));
        assert_eq!(dsp.levels()["chat"], 0.0, "reading a meter starts it over");
    }
    use std::collections::{HashSet, VecDeque};
    use std::time::Instant;

    type Lost = Box<dyn Fn() + Send + Sync>;

    #[derive(Clone, Default)]
    struct Fake {
        results: Arc<Mutex<VecDeque<Result<(), String>>>>,
        opened: Arc<Mutex<Vec<(String, Lost)>>>,
        mixes: Arc<Mutex<Vec<Mix>>>,
        off: Arc<Mutex<HashSet<String>>>,
        /// Hears every look at the outputs, with the name of the thread that looked.
        looks: Arc<Mutex<Option<mpsc::Sender<Option<String>>>>>,
        /// Held by a test to keep a look from finishing.
        gate: Arc<Mutex<()>>,
        /// "open <id>" and "drop <id>" in the order they happen.
        log: Arc<Mutex<Vec<String>>>,
        overlap: Arc<AtomicBool>,
    }

    struct Guard(Arc<Mutex<Vec<String>>>, String);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.lock().unwrap().push(format!("drop {}", self.1));
        }
    }

    impl AudioBackend for Fake {
        type Session = Guard;
        fn overlap_reopen(&self) -> bool {
            self.overlap.load(Relaxed)
        }
        fn outputs(&self) -> Result<Vec<DeviceInfo>, String> {
            if let Some(looks) = &*self.looks.lock().unwrap() {
                let _ = looks.send(std::thread::current().name().map(String::from));
            }
            drop(self.gate.lock().unwrap());
            Ok(["headset", "monitor"].map(|id| DeviceInfo { id: id.into(), name: id.into(), channels: 2, sample_rate: 48000, spatial: false, ..Default::default() }).into())
        }
        fn open(&self, mix: &Mix, _: Arc<Dsp>, on_lost: Lost) -> Result<Guard, String> {
            self.results.lock().unwrap().pop_front().unwrap_or(Ok(()))?;
            self.mixes.lock().unwrap().push(mix.clone());
            let n = self.opened.lock().unwrap().len();
            self.opened.lock().unwrap().push((mix.to.clone(), on_lost));
            self.log.lock().unwrap().push(format!("open {n}"));
            Ok(Guard(self.log.clone(), n.to_string()))
        }
    }

    impl Presence for Fake {
        fn is_on(&self, output: &DeviceInfo) -> bool {
            !self.off.lock().unwrap().contains(&output.id)
        }
    }

    const FAST: Timing = Timing { retry: Duration::from_millis(10), watch: Duration::from_millis(10), absent: Duration::from_millis(10) };

    fn wait_for(what: &str, cond: impl Fn() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(start.elapsed() < Duration::from_secs(3), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn preset(gain_db: f64) -> Preset {
        Preset { preamp_db: 0.0, bands: vec![Band { kind: Kind::Peak, fc: 1000.0, gain_db, q: 1.0 }] }
    }

    fn plan() -> Plan {
        let channel = |id: &str, from: &str| Channel { id: id.into(), from: from.into(), volume: 1.0, preset: Preset::default() };
        Plan { channels: vec![channel("main", "virtual"), channel("chat", "virtual-chat")], outputs: vec![Output { id: "headset".into(), preset: preset(1.0) }, Output { id: "monitor".into(), preset: preset(2.0) }] }
    }

    fn running(id: &str) -> Status {
        Status::Running { output: id.into() }
    }

    #[test]
    fn an_overlapping_backend_opens_the_new_session_before_dropping_the_lost_one() {
        for (overlap, want) in [(true, ["open 0", "open 1", "drop 0"]), (false, ["open 0", "drop 0", "open 1"])] {
            let fake = Fake::default();
            fake.overlap.store(overlap, Relaxed);
            let engine = Engine::start_with(fake.clone(), fake.clone(), FAST);
            engine.set_plan(Some(plan()));
            wait_for("running", || engine.status() == running("headset"));
            (fake.opened.lock().unwrap()[0].1)();
            wait_for("reopened", || fake.log.lock().unwrap().len() == 3);
            assert_eq!(*fake.log.lock().unwrap(), want, "overlap = {overlap}");
        }
    }

    #[test]
    fn retries_failed_opens_and_reopens_lost_sessions() {
        let fake = Fake::default();
        fake.off.lock().unwrap().insert("monitor".into()); // only the headset is usable
        fake.results.lock().unwrap().push_back(Err("device busy".into()));
        let engine = Engine::start_with(fake.clone(), fake.clone(), FAST);
        let opened = || fake.opened.lock().unwrap().len();

        engine.set_plan(Some(plan()));
        wait_for("reconnecting", || engine.status() == Status::Reconnecting { error: "device busy".into() });
        wait_for("running after retry", || engine.status() == running("headset"));
        assert_eq!(opened(), 1);

        (fake.opened.lock().unwrap()[0].1)(); // the OS kills the session
        wait_for("reopen", || opened() == 2);

        (fake.opened.lock().unwrap()[0].1)(); // the dead session's second stream reports too
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(opened(), 2, "a stale lost signal must not tear down the new session");

        engine.set_plan(Some(plan())); // same plan again
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(opened(), 2, "re-sending the active plan must not reopen the session");

        engine.set_plan(None);
        wait_for("stopped", || engine.status() == Status::Stopped);
    }

    #[test]
    fn channels_are_mixed_and_their_settings_apply_without_a_reopen() {
        let fake = Fake::default();
        let engine = Engine::start_with(fake.clone(), fake.clone(), FAST);
        engine.set_plan(Some(plan()));
        wait_for("running", || engine.status() == running("headset"));
        let sources: Vec<String> = fake.mixes.lock().unwrap()[0].sources.iter().map(|s| format!("{}<-{}", s.channel, s.from)).collect();
        assert_eq!(sources, ["main<-virtual", "chat<-virtual-chat"], "one session captures every channel");

        // The Game/Chat balance is dragged: chat goes quiet and gets its own EQ.
        let mut quieter = plan();
        quieter.channels[1].volume = 0.25;
        quieter.channels[1].preset = preset(3.0);
        engine.set_plan(Some(quieter));
        wait_for("chat volume", || engine.dsp.channel("chat").volume() == 0.25);
        assert_eq!(engine.dsp.channel("chat").eq.get(), preset(3.0));
        assert_eq!(engine.dsp.channel("main").volume(), 1.0);
        assert_eq!(fake.opened.lock().unwrap().len(), 1, "a volume or EQ change must not interrupt the audio");

        // The chat device goes away: that is a different capture, so the session is rebuilt.
        let mut solo = plan();
        solo.channels.truncate(1);
        engine.set_plan(Some(solo));
        wait_for("reopen with one channel", || fake.mixes.lock().unwrap().len() == 2);
        assert_eq!(fake.mixes.lock().unwrap()[1].sources.len(), 1);
    }

    #[test]
    fn follows_the_best_usable_output_and_keeps_each_eq() {
        let fake = Fake::default();
        let engine = Engine::start_with(fake.clone(), fake.clone(), FAST);

        engine.set_plan(Some(plan()));
        wait_for("headset first", || engine.status() == running("headset"));
        assert_eq!(engine.dsp.eq.get(), preset(1.0));

        engine.set_preset(preset(1.5)); // the user tunes the headset
        wait_for("live edit", || engine.dsp.eq.get() == preset(1.5));

        fake.off.lock().unwrap().insert("headset".into()); // headset switched off
        wait_for("falls to the monitor", || engine.status() == running("monitor"));
        assert_eq!(engine.dsp.eq.get(), preset(2.0), "the monitor plays with its own EQ");

        fake.off.lock().unwrap().clear(); // headset back on
        wait_for("back to the headset", || engine.status() == running("headset"));
        assert_eq!(engine.dsp.eq.get(), preset(1.5), "the headset gets its tuned EQ back, not the plan's original");

        // A better output that refuses to open must not cost the one that works.
        fake.off.lock().unwrap().insert("headset".into());
        wait_for("monitor again", || engine.status() == running("monitor"));
        for _ in 0..50 {
            fake.results.lock().unwrap().push_back(Err("busy".into()));
        }
        fake.off.lock().unwrap().clear();
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(engine.status(), running("monitor"), "stays on the monitor while the headset won't open");

        // The monitor's session dies after those failed attempts: that must still count.
        fake.off.lock().unwrap().insert("headset".into());
        fake.results.lock().unwrap().clear();
        let before = fake.opened.lock().unwrap().len();
        (fake.opened.lock().unwrap()[before - 1].1)();
        wait_for("a new session after the loss", || fake.opened.lock().unwrap().len() > before);
    }

    /// Nothing ticks on its own for an hour: every look at the outputs below comes from a command.
    const SLOW: Timing = Timing { retry: Duration::from_secs(3600), watch: Duration::from_secs(3600), absent: Duration::from_secs(3600) };

    /// `n` bands of every kind, spread over the audible range.
    fn bands(n: usize, gain_db: f64) -> Preset {
        let kinds = [Kind::Peak, Kind::LowShelf, Kind::HighShelf];
        Preset { preamp_db: -gain_db.abs(), bands: (0..n).map(|i| Band { kind: kinds[i % 3], fc: 30.0 * 1.2f64.powi(i as i32), gain_db, q: 0.7 + 0.05 * i as f64 }).collect() }
    }

    /// The real-time contract: what an audio callback calls never allocates or frees, for presets of
    /// up to `MAX_BANDS` bands, while the UI changes presets, Loud, the analyser and the ear test.
    #[test]
    fn the_audio_paths_never_allocate() {
        let rate = 48_000f32;
        let dsp = Dsp::default();
        let channel = dsp.channel("media");
        let (mut channel_eq, mut master) = (Eq::new(&Preset::default(), rate.into(), 2), Eq::new(&Preset::default(), rate.into(), 2));
        let mut limiter = Limiter::new(rate.into());
        // Where a changed preset is copied: what each audio callback keeps for that.
        let mut spare = Preset { preamp_db: 0.0, bands: Vec::with_capacity(MAX_BANDS) };
        let tone = Tone { hz: 250.0, db: -20.0, reference_db: -25.0 };
        let mut block = vec![0f32; 2 * 256];
        let (mut total, mut retunes, mut rebuilt) = (counting::Counts::default(), 0, 0);
        for step in 0..400 {
            // The UI's side, which may allocate.
            let n = (step * 7) % (MAX_BANDS + 1);
            channel.eq.set(bands(n, 3.0));
            dsp.eq.set(bands(MAX_BANDS - n, -2.0));
            match step % 10 {
                1 => dsp.set_analysing(true),
                4 => dsp.set_probe(Some(tone)),
                6 => dsp.set_probe(None),
                8 => dsp.set_analysing(false),
                _ => {}
            }
            dsp.set_loud(step % 3 == 0);
            block.iter_mut().enumerate().for_each(|(i, s)| *s = 0.4 * ((step * 512 + i) as f32 * 0.03).sin());
            // The ear test follows a new rate: the tone plays from step % 10 == 4 to 5, so this rebuilds it.
            let at = if step % 50 == 45 { 44_100.0 } else { rate };

            // The audio callback's side.
            let (retuned, counts) = counted(|| {
                let mut retuned = 0;
                if channel.eq.take_changed_into(&mut spare) {
                    channel_eq.retune(&spare);
                    retuned += 1;
                }
                let analysing = dsp.analysing();
                if analysing {
                    channel.tap(false, &block, 2, rate);
                }
                channel_eq.set_loud(dsp.loud());
                channel_eq.process(&mut block);
                if analysing {
                    channel.tap(true, &block, 2, rate);
                }
                channel.meter.feed(&block);
                dsp.probe_into(&mut block, 2, at);
                if dsp.eq.take_changed_into(&mut spare) {
                    master.retune(&spare);
                    retuned += 1;
                }
                master.set_loud(dsp.loud());
                master.process(&mut block);
                limiter.process(&mut block, 2);
                crate::eq::limit(&mut block);
                dsp.meter.feed(&block);
                dsp.tap(&block, 2, rate);
                retuned
            });
            total += counts;
            retunes += retuned;
            if at != rate {
                rebuilt += usize::from(dsp.probe.lock().unwrap().1.as_ref().map(Probe::rate) == Some(at));
            }
        }
        assert_eq!(retunes, 800, "every block picked up both new presets");
        assert_eq!(rebuilt, 8, "the ear test was rebuilt at 44.1 kHz inside the counted callback");
        assert_eq!(total, counting::Counts::default(), "the audio side allocated or freed");
        assert_eq!(spare, bands(MAX_BANDS - (399 * 7) % (MAX_BANDS + 1), -2.0), "the last preset arrived whole");

        // The counter does count: the old `take_changed` copies the bands into a new Vec.
        channel.eq.set(bands(3, 1.0));
        let (taken, counts) = counted(|| channel.eq.take_changed());
        assert_eq!((taken, counts.allocs), (Some(bands(3, 1.0)), 1));
        assert_eq!(channel.eq.take_changed(), None, "taken once");
    }

    const RING_BYTES: usize = 8192 * 4;

    #[test]
    fn taps_hold_no_memory_while_the_analyser_is_off() {
        let block = [0.25f32; 2 * 441];
        let ((dsp, channels), off) = counted(|| {
            let dsp = Dsp::default();
            let channels = ["main", "media", "chat"].map(|id| dsp.channel(id));
            for c in &channels {
                c.tap(false, &block, 2, 48_000.0);
                c.tap(true, &block, 2, 48_000.0);
            }
            dsp.tap(&block, 2, 48_000.0);
            (dsp, channels)
        });
        assert!(off.bytes < RING_BYTES, "a mix and three channels, analyser off, took {} bytes", off.bytes);
        assert_eq!((dsp.spectrum(64), dsp.channel_spectrum("media", false, 64)), (None, None));

        // On: the mix's tap and two per channel get their rings, and read what plays.
        let ((), on) = counted(|| dsp.set_analysing(true));
        assert!(on.bytes >= 7 * RING_BYTES && on.bytes < 8 * RING_BYTES, "{on:?}");
        let late = dsp.channel("extra"); // set up while the analyser is on: its taps come at once
        for c in channels.iter().chain([&late]) {
            c.tap(true, &block, 2, 48_000.0);
        }
        dsp.tap(&block, 2, 48_000.0);
        assert!(dsp.spectrum(64).is_some());
        assert!(["main", "media", "chat", "extra"].iter().all(|id| dsp.channel_spectrum(id, true, 64).is_some()));
        assert_eq!(dsp.channel_spectrum("nobody", true, 64), None);

        // Off again: every ring is freed.
        let ((), freed) = counted(|| dsp.set_analysing(false));
        assert!(freed.freed_bytes >= 9 * RING_BYTES && freed.bytes == 0, "{freed:?}");
        assert_eq!((dsp.spectrum(64), dsp.channel_spectrum("extra", true, 64)), (None, None));
    }

    #[test]
    fn a_poke_looks_at_the_outputs_at_once_on_the_engine_thread() {
        let fake = Fake::default();
        let (tx, looks) = mpsc::channel();
        *fake.looks.lock().unwrap() = Some(tx);
        let engine = Engine::start_with(fake.clone(), fake.clone(), SLOW);
        engine.set_plan(Some(plan()));
        assert_eq!(looks.recv_timeout(Duration::from_secs(3)).unwrap().as_deref(), Some("engine"), "the engine's thread is named");
        wait_for("running", || engine.status() == running("headset"));

        // The headset is switched off. Nothing looks for an hour, except when poked.
        fake.off.lock().unwrap().insert("headset".into());
        assert!(looks.recv_timeout(Duration::from_millis(100)).is_err(), "looked without a poke");
        let poked = Instant::now();
        engine.poke();
        looks.recv_timeout(Duration::from_millis(50)).expect("a poke looks within 50 ms");
        let took = poked.elapsed();
        wait_for("moved to the monitor", || engine.status() == running("monitor"));
        assert!(took <= Duration::from_millis(50), "{took:?}");

        // A burst of pokes while a look is under way: one more look after it, not one each.
        let gate = fake.gate.lock().unwrap();
        engine.poke();
        looks.recv_timeout(Duration::from_secs(3)).expect("the look the burst waits behind");
        for _ in 0..100 {
            engine.poke();
        }
        drop(gate);
        looks.recv_timeout(Duration::from_secs(3)).expect("one look for the burst");
        assert!(looks.recv_timeout(Duration::from_millis(100)).is_err(), "a burst of pokes looked more than once");
    }

    #[test]
    fn with_no_usable_output_the_engine_waits_for_a_poke_not_for_retry() {
        const ABSENT: Timing = Timing { retry: Duration::from_millis(10), watch: Duration::from_secs(3600), absent: Duration::from_secs(3600) };
        let fake = Fake::default();
        fake.off.lock().unwrap().extend(["headset".to_string(), "monitor".to_string()]);
        let (tx, looks) = mpsc::channel();
        *fake.looks.lock().unwrap() = Some(tx);
        let engine = Engine::start_with(fake.clone(), fake.clone(), ABSENT);
        engine.set_plan(Some(plan()));
        looks.recv_timeout(Duration::from_secs(3)).expect("the look the plan starts");
        // `retry` is 10 ms, yet nothing looks again: no output is usable, a poke will say when one is.
        assert!(looks.recv_timeout(Duration::from_millis(300)).is_err(), "retried with nothing usable");
        // A usable output that fails to open is still retried at `retry`.
        fake.off.lock().unwrap().remove("headset");
        fake.results.lock().unwrap().extend([Err("busy".into()), Err("busy".into())]);
        engine.poke();
        wait_for("running after the retries", || engine.status() == running("headset"));
    }

    #[test]
    fn on_status_hears_each_change_once() {
        let fake = Fake::default();
        fake.off.lock().unwrap().insert("monitor".into()); // only the headset
        fake.results.lock().unwrap().push_back(Err("device busy".into()));
        let engine = Engine::start_with(fake.clone(), fake.clone(), SLOW);
        let (tx, heard) = mpsc::channel();
        let (tx2, heard_too) = mpsc::channel();
        engine.on_status(move |s| tx.send((s.clone(), std::thread::current().name().map(String::from))).unwrap());
        engine.on_status(move |s| tx2.send(s.clone()).unwrap());
        let next = || {
            let (status, thread) = heard.recv_timeout(Duration::from_secs(3)).expect("a status change");
            assert_eq!(thread.as_deref(), Some("engine"));
            assert_eq!(heard_too.recv_timeout(Duration::from_secs(3)).as_ref(), Ok(&status), "every listener hears it");
            status
        };
        let quiet = || {
            assert!(heard.recv_timeout(Duration::from_millis(100)).is_err(), "heard a change that wasn't one");
            assert!(heard_too.try_recv().is_err());
        };

        engine.set_plan(Some(plan()));
        assert_eq!(next(), Status::Reconnecting { error: "device busy".into() });
        engine.poke(); // the retry
        assert_eq!(next(), running("headset"));
        assert_eq!(engine.status(), running("headset"), "stored before it is announced");

        // Nothing changes: the same plan again, a volume change, looks.
        engine.set_plan(Some(plan()));
        let mut quieter = plan();
        quieter.channels[0].volume = 0.5;
        engine.set_plan(Some(quieter));
        engine.poke();
        quiet();

        fake.off.lock().unwrap().insert("headset".into());
        engine.poke();
        assert_eq!(next(), Status::Reconnecting { error: "none of your outputs is available".into() });
        engine.poke();
        quiet();
        engine.set_plan(None);
        assert_eq!(next(), Status::Stopped);
        engine.poke();
        quiet();
    }

    /// Just enough of a JSON writer to see what the UI gets, without a JSON crate in this one.
    mod json {
        use serde::ser::{self, Impossible, Serialize, SerializeStruct, Serializer};

        #[derive(Debug)]
        pub struct Error(String);
        impl std::fmt::Display for Error {
            fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl std::error::Error for Error {}
        impl ser::Error for Error {
            fn custom<T: std::fmt::Display>(message: T) -> Self {
                Error(message.to_string())
            }
        }

        pub fn to_string<T: Serialize>(value: &T) -> String {
            let mut writer = Writer(String::new());
            value.serialize(&mut writer).unwrap();
            writer.0
        }

        pub struct Writer(String);
        pub struct Fields<'a>(&'a mut Writer, bool);
        type No = Impossible<(), Error>;
        type R<T = ()> = Result<T, Error>;

        fn unsupported<T>(what: &str) -> R<T> {
            Err(ser::Error::custom(format!("{what} not supported")))
        }

        impl<'a> Serializer for &'a mut Writer {
            type Ok = ();
            type Error = Error;
            type SerializeSeq = No;
            type SerializeTuple = No;
            type SerializeTupleStruct = No;
            type SerializeTupleVariant = No;
            type SerializeMap = No;
            type SerializeStruct = Fields<'a>;
            type SerializeStructVariant = No;
            fn serialize_bool(self, v: bool) -> R {
                self.0.push_str(if v { "true" } else { "false" });
                Ok(())
            }
            fn serialize_i8(self, v: i8) -> R {
                self.serialize_i64(v.into())
            }
            fn serialize_i16(self, v: i16) -> R {
                self.serialize_i64(v.into())
            }
            fn serialize_i32(self, v: i32) -> R {
                self.serialize_i64(v.into())
            }
            fn serialize_i64(self, v: i64) -> R {
                self.0.push_str(&v.to_string());
                Ok(())
            }
            fn serialize_u8(self, v: u8) -> R {
                self.serialize_u64(v.into())
            }
            fn serialize_u16(self, v: u16) -> R {
                self.serialize_u64(v.into())
            }
            fn serialize_u32(self, v: u32) -> R {
                self.serialize_u64(v.into())
            }
            fn serialize_u64(self, v: u64) -> R {
                self.0.push_str(&v.to_string());
                Ok(())
            }
            fn serialize_f32(self, _: f32) -> R {
                unsupported("f32")
            }
            fn serialize_f64(self, _: f64) -> R {
                unsupported("f64")
            }
            fn serialize_char(self, v: char) -> R {
                self.serialize_str(v.encode_utf8(&mut [0; 4]))
            }
            fn serialize_str(self, v: &str) -> R {
                self.0.push('"');
                for c in v.chars() {
                    if c == '"' || c == '\\' {
                        self.0.push('\\');
                    }
                    self.0.push(c);
                }
                self.0.push('"');
                Ok(())
            }
            fn serialize_bytes(self, _: &[u8]) -> R {
                unsupported("bytes")
            }
            fn serialize_none(self) -> R {
                self.0.push_str("null");
                Ok(())
            }
            fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> R {
                v.serialize(self)
            }
            fn serialize_unit(self) -> R {
                self.serialize_none()
            }
            fn serialize_unit_struct(self, _: &'static str) -> R {
                self.serialize_none()
            }
            fn serialize_unit_variant(self, _: &'static str, _: u32, variant: &'static str) -> R {
                self.serialize_str(variant)
            }
            fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, v: &T) -> R {
                v.serialize(self)
            }
            fn serialize_newtype_variant<T: ?Sized + Serialize>(self, _: &'static str, _: u32, _: &'static str, _: &T) -> R {
                unsupported("newtype variants")
            }
            fn serialize_seq(self, _: Option<usize>) -> R<No> {
                unsupported("sequences")
            }
            fn serialize_tuple(self, _: usize) -> R<No> {
                unsupported("tuples")
            }
            fn serialize_tuple_struct(self, _: &'static str, _: usize) -> R<No> {
                unsupported("tuple structs")
            }
            fn serialize_tuple_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> R<No> {
                unsupported("tuple variants")
            }
            fn serialize_map(self, _: Option<usize>) -> R<No> {
                unsupported("maps")
            }
            fn serialize_struct(self, _: &'static str, _: usize) -> R<Fields<'a>> {
                self.0.push('{');
                Ok(Fields(self, true))
            }
            fn serialize_struct_variant(self, _: &'static str, _: u32, _: &'static str, _: usize) -> R<No> {
                unsupported("struct variants")
            }
        }

        impl SerializeStruct for Fields<'_> {
            type Ok = ();
            type Error = Error;
            fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> R {
                if !std::mem::replace(&mut self.1, false) {
                    self.0.0.push(',');
                }
                self.0.serialize_str(key)?;
                self.0.0.push(':');
                value.serialize(&mut *self.0)
            }
            fn end(self) -> R {
                self.0.0.push('}');
                Ok(())
            }
        }
    }

    #[test]
    fn device_info_json_is_unchanged_without_a_role() {
        /// `DeviceInfo` as it was before it had a role and a USB id.
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Before {
            id: String,
            name: String,
            channels: u16,
            sample_rate: u32,
            spatial: bool,
        }
        let (id, name) = ("wasapi:{0.0.0.00000000}.{9d1e}", "Headphones (Arctis Nova Pro Wireless)");
        let before = Before { id: id.into(), name: name.into(), channels: 2, sample_rate: 48000, spatial: true };
        let now = DeviceInfo { id: id.into(), name: name.into(), channels: 2, sample_rate: 48000, spatial: true, role: None, usb: Some((0x1038, 0x12e0)) };
        let expected = r#"{"id":"wasapi:{0.0.0.00000000}.{9d1e}","name":"Headphones (Arctis Nova Pro Wireless)","channels":2,"sampleRate":48000,"spatial":true}"#;
        assert_eq!(json::to_string(&before), expected);
        assert_eq!(json::to_string(&now), expected, "no role: the same JSON; the USB id is never sent");

        let spelled = DeviceRole::ALL.map(|role| {
            assert_eq!(role.as_str().parse(), Ok(role));
            let with = json::to_string(&DeviceInfo { role: Some(role), ..now.clone() });
            assert_eq!(with, format!(r#"{},"role":"{}"}}"#, &expected[..expected.len() - 1], role.as_str()));
            role.as_str()
        });
        assert_eq!(spelled, ["main", "media", "chat", "mic", "micFeed"]);
        assert_eq!("Main".parse::<DeviceRole>(), Err(()));
        let blank = DeviceInfo { id: String::new(), name: String::new(), channels: 0, sample_rate: 0, spatial: false, role: None, usb: None };
        assert_eq!(DeviceInfo::default(), blank);
    }
}
