//! The microphone side: capture the real mic, clean it up, play it into a virtual cable's input
//! so that every app can pick the cable's output as its microphone. Same shape as `native.rs`,
//! pointed the other way: one thread, paced by the cable's render event, draining the mic's
//! capture on every wake. Noise suppression is RNNoise (`nnnoiseless`), 10 ms frames.
//!
//! The cleaning itself is `Voice`, which every platform shares: Windows' thread hands it whole
//! 10 ms frames, the Linux engine's real-time callback whatever quantum the graph runs at.

#![allow(unsafe_op_in_unsafe_fn)]

use crate::engine::{PeakMeter, PresetCell};
#[cfg(windows)]
use crate::engine::DeviceInfo;
use crate::eq::{self, Eq, Preset};
#[cfg(windows)]
use crate::native::{at_rate, device, enumerator, format_of, CAPTURE_BUFFER_HNS, ID_PREFIX};
use crate::spectrum::LazyTap;
#[cfg(windows)]
use crate::wasapi::{join_pro_audio, Feed, Tuning};
use nnnoiseless::DenoiseState;
#[cfg(windows)]
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
#[cfg(windows)]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
#[cfg(windows)]
use std::time::Instant;
#[cfg(windows)]
use windows::core::{Interface, PCWSTR};
#[cfg(windows)]
use windows::Win32::Devices::FunctionDiscovery::{PKEY_DeviceInterface_FriendlyName, PKEY_Device_FriendlyName};
#[cfg(windows)]
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
#[cfg(windows)]
use windows::Win32::Media::Audio::*;
#[cfg(windows)]
use windows::Win32::System::Com::{CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
#[cfg(windows)]
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

pub const FRAME: usize = DenoiseState::FRAME_SIZE; // 480 samples, 10 ms at 48 kHz
/// The only rate RNNoise knows. At any other, `Voice` leaves it out.
pub const RNNOISE_RATE: u32 = 48000;
/// Samples RNNoise's output lags its input: one frame, its overlap-add window (see the test).
pub const RNNOISE_DELAY: usize = 480;
/// "Hear yourself" plays the cleaned-up voice on the user's own output. Its buffer is kept this
/// far ahead (three 10 ms periods); more than this much voice waiting for it is dropped.
#[cfg(windows)]
const MONITOR_BUFFER_HNS: i64 = 1_000_000;
#[cfg(windows)]
const CABLE_BUFFER_HNS: i64 = 400_000;
#[cfg(windows)]
const MONITOR_AHEAD: u32 = 3 * 480;
#[cfg(windows)]
const MONITOR_DROP: usize = 5 * 480;

/// What the UI changes while the mic runs.
pub struct Settings {
    /// How much of RNNoise's cleaned-up voice is used, 0 (the raw mic) to 1 (all of it), as f32 bits.
    strength: AtomicU32,
    /// The mic's volume as a linear gain, as f32 bits: the level control Windows' slider on the
    /// virtual mic used to be, before `hold_at_unity` took that slider over.
    gain: AtomicU32,
    pub eq: PresetCell,
    pub meter: PeakMeter,
    /// The analyser (an agent's `listen_mic`) only costs anything while someone is looking: its
    /// tap holds its ring (32 KiB) only while it is on.
    analysing: AtomicBool,
    tap: LazyTap,
    /// Held while the analyser is switched, so the flag and the tap never disagree.
    switching: Mutex<()>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { strength: AtomicU32::new(1f32.to_bits()), gain: AtomicU32::new(1f32.to_bits()), eq: PresetCell::default(), meter: PeakMeter::default(), analysing: AtomicBool::new(false), tap: LazyTap::default(), switching: Mutex::new(()) }
    }
}

impl Settings {
    pub fn set_strength(&self, strength: f32) {
        self.strength.store(strength.clamp(0.0, 1.0).to_bits(), Relaxed);
    }

    /// 0 means RNNoise is not used at all: on Linux, its state is then freed.
    pub fn strength(&self) -> f32 {
        f32::from_bits(self.strength.load(Relaxed))
    }

    /// -12 to +12 dB.
    pub fn set_volume_db(&self, db: f32) {
        self.gain.store(10f32.powf(db.clamp(-12.0, 12.0) / 20.0).to_bits(), Relaxed);
    }

    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Relaxed))
    }

    /// Allocates the analyser's ring before it is switched on, and frees it after it is switched
    /// off. Not for the audio thread.
    pub fn set_analysing(&self, on: bool) {
        let _switching = self.switching.lock().unwrap();
        if on {
            self.tap.set_on(true);
        }
        self.analysing.store(on, Relaxed);
        if !on {
            self.tap.set_on(false);
        }
    }

    /// dBFS per log-spaced band of the voice as it leaves (noise removed, EQ applied), or `None` while the analyser is off.
    pub fn spectrum(&self, bands: usize) -> Option<Vec<f32>> {
        if !self.analysing.load(Relaxed) {
            return None;
        }
        self.tap.spectrum(bands)
    }

    /// For the mic thread. Never blocks and never allocates: a frame that arrives while the UI
    /// reads is skipped.
    fn tap(&self, mono: &[f32], rate: u32) {
        if self.analysing.load(Relaxed) {
            self.tap.push(mono, 1, rate as f32);
        }
    }
}

/// Turns the voice down further in the pauses, where RNNoise leaves a floor of residue and lets
/// keyboard and mouse clicks through (its voice detector does not call them voice). Opens at once
/// on voice, stays open `HOLD` after it so the gaps between words are left alone, then eases down.
pub struct Gate {
    gain: f32,
    hold: usize,
}

impl Gate {
    const OPEN_AT: f32 = 0.5; // RNNoise's voice probability
    const HOLD: usize = 25; // frames: 250 ms
    const DEPTH_DB: f32 = 15.0; // at full strength
    const RELEASE: f32 = 0.9995; // per sample: about 60 ms to close

    pub fn new() -> Gate {
        Gate { gain: 1.0, hold: 0 }
    }

    /// One frame, given RNNoise's voice probability for it; `strength` scales the depth like it scales the denoising.
    pub fn process(&mut self, frame: &mut [f32], voice: f32, strength: f32) {
        if voice >= Self::OPEN_AT {
            self.hold = Self::HOLD;
        } else {
            self.hold = self.hold.saturating_sub(1);
        }
        let floor = 10f32.powf(-Self::DEPTH_DB * strength / 20.0);
        for x in frame.iter_mut() {
            self.gain = if self.hold > 0 { 1.0 } else { (self.gain * Self::RELEASE).max(floor) };
            *x *= self.gain;
        }
    }
}

