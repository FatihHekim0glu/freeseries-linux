//! The order the DSP runs in, shared by every platform's audio backend: what a channel does to
//! the sound it captured, and what the output does to the mix of the channels. Windows' `native`
//! backend and the Linux engine run these same two chains, so both sound the same and a change to
//! the order is made once.
//!
//! Both chains are for the audio thread: they never allocate (for presets of up to
//! `eq::MAX_BANDS` bands), never block on a lock (only `try_lock`) and never log. Build them off
//! that thread.

use crate::engine::{ChannelDsp, Dsp};
use crate::eq::{self, Eq, Limiter, Preset};
use std::sync::Arc;

/// The channel apps play into by default, the OS default device. The OS's volume keys, its slider
/// and its mute act on it, and they are expected to move everything you hear.
pub const MAIN: &str = "main";

/// The gain the OS asks for on channel `id`: its own device's volume (`own`, 0 when muted), and
/// for every channel but Main, Main's volume (`main`) on top.
pub fn os_gain(id: &str, own: f32, main: f32) -> f32 {
    if id == MAIN { own } else { own * main }
}

/// Scales interleaved `samples`, moving from `from` to `to` across them so a change never clicks.
pub fn ramp(samples: &mut [f32], frame: usize, from: f32, to: f32) {
    let frames = (samples.len() / frame).max(1) as f32;
    for (i, f) in samples.chunks_mut(frame).enumerate() {
        let g = from + (to - from) * (i + 1) as f32 / frames;
        f.iter_mut().for_each(|x| *x *= g);
    }
}

/// Where a changed preset is copied on the audio thread: room for `eq::MAX_BANDS`, so the copy
/// never allocates.
fn spare() -> Preset {
    Preset { preamp_db: 0.0, bands: Vec::with_capacity(eq::MAX_BANDS) }
}

/// One channel's own processing of what it captured: its EQ, then its volume and the OS's.
pub struct ChannelChain {
    dsp: Arc<ChannelDsp>,
    eq: Eq,
    spare: Preset,
    /// The OS gain last applied, to ramp from on a change instead of clicking.
    heard: f32,
    channels: usize,
    rate: u32,
}

impl ChannelChain {
    /// Not for the audio thread: builds the EQ. `channels` per interleaved frame, at `rate` Hz;
    /// `heard` is the OS gain the sound already had, so the first block ramps from there.
    pub fn new(dsp: Arc<ChannelDsp>, rate: u32, channels: usize, heard: f32) -> ChannelChain {
        let eq = Eq::new(&dsp.eq.get(), rate as f64, channels);
        ChannelChain { dsp, eq, spare: spare(), heard, channels, rate }
    }

    /// One block of the channel's interleaved frames, in place. `os_gain` is what `os_gain`
    /// returns for it now. In order: a changed preset is picked up, the analyser hears the block
    /// before the EQ, the EQ runs (with "Loud") unless everything is bypassed, the analyser hears
    /// it after the EQ, the channel's volume and the OS's apply (ramped when the OS's changed),
    /// and the meter reads the result. The caller adds the block to the mix.
    pub fn process(&mut self, dsp: &Dsp, samples: &mut [f32], os_gain: f32) {
        if self.dsp.eq.take_changed_into(&mut self.spare) {
            self.eq.retune(&self.spare);
        }
        let rate = self.rate as f32;
        let analysing = dsp.analysing();
        if analysing {
            self.dsp.tap(false, samples, self.channels, rate);
        }
        if !dsp.bypassed() {
            if self.eq.is_loud() != dsp.loud() {
                self.eq.set_loud(dsp.loud());
            }
            self.eq.process(samples);
        }
        if analysing {
            self.dsp.tap(true, samples, self.channels, rate);
        }
        let volume = self.dsp.volume();
        if volume != 1.0 || os_gain != 1.0 || self.heard != os_gain {
            ramp(samples, self.channels, self.heard * volume, os_gain * volume);
            self.heard = os_gain;
        }
        self.dsp.meter.feed(samples);
    }
}

/// What the output does to the mix of every channel before it plays.
pub struct OutputChain {
    eq: Eq,
    limiter: Limiter,
    spare: Preset,
    channels: usize,
    rate: u32,
}

