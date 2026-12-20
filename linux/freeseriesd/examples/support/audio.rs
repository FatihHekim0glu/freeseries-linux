//! WAV I/O, RMS, Goertzel phase tracking and click-lag estimation.
use std::f64::consts::{PI, TAU};

pub struct Wav {
    pub rate: u32,
    pub channels: usize,
    /// Interleaved samples as f32.
    pub data: Vec<f32>,
}

impl Wav {
    pub fn channel(&self, c: usize) -> Vec<f32> {
        self.data
            .chunks_exact(self.channels)
            .map(|f| f[c])
            .collect()
    }
}

fn u16le(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}
fn u32le(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// Parses a RIFF/WAVE file: PCM 16/24/32-bit or IEEE float 32. A data size of 0 or 0xFFFFFFFF (a writer that was
/// killed before it patched the header) means "to the end of the file".
pub fn parse_wav(b: &[u8]) -> Result<Wav, String> {
    if b.len() < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let (mut i, mut fmt) = (12usize, None);
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let size = u32le(b, i + 4) as usize;
        let body = i + 8;
        if id == b"fmt " {
            let tag = u16le(b, body);
            let tag = if tag == 0xFFFE && size >= 26 {
                u16le(b, body + 24)
            } else {
                tag
            };
            fmt = Some((
                tag,
                u16le(b, body + 2) as usize,
                u32le(b, body + 4),
                u16le(b, body + 14) as usize,
            ));
        } else if id == b"data" {
            let (tag, ch, rate, bits) = fmt.ok_or("data before fmt")?;
            let end = if size == 0 || size == 0xFFFF_FFFF || body + size > b.len() {
                b.len()
            } else {
                body + size
            };
            let d = &b[body..end];
            let data: Vec<f32> = match (tag, bits) {
                (3, 32) => d
                    .chunks_exact(4)
                    .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                    .collect(),
                (1, 16) => d
                    .chunks_exact(2)
                    .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
                    .collect(),
                (1, 24) => d
                    .chunks_exact(3)
                    .map(|c| (i32::from_le_bytes([0, c[0], c[1], c[2]]) >> 8) as f32 / 8_388_608.0)
                    .collect(),
                (1, 32) => d
                    .chunks_exact(4)
                    .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]) as f32 / 2_147_483_648.0)
                    .collect(),
                _ => return Err(format!("unsupported WAV format tag {tag} / {bits} bit")),
            };
            let n = data.len() / ch * ch;
            return Ok(Wav {
                rate,
                channels: ch,
                data: data[..n].to_vec(),
            });
        }
        i = body + size + (size & 1);
    }
    Err("no data chunk".into())
}

/// Writes mono or interleaved f32 WAV.
pub fn wav_f32_bytes(rate: u32, channels: u16, data: &[f32]) -> Vec<u8> {
    let bytes = (data.len() * 4) as u32;
    let mut o = Vec::with_capacity(44 + data.len() * 4);
    o.extend_from_slice(b"RIFF");
    o.extend_from_slice(&(36 + bytes).to_le_bytes());
    o.extend_from_slice(b"WAVEfmt ");
    o.extend_from_slice(&16u32.to_le_bytes());
    o.extend_from_slice(&3u16.to_le_bytes());
    o.extend_from_slice(&channels.to_le_bytes());
    o.extend_from_slice(&rate.to_le_bytes());
    o.extend_from_slice(&(rate * channels as u32 * 4).to_le_bytes());
    o.extend_from_slice(&(channels * 4).to_le_bytes());
    o.extend_from_slice(&32u16.to_le_bytes());
    o.extend_from_slice(b"data");
    o.extend_from_slice(&bytes.to_le_bytes());
    for s in data {
        o.extend_from_slice(&s.to_le_bytes());
    }
    o
}

pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        0.0
    } else {
        (x.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / x.len() as f64).sqrt() as f32
    }
}

