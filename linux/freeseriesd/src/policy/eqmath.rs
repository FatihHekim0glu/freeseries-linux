//! app/src/eqmath.ts and app/src/eartest.ts, line for line.
//!
//! The expressions keep TypeScript's operand order, so IEEE arithmetic matches bit for bit;
//! what can differ is the last ulp of a transcendental (V8's fdlibm `pow`, `log10`, `cos`, `sin`,
//! `log` against the platform libm). The fixtures bound that at 1e-9 (NOTES.md has the measured
//! numbers). JavaScript's own number semantics that Rust does differently are in [`js`].
//!
//! Nothing here allocates except where the TypeScript returns a new array or string; the 200- and
//! 120-point sweeps are iterators, not vectors.

use std::borrow::Cow;
use std::f64::consts::PI;

use serde::{Deserialize, Serialize};

use freeseries::eq::{Band, Kind, Preset};

pub const F_MIN: f64 = 20.0;
pub const F_MAX: f64 = 20000.0;
pub const DB_RANGE: f64 = 18.0;
const SAMPLE_RATE: f64 = 48000.0;

#[path = "fdlibm.rs"]
mod fdlibm;

/// JavaScript number semantics where Rust's differ.
pub mod js {
    /// V8's Math.sin, Math.cos, Math.log, Math.log10 (fdlibm; see fdlibm.rs).
    pub use super::fdlibm::{cos, log, log10, sin};

    /// `Math.round`: halves go towards +Infinity (`f64::round` goes away from zero), -0 kept.
    pub fn round(x: f64) -> f64 {
        if !x.is_finite() || x == 0.0 {
            return x;
        }
        let f = x.floor();
        let r = if x - f >= 0.5 { f + 1.0 } else { f };
        if r == 0.0 && x < 0.0 { -0.0 } else { r }
    }

    /// `Math.max(a, b)`: NaN wins (`f64::max` drops it), +0 above -0.
    pub fn max(a: f64, b: f64) -> f64 {
        if a.is_nan() || b.is_nan() {
            f64::NAN
        } else if a == b {
            if a == 0.0 && (a.is_sign_positive() || b.is_sign_positive()) {
                0.0
            } else {
                a
            }
        } else if a > b {
            a
        } else {
            b
        }
    }

    /// `Math.min(a, b)`: NaN wins, -0 below +0.
    pub fn min(a: f64, b: f64) -> f64 {
        if a.is_nan() || b.is_nan() {
            f64::NAN
        } else if a == b {
            if a == 0.0 && (a.is_sign_negative() || b.is_sign_negative()) {
                -0.0
            } else {
                a
            }
        } else if a < b {
            a
        } else {
            b
        }
    }

    /// `x ** y` / `Math.pow`: V8's fdlibm pow, which already has JavaScript's special cases
    /// (`1 ** ±Infinity` and `(±1) ** NaN` are NaN). `** 2` in the TypeScript is written `x * x`
    /// at the call sites, which is what this pow returns for y = 2.
    pub fn pow(x: f64, y: f64) -> f64 {
        super::fdlibm::pow(x, y)
    }

    /// `Number.prototype.toString()` (ECMA-262 Number::toString, radix 10). Rust's shortest
    /// round-trip digits are the same digits except on exact ties (see `shortest`); the layout
    /// differs.
    pub fn to_string(x: f64) -> String {
        if x.is_nan() {
            return "NaN".into();
        }
        if x == 0.0 {
            return "0".into();
        }
        if x.is_infinite() {
            return if x > 0.0 {
                "Infinity".into()
            } else {
                "-Infinity".into()
            };
        }
        if x < 0.0 {
            return format!("-{}", to_string(-x));
        }
        let (digits, e) = shortest(x);
        let k = digits.len() as i32;
        let n = e + 1;
        if k <= n && n <= 21 {
            format!("{digits}{}", "0".repeat((n - k) as usize))
        } else if 0 < n && n <= 21 {
            format!("{}.{}", &digits[..n as usize], &digits[n as usize..])
        } else if -6 < n && n <= 0 {
            format!("0.{}{digits}", "0".repeat((-n) as usize))
        } else {
            let e = n - 1;
            let sign = if e < 0 { '-' } else { '+' };
            if k == 1 {
                format!("{digits}e{sign}{}", e.abs())
            } else {
                format!("{}.{}e{sign}{}", &digits[..1], &digits[1..], e.abs())
            }
        }
    }

