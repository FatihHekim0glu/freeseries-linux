//! owned by WP09: real-time helpers: the engine's `process()` DSP, the RT-to-main-loop waker, the allocation
//! guard (`rt-alloc-guard`), and denormal checks.
//!
//! `EngineDsp` is what runs on `data-loop.0` (plan §6.4). Rules: no allocation, no blocking lock (the chains
//! only `try_lock`), no logging, no syscalls except the eventfd write that tells the main loop about a lost
//! session or a glitch, and that only when a counter changes. Everything it needs is built before the first
//! cycle (`EngineDsp::new`, on the main loop) and fixed afterwards: the chains, their EQs and the 256-frame
//! stack scratch.
//!
//! The chain order is shared with Windows through `freeseries::chain` (`ChannelChain`, `OutputChain`); this
//! file only decides what goes into them: the volume the OS asks for (`GAINS`, written by the main loop from
//! each sink's Props), which blocks can be skipped because they are silent, and where the output goes.
//!
//! Skipping (the plan's "exact-zero skip"). A channel whose input has been exactly zero for `SETTLE` seconds
//! is not processed: its EQ's tail has decayed far below anything audible by then, and the output would be
//! zero anyway. The same holds for the output chain while every channel is skipped, unless the ear test plays
//! (`set_probe` below) or the analyser is on. This is a deviation from the plan's "eq state all zero": the
//! EQ's state is private to `eq.rs`, and with FTZ/DAZ a pole near 1 takes minutes to reach exact zero.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use freeseries::chain::{ChannelChain, OutputChain};
use freeseries::engine::{DeviceRole, Dsp, Source};
use freeseries::probe::Tone;
use spa_sys::spa_io_position;

use crate::daemon::Waker;
use crate::pw::filter::{Dsp as FilterDsp, Ports};
use crate::pw::props::GAINS;

/// Frames per block: the stack scratch is `2 * BLOCK` floats per buffer, never sized to quantum-limit.
pub const BLOCK: usize = 256;
/// How long a channel's input must be exactly zero before its chain is skipped.
pub const SETTLE_SECONDS: u32 = 4;

// ---- the allocation guard ------------------------------------------------------------------------