/// Deterministic 128-sample Hann-windowed noise burst: sharp autocorrelation peak, survives flat EQ unchanged.
pub fn click() -> Vec<f32> {
    let mut seed = 0x1234_5678u32;
    (0..128)
        .map(|n| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let w = 0.5 - 0.5 * (TAU * n as f64 / 127.0).cos();
            ((seed as f64 / u32::MAX as f64 - 0.5) * 1.6 * w) as f32
        })
        .collect()
}

/// Click train: `lead` samples of silence, then `n` clicks every `spacing` samples, then `tail` of silence.
/// Returns the signal and the sample index of each click start.
pub fn click_train(n: usize, spacing: usize, lead: usize, tail: usize) -> (Vec<f32>, Vec<usize>) {
    let c = click();
    let mut v = vec![0.0f32; lead + n * spacing + tail];
    let starts: Vec<usize> = (0..n).map(|k| lead + k * spacing).collect();
    for &s in &starts {
        v[s..s + c.len()].copy_from_slice(&c);
    }
    (v, starts)
}

/// Onsets of clicks in `x`: first sample over `thr` after at least `quiet` samples under it.
pub fn find_onsets(x: &[f32], thr: f32, quiet: usize) -> Vec<usize> {
    let (mut out, mut last_loud, mut armed) = (vec![], 0usize, true);
    for (i, v) in x.iter().enumerate() {
        if v.abs() > thr {
            if armed && (out.is_empty() || i - last_loud > quiet) {
                out.push(i);
            }
            armed = false;
            last_loud = i;
        } else if i - last_loud > quiet {
            armed = true;
        }
    }
    out
}

/// Lag in samples of `b` relative to `a` around one click: window of `a` starting at `onset - pre`, length `len`,
/// compared with `b` shifted by lags in `[-pre, max_lag]`. Parabolic interpolation gives sub-sample resolution.
/// Returns (lag, peak / second-best-peak-farther-than-8-samples).
pub fn click_lag(
    a: &[f32],
    b: &[f32],
    onset: usize,
    pre: usize,
    len: usize,
    max_lag: usize,
) -> Option<(f64, f64)> {
    let a0 = onset.checked_sub(pre)?;
    if a0 + len > a.len() {
        return None;
    }
    let w = &a[a0..a0 + len];
    let lags: Vec<i64> = (-(pre as i64)..=max_lag as i64).collect();
    let score = |lag: i64| -> f64 {
        let s = a0 as i64 + lag;
        if s < 0 || s as usize + len > b.len() {
            return f64::NEG_INFINITY;
        }
        w.iter()
            .zip(&b[s as usize..s as usize + len])
            .map(|(x, y)| *x as f64 * *y as f64)
            .sum()
    };
    let sc: Vec<f64> = lags.iter().map(|l| score(*l)).collect();
    let best = (0..sc.len()).max_by(|&i, &j| sc[i].total_cmp(&sc[j]))?;
    if !sc[best].is_finite() || sc[best] <= 0.0 {
        return None;
    }
    let second = sc
        .iter()
        .enumerate()
        .filter(|(i, _)| i.abs_diff(best) > 8 && sc[*i].is_finite())
        .map(|(_, s)| s.abs())
        .fold(1e-12, f64::max);
    let mut lag = lags[best] as f64;
    if best > 0 && best + 1 < sc.len() && sc[best - 1].is_finite() && sc[best + 1].is_finite() {
        let (l, c, r) = (sc[best - 1], sc[best], sc[best + 1]);
        let d = l - 2.0 * c + r;
        if d != 0.0 {
            lag += 0.5 * (l - r) / d;
        }
    }
    Some((lag, sc[best] / second))
}

/// Streaming 10 ms block analyser for a steady tone (the algorithm of the Windows soak.rs): RMS per block and
/// the Goertzel phase of the tone, with the phase counter continuous over blocks.
pub struct ToneBlocks {
    pub hz: f64,
    block: usize,
    w: f64,
    t: u64,
    n: usize,
    sum: f64,
    re: f64,
    im: f64,
    pub blocks: Vec<(f32, f32)>,
}