    /// The shortest digits that read back as `x`, and the decimal exponent of the first one.
    /// Rust's `{:e}` gives the same digits as ECMA-262 except on an exact tie between two
    /// shortest candidates: Rust rounds the tie up, JavaScript takes the even one.
    fn shortest(x: f64) -> (String, i32) {
        let sci = format!("{x:e}"); // "d.ddde[-]E"
        let (mant, exp) = sci.split_once('e').expect("{:e} has an exponent");
        let mut digits: String = mant.chars().filter(|c| *c != '.').collect();
        let e: i32 = exp.parse().expect("integer exponent");
        let last = digits.as_bytes()[digits.len() - 1];
        if digits.len() > 1 && (last - b'0') % 2 == 1 {
            // Is x exactly halfway between these digits and the ones a unit below?
            let mut lower = digits.clone();
            lower.pop();
            lower.push((last - 1) as char);
            let mid = format!("{lower}5");
            let exact = format!("{x:.800e}");
            let (em, _) = exact.split_once('e').expect("{:e} has an exponent");
            let exact: String = em.chars().filter(|c| *c != '.').collect();
            let tie = exact.starts_with(&mid) && exact[mid.len()..].bytes().all(|b| b == b'0');
            let reads_back = format!("{}.{}e{e}", &lower[..1], &lower[1..])
                .parse::<f64>()
                .ok()
                == Some(x);
            if tie && reads_back {
                digits = lower;
            }
        }
        (digits, e)
    }

    /// `Number.prototype.toFixed(f)`, f ≤ 20: exact decimal value, ties to the larger magnitude
    /// (Rust's `{:.f}` ties to even), "-" only for x < 0 (so -0 is "0.0").
    pub fn to_fixed(x: f64, f: u32) -> String {
        assert!(f <= 20);
        if x.is_nan() {
            return "NaN".into();
        }
        if x.abs() >= 1e21 || x.is_infinite() {
            return to_string(x);
        }
        let neg = x < 0.0;
        // At or above 2^53 every double is an integer (and below 1e21 < 2^70 it fits a u128):
        // its digits then f zeros. x · 10^f itself can overflow a u128 there (5e20 with f = 20).
        let mut m = if x.abs() >= 9007199254740992.0 {
            format!("{}{}", x.abs() as u128, "0".repeat(f as usize))
        } else {
            scaled_round_half_up(x.abs(), f).to_string()
        };
        if f > 0 {
            let f = f as usize;
            if m.len() <= f {
                m = format!("{}{m}", "0".repeat(f + 1 - m.len()));
            }
            let at = m.len() - f;
            m.insert(at, '.');
        }
        if neg { format!("-{m}") } else { m }
    }

    /// round_half_up(x · 10^f) for 0 ≤ x < 2^53 (to_fixed handles larger integers itself),
    /// exactly, from the double's mantissa and exponent.
    fn scaled_round_half_up(x: f64, f: u32) -> u128 {
        if x == 0.0 {
            return 0;
        }
        let bits = x.to_bits();
        let exp = ((bits >> 52) & 0x7ff) as i32;
        let frac = bits & ((1u64 << 52) - 1);
        let (m, e) = if exp == 0 {
            (frac, -1074)
        } else {
            (frac | (1u64 << 52), exp - 1075)
        };
        let p = 10u128.pow(f); // ≤ 1e20 < 2^67
        let v = m as u128 * p; // < 2^53 · 2^67 = 2^120
        if e >= 0 {
            // x < 1e21 < 2^70, so v << e stays below 2^(70 + 67)... only when f is small; check.
            return v
                .checked_shl(e as u32)
                .filter(|r| r >> e == v)
                .expect("x < 1e21 and f ≤ 20 overflowed u128");
        }
        let k = (-e) as u32;
        if k >= 128 {
            // v < 2^120 < 2^(k-1): below one half.
            return 0;
        }
        let q = v >> k;
        let r = v & ((1u128 << k) - 1);
        let half = 1u128 << (k - 1);
        if r >= half { q + 1 } else { q }
    }
}