impl Default for Gate {
    fn default() -> Gate {
        Gate::new()
    }
}

/// RNNoise's state, boxed: allocate and free it off the audio thread.
pub type Denoiser = Box<DenoiseState<'static>>;

/// What `Voice::process` holds back is never more than two frames (see there).
const OUT_CAP: usize = 2 * FRAME;

/// The voice's processing, 10 ms frame by 10 ms frame: RNNoise at the strength's share, with the
/// raw voice added back for the rest (delayed to line up with it), the gate, the volume, the mic
/// EQ and the limiter, then the meter and the analyser.
///
/// Every platform runs this: Windows hands `frame` whole frames, the Linux engine's real-time
/// callback hands `process` whatever quantum the graph runs at. Neither ever allocates, blocks on
/// a lock (only `try_lock`) or logs, provided that the mic EQ has at most `eq::MAX_BANDS` bands and
/// `warm_up` ran on the calling thread before the first frame with RNNoise. The one syscall the
/// audio thread can make is a non-blocking futex wake: when the UI thread waits for the preset's
/// or the analyser's lock just as the audio thread lets go of it.
pub struct Voice {
    rate: u32,
    /// `None` on Linux while the strength is 0, which frees its memory. Always there on Windows.
    denoiser: Option<Denoiser>,
    gate: Gate,
    eq: Eq,
    /// Where a changed preset is copied (`PresetCell::take_changed_into`); room for `eq::MAX_BANDS`.
    preset: Preset,
    strength: f32,
    gain: f32,
    clean: [f32; FRAME],
    scaled: [f32; FRAME],
    /// The raw voice, lined up with RNNoise's output: a ring of `RNNOISE_DELAY` samples.
    dry: [f32; RNNOISE_DELAY],
    dry_at: usize,
    /// For `process`: the frame being filled, and what is ready to go out (a ring).
    input: [f32; FRAME],
    filled: usize,
    out: [f32; OUT_CAP],
    out_at: usize,
    out_len: usize,
}

impl Voice {
    /// Not for the audio thread: allocates. `denoiser` may be `None`, which plays as strength 0.
    pub fn new(settings: &Settings, rate: u32, denoiser: Option<Denoiser>) -> Box<Voice> {
        Box::new(Voice {
            rate,
            denoiser,
            gate: Gate::new(),
            eq: Eq::new(&settings.eq.get(), rate as f64, 1),
            preset: Preset { preamp_db: 0.0, bands: Vec::with_capacity(eq::MAX_BANDS) },
            strength: settings.strength(),
            gain: settings.gain(),
            clean: [0.0; FRAME],
            scaled: [0.0; FRAME],
            dry: [0.0; RNNOISE_DELAY],
            dry_at: 0,
            input: [0.0; FRAME],
            filled: 0,
            out: [0.0; OUT_CAP],
            out_at: 0,
            out_len: FRAME, // a frame of silence first: the constant delay `process` adds
        })
    }

    /// Swaps RNNoise's state in or out: only a pointer moves, so this is fine on the audio thread.
    /// Free what comes out off it.
    pub fn swap_denoiser(&mut self, other: &mut Option<Denoiser>) {
        std::mem::swap(&mut self.denoiser, other);
    }

    pub fn has_denoiser(&self) -> bool {
        self.denoiser.is_some()
    }

    /// Picks up the strength, the volume and a changed EQ. Once per wake or callback.
    pub fn update(&mut self, settings: &Settings) {
        self.strength = settings.strength();
        self.gain = settings.gain();
        if settings.eq.take_changed_into(&mut self.preset) {
            self.eq.retune(&self.preset);
        }
    }

    /// One whole frame of the mic, mono; returns it cleaned up.
    pub fn frame(&mut self, frame: &[f32], settings: &Settings) -> &[f32; FRAME] {
        self.input.copy_from_slice(frame);
        self.run(settings);
        &self.clean
    }

    /// `self.input` through everything, into `self.clean`.
    fn run(&mut self, settings: &Settings) {
        let frame = &self.input;
        let strength = self.strength;
        match self.denoiser.as_mut() {
            // RNNoise only knows 48 kHz: at another rate the volume, the EQ and the limiter still run.
            Some(denoiser) if strength > 0.0 && self.rate == RNNOISE_RATE => {
                // RNNoise counts in 16-bit units.
                for (s, x) in self.scaled.iter_mut().zip(frame) {
                    *s = x * 32767.0;
                }
                let voice = denoiser.process_frame(&mut self.clean, &self.scaled);
                for (c, &x) in self.clean.iter_mut().zip(frame) {
                    let raw = self.dry[self.dry_at];
                    self.dry[self.dry_at] = x;
                    self.dry_at = if self.dry_at + 1 == RNNOISE_DELAY { 0 } else { self.dry_at + 1 };
                    *c = raw + strength * (*c / 32767.0 - raw);
                }
                self.gate.process(&mut self.clean, voice, strength);
            }
            _ => self.clean.copy_from_slice(frame),
        }
        if self.gain != 1.0 {
            let gain = self.gain;
            self.clean.iter_mut().for_each(|x| *x *= gain);
        }
        self.eq.process(&mut self.clean);
        eq::limit(&mut self.clean);
        settings.meter.feed(&self.clean);
        settings.tap(&self.clean, self.rate);
    }

    /// For a real-time callback of any size: `output.len()` samples in (from `input`, which has at
    /// least as many; `None` is silence) and as many out, each `FRAME` samples after it went in
    /// and cleaned up exactly as `frame` would. Picks up the settings first, like `update`.
    ///
    /// What waits to go out never runs dry and never outgrows `OUT_CAP`: after a chunk it holds
    /// `FRAME - (n mod FRAME)` samples (n = all samples so far), so 1 to `FRAME`; the chunk that
    /// completes a frame adds `FRAME` before it takes its own, at most `2 * FRAME`. A chunk never
    /// crosses a frame's end.
    pub fn process(&mut self, settings: &Settings, input: Option<&[f32]>, output: &mut [f32]) {
        self.update(settings);
        let n = output.len();
        let mut done = 0;
        while done < n {
            let c = (n - done).min(FRAME - self.filled);
            let to = &mut self.input[self.filled..self.filled + c];
            match input {
                Some(x) => to.copy_from_slice(&x[done..done + c]),
                None => to.fill(0.0),
            }
            self.filled += c;
            if self.filled == FRAME {
                self.filled = 0;
                self.run(settings);
                let mut w = (self.out_at + self.out_len) % OUT_CAP;
                for &x in self.clean.iter() {
                    self.out[w] = x;
                    w = if w + 1 == OUT_CAP { 0 } else { w + 1 };
                }
                self.out_len += FRAME;
            }
            for y in output[done..done + c].iter_mut() {
                *y = self.out[self.out_at];
                self.out_at = if self.out_at + 1 == OUT_CAP { 0 } else { self.out_at + 1 };
            }
            self.out_len -= c;
            done += c;
        }
    }
}