thread_local! {
    /// Set while this thread runs `EngineDsp::process`. A `const` thread-local with no destructor: reading
    /// it never allocates, which the allocator below depends on.
    static ON_RT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Allocations by the audio thread since start, counted when the guard is armed (see `rt_allocs`).
static RT_ALLOCS: AtomicU64 = AtomicU64::new(0);

/// Marks the calling thread as the audio thread for the duration of the guard.
pub struct RtScope(());

impl RtScope {
    #[inline]
    pub fn enter() -> RtScope {
        ON_RT.with(|c| c.set(true));
        RtScope(())
    }
}

impl Drop for RtScope {
    #[inline]
    fn drop(&mut self) {
        ON_RT.with(|c| c.set(false));
    }
}

/// How many allocations the audio thread made (only counted with the `rt-alloc-guard` feature, where the
/// first one also aborts the daemon; always 0 otherwise).
pub fn rt_allocs() -> u64 {
    RT_ALLOCS.load(Relaxed)
}

/// `rt-alloc-guard` (§17.4, test builds only): an allocator that treats an allocation or free on the audio
/// thread as a bug. It notes it and aborts the process, so a sandbox test sees the daemon die instead of a
/// glitch nobody hears. It cannot see libpipewire's own allocations (C `malloc`); `verify/allocshim` of the
/// pw-filter pre-work does, through LD_PRELOAD.
#[cfg(feature = "rt-alloc-guard")]
mod guard {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::Ordering::Relaxed;

    struct Guard;

    #[inline]
    fn check(what: &str) {
        if super::ON_RT.with(|c| c.get()) {
            super::RT_ALLOCS.fetch_add(1, Relaxed);
            // No formatting (it allocates): one write(2) and out.
            let msg = what.as_bytes();
            // SAFETY: plain write to stderr, then abort.
            unsafe {
                libc::write(
                    2,
                    b"freeseriesd: the audio thread used the allocator: "
                        .as_ptr()
                        .cast(),
                    50,
                );
                libc::write(2, msg.as_ptr().cast(), msg.len());
                libc::write(2, b"\n".as_ptr().cast(), 1);
                libc::abort();
            }
        }
    }

    unsafe impl GlobalAlloc for Guard {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            check("alloc");
            unsafe { System.alloc(layout) }
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            check("alloc_zeroed");
            unsafe { System.alloc_zeroed(layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            check("realloc");
            unsafe { System.realloc(ptr, layout, new_size) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            check("dealloc");
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static GUARD: Guard = Guard;
}

// ---- RT to main-loop signalling --------------------------------------------------------------------

/// The one waker the audio thread uses. Created on the main loop by `engine_host::start`.
static WAKER: OnceLock<Waker> = OnceLock::new();

/// Installs the waker (main thread, once). `cb` runs on the main loop after one or more wakes.
pub fn init_waker(lp: &'static pipewire::loop_::Loop, cb: Box<dyn Fn()>) {
    let _ = WAKER.get_or_init(|| Waker::new(lp, cb));
}

/// One eventfd write; only when something changed.
#[inline]
fn wake() {
    if let Some(w) = WAKER.get() {
        w.wake();
    }
}

/// The graph rate the audio thread saw last, when it differed from the session's (0: none waiting). The next
/// `open` uses it in preference to the registry snapshot, which learns of a forced rate a few
/// milliseconds later and would make the new session see the same mismatch.
static OBSERVED_RATE: AtomicU32 = AtomicU32::new(0);

/// Takes the observed rate (once: a later session goes back to the snapshot, which has caught up by then,
/// so a rate that has since returned to normal is not applied twice).
pub fn take_observed_rate() -> u32 {
    OBSERVED_RATE.swap(0, Relaxed)
}

/// What one session's audio thread tells the main loop. Plain atomics.
#[derive(Default)]
pub struct Shared {
    /// The graph's rate is not the session's: the session must be reopened.
    pub rate_changed: AtomicBool,
    /// Cycles we missed: the clock's position jumped by more than a cycle while real time passed with it
    /// (`EngineDsp::clock`), or the graph flagged `SPA_IO_CLOCK_FLAG_XRUN_RECOVER`. One per event.
    pub xruns: AtomicU64,
    /// Cycles in which the clock jumped (`SPA_IO_CLOCK_FLAG_DISCONT`).
    pub discontinuities: AtomicU64,
    /// Cycles run.
    pub cycles: AtomicU64,
}

// ---- the ear test flag -----------------------------------------------------------------------------

/// Whether the ear test plays. `Dsp::set_probe` has no getter, and the silent-output skip must not hide a
/// tone, so whoever starts one through `set_probe` below sets this too.
static PROBING: AtomicBool = AtomicBool::new(false);

/// Starts or stops the ear test (`None`). Use this instead of `Dsp::set_probe` so a silent mix still plays it.
pub fn set_probe(dsp: &Dsp, tone: Option<Tone>) {
    PROBING.store(tone.is_some(), Relaxed);
    dsp.set_probe(tone);
}

/// Whether the ear test plays now.
pub fn probing() -> bool {
    PROBING.load(Relaxed)
}

// ---- output mapping --------------------------------------------------------------------------------

/// How the stereo mix reaches the target's ports (D10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutMap {
    /// FL <- L, FR <- R.
    Stereo,
    /// MONO <- (L + R) / 2.
    Mono,
    /// AUX0 <- L, AUX1 <- R (pro-audio sinks with no FL/FR).
    Aux,
}

impl OutMap {
    /// Picks the mapping from the positions the target's playback ports have (`audio.channel`), or `None`
    /// when none of the three works. Every other position stays unlinked, so it is silent.
    pub fn for_positions<'a>(positions: impl Iterator<Item = &'a str> + Clone) -> Option<OutMap> {
        let has = |p: &str| positions.clone().any(|x| x == p);
        if has("FL") && has("FR") {
            Some(OutMap::Stereo)
        } else if has("MONO") {
            Some(OutMap::Mono)
        } else if has("AUX0") && has("AUX1") {
            Some(OutMap::Aux)
        } else {
            None
        }
    }

    /// The engine filter's output ports: (`port.name`, `audio.channel`).
    pub fn ports(self) -> &'static [(&'static str, &'static str)] {
        match self {
            OutMap::Stereo => &[("out_FL", "FL"), ("out_FR", "FR")],
            OutMap::Mono => &[("out_MONO", "MONO")],
            OutMap::Aux => &[("out_AUX0", "AUX0"), ("out_AUX1", "AUX1")],
        }
    }

    /// The target's input port for each of `ports()`: `playback_<position>` (what null sinks, ALSA and
    /// Bluetooth sinks call them).
    pub fn target_ports(self) -> &'static [&'static str] {
        match self {
            OutMap::Stereo => &["playback_FL", "playback_FR"],
            OutMap::Mono => &["playback_MONO"],
            OutMap::Aux => &["playback_AUX0", "playback_AUX1"],
        }
    }

    pub fn outputs(self) -> usize {
        self.ports().len()
    }
}

// ---- the DSP ---------------------------------------------------------------------------------------

struct Channel {
    chain: ChannelChain,
    role: Option<DeviceRole>,
    /// Frames of exactly-zero input in a row (saturating).
    quiet: u32,
}

/// The engine filter's DSP state (`pw::filter::Dsp`). Built off the audio thread; `process` never allocates.
pub struct EngineDsp {
    dsp: Arc<Dsp>,
    channels: Vec<Channel>,
    output: OutputChain,
    map: OutMap,
    rate: u32,
    settle: u32,
    shared: Arc<Shared>,
    /// A glitch counter the last cycle saw, to wake the main loop only on a change.
    seen_xruns: u64,
    seen_discont: u64,
    /// The previous cycle's clock (`position`, `duration`, `nsec`), for the continuity check.
    last: Option<(u64, u64, u64)>,
}

impl EngineDsp {
    /// Not for the audio thread: builds the chains for `sources` at `rate` Hz. Every channel starts from
    /// gain 0 and ramps to what the OS asks for (§WP07 hand-off: the first Props events after a restart
    /// still say unity), so a session never opens at full volume by accident.
    pub fn new(
        dsp: Arc<Dsp>,
        sources: &[Source],
        rate: u32,
        map: OutMap,
        shared: Arc<Shared>,
    ) -> EngineDsp {
        let channels = sources
            .iter()
            .map(|s| Channel {
                chain: ChannelChain::new(dsp.channel(&s.channel), rate, 2, 0.0),
                role: s.channel.parse::<DeviceRole>().ok(),
                quiet: u32::MAX,
            })
            .collect();
        let output = OutputChain::new(&dsp, rate, 2);
        EngineDsp {
            dsp,
            channels,
            output,
            map,
            rate,
            settle: rate.saturating_mul(SETTLE_SECONDS),
            shared,
            seen_xruns: 0,
            seen_discont: 0,
            last: None,
        }
    }

    /// The gain the OS asks for on channel `i` (`chain::os_gain`).
    #[inline]
    fn gain(&self, i: usize) -> f32 {
        let c = &self.channels[i];
        match c.role {
            Some(role) => GAINS.effective(role),
            // A channel that is not one of the three has no sink Props to follow.
            None => 1.0,
        }
    }

    /// Mixes `n` frames in blocks of at most `BLOCK`. `input(i)` is input port `i` (`2 * channel` is that
    /// channel's left, `+ 1` its right; `None` is silence). `emit(start, mix)` gets each finished block of
    /// interleaved stereo; the caller maps it to the output ports.
    pub fn run<'a>(
        &mut self,
        n: usize,
        input: impl Fn(usize) -> Option<&'a [f32]>,
        mut emit: impl FnMut(usize, &[f32]),
    ) {
        let mut at = 0;
        while at < n {
            let frames = BLOCK.min(n - at);
            let analysing = self.dsp.analysing();
            let mut mix = [0f32; 2 * BLOCK];
            let mut scratch = [0f32; 2 * BLOCK];
            let mut any = false;
            for i in 0..self.channels.len() {
                let (l, r) = (
                    input(2 * i).map(|s| &s[at..at + frames]),
                    input(2 * i + 1).map(|s| &s[at..at + frames]),
                );
                let silent = l.is_none_or(is_zero) && r.is_none_or(is_zero);
                let ch = &mut self.channels[i];
                ch.quiet = if silent {
                    ch.quiet.saturating_add(frames as u32)
                } else {
                    0
                };
                if silent && ch.quiet >= self.settle && !analysing {
                    continue;
                }
                let block = &mut scratch[..2 * frames];
                for k in 0..frames {
                    block[2 * k] = l.map_or(0.0, |s| s[k]);
                    block[2 * k + 1] = r.map_or(0.0, |s| s[k]);
                }
                let gain = self.gain(i);
                self.channels[i].chain.process(&self.dsp, block, gain);
                mix.iter_mut().zip(block.iter()).for_each(|(m, x)| *m += x);
                any = true;
            }
            let block = &mut mix[..2 * frames];
            // Every channel skipped: the output's own tail has had as long to decay as theirs (it started when
            // the sound did), and its limiter has recovered.
            if any || analysing || PROBING.load(Relaxed) {
                self.output.process(&self.dsp, block);
            }
            emit(at, block);
            at += frames;
        }
    }

    /// The graph's clock for this cycle: a rate that is not the session's, missed cycles and discontinuities.
    /// Returns false when the session must stop playing (rate change).
    #[inline]
    fn clock(&mut self, pos: &spa_io_position) -> bool {
        let rate = pos.clock.rate.denom;
        if rate != 0 && rate != self.rate {
            OBSERVED_RATE.store(rate, Relaxed);
            if !self.shared.rate_changed.swap(true, Relaxed) {
                wake();
            }
            return false;
        }
        self.shared.cycles.fetch_add(1, Relaxed);
        let flags = pos.clock.flags;
        let (mut changed, mut x, mut d) = (false, self.seen_xruns, self.seen_discont);
        let discont = flags & spa_sys::SPA_IO_CLOCK_FLAG_DISCONT != 0;
        // The filter only gets XRUN_RECOVER when the server itself blames this node, which it does not for
        // cycles that were never started because we were late. Those show as a hole in the clock instead:
        // this cycle starts later than the last one ended, and real time passed with it. Not counted: the
        // first cycle, a flagged DISCONT, a long pause (the driver slept or was swapped: the hole is the
        // idle time, not a miss), and a position jump that real time does not account for (another driver).
        let hole = match self.last {
            Some((p, dur, ns)) if !discont && dur > 0 => {
                let gap = pos.clock.position.wrapping_sub(p);
                let ns_passed = pos.clock.nsec.wrapping_sub(ns);
                gap > dur + dur / 2
                    && gap < (1 << 40)
                    && ns_passed < 1_000_000_000
                    && (ns_passed as u128) * (self.rate as u128) >= (gap as u128) * 500_000_000
            }
            _ => false,
        };
        self.last = Some((pos.clock.position, pos.clock.duration, pos.clock.nsec));
        if flags & spa_sys::SPA_IO_CLOCK_FLAG_XRUN_RECOVER != 0 || hole {
            x = self.shared.xruns.fetch_add(1, Relaxed) + 1;
            changed = true;
        }
        if discont {
            d = self.shared.discontinuities.fetch_add(1, Relaxed) + 1;
            changed = true;
        }
        self.seen_xruns = x;
        self.seen_discont = d;
        if changed {
            wake();
        }
        true
    }
}