/// Gain in dB of one band at `freq`.
pub fn band_gain_db(band: &Band, freq: f64) -> f64 {
    let a = js::pow(10.0, band.gain_db / 40.0);
    let w0 = (2.0 * PI * band.fc) / SAMPLE_RATE;
    let cos = js::cos(w0);
    let alpha = js::sin(w0) / (2.0 * band.q);
    let (b0, b1, b2, a0, a1, a2);
    if band.kind == Kind::Peak {
        (b0, b1, b2, a0, a1, a2) = (
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        );
    } else {
        let s = 2.0 * a.sqrt() * alpha;
        let sign = if band.kind == Kind::LowShelf {
            1.0
        } else {
            -1.0
        }; // high shelf is the low shelf with cos terms flipped
        b0 = a * (a + 1.0 - sign * (a - 1.0) * cos + s);
        b1 = sign * 2.0 * a * (a - 1.0 - sign * (a + 1.0) * cos);
        b2 = a * (a + 1.0 - sign * (a - 1.0) * cos - s);
        a0 = a + 1.0 + sign * (a - 1.0) * cos + s;
        a1 = sign * -2.0 * (a - 1.0 + sign * (a + 1.0) * cos);
        a2 = a + 1.0 + sign * (a - 1.0) * cos - s;
    }
    // |H(e^jw)|^2 for a biquad, evaluated directly.
    let w = (2.0 * PI * freq) / SAMPLE_RATE;
    let (c1, c2) = (js::cos(w), js::cos(2.0 * w));
    let num = b0 * b0 + b1 * b1 + b2 * b2 + 2.0 * (b0 * b1 + b1 * b2) * c1 + 2.0 * b0 * b2 * c2;
    let den = a0 * a0 + a1 * a1 + a2 * a2 + 2.0 * (a0 * a1 + a1 * a2) * c1 + 2.0 * a0 * a2 * c2;
    10.0 * js::log10(num / den)
}

/// `preset.bands.reduce((sum, b) => sum + bandGainDb(b, freq), preamp)`.
fn sum_db(bands: &[Band], preamp_db: f64, freq: f64) -> f64 {
    bands
        .iter()
        .fold(preamp_db, |sum, b| sum + band_gain_db(b, freq))
}

pub fn total_gain_db(preset: &Preset, freq: f64) -> f64 {
    sum_db(&preset.bands, preset.preamp_db, freq)
}

/// Log-spaced frequencies across the audible range (`frequencies(count)`), without a Vec.
pub fn frequencies(count: usize) -> impl ExactSizeIterator<Item = f64> + Clone {
    (0..count).map(move |i| F_MIN * js::pow(F_MAX / F_MIN, i as f64 / (count as f64 - 1.0)))
}

/// `Math.min(hi, Math.max(lo, v))`
pub fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    js::min(hi, js::max(lo, v))
}

/// `.replace(/\.?0+$/, "")`
fn strip_zeros(s: &str) -> &str {
    let t = s.trim_end_matches('0');
    if t.len() == s.len() {
        return s;
    }
    t.strip_suffix('.').unwrap_or(t)
}

pub fn format_hz(hz: f64) -> String {
    if hz >= 1000.0 {
        let fixed = js::to_fixed(hz / 1000.0, if hz >= 10000.0 { 1 } else { 2 });
        format!("{} kHz", strip_zeros(&fixed))
    } else {
        format!("{} Hz", js::to_string(js::round(hz)))
    }
}

pub fn format_db(db: f64) -> String {
    let sign = if db > 0.0 {
        "+"
    } else if db < 0.0 {
        "\u{2212}"
    } else {
        ""
    };
    format!("{sign}{} dB", js::to_fixed(db.abs(), 1))
}