impl OutputChain {
    /// Not for the audio thread: builds the output's EQ and the limiter.
    pub fn new(dsp: &Dsp, rate: u32, channels: usize) -> OutputChain {
        OutputChain { eq: Eq::new(&dsp.eq.get(), rate as f64, channels), limiter: Limiter::new(rate as f64), spare: spare(), channels, rate }
    }

    /// The finished mix, in place. In order: while the ear test plays, its signal replaces the mix
    /// (so no channel's or OS volume scales it, and silence never skips it); a changed preset is
    /// picked up; the output's EQ (with "Loud") and the limiter run unless everything is bypassed;
    /// the meter and the analyser read the result.
    pub fn process(&mut self, dsp: &Dsp, data: &mut [f32]) {
        let rate = self.rate as f32;
        dsp.probe_into(data, self.channels, rate);
        if dsp.eq.take_changed_into(&mut self.spare) {
            self.eq.retune(&self.spare);
        }
        if !dsp.bypassed() {
            if self.eq.is_loud() != dsp.loud() {
                self.eq.set_loud(dsp.loud());
            }
            self.eq.process(data);
            self.limiter.process(data, self.channels);
        }
        dsp.meter.feed(data);
        dsp.tap(data, self.channels, rate);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::counting::{Counts, counted};
    use crate::eq::{Band, Kind};
    use crate::probe::Tone;

    #[test]
    fn a_volume_change_ramps_across_the_packet_and_ends_on_the_new_level() {
        let mut s = vec![1.0f32; 8]; // 4 stereo frames
        ramp(&mut s, 2, 1.0, 0.0);
        assert_eq!(s, [0.75, 0.75, 0.5, 0.5, 0.25, 0.25, 0.0, 0.0]);
        let mut s = vec![1.0f32; 4];
        ramp(&mut s, 2, 0.5, 0.5);
        assert_eq!(s, [0.5; 4]);
    }

    #[test]
    fn the_os_volume_of_main_moves_every_channel() {
        assert_eq!(os_gain(MAIN, 0.5, 0.5), 0.5, "Main gets its own volume once");
        assert_eq!(os_gain("media", 0.5, 0.25), 0.125, "the others get theirs times Main's");
        assert_eq!(os_gain("chat", 1.0, 0.0), 0.0, "Main muted silences them all");
    }

    /// A frozen copy of `native.rs` at 8a617c6, the DSP it ran before the chains existed: `drain`
    /// (lines 294-342) and the end of `run` (lines 426-438). Only WASAPI is cut out: a packet comes
    /// in as interleaved frames with the output's channel count, the per-channel queue and its
    /// `Feed` become a plain sum into the mix, and `own`/`master` arrive as numbers instead of
    /// from `IAudioEndpointVolume`. It still calls the allocating `take_changed`, as it did.
    mod frozen {
        use crate::engine::{ChannelDsp, Dsp};
        use crate::eq::{Eq, Limiter};
        use std::sync::Arc;

        const MAIN: &str = "main";

        pub(super) struct Capture {
            pub channel: String,
            pub eq: Eq,
            pub dsp: Arc<ChannelDsp>,
            pub scratch: Vec<f32>,
            pub heard: f32,
        }

        #[allow(clippy::too_many_arguments)]
        pub(super) fn drain(c: &mut Capture, dsp: &Dsp, out_ch: usize, own: f32, master: f32, rate: f32, samples: &[f32], silent: bool) {
            let windows = if c.channel == MAIN { own } else { own * master };
            if let Some(preset) = c.dsp.eq.take_changed() {
                c.eq.retune(&preset);
            }
            c.scratch.clear();
            for frame in samples.chunks_exact(out_ch) {
                c.scratch.extend((0..out_ch).map(|ch| if silent { 0.0 } else { frame[ch.min(out_ch - 1)] }));
            }
            let analysing = dsp.analysing();
            if analysing {
                c.dsp.tap(false, &c.scratch, out_ch, rate);
            }
            if !dsp.bypassed() {
                if c.eq.is_loud() != dsp.loud() {
                    c.eq.set_loud(dsp.loud());
                }
                c.eq.process(&mut c.scratch);
            }
            if analysing {
                c.dsp.tap(true, &c.scratch, out_ch, rate);
            }
            let volume = c.dsp.volume();
            if volume != 1.0 || windows != 1.0 || c.heard != windows {
                super::ramp(&mut c.scratch, out_ch, c.heard * volume, windows * volume);
                c.heard = windows;
            }
            c.dsp.meter.feed(&c.scratch);
        }

        pub(super) fn output(master: &mut Eq, limiter: &mut Limiter, dsp: &Dsp, data: &mut [f32], out_ch: usize, rate: u32) {
            dsp.probe_into(data, out_ch, rate as f32);
            if let Some(preset) = dsp.eq.take_changed() {
                master.retune(&preset);
            }
            if !dsp.bypassed() {
                if master.is_loud() != dsp.loud() {
                    master.set_loud(dsp.loud());
                }
                master.process(data);
                limiter.process(data, out_ch);
            }
            dsp.meter.feed(data);
            dsp.tap(data, out_ch, rate as f32);
        }
    }

    const RATE: u32 = 48_000;
    const CH: usize = 2;
    const IDS: [&str; 3] = [MAIN, "media", "chat"];

    /// `n` bands of every kind over the audible range, boosted by `gain_db`, with as much preamp cut.
    fn bands(n: usize, gain_db: f64) -> Preset {
        let kinds = [Kind::Peak, Kind::LowShelf, Kind::HighShelf];
        Preset { preamp_db: -gain_db.abs(), bands: (0..n).map(|i| Band { kind: kinds[i % 3], fc: 30.0 * 1.25f64.powi(i as i32), gain_db, q: 0.7 + 0.05 * i as f64 }).collect() }
    }

    /// Loud enough, with the boosts above, to reach the limiter: tones plus a little noise.
    fn signal(channel: usize, from: usize, frames: usize) -> Vec<f32> {
        let hz = [110.0, 440.0, 1900.0][channel];
        (from..from + frames)
            .flat_map(|i| {
                let t = i as f32 / RATE as f32;
                let mut seed = (i as u32).wrapping_mul(2_654_435_761) ^ channel as u32;
                seed ^= seed << 13;
                seed ^= seed >> 17;
                let noise = (seed as f32 / u32::MAX as f32 - 0.5) * 0.05;
                let left = 0.6 * (2.0 * std::f32::consts::PI * hz * t).sin() + noise;
                let right = 0.5 * (2.0 * std::f32::consts::PI * hz * 1.5 * t).sin() - noise;
                [left, right]
            })
            .collect()
    }

    /// What the UI and the OS change, before the given packet: the same on both sides. Returns
    /// whether the ear test plays from this packet on, at a step that starts or stops it.
    fn change(step: usize, dsp: &Dsp, own: &mut [f32; 3]) -> Option<bool> {
        let channel = |i: usize| dsp.channel(IDS[i]);
        let probe = |tone: Option<Tone>| {
            let on = tone.is_some();
            dsp.set_probe(tone);
            Some(on)
        };
        match step % 40 {
            0 => channel(step / 40 % 3).eq.set(bands(step % 33, 4.0)),
            3 => dsp.eq.set(bands((step * 7) % 33, -3.0)),
            5 => dsp.set_loud(!dsp.loud()),
            7 => channel(1).set_volume(0.5),
            9 => own[0] = 0.5,                       // the volume keys turn Main down: everything ramps
            11 => own[2] = 0.0,                      // chat muted in the OS
            13 => dsp.set_bypass(true),
            15 => dsp.set_analysing(true),
            17 => return probe(Some(Tone { hz: 2000.0, db: -30.0, reference_db: -25.0 })),
            19 => own[1] = 0.25,
            21 => dsp.set_bypass(false),
            23 => return probe(None),
            25 => channel(1).set_volume(1.0),
            27 => *own = [1.0; 3],
            29 => channel(2).set_volume(0.0),
            31 => dsp.set_analysing(false),
            33 => channel(2).set_volume(0.8),
            35 => return probe(Some(Tone { hz: 125.0, db: -20.0, reference_db: -22.0 })),
            37 => return probe(None),
            _ => {}
        }
        None
    }

    fn bits(samples: &[f32]) -> Vec<u32> {
        samples.iter().map(|x| x.to_bits()).collect()
    }

    /// Whether two analyser readings agree. `None`: not comparable, because one of them went stale
    /// (all floor: a tap reads nothing after 250 ms without audio), which only a long stall of the
    /// test thread between the two readings can cause.
    fn same_spectrum(a: Option<Vec<f32>>, b: Option<Vec<f32>>) -> Option<bool> {
        let stale = |s: &Option<Vec<f32>>| s.as_ref().is_some_and(|bands| bands.iter().all(|&db| db == -120.0));
        if a == b && !stale(&a) {
            Some(true)
        } else if stale(&a) || stale(&b) {
            None
        } else {
            Some(false)
        }
    }

    fn level_bits(dsp: &Dsp) -> Vec<(String, u32)> {
        let mut levels: Vec<(String, u32)> = dsp.levels().into_iter().map(|(id, peak)| (id, peak.to_bits())).collect();
        levels.sort();
        levels
    }

    /// The chains do exactly what native.rs did, bit for bit: per channel, per mix, per meter and
    /// per analyser, through preset edits, Loud, bypass, the ear test, the analyser, the channels'
    /// volumes and the OS's (ramped), and packets of any size, silent ones included.
    #[test]
    fn the_chains_are_bit_identical_to_the_frozen_native_loop() {
        let (old, new) = (Dsp::default(), Dsp::default());
        for dsp in [&old, &new] {
            IDS.iter().enumerate().for_each(|(i, id)| dsp.channel(id).eq.set(bands(3 + i, 2.0)));
            dsp.eq.set(bands(5, 1.5));
        }
        let own_at_open = [0.8f32, 1.0, 0.6];
        let mut captures: Vec<frozen::Capture> = IDS
            .iter()
            .zip(own_at_open)
            .map(|(id, own)| {
                let dsp = old.channel(id);
                frozen::Capture { channel: id.to_string(), eq: Eq::new(&dsp.eq.get(), RATE as f64, CH), dsp, scratch: Vec::new(), heard: own }
            })
            .collect();
        let (mut master, mut limiter) = (Eq::new(&old.eq.get(), RATE as f64, CH), Limiter::new(RATE as f64));
        let mut chains: Vec<ChannelChain> = IDS.iter().zip(own_at_open).map(|(id, own)| ChannelChain::new(new.channel(id), RATE, CH, own)).collect();
        let mut output = OutputChain::new(&new, RATE, CH);

        let mut own = own_at_open;
        let (mut at, mut ramped, mut compared_spectra) = (0usize, 0usize, 0usize);
        let sizes = [480usize, 441, 1, 256, 1024, 33, 480, 4096, 7];
        let (mut probing, mut probed, mut bypassed, mut loud, mut analysed) = (false, 0, 0, 0, 0);
        for step in 0..400 {
            let mut own_new = own;
            let switched = change(step, &old, &mut own);
            assert_eq!(change(step, &new, &mut own_new), switched);
            assert_eq!(own, own_new);
            probing = switched.unwrap_or(probing);
            let frames = sizes[step % sizes.len()];
            let silent = step % 17 == 16;

            let mut old_mix = vec![0f32; frames * CH];
            let mut new_mix = vec![0f32; frames * CH];
            for (i, (c, chain)) in captures.iter_mut().zip(&mut chains).enumerate() {
                let input = signal(i, at, frames);
                ramped += usize::from(c.heard != os_gain(IDS[i], own[i], own[0]));
                frozen::drain(c, &old, CH, own[i], own[0], RATE as f32, &input, silent);
                let mut block = if silent { vec![0.0; input.len()] } else { input };
                chain.process(&new, &mut block, os_gain(IDS[i], own[i], own[0]));
                assert_eq!(bits(&block), bits(&c.scratch), "step {step}: channel {} differs", IDS[i]);
                old_mix.iter_mut().zip(&c.scratch).for_each(|(m, x)| *m += x);
                new_mix.iter_mut().zip(&block).for_each(|(m, x)| *m += x);
            }
            frozen::output(&mut master, &mut limiter, &old, &mut old_mix, CH, RATE);
            output.process(&new, &mut new_mix);
            assert_eq!(bits(&new_mix), bits(&old_mix), "step {step}: the output differs");
            assert_eq!(level_bits(&new), level_bits(&old), "step {step}: the meters differ");
            if new.analysing() && step % 4 == 0 {
                let mut readings = vec![("mix".to_string(), same_spectrum(new.spectrum(64), old.spectrum(64)))];
                for id in IDS {
                    for after in [false, true] {
                        readings.push((format!("{id} after {after}"), same_spectrum(new.channel_spectrum(id, after, 64), old.channel_spectrum(id, after, 64))));
                    }
                }
                for (what, same) in &readings {
                    assert_ne!(*same, Some(false), "step {step}: the analyser of {what} differs");
                }
                compared_spectra += usize::from(readings.iter().all(|(_, same)| *same == Some(true)));
            }
            probed += usize::from(probing);
            bypassed += usize::from(new.bypassed());
            loud += usize::from(new.loud());
            analysed += usize::from(new.analysing());
            at += frames;
        }
        // The scenario really went everywhere it claims to.
        assert!(ramped >= 20, "only {ramped} OS volume ramps");
        assert!(probed >= 40 && bypassed >= 40 && loud >= 40 && analysed >= 40, "probe {probed}, bypass {bypassed}, loud {loud}, analyser {analysed}");
        assert!(compared_spectra >= 10, "every analyser compared, and none silent, only {compared_spectra} times");
    }

    /// The real-time contract (plan §6.4): with blocks of at most 256 frames on the stack, the
    /// chains never allocate or free, while the UI changes presets of up to `MAX_BANDS` bands,
    /// Loud, bypass, the analyser, the ear test and the volumes.
    #[test]
    fn the_chains_never_allocate() {
        let dsp = Dsp::default();
        let mut chains: Vec<ChannelChain> = IDS.iter().map(|id| ChannelChain::new(dsp.channel(id), RATE, CH, 1.0)).collect();
        let mut output = OutputChain::new(&dsp, RATE, CH);
        let mut own = [1.0f32; 3];
        let mut total = Counts::default();
        for step in 0..400 {
            change(step, &dsp, &mut own);
            dsp.channel(IDS[step % 3]).eq.set(bands((step * 5) % (eq::MAX_BANDS + 1), 3.0));
            let inputs: Vec<Vec<f32>> = (0..3).map(|i| signal(i, step * 256, 256)).collect();
            let ((), counts) = counted(|| {
                let mut mix = [0f32; 256 * CH];
                let mut block = [0f32; 256 * CH];
                for (i, chain) in chains.iter_mut().enumerate() {
                    block.copy_from_slice(&inputs[i]);
                    chain.process(&dsp, &mut block, os_gain(IDS[i], own[i], own[0]));
                    mix.iter_mut().zip(&block).for_each(|(m, x)| *m += x);
                }
                output.process(&dsp, &mut mix);
            });
            total += counts;
        }
        assert_eq!(total, Counts::default(), "the audio side allocated or freed");
    }

    /// The ear test is heard at its own level, whatever the channels' and the OS's volumes are.
    #[test]
    fn the_ear_test_replaces_the_mix_and_ignores_every_volume() {
        let tone = Tone { hz: 1000.0, db: -30.0, reference_db: -30.0 };
        let play = |own: f32, volume: f32| {
            let dsp = Dsp::default();
            dsp.channel(MAIN).set_volume(volume);
            dsp.set_probe(Some(tone));
            let mut main = ChannelChain::new(dsp.channel(MAIN), RATE, CH, own);
            let mut output = OutputChain::new(&dsp, RATE, CH);
            let mut mix = signal(0, 0, 4800);
            main.process(&dsp, &mut mix, own);
            output.process(&dsp, &mut mix);
            bits(&mix)
        };
        let reference = play(1.0, 1.0);
        assert!(reference.iter().any(|&b| f32::from_bits(b) != 0.0), "the tone plays");
        assert_eq!(play(0.5, 1.0), reference, "Main's OS volume does not scale it");
        assert_eq!(play(0.0, 0.0), reference, "not even when muted");
    }
}