/// RNNoise plans its FFTs (nnnoiseless 0.5, through easyfft) in thread-local caches that the first
/// frame on each thread allocates. Run this once on the audio thread before its first frame, with a
/// throwaway `scratch` allocated and freed elsewhere, and that first frame allocates nothing.
pub fn warm_up(scratch: &mut DenoiseState<'static>) {
    let mut out = [0f32; FRAME];
    let mut noise = [0f32; FRAME];
    let mut seed = 0x2545_f491u32;
    for x in noise.iter_mut() {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        *x = (seed as f32 / u32::MAX as f32 - 0.5) * 2000.0;
    }
    for _ in 0..3 {
        scratch.process_frame(&mut out, &noise);
    }
}

/// The mic stream ends when this is dropped.
pub struct Session {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(windows)]
/// The microphones Windows has, in the same id form as the outputs.
pub fn mics() -> Result<Vec<DeviceInfo>, String> {
    unsafe {
        let all = enumerator()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).map_err(|e| e.to_string())?;
        let mut found = Vec::new();
        for i in 0..all.GetCount().map_err(|e| e.to_string())? {
            let d = all.Item(i).map_err(|e| e.to_string())?;
            let id = d.GetId().map_err(|e| e.to_string())?.to_string().map_err(|e| e.to_string())?;
            let name = d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_Device_FriendlyName)).map(|v| v.to_string()).unwrap_or_default();
            let Ok(client) = d.Activate::<IAudioClient>(CLSCTX_ALL, None) else { continue };
            let Ok((format, _)) = format_of(&client) else { continue };
            found.push(DeviceInfo { id: format!("{ID_PREFIX}{id}"), name, channels: format.channels as u16, sample_rate: format.rate, spatial: false, ..Default::default() });
        }
        Ok(found)
    }
}

#[cfg(windows)]
/// Starts the mic: `from` is a microphone (or an output, whose loopback then stands in for one:
/// that is how the delay is measured), `into` the cable's input, `monitor` an output to also play
/// the voice on, so the user hears what the settings do. `on_lost` is called if the stream dies,
/// the way the output engine does it.
pub fn start(from: &str, into: &str, monitor: Option<&str>, settings: Arc<Settings>, on_lost: Box<dyn Fn() + Send + Sync>) -> Result<Session, String> {
    let (from, into, monitor) = (from.to_string(), into.to_string(), monitor.map(str::to_string));
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("mic".into())
        .spawn(move || {
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            match unsafe { open(&from, &into, monitor.as_deref()) } {
                Ok(running) => {
                    let _ = ready_tx.send(Ok(()));
                    if let Err(e) = unsafe { run(running, &settings, &stopping) } {
                        log::error!("mic session died: {e}");
                        on_lost();
                    }
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            }
        })
        .map_err(|e| e.to_string())?;
    ready_rx.recv().map_err(|_| "the mic thread ended before it started".to_string())??;
    Ok(Session { stop, thread: Some(thread) })
}

#[cfg(windows)]
struct Running {
    capture: IAudioClient,
    reader: IAudioCaptureClient,
    in_ch: usize,
    render: IAudioClient,
    writer: IAudioRenderClient,
    event: HANDLE,
    out_size: u32,
    out_ch: usize,
    rate: u32,
    monitor: Option<Monitor>,
    /// The cable's other end, the microphone apps record from.
    virtual_mic: Option<IAudioEndpointVolume>,
}

#[cfg(windows)]
/// The recording end of the cable `into` plays into: the capture endpoint of the same driver.
unsafe fn virtual_mic(into: &IMMDevice) -> Option<IAudioEndpointVolume> {
    let driver = |d: &IMMDevice| d.OpenPropertyStore(STGM_READ).and_then(|s| s.GetValue(&PKEY_DeviceInterface_FriendlyName)).map(|v| v.to_string()).ok();
    let ours = driver(into)?;
    let all = enumerator().ok()?.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE).ok()?;
    let d = (0..all.GetCount().ok()?).filter_map(|i| all.Item(i).ok()).find(|d| driver(d).as_deref() == Some(ours.as_str()))?;
    d.Activate(CLSCTX_ALL, None).ok()
}

#[cfg(windows)]
/// Windows' level on the virtual mic cuts the voice after all our processing: Discord's automatic
/// gain control left it at 40 %, -14 dB (2026-12-18). The level belongs on the real mic, so the
/// virtual one is held at 0 dB. Says whether it had to be put back.
unsafe fn hold_at_unity(v: &IAudioEndpointVolume) -> bool {
    let low = v.GetMasterVolumeLevelScalar().is_ok_and(|s| s < 0.999) || v.GetMute().is_ok_and(|m| m.as_bool());
    if low {
        let _ = v.SetMasterVolumeLevelScalar(1.0, std::ptr::null());
        let _ = v.SetMute(false, std::ptr::null());
    }
    low
}

#[cfg(windows)]
/// The user's own output, playing the voice back ("hear yourself").
struct Monitor {
    client: IAudioClient,
    writer: IAudioRenderClient,
    ch: usize,
    size: u32,
}