#[inline]
fn is_zero(block: &[f32]) -> bool {
    block.iter().all(|&x| x == 0.0)
}

impl FilterDsp for EngineDsp {
    fn process(&mut self, ports: &Ports<'_>, n: u32, pos: &spa_io_position) {
        let _scope = RtScope::enter();
        let n = n as usize;
        if !self.clock(pos) {
            for o in 0..ports.n_out() {
                if let Some(out) = ports.output(o) {
                    out[..n].fill(0.0);
                }
            }
            return;
        }
        let map = self.map;
        self.run(
            n,
            |i| ports.input(i).map(|s| &s[..n]),
            |at, mix| {
                let frames = mix.len() / 2;
                match map {
                    OutMap::Stereo | OutMap::Aux => {
                        for port in 0..2 {
                            if let Some(out) = ports.output(port) {
                                for k in 0..frames {
                                    out[at + k] = mix[2 * k + port];
                                }
                            }
                        }
                    }
                    OutMap::Mono => {
                        if let Some(out) = ports.output(0) {
                            for k in 0..frames {
                                out[at + k] = 0.5 * (mix[2 * k] + mix[2 * k + 1]);
                            }
                        }
                    }
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freeseries::eq::{Band, Kind, Preset};

    const RATE: u32 = 48_000;

    /// The OS gains are one static for the process: tests that play take turns.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sources() -> Vec<Source> {
        ["main", "media", "chat"]
            .iter()
            .map(|c| Source {
                channel: c.to_string(),
                from: format!("pw:freeseries.{c}"),
            })
            .collect()
    }

    fn tone(frames: usize, from: usize, amp: f32) -> Vec<f32> {
        (from..from + frames)
            .map(|i| amp * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / RATE as f32).sin())
            .collect()
    }

    fn rms_db(x: &[f32]) -> f32 {
        let e = x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64;
        (10.0 * e.log10()) as f32
    }

    /// Plays `seconds` of `input` through a fresh DSP on the media channel (port 2, 3), 1024 frames a cycle.
    fn play(dsp: &Arc<Dsp>, seconds: f32, amp: f32) -> Vec<f32> {
        let mut e = EngineDsp::new(
            dsp.clone(),
            &sources(),
            RATE,
            OutMap::Stereo,
            Arc::default(),
        );
        let cycles = (seconds * RATE as f32 / 1024.0) as usize;
        let mut out = Vec::new();
        for c in 0..cycles {
            let t = tone(1024, c * 1024, amp);
            let mut left = vec![0f32; 1024];
            e.run(
                1024,
                |i| (i == 2 || i == 3).then_some(&t[..]),
                |at, mix| {
                    for k in 0..mix.len() / 2 {
                        left[at + k] = mix[2 * k];
                    }
                },
            );
            out.extend(left);
        }
        out
    }

    #[test]
    fn unity_passes_a_tone_untouched_and_main_is_the_master() {
        let _g = serial();
        // The static gains are shared by every test in this process: this is the only one that sets them.
        use crate::pw::props::{GAINS, State};
        for r in [DeviceRole::Main, DeviceRole::Media, DeviceRole::Chat] {
            GAINS.set(r, &State::default());
        }
        let dsp = Arc::new(Dsp::default());
        let amp = 0.1; // -20 dBFS peak, -23 dBFS rms
        let out = play(&dsp, 0.5, amp);
        let tail = |out: &[f32]| rms_db(&out[out.len() / 2..]);
        let a = rms_db(&tone(12_000, 0, amp));
        let b = tail(&out);
        assert!((a - b).abs() < 0.01, "{a} vs {b}");

        // Main at 0.5 moves Media by -6.02 dB.
        GAINS.set(
            DeviceRole::Main,
            &State {
                volume: 0.5,
                ..State::default()
            },
        );
        let out = play(&dsp, 0.5, amp);
        assert!((tail(&out) - (a - 6.0206)).abs() < 0.01, "{}", tail(&out));
        // ...ramped, not stepped: the first block's samples grow from near zero.
        assert!(out[..8].iter().all(|x| x.abs() < 0.01), "{:?}", &out[..8]);

        // Mute gives silence.
        GAINS.set(
            DeviceRole::Main,
            &State {
                mute: true,
                ..State::default()
            },
        );
        let out = play(&dsp, 0.2, amp);
        assert!(out[2048..].iter().all(|x| *x == 0.0));
        GAINS.set(DeviceRole::Main, &State::default());

        // A +6 dB peak band at the tone's frequency gives +6 dB.
        dsp.eq.set(Preset {
            preamp_db: 0.0,
            bands: vec![Band {
                kind: Kind::Peak,
                fc: 1000.0,
                gain_db: 6.0,
                q: 1.0,
            }],
        });
        let out = play(&dsp, 0.5, amp);
        assert!((tail(&out) - (a + 6.0)).abs() < 0.2, "{}", tail(&out));

        // Bypass is exact.
        dsp.set_bypass(true);
        let out = play(&dsp, 0.5, amp);
        let input = tone(out.len(), 0, amp);
        assert_eq!(out[out.len() / 2..], input[out.len() / 2..]);
        dsp.set_bypass(false);
        dsp.eq.set(Preset::default());
    }

    #[test]
    fn the_limiter_holds_peaks_at_minus_one_dbfs_and_loud_lifts_the_preamp_cut() {
        let _g = serial();
        let dsp = Arc::new(Dsp::default());
        // Preamp -9 dB with +9 dB of bass boost: a full-scale bass tone peaks at the preamp-cut level.
        dsp.eq.set(Preset {
            preamp_db: -9.0,
            bands: vec![Band {
                kind: Kind::Peak,
                fc: 1000.0,
                gain_db: 9.0,
                q: 1.0,
            }],
        });
        dsp.set_loud(true);
        let out = play(&dsp, 1.0, 0.9);
        let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(peak <= 0.891 + 1e-6, "peak {peak}");
        assert!(
            peak > 0.8,
            "the limiter holds the level near the ceiling, not far below it: {peak}"
        );
        dsp.set_loud(false);
    }

    #[test]
    fn the_ear_test_replaces_the_mix_and_ignores_the_volumes() {
        let _g = serial();
        use crate::pw::props::{GAINS, State};
        let t = Tone {
            hz: 1000.0,
            db: -30.0,
            reference_db: -30.0,
        };
        // The same generator state at the start, so the two runs compare sample for sample.
        let run = |main: f32, amp: f32| {
            let dsp = Arc::new(Dsp::default());
            set_probe(&dsp, Some(t));
            GAINS.set(
                DeviceRole::Main,
                &State {
                    volume: main,
                    ..State::default()
                },
            );
            let out = play(&dsp, 0.3, amp);
            set_probe(&dsp, None);
            out
        };
        let reference = run(1.0, 0.0); // silence in: the tone still plays, the output is never skipped
        assert!(rms_db(&reference[4096..]) > -40.0, "the tone plays");
        assert_eq!(run(0.25, 0.0), reference, "Main's volume does not scale it");
        assert_eq!(
            run(1.0, 0.7),
            reference,
            "and the mix is replaced, not added to"
        );
        GAINS.set(DeviceRole::Main, &State::default());
    }

    #[test]
    fn silence_is_skipped_after_the_settle_time_and_wakes_again() {
        let _g = serial();
        let dsp = Arc::new(Dsp::default());
        let mut e = EngineDsp::new(
            dsp.clone(),
            &sources(),
            RATE,
            OutMap::Stereo,
            Arc::default(),
        );
        let silent = vec![0f32; 1024];
        let worked = |e: &mut EngineDsp, input: &[f32]| {
            let mut peak = 0f32;
            e.run(
                1024,
                |i| (i < 6).then_some(input),
                |_, m| peak = m.iter().fold(peak, |p, x| p.max(x.abs())),
            );
            peak
        };
        let loud = tone(1024, 0, 0.5);
        assert!(worked(&mut e, &loud) > 0.1);
        let cycles = (RATE * SETTLE_SECONDS / 1024 + 4) as usize;
        for _ in 0..cycles {
            assert!(worked(&mut e, &silent) < 0.5);
        }
        assert!(
            e.channels.iter().all(|c| c.quiet >= e.settle),
            "everything skipped"
        );
        assert_eq!(worked(&mut e, &silent), 0.0);
        // Sound returns: processed again at once.
        assert!(worked(&mut e, &loud) > 0.1);
        assert!(e.channels.iter().all(|c| c.quiet == 0));
        // The analyser keeps the chains running on silence.
        dsp.set_analysing(true);
        for _ in 0..cycles {
            worked(&mut e, &silent);
        }
        assert!(dsp.analysing());
        dsp.set_analysing(false);
    }

    #[test]
    fn the_output_mapping_follows_the_target_ports() {
        let m = |p: &[&str]| OutMap::for_positions(p.iter().copied());
        assert_eq!(m(&["FL", "FR"]), Some(OutMap::Stereo));
        assert_eq!(
            m(&["FL", "FR", "LFE", "FC"]),
            Some(OutMap::Stereo),
            "every other position stays unlinked"
        );
        assert_eq!(m(&["MONO"]), Some(OutMap::Mono));
        assert_eq!(m(&["AUX0", "AUX1", "AUX2"]), Some(OutMap::Aux));
        assert_eq!(m(&["FL"]), None);
        assert_eq!(m(&[]), None);
        for map in [OutMap::Stereo, OutMap::Mono, OutMap::Aux] {
            assert_eq!(map.ports().len(), map.target_ports().len());
            assert_eq!(map.outputs(), map.ports().len());
        }
        assert_eq!(OutMap::Mono.target_ports(), ["playback_MONO"]);
    }

    /// The real-time contract on the actual DSP, checked by the `rt-alloc-guard` allocator (which aborts the
    /// test binary on the first allocation or free while an `RtScope` is open): a preset edit of up to 32
    /// bands every cycle, the analyser on, the ear test and the volumes moving.
    #[cfg(feature = "rt-alloc-guard")]
    #[test]
    fn run_never_allocates() {
        let _g = serial();
        let dsp = Arc::new(Dsp::default());
        let mut e = EngineDsp::new(
            dsp.clone(),
            &sources(),
            RATE,
            OutMap::Stereo,
            Arc::default(),
        );
        dsp.set_analysing(true);
        let t = tone(1024, 0, 0.3);
        for c in 0..300usize {
            let bands = (0..(c % 33).min(32))
                .map(|i| Band {
                    kind: Kind::Peak,
                    fc: 100.0 * (i + 1) as f64,
                    gain_db: 2.0,
                    q: 1.0,
                })
                .collect();
            dsp.channel("media").eq.set(Preset {
                preamp_db: -3.0,
                bands,
            });
            dsp.eq.set(Preset {
                preamp_db: -2.0,
                bands: vec![Band {
                    kind: Kind::LowShelf,
                    fc: 90.0 + c as f64,
                    gain_db: 4.0,
                    q: 0.7,
                }],
            });
            dsp.set_loud(c % 7 == 0);
            set_probe(
                &dsp,
                (c % 50 < 5).then_some(Tone {
                    hz: 2000.0,
                    db: -30.0,
                    reference_db: -25.0,
                }),
            );
            let _scope = RtScope::enter();
            e.run(1024, |i| (i < 6).then_some(&t[..]), |_, _| {});
        }
        set_probe(&dsp, None);
        dsp.set_analysing(false);
        assert_eq!(rt_allocs(), 0);
    }
}
