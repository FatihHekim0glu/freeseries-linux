//! Signals and measurements for the sandbox tests (plan §17.3): float WAV files in and out of `pw-cat` and
//! `pw-record`, RMS and Goertzel levels in dBFS, peak, and the lag of an impulse. Pure functions, no
//! PipeWire. Used with `mod support;` (`tests/support/mod.rs`).
#![allow(dead_code)]

use std::f64::consts::PI;
use std::path::Path;

/// A decoded WAV: interleaved samples as f32, whatever the file held.
pub struct Wav {
    pub rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

impl Wav {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1)
    }

    /// One channel's samples.
    pub fn channel(&self, ch: usize) -> Vec<f32> {
        self.samples
            .iter()
            .skip(ch)
            .step_by(self.channels)
            .copied()
            .collect()
    }
}

/// Writes a 32-bit float WAV (format tag 3), the format `pw-cat` plays without conversion.
pub fn write_wav(path: &Path, rate: u32, channels: usize, samples: &[f32]) {
    let data_len = (samples.len() * 4) as u32;
    let mut out = Vec::with_capacity(44 + samples.len() * 4);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&(channels as u16).to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * channels as u32 * 4).to_le_bytes());
    out.extend_from_slice(&(channels as u16 * 4).to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    std::fs::write(path, out).unwrap();
}

/// Reads a WAV of 16, 24 or 32-bit integers or 32-bit floats. Tolerates a data size that is zero or too
/// large (a recorder that was killed): the rest of the file is the data.
pub fn read_wav(path: &Path) -> Wav {
    let b = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert!(
        b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WAVE",
        "{} is not a WAV",
        path.display()
    );
    let u16_at = |i: usize| u16::from_le_bytes([b[i], b[i + 1]]);
    let u32_at = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    let (mut at, mut fmt) = (12, None);
    while at + 8 <= b.len() {
        let id = &b[at..at + 4];
        let size = u32_at(at + 4) as usize;
        let body = at + 8;
        if id == b"fmt " {
            fmt = Some((
                u16_at(body),
                u16_at(body + 2) as usize,
                u32_at(body + 4),
                u16_at(body + 14) as usize,
            ));
        } else if id == b"data" {
            let (tag, channels, rate, bits) = fmt.expect("fmt before data");
            let end = if size == 0 || body + size > b.len() {
                b.len()
            } else {
                body + size
            };
            let raw = &b[body..end];
            #[allow(clippy::chunks_exact_to_as_chunks)]
            // test code: readability over the newest slice API
            let samples: Vec<f32> = match (tag, bits) {
                (3, 32) => raw
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect(),
                (1, 16) => raw
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                    .collect(),
                (1, 24) => raw
                    .chunks_exact(3)
                    .map(|c| (i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8) as f32 / 8_388_608.0)
                    .collect(),
                (1, 32) => raw
                    .chunks_exact(4)
                    .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32 / 2_147_483_648.0)
                    .collect(),
                other => panic!("unsupported WAV format {other:?}"),
            };
            return Wav {
                rate,
                channels,
                samples,
            };
        }
        at = body + size + (size & 1);
    }
    panic!("{} has no data chunk", path.display());
}

/// `seconds` of a sine, the same in `channels` channels, `db` dBFS peak.
pub fn sine(rate: u32, channels: usize, seconds: f32, hz: f64, peak_db: f64) -> Vec<f32> {
    let amp = 10f64.powf(peak_db / 20.0);
    let frames = (rate as f32 * seconds) as usize;
    (0..frames)
        .flat_map(|i| {
            std::iter::repeat_n(
                (amp * (2.0 * PI * hz * i as f64 / rate as f64).sin()) as f32,
                channels,
            )
        })
        .collect()
}

/// `seconds` of a constant: a step in the volume then shows as a step in the samples.
pub fn dc(channels: usize, frames: usize, level: f32) -> Vec<f32> {
    vec![level; frames * channels]
}

/// Silence with one impulse of `amp` at frame `at`.
pub fn impulse(channels: usize, frames: usize, at: usize, amp: f32) -> Vec<f32> {
    let mut v = vec![0.0; frames * channels];
    for ch in 0..channels {
        v[at * channels + ch] = amp;
    }
    v
}