impl ToneBlocks {
    pub fn new(hz: f64, rate: u32) -> Self {
        Self {
            hz,
            block: rate as usize / 100,
            w: TAU * hz / rate as f64,
            t: 0,
            n: 0,
            sum: 0.0,
            re: 0.0,
            im: 0.0,
            blocks: vec![],
        }
    }
    pub fn push(&mut self, x: f32) {
        let x = x as f64;
        let a = self.w * (self.t % 1_000_000_000) as f64; // keeps the argument small over a 2 h run
        self.sum += x * x;
        self.re += x * a.cos();
        self.im -= x * a.sin();
        self.t += 1;
        self.n += 1;
        if self.n == self.block {
            self.blocks.push((
                (self.sum / self.block as f64).sqrt() as f32,
                self.im.atan2(self.re) as f32,
            ));
            self.n = 0;
            self.sum = 0.0;
            self.re = 0.0;
            self.im = 0.0;
        }
    }
}

pub struct ToneReport {
    pub steady: usize,
    pub nominal: f32,
    pub dropouts: Vec<usize>,
    pub jumps: Vec<usize>,
}

/// Same verdict rules as examples/soak.rs on Windows: skip the first `skip` blocks; a block below 80 % of the median
/// level is a dropout; a change of more than 0.5 rad in the per-block phase advance is a jump (samples cut or inserted).
/// Indices are relative to the steady part.
pub fn analyse_tone(blocks: &[(f32, f32)], skip: usize) -> ToneReport {
    let steady = &blocks[blocks.len().min(skip)..];
    let mut s: Vec<f32> = steady.iter().map(|b| b.0).collect();
    s.sort_by(f32::total_cmp);
    let nominal = s.get(s.len() / 2).copied().unwrap_or(0.0);
    let dropouts = steady
        .iter()
        .enumerate()
        .filter(|(_, b)| b.0 < nominal * 0.8)
        .map(|(i, _)| i)
        .collect();
    let wrap = |a: f64| (a + PI).rem_euclid(TAU) - PI;
    let jumps = steady
        .windows(3)
        .enumerate()
        .filter(|(_, w)| {
            wrap((w[2].1 as f64 - w[1].1 as f64) - (w[1].1 as f64 - w[0].1 as f64)).abs() > 0.5
        })
        .map(|(i, _)| i + 2)
        .collect();
    ToneReport {
        steady: steady.len(),
        nominal,
        dropouts,
        jumps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn click_lag_finds_known_delay() {
        let (x, starts) = click_train(5, 24000, 24000, 24000);
        let d = 240usize; // 5 ms
        let mut y = vec![0.0; x.len()];
        y[d..].copy_from_slice(&x[..x.len() - d]);
        let on = find_onsets(&x, 0.05, 2000);
        assert_eq!(on.len(), 5);
        for s in starts {
            let (lag, q) = click_lag(&x, &y, s, 64, 256, 4800).unwrap();
            assert!((lag - d as f64).abs() < 0.2, "{lag}");
            assert!(q > 3.0);
        }
    }
    #[test]
    fn tone_clean_then_glitched() {
        let (rate, hz) = (48000u32, 1130.0);
        let mk = |cut: Option<usize>| {
            let mut t = ToneBlocks::new(hz, rate);
            let mut n = 0usize;
            for i in 0..rate as usize * 5 {
                if Some(i) == cut {
                    n += 7;
                }
                t.push((0.05 * (TAU * hz / rate as f64 * n as f64).sin()) as f32);
                n += 1;
            }
            t.blocks
        };
        let r = analyse_tone(&mk(None), 100);
        assert!(r.dropouts.is_empty() && r.jumps.is_empty(), "{:?}", r.jumps);
        let r = analyse_tone(&mk(Some(150_000)), 100);
        assert!(!r.jumps.is_empty());
    }
    #[test]
    fn wav_roundtrip() {
        let d = vec![0.25f32, -0.5, 0.0, 1.0];
        let w = parse_wav(&wav_f32_bytes(48000, 2, &d)).unwrap();
        assert_eq!((w.rate, w.channels, w.data), (48000, 2, d));
    }
}