#[cfg(windows)]
unsafe fn open(from: &str, into: &str, monitor: Option<&str>) -> Result<Running, String> {
    let source = device(from)?;
    let capture: IAudioClient = source.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
    let (input, in_format) = format_of(&capture)?;
    let cable = device(into)?;
    let render: IAudioClient = cable.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
    let virtual_mic = virtual_mic(&cable);
    let (output, out_format) = format_of(&render)?;
    // RNNoise wants 48 kHz: Windows converts a mic or cable that runs at another rate.
    let (convert_in, convert_out) = (at_rate(in_format, RNNOISE_RATE), at_rate(out_format, RNNOISE_RATE));
    // An output as the source: capture its loopback (the delay measurement plays a click into one).
    let flow = source.cast::<IMMEndpoint>().and_then(|e| e.GetDataFlow()).map_err(|e| e.to_string())?;
    let flags = if flow == eRender { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 } | convert_in;
    capture.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, CAPTURE_BUFFER_HNS, 0, in_format, None).map_err(|e| format!("mic: {e}"))?;
    let reader: IAudioCaptureClient = capture.GetService().map_err(|e| e.to_string())?;
    // 40 ms of room: the default (22 ms on VB-CABLE) cannot hold the three periods `run` keeps ahead.
    render.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK | convert_out, CABLE_BUFFER_HNS, 0, out_format, None).map_err(|e| format!("cable: {e}"))?;
    let event = CreateEventW(None, false, false, PCWSTR::null()).map_err(|e| e.to_string())?;
    render.SetEventHandle(event).map_err(|e| e.to_string())?;
    let writer: IAudioRenderClient = render.GetService().map_err(|e| e.to_string())?;
    let out_size = render.GetBufferSize().map_err(|e| e.to_string())?;
    // No monitor is not an error: the voice still reaches the cable.
    let monitor = monitor.and_then(|id| match open_monitor(id) {
        Ok(m) => Some(m),
        Err(e) => {
            log::warn!("mic: not playing the voice back: {e}");
            None
        }
    });
    capture.Start().map_err(|e| e.to_string())?;
    render.Start().map_err(|e| e.to_string())?;
    log::info!("mic: {} ch at {} Hz -> cable {} ch, {} ms of mic room, {} ms of cable room{}", input.channels, input.rate, output.channels, capture.GetBufferSize().map_or(0, |f| f * 1000 / RNNOISE_RATE), out_size * 1000 / RNNOISE_RATE, if monitor.is_some() { ", played back" } else { "" });
    Ok(Running { capture, reader, in_ch: input.channels, render, writer, event, out_size, out_ch: output.channels, rate: RNNOISE_RATE, monitor, virtual_mic })
}

#[cfg(windows)]
unsafe fn open_monitor(id: &str) -> Result<Monitor, String> {
    let client: IAudioClient = device(id)?.Activate(CLSCTX_ALL, None).map_err(|e| e.to_string())?;
    let (info, format) = format_of(&client)?;
    let convert = at_rate(format, RNNOISE_RATE);
    client.Initialize(AUDCLNT_SHAREMODE_SHARED, convert, MONITOR_BUFFER_HNS, 0, format, None).map_err(|e| e.to_string())?;
    let writer: IAudioRenderClient = client.GetService().map_err(|e| e.to_string())?;
    let size = client.GetBufferSize().map_err(|e| e.to_string())?;
    client.Start().map_err(|e| e.to_string())?;
    Ok(Monitor { client, writer, ch: info.channels, size })
}