pub fn db(linear: f64) -> f64 {
    20.0 * linear.max(1e-12).log10()
}

/// RMS in dBFS of `x`.
pub fn rms_db(x: &[f32]) -> f64 {
    if x.is_empty() {
        return -240.0;
    }
    let e = x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64;
    10.0 * e.max(1e-24).log10()
}

/// The level, in dBFS (peak amplitude), of the sine at `hz` in `x`: one Goertzel bin. For a pure sine this
/// is the sine's peak level; other frequencies and noise barely count.
pub fn goertzel_db(x: &[f32], rate: u32, hz: f64) -> f64 {
    let w = 2.0 * PI * hz / rate as f64;
    let (mut re, mut im) = (0.0f64, 0.0f64);
    for (i, s) in x.iter().enumerate() {
        re += *s as f64 * (w * i as f64).cos();
        im -= *s as f64 * (w * i as f64).sin();
    }
    db(2.0 * (re * re + im * im).sqrt() / x.len() as f64)
}

pub fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0, |m, s| m.max(s.abs()))
}

/// The middle of `x` with `margin` seconds cut from both ends: past the start-up of the player and the
/// recorder, clear of the end.
pub fn steady(x: &[f32], rate: u32, channels: usize, margin: f32) -> &[f32] {
    let m = (rate as f32 * margin) as usize * channels;
    if x.len() > 2 * m {
        &x[m..x.len() - m]
    } else {
        x
    }
}

/// The first frame whose absolute value reaches `threshold`.
pub fn first_over(x: &[f32], threshold: f32) -> Option<usize> {
    x.iter().position(|s| s.abs() >= threshold)
}

/// How many frames `b` is behind `a`, for signals that each hold one impulse.
pub fn impulse_lag(a: &[f32], b: &[f32]) -> Option<i64> {
    Some(first_over(b, 0.25)? as i64 - first_over(a, 0.25)? as i64)
}

/// The shift (in frames, within +-`window`) at which `b` best matches `a` by cross-correlation, so two
/// recordings of the same signal that started at different moments can be compared sample for sample.
pub fn best_shift(a: &[f32], b: &[f32], window: usize) -> i64 {
    let n = a.len().min(b.len()).saturating_sub(2 * window).min(20_000);
    let mid = window.min(a.len() / 4);
    let (mut best, mut best_score) = (0i64, f64::MIN);
    for shift in -(window as i64)..=(window as i64) {
        let mut score = 0.0f64;
        for i in 0..n {
            let (ia, ib) = (mid + i, (mid as i64 + i as i64 + shift) as usize);
            if ib < b.len() {
                score += a[ia] as f64 * b[ib] as f64;
            }
        }
        if score > best_score {
            best_score = score;
            best = shift;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_of_a_sine() {
        let x = sine(48_000, 1, 1.0, 1000.0, -20.0);
        assert!((goertzel_db(&x, 48_000, 1000.0) + 20.0).abs() < 0.01);
        assert!((rms_db(&x) + 23.01).abs() < 0.01);
        assert!(goertzel_db(&x, 48_000, 2000.0) < -80.0);
        assert!((db(peak(&x) as f64) + 20.0).abs() < 0.01);
    }

    #[test]
    fn wav_round_trip_and_impulse_lag() {
        let dir = std::env::temp_dir().join(format!("fs-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (impulse(2, 4800, 1000, 0.5), impulse(2, 4800, 1031, 0.5));
        write_wav(&dir.join("a.wav"), 48_000, 2, &a);
        let w = read_wav(&dir.join("a.wav"));
        assert_eq!((w.rate, w.channels, w.frames()), (48_000, 2, 4800));
        assert_eq!(w.samples, a);
        assert_eq!(
            impulse_lag(
                &w.channel(0),
                &b.iter().step_by(2).copied().collect::<Vec<_>>()
            ),
            Some(31)
        );
        let x = sine(48_000, 1, 0.5, 440.0, -6.0);
        let y: Vec<f32> = std::iter::repeat_n(0.0, 17)
            .chain(x.iter().copied())
            .collect();
        assert_eq!(best_shift(&x, &y, 64), 17);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