/// A headphone correction with a sound preset on top: all bands in series, preamps added.
/// No correction gives the sound preset itself (TS returns the same object).
pub fn combine<'a>(correction: Option<&Preset>, sound: &'a Preset) -> Cow<'a, Preset> {
    match correction {
        None => Cow::Borrowed(sound),
        Some(c) => Cow::Owned(Preset {
            preamp_db: js::round((c.preamp_db + sound.preamp_db) * 10.0) / 10.0,
            bands: c.bands.iter().chain(&sound.bands).copied().collect(),
        }),
    }
}

fn code(kind: Kind) -> &'static str {
    match kind {
        Kind::Peak => "PK",
        Kind::LowShelf => "LSC",
        Kind::HighShelf => "HSC",
    }
}

/// Equalizer APO / AutoEq `ParametricEQ.txt` text.
pub fn format_preset(preset: &Preset) -> String {
    let mut out = format!("Preamp: {} dB", js::to_fixed(preset.preamp_db, 1));
    for (i, b) in preset.bands.iter().enumerate() {
        out.push_str(&format!(
            "\nFilter {}: ON {} Fc {} Hz Gain {} dB Q {}",
            i + 1,
            code(b.kind),
            js::to_string(js::round(b.fc)),
            js::to_fixed(b.gain_db, 1),
            js::to_fixed(b.q, 2)
        ));
    }
    out.push('\n');
    out
}

/// The preamp the engine plays: with Loud, a negative preamp is left out (eq::Eq::set_loud).
pub fn played_preamp_db(preamp_db: f64, loud: bool) -> f64 {
    if loud {
        js::max(0.0, preamp_db)
    } else {
        preamp_db
    }
}

const K_SHELF: Band = Band {
    kind: Kind::HighShelf,
    fc: 1681.0,
    gain_db: 4.0,
    q: 0.71,
};

/// How loud a curve makes pink noise, in dB against no EQ, K-weighted (BS.1770).
pub fn loudness_db(preset: &Preset, loud: bool) -> f64 {
    let preamp = played_preamp_db(preset.preamp_db, loud);
    let mut weighted = 0.0;
    let mut total = 0.0;
    for hz in frequencies(200) {
        let f2 = hz * hz;
        let high_pass =
            (f2 * f2) / (js::pow(38.0 * 38.0 - f2, 2.0) + js::pow(hz * 38.0 * 2.0, 2.0));
        let w = high_pass * js::pow(10.0, band_gain_db(&K_SHELF, hz) / 10.0);
        weighted += w * js::pow(10.0, sum_db(&preset.bands, preamp, hz) / 10.0);
        total += w;
    }
    10.0 * js::log10(weighted / total)
}

/// dB to turn each of two presets by so they play equally loud: the louder one comes down.
pub fn level_match(a: &Preset, b: &Preset, loud: bool) -> [f64; 2] {
    let (la, lb) = (loudness_db(a, loud), loudness_db(b, loud));
    let quiet = js::min(la, lb);
    [quiet - la, quiet - lb]
}

// ---- eartest.ts ---------------------------------------------------------------------------------

pub const EAR_BANDS: [f64; 8] = [63.0, 125.0, 250.0, 500.0, 2000.0, 4000.0, 6300.0, 10000.0];
/// The reference's level, RMS dBFS.
pub const REFERENCE_DB: f64 = -50.0;
/// Mirrors probe::MAX_DB in the engine.
pub const CEILING_DB: f64 = -15.0;
const FLOOR_DB: f64 = -70.0;
const FIRST_STEP: f64 = 6.0;
const MIN_STEP: f64 = 1.5;
const MAX_ANSWERS: u32 = 12;