#[cfg(windows)]
unsafe fn run(s: Running, settings: &Settings, stop: &AtomicBool) -> Result<(), String> {
    join_pro_audio();
    let started = Instant::now();
    let ms = |n: usize| s.rate as usize * s.out_ch * n / 1000;
    // No cushion in the queue: the device buffer is the cushion. It is kept three periods ahead,
    // and only what the queue holds is written, so a wake without a packet leaves it one period low
    // and the next wake, with two packets, fills it back up. Three, not two (2026-11-02): at two, one
    // missed packet left the cable with nothing in hand at the next wake, and a late wake after a
    // stall left it that way for the two seconds the stretch below took to pay the period back,
    // with every wake a gap waiting to happen. Below three periods for a whole second means the
    // mic's clock is slower than the cable's: the queue is then stretched over the difference.
    let tuning = Tuning { cushion: 0, slack: ms(2), frame: s.out_ch, per_ms: ms(1) };
    let last_packet_ms = Arc::new(AtomicU64::new(0));
    let queue = Arc::new(Mutex::new(VecDeque::with_capacity(ms(200))));
    let mut feed = Feed::new(queue.clone(), last_packet_ms.clone());
    let period = s.rate as usize / 100;
    let ahead = ((3 * period) as u32).min(s.out_size); // a cable that refused the bigger buffer is kept as full as it goes, not stretched for ever
    let window = ms(1000);
    let mut played = 0usize;
    let mut primed = false; // a write fills the device to three periods; until then nothing is written
    let mut ever_primed = false;
    // The least voice in hand after a write this second: the cable's buffer plus what waits in the
    // queue. One number, because a packet landing just after the cable's wake moves voice from the
    // one to the other without changing the sum (2026-11-13: the feed eased that "excess" out of the
    // queue on its own, the cable came up 10 ms short, the mic was stretched back, every 10-30 s).
    let mut least_lead = usize::MAX;
    let mut pending: Vec<f32> = Vec::with_capacity(FRAME * 4); // mono, waiting for a whole RNNoise frame
    let mut voice = Voice::new(settings, s.rate, Some(DenoiseState::new()));
    let mut monitor_q: Vec<f32> = Vec::new(); // mono, waiting for the monitor
    // Evidence for a voice that sounds wrong, once a second: packets the mic reported losing, and
    // wakes that found the cable's buffer empty (it played silence to Discord until this write).
    let (mut skipped, mut ran_dry) = (0u32, 0u32);
    let mut said_level = false;
    // A capture error is the microphone gone: the headset's base station dropping off USB for a
    // moment does it (2026-11-01). The session ends and the app starts it again every two seconds
    // until the mic is back; swallowed, Discord would hear silence until the user toggled the mic.
    let result = 'session: loop {
        if stop.load(Relaxed) {
            break Ok(());
        }
        if WaitForSingleObject(s.event, 1000) != WAIT_OBJECT_0 {
            continue;
        }
        let now_ms = started.elapsed().as_millis() as u64;
        // Everything the mic has, as mono.
        loop {
            let next = match s.reader.GetNextPacketSize() {
                Ok(n) => n,
                Err(e) => break 'session Err(format!("mic: {e}")),
            };
            if next == 0 {
                break;
            }
            let (mut data, mut got, mut flags) = (std::ptr::null_mut::<u8>(), 0u32, 0u32);
            if let Err(e) = s.reader.GetBuffer(&mut data, &mut got, &mut flags, None, None) {
                break 'session Err(format!("mic: {e}"));
            }
            let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            if flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0 {
                skipped += 1;
            }
            let samples = std::slice::from_raw_parts(data as *const f32, got as usize * s.in_ch);
            pending.extend(samples.chunks_exact(s.in_ch).map(|f| if silent { 0.0 } else { f[0] }));
            if let Err(e) = s.reader.ReleaseBuffer(got) {
                break 'session Err(format!("mic: {e}"));
            }
        }
        // Whole frames through the voice's processing (`Voice`), then out to every cable channel.
        voice.update(settings);
        let mut q = queue.lock().unwrap();
        let mut taken = 0;
        for frame in pending.chunks_exact(FRAME) {
            let clean = voice.frame(frame, settings);
            q.extend(clean.iter().flat_map(|&x| std::iter::repeat_n(x, s.out_ch)));
            if s.monitor.is_some() {
                monitor_q.extend_from_slice(clean);
            }
            taken += FRAME;
        }
        if taken > 0 {
            pending.drain(..taken);
            last_packet_ms.store(now_ms, Relaxed);
        }
        drop(q);

        let padding = match s.render.GetCurrentPadding() {
            Ok(p) => p,
            Err(e) => break Err(format!("cable: {e}")),
        };
        // Run dry: the mic held its packets back (the headset does, for ~280 ms, 2026-11-14). Writing
        // each packet as it comes leaves the cable with nothing in hand at every wake until the stretch
        // has paid three periods back, a second of broken voice after every hole. So the cable is
        // primed again instead: 30 ms more silence, then clean voice with the lead back.
        if primed && padding == 0 {
            ran_dry += 1;
            primed = false;
        }
        let ready = feed.ready(&tuning) as u32;
        if !primed && ready < ahead {
            continue;
        }
        if !primed && !ever_primed {
            (skipped, ran_dry) = (0, 0); // the first packet always says "discontinuity": nothing came before it
        }
        (primed, ever_primed) = (true, true);
        let space = (s.out_size - padding).min(ahead.saturating_sub(padding)).min(ready);
        if space == 0 {
            continue;
        }
        let buffer = match s.writer.GetBuffer(space) {
            Ok(b) => b,
            Err(e) => break Err(format!("cable: {e}")),
        };
        let data = std::slice::from_raw_parts_mut(buffer as *mut f32, space as usize * s.out_ch);
        data.fill(0.0);
        played += data.len();
        let second_over = played >= window;
        feed.mix_into(data, now_ms, false, &tuning); // the lead is steered here, not by the feed's own look at its queue
        let left = queue.lock().unwrap().len() / s.out_ch;
        least_lead = least_lead.min((padding + space) as usize + left);
        if second_over {
            played = 0;
            match steer(least_lead, ahead as usize, tuning.slack / s.out_ch, period) {
                Steer::Stretch(n) => {
                    log::info!("mic: {} ms short of three periods all second: stretching the mic over it", n * 1000 / s.rate as usize);
                    feed.ease_by(-(n as isize));
                }
                Steer::Ease(n) => feed.ease_by(n as isize),
                Steer::Cut(n) => {
                    let n = n.min(left);
                    queue.lock().unwrap().drain(..n * s.out_ch);
                    log::info!("mic: dropped {} ms of voice that piled up behind a stall", n * 1000 / s.rate as usize);
                }
                Steer::Hold => {}
            }
            least_lead = usize::MAX;
            if s.virtual_mic.as_ref().is_some_and(|v| hold_at_unity(v)) && !said_level {
                log::warn!("mic: something turned the virtual mic down in Windows (Discord's automatic gain control does); put back to 100 %, said once");
                said_level = true;
            }
            if skipped > 0 || ran_dry > 0 {
                log::warn!("mic: in the last second the microphone skipped {skipped} packet(s) and the cable had nothing in hand at {ran_dry} wake(s): a late wake there is a gap in the voice");
                (skipped, ran_dry) = (0, 0);
            }
        }
        if let Err(e) = s.writer.ReleaseBuffer(space, 0) {
            break Err(format!("cable: {e}"));
        }
        if let Some(m) = &s.monitor {
            play_back(m, &mut monitor_q);
        }
    };
    if let Some(m) = &s.monitor {
        let _ = m.client.Stop();
    }
    let _ = s.render.Stop();
    let _ = s.capture.Stop();
    let _ = CloseHandle(s.event);
    result
}

