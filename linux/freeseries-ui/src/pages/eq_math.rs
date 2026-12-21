//! Port of app/src/eqmath.ts (the drawn magnitude response of the engine's RBJ biquads) and of the small pieces of
//! policy.ts / views.tsx the EQ page needs (edited_name = withPreset's naming rule, emptiest_frequency, formatting).
//! `cargo test` checks it against the values in app/src/eqmath.check.ts.
use serde_json::{Value, json};

pub const F_MIN: f64 = 20.0;
pub const F_MAX: f64 = 20000.0;
pub const DB_RANGE: f64 = 18.0;
const SAMPLE_RATE: f64 = 48000.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Peak,
    LowShelf,
    HighShelf,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Peak => "peak",
            Kind::LowShelf => "lowShelf",
            Kind::HighShelf => "highShelf",
        }
    }
    pub fn parse(s: &str) -> Kind {
        match s {
            "lowShelf" => Kind::LowShelf,
            "highShelf" => Kind::HighShelf,
            _ => Kind::Peak,
        }
    }
    /// Order of the Type select: Low shelf, Peak, High shelf (views.tsx KINDS).
    pub fn index(self) -> i32 {
        match self {
            Kind::LowShelf => 0,
            Kind::Peak => 1,
            Kind::HighShelf => 2,
        }
    }
    pub fn from_index(i: i32) -> Kind {
        match i {
            0 => Kind::LowShelf,
            2 => Kind::HighShelf,
            _ => Kind::Peak,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Band {
    pub kind: Kind,
    pub fc: f64,
    pub gain_db: f64,
    pub q: f64,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Preset {
    pub preamp_db: f64,
    pub bands: Vec<Band>,
}

pub fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    v.max(lo).min(hi)
}
/// JavaScript's Math.round (halves go up).
pub fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

/// Coefficients of one band, computed once per edit; `gain_db` is the |H|^2 of eqmath.ts bandGainDb.
#[derive(Clone, Copy)]
pub struct Coef {
    b: [f64; 3],
    a: [f64; 3],
}
impl Coef {
    pub fn new(band: &Band) -> Coef {
        let a = 10f64.powf(band.gain_db / 40.0);
        let w0 = 2.0 * std::f64::consts::PI * band.fc / SAMPLE_RATE;
        let cos = w0.cos();
        let alpha = w0.sin() / (2.0 * band.q);
        let (b0, b1, b2, a0, a1, a2);
        if band.kind == Kind::Peak {
            (b0, b1, b2, a0, a1, a2) = (1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cos, 1.0 - alpha / a);
        } else {
            let s = 2.0 * a.sqrt() * alpha;
            let sign = if band.kind == Kind::LowShelf { 1.0 } else { -1.0 };
            b0 = a * (a + 1.0 - sign * (a - 1.0) * cos + s);
            b1 = sign * 2.0 * a * (a - 1.0 - sign * (a + 1.0) * cos);
            b2 = a * (a + 1.0 - sign * (a - 1.0) * cos - s);
            a0 = a + 1.0 + sign * (a - 1.0) * cos + s;
            a1 = sign * -2.0 * (a - 1.0 + sign * (a + 1.0) * cos);
            a2 = a + 1.0 + sign * (a - 1.0) * cos - s;
        }
        Coef { b: [b0, b1, b2], a: [a0, a1, a2] }
    }
    /// `c1`, `c2`: cos(w) and cos(2w) of the frequency (w = 2 pi f / 48000).
    pub fn gain_db(&self, c1: f64, c2: f64) -> f64 {
        let [b0, b1, b2] = self.b;
        let [a0, a1, a2] = self.a;
        let num = b0 * b0 + b1 * b1 + b2 * b2 + 2.0 * (b0 * b1 + b1 * b2) * c1 + 2.0 * b0 * b2 * c2;
        let den = a0 * a0 + a1 * a1 + a2 * a2 + 2.0 * (a0 * a1 + a1 * a2) * c1 + 2.0 * a0 * a2 * c2;
        10.0 * (num / den).log10()
    }
}

pub fn cos_pair(freq: f64) -> (f64, f64) {
    let w = 2.0 * std::f64::consts::PI * freq / SAMPLE_RATE;
    (w.cos(), (2.0 * w).cos())
}

pub fn band_gain_db(band: &Band, freq: f64) -> f64 {
    let (c1, c2) = cos_pair(freq);
    Coef::new(band).gain_db(c1, c2)
}

pub fn total_gain_db(preset: &Preset, freq: f64) -> f64 {
    preset.bands.iter().fold(preset.preamp_db, |s, b| s + band_gain_db(b, freq))
}

/// Log-spaced frequencies across the audible range.
pub fn frequencies(count: usize) -> Vec<f64> {
    (0..count).map(|i| F_MIN * (F_MAX / F_MIN).powf(i as f64 / (count - 1) as f64)).collect()
}

pub fn format_hz(hz: f64) -> String {
    if hz >= 1000.0 {
        let s = format!("{:.*}", if hz >= 10000.0 { 1 } else { 2 }, hz / 1000.0);
        // .replace(/\.?0+$/, "")
        let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
        format!("{s} kHz")
    } else {
        format!("{} Hz", js_round(hz) as i64)
    }
}

/// EqGraph writes a true minus sign (U+2212); the system font of the software renderer has no glyph for it, so a hyphen.
pub fn format_db(db: f64) -> String {
    format!("{}{:.1} dB", if db > 0.0 { "+" } else if db < 0.0 { "\u{2212}" } else { "" }, db.abs())
}

/// A headphone correction with a sound preset on top: all bands in series, preamps added.
pub fn combine(correction: Option<&Preset>, sound: &Preset) -> Preset {
    match correction {
        None => sound.clone(),
        Some(c) => Preset { preamp_db: js_round((c.preamp_db + sound.preamp_db) * 10.0) / 10.0, bands: c.bands.iter().chain(sound.bands.iter()).copied().collect() },
    }
}

/// policy.ts withPreset: "Flat" when there is nothing to it, the given name, else the old name marked "(edited)".
pub fn edited_name(was: &str, next: &Preset, name: Option<&str>) -> String {
    if next.bands.is_empty() && (next.preamp_db == 0.0 || next.preamp_db.is_nan()) {
        return "Flat".into();
    }
    match name {
        Some(n) => n.into(),
        None if was.ends_with(" (edited)") || was == "Flat" => was.into(),
        None => format!("{was} (edited)"),
    }
}

/// views.tsx emptiestFrequency: the middle (log scale) of the widest stretch with no band yet.
pub fn emptiest_frequency(bands: &[Band]) -> f64 {
    let mut marks = vec![F_MIN];
    let mut fcs: Vec<f64> = bands.iter().map(|b| b.fc).collect();
    fcs.sort_by(|a, b| a.total_cmp(b));
    marks.extend(fcs);
    marks.push(F_MAX);
    let (mut ratio, mut fc) = (0.0, 1000.0);
    for i in 1..marks.len() {
        let r = marks[i] / marks[i - 1];
        if r > ratio {
            ratio = r;
            fc = js_round((marks[i] * marks[i - 1]).sqrt());
        }
    }
    if bands.is_empty() { 1000.0 } else { fc }
}

/// A number as JavaScript would write it into JSON (1000 not 1000.0).
pub fn num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9e15 { json!(v as i64) } else { json!(v) }
}

pub fn band_json(b: &Band) -> Value {
    json!({"kind": b.kind.name(), "fc": num(b.fc), "gainDb": num(b.gain_db), "q": num(b.q)})
}
pub fn preset_json(p: &Preset) -> Value {
    json!({"preampDb": num(p.preamp_db), "bands": p.bands.iter().map(band_json).collect::<Vec<_>>()})
}
pub fn preset_of(v: Option<&Value>) -> Preset {
    let Some(v) = v else { return Preset::default() };
    Preset {
        preamp_db: v.get("preampDb").and_then(Value::as_f64).unwrap_or(0.0),
        bands: v
            .get("bands")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|b| Band {
                        kind: Kind::parse(b.get("kind").and_then(Value::as_str).unwrap_or("peak")),
                        fc: b.get("fc").and_then(Value::as_f64).unwrap_or(1000.0),
                        gain_db: b.get("gainDb").and_then(Value::as_f64).unwrap_or(0.0),
                        q: b.get("q").and_then(Value::as_f64).unwrap_or(1.41),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The graph's rounding of a dragged band: whole Hz, 0.1 dB, 0.01 Q.
pub fn round_band(b: Band) -> Band {
    Band { fc: js_round(b.fc), gain_db: js_round(b.gain_db * 10.0) / 10.0, q: js_round(b.q * 100.0) / 100.0, ..b }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn near(actual: f64, expected: f64, what: &str) {
        assert!((actual - expected).abs() < 0.1, "{what}: got {actual:.2}, expected {expected}");
    }
    fn b(kind: Kind, fc: f64, gain_db: f64, q: f64) -> Band {
        Band { kind, fc, gain_db, q }
    }
    // The checks of app/src/eqmath.check.ts, value for value.
    #[test]
    fn matches_eqmath_check_ts() {
        near(band_gain_db(&b(Kind::Peak, 1000.0, 6.0, 1.0), 1000.0), 6.0, "peak at its centre");
        near(band_gain_db(&b(Kind::Peak, 1000.0, 6.0, 1.0), 60.0), 0.0, "peak far below its centre");
        near(band_gain_db(&b(Kind::LowShelf, 200.0, -4.0, 1.0), 20.0), -4.0, "low shelf plateau");
        near(band_gain_db(&b(Kind::HighShelf, 4000.0, 5.0, 1.0), 18000.0), 5.0, "high shelf plateau");
        near(band_gain_db(&b(Kind::Peak, 1000.0, 6.0, 1.41), 500.0), 1.1, "skirt matches the hardware measurement");
        near(total_gain_db(&Preset { preamp_db: -3.0, bands: vec![b(Kind::Peak, 1000.0, 6.0, 1.0)] }, 1000.0), 3.0, "preamp adds in");
    }
    #[test]
    fn combine_adds_preamps_and_concatenates() {
        let c = Preset { preamp_db: -5.8, bands: vec![b(Kind::Peak, 4875.0, 6.6, 1.76)] };
        let s = Preset { preamp_db: -4.7, bands: vec![b(Kind::LowShelf, 110.0, -4.0, 0.71)] };
        let both = combine(Some(&c), &s);
        assert!(both.preamp_db == -10.5 && both.bands.len() == 2);
        assert_eq!(combine(None, &s), s);
    }
    #[test]
    fn formats_like_the_graph_readout() {
        assert_eq!(format_hz(31.0), "31 Hz");
        assert_eq!(format_hz(1000.0), "1 kHz");
        assert_eq!(format_hz(2500.0), "2.5 kHz");
        assert_eq!(format_hz(16000.0), "16 kHz");
        assert_eq!(format_hz(12500.0), "12.5 kHz");
        assert_eq!(format_db(2.2), "+2.2 dB");
        assert_eq!(format_db(-0.3), "\u{2212}0.3 dB");
        assert_eq!(format_db(0.0), "0.0 dB");
    }
    #[test]
    fn naming_and_emptiest() {
        let flat = Preset::default();
        let one = Preset { preamp_db: 0.0, bands: vec![b(Kind::Peak, 1000.0, 1.0, 1.0)] };
        assert_eq!(edited_name("PSense Game", &flat, None), "Flat");
        assert_eq!(edited_name("PSense Game", &one, None), "PSense Game (edited)");
        assert_eq!(edited_name("PSense Game (edited)", &one, None), "PSense Game (edited)");
        assert_eq!(edited_name("Flat", &one, None), "Flat");
        assert_eq!(edited_name("Flat", &one, Some("Mine")), "Mine");
        assert_eq!(emptiest_frequency(&[]), 1000.0);
        assert_eq!(emptiest_frequency(&[b(Kind::Peak, 1000.0, 0.0, 1.0)]), 141.0); // 20..1000 is the wider stretch (ratio 50 vs 20)
    }
    #[test]
    fn json_numbers_are_integers_when_whole() {
        assert_eq!(band_json(&b(Kind::Peak, 1000.0, 2.5, 1.41)).to_string(), r#"{"kind":"peak","fc":1000,"gainDb":2.5,"q":1.41}"#);
        let p = preset_of(Some(&json!({"preampDb": -4.5, "bands": [{"kind": "lowShelf", "fc": 110, "gainDb": -4, "q": 0.71}]})));
        assert_eq!(p.bands[0].kind, Kind::LowShelf);
        assert_eq!(preset_json(&p).to_string(), r#"{"preampDb":-4.5,"bands":[{"kind":"lowShelf","fc":110,"gainDb":-4,"q":0.71}]}"#);
    }
}