// ISO 226:2003 parameters at its 29 third-octave frequencies.
const F: [f64; 29] = [
    20.0, 25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0, 400.0,
    500.0, 630.0, 800.0, 1000.0, 1250.0, 1600.0, 2000.0, 2500.0, 3150.0, 4000.0, 5000.0, 6300.0,
    8000.0, 10000.0, 12500.0,
];
const AF: [f64; 29] = [
    0.532, 0.506, 0.48, 0.455, 0.432, 0.409, 0.387, 0.367, 0.349, 0.33, 0.315, 0.301, 0.288, 0.276,
    0.267, 0.259, 0.253, 0.25, 0.246, 0.244, 0.243, 0.243, 0.243, 0.242, 0.242, 0.245, 0.254,
    0.271, 0.301,
];
const LU: [f64; 29] = [
    -31.6, -27.2, -23.0, -19.1, -15.9, -13.0, -10.3, -8.1, -6.2, -4.5, -3.1, -2.0, -1.1, -0.4, 0.0,
    0.3, 0.5, 0.0, -2.7, -4.1, -1.0, 1.7, 2.5, 1.2, -2.1, -7.1, -11.2, -10.7, -3.1,
];
const TF: [f64; 29] = [
    78.5, 68.7, 59.5, 51.1, 44.0, 37.5, 31.5, 26.5, 22.1, 17.9, 14.4, 11.4, 8.6, 6.2, 4.4, 3.0,
    2.2, 2.4, 3.5, 1.7, -1.3, -4.2, -6.0, -5.4, -1.5, 6.0, 12.6, 13.9, 12.3,
];
const I_1K: usize = 17; // F.indexOf(1000)

/// dB SPL a typical ear needs at the i-th ISO frequency to hear `phon`.
fn iso(i: usize, phon: f64) -> f64 {
    let af = 4.47e-3 * (js::pow(10.0, 0.025 * phon) - 1.15)
        + js::pow(0.4 * js::pow(10.0, (TF[i] + LU[i]) / 10.0 - 9.0), AF[i]);
    (10.0 / AF[i]) * js::log10(af) - LU[i] + 94.0
}

fn at(i: usize) -> f64 {
    iso(i, 60.0) - iso(I_1K, 60.0)
}