#[cfg(windows)]
/// Writes what the monitor has room for, keeping its buffer MONITOR_AHEAD at most. The monitor runs
/// on its own clock: when it is slower, voice piles up and is dropped (ponytail: a drop every few
/// minutes instead of a resampler); when faster, a wake without voice leaves a short gap.
unsafe fn play_back(m: &Monitor, voice: &mut Vec<f32>) {
    let Ok(padding) = m.client.GetCurrentPadding() else { return };
    let n = ((m.size - padding).min(MONITOR_AHEAD.saturating_sub(padding)) as usize).min(voice.len());
    if n > 0 {
        if let Ok(buffer) = m.writer.GetBuffer(n as u32) {
            let data = std::slice::from_raw_parts_mut(buffer as *mut f32, n * m.ch);
            for (frame, &x) in data.chunks_exact_mut(m.ch).zip(voice.iter()) {
                frame.fill(x);
            }
            let _ = m.writer.ReleaseBuffer(n as u32, 0);
        }
        voice.drain(..n);
    }
    if voice.len() > MONITOR_DROP {
        voice.clear();
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
enum Steer {
    Hold,
    /// The lead fell short all second (mic clock slower, or a stall): read this many frames fewer.
    Stretch(usize),
    /// A little extra lead all second: read this many more.
    Ease(usize),
    /// A backlog after a stall: easing it out at 2 % would speed the voice up for seconds. Cut it;
    /// there was a gap there anyway.
    Cut(usize),
}

/// What to do with the least lead (cable buffer plus queue, frames) seen over a second.
#[cfg(any(windows, test))]
fn steer(least_lead: usize, ahead: usize, slack: usize, period: usize) -> Steer {
    if least_lead + slack < ahead {
        Steer::Stretch(ahead - least_lead)
    } else if least_lead > ahead + 3 * period {
        Steer::Cut(least_lead - ahead)
    } else if least_lead > ahead + slack {
        Steer::Ease(least_lead - ahead)
    } else {
        Steer::Hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::counting::counted;
    use std::collections::VecDeque;

    #[test]
    fn the_gate_leaves_voice_alone_and_closes_in_pauses() {
        let mut gate = Gate::new();
        let mut frame = [1f32; FRAME];
        gate.process(&mut frame, 0.9, 1.0);
        assert!(frame.iter().all(|&x| x == 1.0), "voice passes untouched");
        for _ in 1..Gate::HOLD {
            frame = [1.0; FRAME];
            gate.process(&mut frame, 0.1, 1.0);
        }
        assert_eq!(frame[FRAME - 1], 1.0, "open through the hold: the gaps between words");
        for _ in 0..20 {
            frame = [1.0; FRAME];
            gate.process(&mut frame, 0.1, 1.0);
        }
        assert!((frame[FRAME - 1] - 10f32.powf(-15.0 / 20.0)).abs() < 1e-4, "down 15 dB in a pause");
        let mut off = Gate::new();
        for _ in 0..100 {
            frame = [1.0; FRAME];
            off.process(&mut frame, 0.0, 0.0);
        }
        assert_eq!(frame[0], 1.0, "strength 0 gates nothing");
    }

    #[test]
    fn the_lead_is_steered_from_one_number() {
        let (ahead, slack, period) = (1440, 96, 480);
        assert_eq!(steer(1440, ahead, slack, period), Steer::Hold);
        assert_eq!(steer(1400, ahead, slack, period), Steer::Hold, "inside the slack");
        assert_eq!(steer(960, ahead, slack, period), Steer::Stretch(480), "a period short all second");
        assert_eq!(steer(1920, ahead, slack, period), Steer::Ease(480), "a period extra all second");
        assert_eq!(steer(1440 + 10_000, ahead, slack, period), Steer::Cut(10_000), "a backlog is cut, not played 2 % fast for seconds");
    }

    /// RNNoise's output lags its input by a fixed number of samples. The strength mix adds the dry
    /// voice back in, delayed by exactly that, or it would comb-filter against the cleaned one.
    #[test]
    fn rnnoise_delay() {
        let mut denoiser = DenoiseState::new();
        let n = FRAME * 60;
        // A voiced sound: 210 Hz and its harmonics, on for 100 ms, off for 100 ms.
        let input: Vec<f32> = (0..n)
            .map(|i| {
                let t = i as f32 / RNNOISE_RATE as f32;
                let on = (i / (FRAME * 10)) % 2 == 1;
                if !on { return 0.0; }
                (1..6).map(|h| (2.0 * std::f32::consts::PI * 210.0 * h as f32 * t).sin() / h as f32).sum::<f32>() * 8000.0
            })
            .collect();
        let mut output = vec![0f32; n];
        for (i, frame) in input.chunks_exact(FRAME).enumerate() {
            denoiser.process_frame(&mut output[i * FRAME..(i + 1) * FRAME], frame);
        }
        // Best lag by cross-correlation over the second half, once the network has settled.
        let from = n / 2;
        let best = (0..2 * FRAME)
            .map(|lag| (lag, (from..n).map(|i| output[i] * input[i - lag]).sum::<f32>()))
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        // The band gains and the pitch filter pull the peak a couple of samples off the structural delay.
        println!("rnnoise delay: {} samples (correlation {:.3e})", best.0, best.1);
        assert!((best.0 as i64 - RNNOISE_DELAY as i64).abs() <= 4, "lag {} is not near {RNNOISE_DELAY}", best.0);
    }

    /// A test voice: harmonics at 210 Hz, switching on and off, over a little white noise.
    fn test_signal(n: usize) -> Vec<f32> {
        let mut seed = 1u32;
        (0..n)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed as f32 / u32::MAX as f32 - 0.5) * 0.02;
                let t = i as f32 / RNNOISE_RATE as f32;
                let on = (i / (FRAME * 25)) % 2 == 1;
                let voice = if on { (1..6).map(|h| (2.0 * std::f32::consts::PI * 210.0 * h as f32 * t).sin() / h as f32).sum::<f32>() * 0.25 } else { 0.0 };
                voice + noise
            })
            .collect()
    }

    fn eq_preset(gain_db: f64) -> Preset {
        Preset { preamp_db: -1.0, bands: vec![eq::Band { kind: eq::Kind::Peak, fc: 1000.0, gain_db, q: 1.0 }, eq::Band { kind: eq::Kind::HighShelf, fc: 6000.0, gain_db: 3.0, q: 0.7 }] }
    }

    /// What the UI changes at a wake (a wake is three frames).
    type Wake = (usize, Box<dyn Fn(&Settings)>);

    /// A frozen copy of the Windows loop before `Voice` existed (src/mic.rs at 8a617c6, the state
    /// set up at lines 337-343 and the per-wake block at 385-413), without the cable's queue and
    /// the monitor, which do not change the voice. A wake hands it three frames. Only change:
    /// `chunks_exact(FRAME)` is spelled `as_chunks::<FRAME>()`, the same frames.
    fn frozen_windows(input: &[f32], settings: &Settings, wakes: &[Wake]) -> Vec<f32> {
        let rate = RNNOISE_RATE;
        let mut denoiser = DenoiseState::new();
        let mut gate = Gate::new();
        let mut clean = [0f32; FRAME];
        let mut scaled = [0f32; FRAME];
        let mut dry: VecDeque<f32> = std::iter::repeat_n(0.0, RNNOISE_DELAY).collect();
        let mut eq = Eq::new(&settings.eq.get(), rate as f64, 1);
        let mut out = Vec::new();
        for (w, chunk) in input.chunks(FRAME * 3).enumerate() {
            for (at, f) in wakes {
                if *at == w {
                    f(settings);
                }
            }
            let (strength, gain) = (settings.strength(), settings.gain());
            if let Some(preset) = settings.eq.take_changed() {
                eq.retune(&preset);
            }
            for frame in chunk.as_chunks::<FRAME>().0 {
                if strength > 0.0 {
                    for (s, x) in scaled.iter_mut().zip(frame) {
                        *s = x * 32767.0;
                    }
                    let voice = denoiser.process_frame(&mut clean, &scaled);
                    for (c, &x) in clean.iter_mut().zip(frame) {
                        dry.push_back(x);
                        let raw = dry.pop_front().unwrap_or(0.0);
                        *c = raw + strength * (*c / 32767.0 - raw);
                    }
                    gate.process(&mut clean, voice, strength);
                } else {
                    clean.copy_from_slice(frame);
                }
                if gain != 1.0 {
                    clean.iter_mut().for_each(|x| *x *= gain);
                }
                eq.process(&mut clean);
                eq::limit(&mut clean);
                settings.meter.feed(&clean);
                settings.tap(&clean, rate);
                out.extend_from_slice(&clean);
            }
        }
        out
    }

    /// What the UI changes, and at which wake.
    fn wakes() -> Vec<Wake> {
        vec![
            (0, Box::new(|s: &Settings| {
                s.set_strength(1.0);
                s.set_volume_db(4.0);
                s.eq.set(eq_preset(6.0));
            })),
            (20, Box::new(|s: &Settings| s.set_strength(0.5))),
            (35, Box::new(|s: &Settings| {
                s.eq.set(eq_preset(-6.0));
                s.set_volume_db(-3.0);
            })),
            (50, Box::new(|s: &Settings| s.set_strength(0.0))),
            (60, Box::new(|s: &Settings| s.set_strength(1.0))),
        ]
    }

    /// The Windows loop, now `Voice::update` once per wake and `Voice::frame` per frame, sounds
    /// exactly as it did: through strength, volume and EQ changes, and strength 0 and back.
    #[test]
    fn voice_is_bit_identical_to_the_windows_loop() {
        let input = test_signal(FRAME * 3 * 80);
        let old = Settings::default();
        let golden = frozen_windows(&input, &old, &wakes());
        let settings = Settings::default();
        let mut voice = Voice::new(&settings, RNNOISE_RATE, Some(DenoiseState::new()));
        let mut out = Vec::new();
        let w = wakes();
        for (i, chunk) in input.chunks(FRAME * 3).enumerate() {
            for (at, f) in &w {
                if *at == i {
                    f(&settings);
                }
            }
            voice.update(&settings);
            for frame in chunk.as_chunks::<FRAME>().0 {
                out.extend_from_slice(voice.frame(frame, &settings));
            }
        }
        assert_eq!(out.len(), golden.len());
        let first_diff = out.iter().zip(&golden).position(|(a, b)| a.to_bits() != b.to_bits());
        assert_eq!(first_diff, None, "Voice differs from the frozen Windows loop");
        let peak = out.iter().fold(0f32, |m, x| m.max(x.abs()));
        assert_eq!((settings.meter.take(), old.meter.take()), (peak, peak), "the meter reads what leaves");
    }

    /// Any quantum the graph runs at gives the frame-wise result, exactly `FRAME` samples later:
    /// 128, 256, 480 and 1024, and odd ones.
    #[test]
    fn any_quantum_equals_framewise_processing_480_later() {
        let input = test_signal(FRAME * 200);
        let reference = {
            let settings = Settings::default();
            settings.eq.set(eq_preset(6.0));
            let mut voice = Voice::new(&settings, RNNOISE_RATE, Some(DenoiseState::new()));
            voice.update(&settings);
            let mut out = vec![0f32; FRAME];
            for frame in input.as_chunks::<FRAME>().0 {
                out.extend_from_slice(voice.frame(frame, &settings));
            }
            out
        };
        for quantum in [128usize, 256, 480, 1024, 1, 479, 481, 8192] {
            let settings = Settings::default();
            settings.eq.set(eq_preset(6.0));
            let mut voice = Voice::new(&settings, RNNOISE_RATE, Some(DenoiseState::new()));
            let mut out = vec![0f32; input.len()];
            for (i, o) in input.chunks(quantum).zip(out.chunks_mut(quantum)) {
                voice.process(&settings, Some(i), o);
            }
            let same = out.iter().zip(&reference).all(|(a, b)| a.to_bits() == b.to_bits());
            assert!(same, "quantum {quantum}: differs from frame-wise processing delayed by {FRAME}");
        }
    }

    /// `process` picks up the strength, the volume and the EQ once per callback, exactly as
    /// frame-wise processing does when it calls `update` before the frames that complete in that
    /// callback. Without this, a `process` that never looked at the settings passed every test.
    #[test]
    fn process_picks_up_setting_changes_once_per_callback() {
        let input = test_signal(FRAME * 3 * 80);
        // Sample positions at which the UI changes something (the golden test's wakes).
        let at = |w: usize| w * FRAME * 3;
        for quantum in [480usize, 1024, 256, 1440] {
            let online = {
                let settings = Settings::default();
                let mut voice = Voice::new(&settings, RNNOISE_RATE, Some(DenoiseState::new()));
                let (w, mut next) = (wakes(), 0);
                let mut out = vec![0f32; input.len()];
                for (k, (i, o)) in input.chunks(quantum).zip(out.chunks_mut(quantum)).enumerate() {
                    while next < w.len() && at(w[next].0) <= k * quantum {
                        (w[next].1)(&settings);
                        next += 1;
                    }
                    voice.process(&settings, Some(i), o);
                }
                out
            };
            let framewise = {
                let settings = Settings::default();
                let mut voice = Voice::new(&settings, RNNOISE_RATE, Some(DenoiseState::new()));
                let (w, mut next) = (wakes(), 0);
                let mut out = vec![0f32; FRAME];
                for (j, frame) in input.as_chunks::<FRAME>().0.iter().enumerate() {
                    let callback = ((j + 1) * FRAME - 1) / quantum; // the callback in which frame j completes
                    while next < w.len() && at(w[next].0) <= callback * quantum {
                        (w[next].1)(&settings);
                        next += 1;
                    }
                    voice.update(&settings);
                    out.extend_from_slice(voice.frame(frame, &settings));
                }
                out
            };
            let first_diff = online.iter().zip(&framewise).position(|(a, b)| a.to_bits() != b.to_bits());
            assert_eq!(first_diff, None, "quantum {quantum}: process() missed or mistimed a setting change");
        }
    }

    /// At strength 0, flat, at 0 dB and under the limiter's knee, the voice is the mic `FRAME` later.
    #[test]
    fn strength_zero_is_gain_eq_limit_delayed_exactly_480() {
        let settings = Settings::default();
        settings.set_strength(0.0);
        let mut voice = Voice::new(&settings, RNNOISE_RATE, None);
        let input = test_signal(FRAME * 20);
        let mut out = vec![0f32; input.len()];
        for (i, o) in input.chunks(1024).zip(out.chunks_mut(1024)) {
            voice.process(&settings, Some(i), o);
        }
        assert!(out[..FRAME].iter().all(|&x| x == 0.0));
        assert!(out[FRAME..].iter().zip(&input).all(|(a, b)| a.to_bits() == b.to_bits()), "flat EQ, 0 dB, under the knee: identity");
    }

    /// At a graph rate RNNoise does not know, the voice is not denoised, but the volume still applies.
    #[test]
    fn rnnoise_sits_out_another_rate() {
        let settings = Settings::default();
        settings.set_volume_db(-6.0);
        let mut voice = Voice::new(&settings, 44_100, Some(DenoiseState::new()));
        let input = test_signal(FRAME * 4);
        let mut out = vec![0f32; input.len()];
        voice.process(&settings, Some(&input), &mut out);
        let gain = 10f32.powf(-6.0 / 20.0);
        assert!(out[FRAME..].iter().zip(&input).all(|(a, b)| a.to_bits() == (b * gain).to_bits()));
    }

    /// The analyser's ring exists only while it is on, and it hears the voice as it leaves.
    #[test]
    fn the_mic_analyser_holds_no_memory_while_off() {
        let (settings, made) = counted(Settings::default);
        assert!(made.bytes < 1024, "{made:?}");
        assert_eq!(settings.spectrum(64), None);
        let ((), on) = counted(|| settings.set_analysing(true));
        assert!(on.bytes >= 8192 * 4, "{on:?}");
        let mut voice = Voice::new(&settings, RNNOISE_RATE, None);
        let input = test_signal(FRAME * 4);
        let mut out = vec![0f32; input.len()];
        voice.process(&settings, Some(&input), &mut out);
        assert!(settings.spectrum(64).is_some_and(|bands| bands.iter().any(|&db| db > -120.0)));
        let ((), off) = counted(|| settings.set_analysing(false));
        assert!(off.freed_bytes >= 8192 * 4 && off.bytes == 0, "{off:?}");
        assert_eq!(settings.spectrum(64), None);
    }

    fn on_fresh_thread<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
        std::thread::spawn(f).join().unwrap()
    }

    fn bands(n: usize, gain_db: f64) -> Preset {
        Preset { preamp_db: -3.0, bands: (0..n).map(|i| eq::Band { kind: eq::Kind::Peak, fc: 40.0 * 1.2f64.powi(i as i32), gain_db, q: 1.2 }).collect() }
    }

    /// Why `warm_up` exists: RNNoise's FFTs are planned in thread-local caches that the first
    /// frame on a thread allocates. After that, nothing, not even for a second state.
    #[test]
    fn the_first_rnnoise_frame_on_a_thread_allocates_then_never_again() {
        let (first, later) = on_fresh_thread(|| {
            let mut d = DenoiseState::new();
            let input: Vec<f32> = test_signal(FRAME).iter().map(|x| x * 32767.0).collect();
            let mut out = [0f32; FRAME];
            let (_, first) = counted(|| d.process_frame(&mut out, &input));
            let (_, later) = counted(|| {
                for _ in 0..200 {
                    d.process_frame(&mut out, &input);
                }
            });
            let mut d2 = DenoiseState::new();
            let (_, second_state) = counted(|| d2.process_frame(&mut out, &input));
            (first.allocs, later.allocs + later.frees + second_state.allocs + second_state.frees)
        });
        assert!(first > 0, "expected RNNoise's lazy thread-local allocation on first use");
        assert_eq!(later, 0);
    }

    /// The real-time contract: after `warm_up` on the thread, `process` never allocates or frees,
    /// at any quantum, with silent (`None`) callbacks, while the strength, the volume, the EQ (up
    /// to `MAX_BANDS` bands) and the analyser change.
    #[test]
    fn voice_process_never_allocates_after_warm_up() {
        let (counts, callbacks) = on_fresh_thread(|| {
            let settings = Settings::default();
            settings.eq.set(bands(10, 3.0));
            let mut voice = Voice::new(&settings, RNNOISE_RATE, Some(DenoiseState::new()));
            let mut scratch = DenoiseState::new();
            warm_up(&mut scratch);
            drop(scratch);
            let input = test_signal(8192);
            let mut out = vec![0f32; 8192];
            let mut total = crate::engine::counting::Counts::default();
            let mut callbacks = 0;
            for (step, quantum) in [128usize, 256, 480, 1024, 8192, 1, 479, 481, 32, 2048].iter().cycle().take(400).enumerate() {
                // The UI's side, outside the count.
                match step % 9 {
                    0 => settings.eq.set(bands(eq::MAX_BANDS, -2.0)),
                    1 => settings.set_strength(0.5),
                    2 => settings.set_volume_db(6.0),
                    3 => settings.set_analysing(true),
                    4 => settings.eq.set(bands(1, 4.0)),
                    5 => settings.set_strength(0.0),
                    6 => settings.set_strength(1.0),
                    7 => settings.set_analysing(false),
                    _ => settings.eq.set(bands(10, 3.0)),
                }
                let silent = step % 13 == 0;
                let ((), counts) = counted(|| voice.process(&settings, if silent { None } else { Some(&input[..*quantum]) }, &mut out[..*quantum]));
                total += counts;
                callbacks += 1;
            }
            (total, callbacks)
        });
        assert_eq!(callbacks, 400);
        assert_eq!((counts.allocs, counts.frees), (0, 0), "{counts:?}");
    }

    /// The hazard `warm_up` removes, measured: without it, the first callback with RNNoise allocates.
    #[test]
    fn without_warm_up_the_first_callback_allocates() {
        let allocs = on_fresh_thread(|| {
            let settings = Settings::default();
            let mut voice = Voice::new(&settings, RNNOISE_RATE, Some(DenoiseState::new()));
            let input = test_signal(1024);
            let mut out = vec![0f32; 1024];
            counted(|| voice.process(&settings, Some(&input), &mut out)).1.allocs
        });
        assert!(allocs > 0);
    }

    /// Handing RNNoise's state in and out moves a pointer; it is freed wherever the caller drops it.
    #[test]
    fn swapping_the_denoiser_does_not_allocate_or_free() {
        let counts = on_fresh_thread(|| {
            let settings = Settings::default();
            let mut voice = Voice::new(&settings, RNNOISE_RATE, None);
            let mut slot: Option<Denoiser> = Some(DenoiseState::new());
            let ((), mut counts) = counted(|| voice.swap_denoiser(&mut slot));
            assert!(voice.has_denoiser() && slot.is_none());
            let ((), back) = counted(|| voice.swap_denoiser(&mut slot));
            assert!(!voice.has_denoiser() && slot.is_some());
            counts += back;
            counts
        });
        assert_eq!((counts.allocs, counts.frees), (0, 0));
    }
}