/// How much more level than 1 kHz a typical ear needs at `hz` to hear it as loud, at 60 phon.
pub fn typical_db(hz: f64) -> f64 {
    if hz <= F[0] {
        return at(0);
    }
    if hz >= F[F.len() - 1] {
        return at(F.len() - 1);
    }
    let Some(i) = F.iter().position(|&f| f >= hz) else {
        return f64::NAN; // only NaN gets here; TS reads F[-1] and also ends in NaN
    };
    if F[i] == hz {
        return at(i);
    }
    let t = js::log(hz / F[i - 1]) / js::log(F[i] / F[i - 1]);
    at(i - 1) + t * (at(i) - at(i - 1))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EarAnswer {
    Louder,
    Quieter,
    Same,
}

pub use super::settings::EarPoint;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EarState {
    /// Index into EAR_BANDS; EAR_BANDS.len() when done.
    pub band: usize,
    /// The test band's level now, RMS dBFS.
    pub db: f64,
    pub step: f64,
    /// Last move: +1 up, -1 down, 0 none yet.
    pub last: i8,
    pub reversals: Vec<f64>,
    pub answers: u32,
    /// Times it wanted past the ceiling or the floor in a row.
    pub pinned: u32,
    pub points: Vec<EarPoint>,
}

impl EarState {
    pub fn done(&self) -> bool {
        self.band >= EAR_BANDS.len()
    }
}

fn start_band(band: usize, points: Vec<EarPoint>) -> EarState {
    EarState {
        band,
        db: if band < EAR_BANDS.len() {
            js::min(CEILING_DB, REFERENCE_DB + typical_db(EAR_BANDS[band]))
        } else {
            0.0
        },
        step: FIRST_STEP,
        last: 0,
        reversals: Vec::new(),
        answers: 0,
        pinned: 0,
        points,
    }
}

pub fn start_ear() -> EarState {
    start_band(0, Vec::new())
}

fn half_round(v: f64) -> f64 {
    js::round(v * 2.0) / 2.0
}

/// The next state after an answer about the second burst. A finished test is returned as it is
/// (the UI never answers then; TS would append a point with `hz: undefined` and NaN).
pub fn answer(s: &EarState, heard: EarAnswer) -> EarState {
    if s.done() {
        return s.clone();
    }
    let hz = EAR_BANDS[s.band];
    let finish = |db: f64, limited: bool| {
        let mut points = s.points.clone();
        points.push(EarPoint {
            hz,
            deviation_db: half_round(db - REFERENCE_DB - typical_db(hz)),
            limited,
        });
        start_band(s.band + 1, points)
    };
    if heard == EarAnswer::Same {
        return finish(s.db, false);
    }
    let dir: i8 = if heard == EarAnswer::Louder { -1 } else { 1 };
    let want = s.db + dir as f64 * s.step;
    let pinned = if want > CEILING_DB || want < FLOOR_DB {
        s.pinned + 1
    } else {
        0
    };
    if pinned >= 2 {
        return finish(s.db, true);
    }
    let reversed = s.last != 0 && dir != s.last;
    let mut reversals = s.reversals.clone();
    if reversed {
        reversals.push(s.db);
    }
    let step = if reversed {
        js::max(MIN_STEP, s.step / 2.0)
    } else {
        s.step
    };
    let answers = s.answers + 1;
    // Settled: it keeps flipping at the smallest step, or the person has had enough tries.
    if reversals.len() >= 4 || answers >= MAX_ANSWERS {
        let tail = &reversals[reversals.len().saturating_sub(2)..];
        let db = if tail.is_empty() {
            s.db
        } else {
            tail.iter().fold(0.0, |a, b| a + b) / tail.len() as f64
        };
        return finish(db, false);
    }
    EarState {
        db: js::min(CEILING_DB, js::max(FLOOR_DB, s.db + dir as f64 * step)),
        step,
        last: dir,
        reversals,
        answers,
        pinned,
        ..s.clone()
    }
}

/// A preset that evens out what the test found: a bell per band, at most 6 dB either way,
/// under 1 dB left alone, a preamp for the headroom.
pub fn ear_preset(points: &[EarPoint]) -> Preset {
    let bands: Vec<Band> = points
        .iter()
        .filter(|p| p.deviation_db.abs() >= 1.0)
        .map(|p| Band {
            kind: Kind::Peak,
            fc: p.hz,
            gain_db: js::max(-6.0, js::min(6.0, p.deviation_db)),
            q: 1.0,
        })
        .collect();
    let loudest = frequencies(120).fold(0.0, |m, hz| js::max(m, sum_db(&bands, 0.0, hz)));
    Preset {
        preamp_db: -js::round(loudest * 10.0) / 10.0,
        bands,
    }
}

#[cfg(test)]
mod tests {
    use super::js;

    #[test]
    fn js_number_edge_cases() {
        // Values JSON cannot carry into the fixtures; the answers are V8's.
        assert_eq!(js::to_fixed(-0.0, 1), "0.0");
        assert_eq!(js::to_fixed(-0.04, 1), "-0.0");
        assert_eq!(js::to_string(-0.0), "0");
        assert!(js::round(-0.4).is_sign_negative() && js::round(-0.4) == 0.0);
        assert_eq!(js::round(-2.5), -2.0);
        assert_eq!(js::round(2.5), 3.0);
        assert!(js::max(0.0, -0.0).is_sign_positive());
        assert!(js::min(0.0, -0.0).is_sign_negative());
        assert!(js::max(f64::NAN, 1.0).is_nan());
        assert!(
            js::pow(1.0, f64::INFINITY).is_nan()
                && js::pow(1.0, f64::NAN).is_nan()
                && js::pow(f64::NAN, 0.0) == 1.0
        );
        assert_eq!(js::to_string(f64::INFINITY), "Infinity");
        assert_eq!(js::to_fixed(f64::NEG_INFINITY, 2), "-Infinity");
        assert_eq!(js::to_fixed(0.125, 2), "0.13");
        assert_eq!(js::to_fixed(0.25, 1), "0.3");
        assert_eq!(js::to_fixed(-0.25, 1), "-0.3");
        // Large integers with many decimals once overflowed the u128 product (V8's answers).
        assert_eq!(
            js::to_fixed(5e20, 20),
            "500000000000000000000.00000000000000000000"
        );
        assert_eq!(
            js::to_fixed(-1e20, 20),
            "-100000000000000000000.00000000000000000000"
        );
        assert_eq!(
            js::to_fixed(9007199254740992.0, 20),
            "9007199254740992.00000000000000000000"
        );
    }
}
