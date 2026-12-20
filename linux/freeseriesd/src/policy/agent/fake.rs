//! A host that answers from a captured scenario (`tests/fixtures/scenarios.json`, written by
//! node/scenarios.mjs) and records its calls exactly as that file's JS `makeHost` does, so a
//! transcript can be replayed against the Rust tools and compared byte for byte.

use super::host::*;
use super::js::{self, Js, W};

pub struct FakeHost {
    pub state: State,
    pub library: Vec<(String, Preset)>,
    pub mic: Mic,
    spectrum: String,
    mic_spectrum: String,
    autoeq: Vec<String>,
    comparison: Option<(String, String)>,
    fail: Vec<String>,
    spectra: u32,
    mic_spectra: u32,
    /// Every call but state(), as `JSON.stringify([name, ...args])`.
    pub calls: Vec<String>,
    /// Answer AutoEq calls `Pending` this many times first (as a download would), unlogged.
    pub pending_first: u32,
    pending_left: u32,
}

fn str_of(v: Option<&Js>) -> String {
    v.and_then(Js::as_str).unwrap_or_default().to_string()
}

fn opt_str(v: Option<&Js>) -> Option<String> {
    v.and_then(Js::as_str).map(str::to_string)
}

fn num(v: Option<&Js>) -> f64 {
    match v {
        Some(Js::Num(n)) => *n,
        _ => f64::NAN,
    }
}

fn opt_bool(v: Option<&Js>) -> Option<bool> {
    match v {
        Some(Js::Bool(b)) => Some(*b),
        _ => None,
    }
}

fn pairs(v: Option<&Js>) -> Vec<(String, String)> {
    match v {
        Some(Js::Obj(p)) => p
            .iter()
            .map(|(k, v)| (k.clone(), str_of(Some(v))))
            .collect(),
        _ => Vec::new(),
    }
}

fn list(v: Option<&Js>) -> Vec<String> {
    match v {
        Some(Js::Arr(items)) => items.iter().map(|i| str_of(Some(i))).collect(),
        _ => Vec::new(),
    }
}

pub fn preset_from(v: &Js) -> Preset {
    let bands = match v.get("bands") {
        Some(Js::Arr(b)) => b
            .iter()
            .map(|b| Band {
                kind: kind_from_ts(&str_of(b.get("kind"))).expect("kind"),
                fc: num(b.get("fc")),
                gain_db: num(b.get("gainDb")),
                q: num(b.get("q")),
            })
            .collect(),
        _ => Vec::new(),
    };
    Preset {
        preamp_db: num(v.get("preampDb")),
        bands,
    }
}

/// `JSON.stringify(preset)` of an api.ts Preset.
pub fn write_preset(w: &mut W, p: &Preset) {
    let mut o = w.obj();
    o.key("preampDb").num(p.preamp_db);
    let mut bands = o.key("bands").arr();
    for b in &p.bands {
        let mut x = bands.item().obj();
        x.key("kind").str(kind_ts(b.kind));
        x.key("fc").num(b.fc);
        x.key("gainDb").num(b.gain_db);
        x.key("q").num(b.q);
        x.end();
    }
    bands.end();
    o.end();
}

impl FakeHost {
    pub fn from_scenario(s: &Js) -> FakeHost {
        let st = s.get("state").expect("state");
        let channels = match st.get("channels") {
            Some(Js::Arr(cs)) => cs
                .iter()
                .map(|c| Channel {
                    key: str_of(c.get("key")),
                    label: str_of(c.get("label")),
                    preset_name: str_of(c.get("presetName")),
                    preset: preset_from(c.get("preset").expect("preset")),
                    volume: num(c.get("volume")),
                    muted: opt_bool(c.get("muted")).unwrap_or(false),
                })
                .collect(),
            _ => Vec::new(),
        };
        let output = st
            .get("output")
            .filter(|o| !matches!(o, Js::Null))
            .map(|o| Output {
                name: str_of(o.get("name")),
                correction: o
                    .get("correction")
                    .filter(|c| !matches!(c, Js::Null))
                    .map(|c| {
                        (
                            str_of(c.get("name")),
                            preset_from(c.get("preset").expect("preset")),
                        )
                    }),
                spatial: opt_bool(o.get("spatial")),
                presets: pairs(o.get("presets")),
                ear_test: o
                    .get("earTest")
                    .filter(|e| !matches!(e, Js::Null))
                    .map(|e| EarTest {
                        date: str_of(e.get("date")),
                        correction: opt_str(e.get("correction")),
                        points: match e.get("points") {
                            Some(Js::Arr(ps)) => ps
                                .iter()
                                .map(|p| EarPoint {
                                    hz: num(p.get("hz")),
                                    deviation_db: num(p.get("deviationDb")),
                                    limited: opt_bool(p.get("limited")).unwrap_or(false),
                                })
                                .collect(),
                            _ => Vec::new(),
                        },
                    }),
            });
        let device = st
            .get("device")
            .filter(|d| !matches!(d, Js::Null))
            .map(|d| Device {
                name: str_of(d.get("name")),
                spatial: opt_bool(d.get("spatial")),
            });
        let headset = st
            .get("headset")
            .filter(|h| !matches!(h, Js::Null))
            .map(|h| Headset {
                model: str_of(h.get("model")),
                settings: pairs(h.get("settings")),
            });
        let comparison = st
            .get("comparison")
            .filter(|c| !matches!(c, Js::Null))
            .map(|c| Comparison {
                channel: str_of(c.get("channel")),
                playing: num(c.get("playing")) as u8,
                revealed: opt_bool(c.get("revealed")).unwrap_or(false),
            });
        let state = State {
            running: opt_bool(st.get("running")).unwrap_or(false),
            bypass: opt_bool(st.get("bypass")).unwrap_or(false),
            channels,
            output,
            device,
            headset,
            presets: list(st.get("presets")),
            comparison,
        };
        let library = match s.get("library") {
            Some(Js::Obj(p)) => p.iter().map(|(k, v)| (k.clone(), preset_from(v))).collect(),
            _ => Vec::new(),
        };
        let m = s.get("mic").expect("mic");
        let mic = Mic {
            cable: opt_bool(m.get("cable")).unwrap_or(false),
            on: opt_bool(m.get("on")).unwrap_or(false),
            running: opt_bool(m.get("running")).unwrap_or(false),
            error: opt_str(m.get("error")),
            device: opt_str(m.get("device")),
            devices: list(m.get("devices")),
            strength: num(m.get("strength")),
            eq: preset_from(m.get("eq").expect("eq")),
        };
        let comparison = s
            .get("comparison")
            .filter(|c| !matches!(c, Js::Null))
            .map(|c| (str_of(c.get("one")), str_of(c.get("two"))));
        FakeHost {
            state,
            library,
            mic,
            spectrum: str_of(s.get("spectrum")),
            mic_spectrum: str_of(s.get("micSpectrum")),
            autoeq: list(s.get("autoeq")),
            comparison,
            fail: list(s.get("fail")),
            spectra: 0,
            mic_spectra: 0,
            calls: Vec::new(),
            pending_first: 0,
            pending_left: 0,
        }
    }

    fn log(&mut self, name: &str, f: impl FnOnce(&mut super::js::Arr)) {
        let mut w = W::default();
        let mut a = w.arr();
        a.item().str(name);
        f(&mut a);
        a.end();
        self.calls.push(w.s);
    }

    /// AutoEq answers come `n` asks late, like a download would.
    pub fn with_pending(mut self, n: u32) -> FakeHost {
        self.pending_first = n;
        self.pending_left = n;
        self
    }

    fn pending(&mut self) -> bool {
        if self.pending_left > 0 {
            self.pending_left -= 1;
            return true;
        }
        self.pending_left = self.pending_first; // the next call waits as long
        false
    }
}

/// node/scenarios.mjs `fakeSpectrum`.
fn fake_spectrum(
    mode: &str,
    n: u32,
    out: &mut [f64],
    channel: Option<(&str, bool)>,
) -> Result<bool, Failed> {
    match mode {
        "silent" => return Ok(false),
        "fail" => return Err("the engine is not running".into()),
        _ => {}
    }
    if n % 5 == 4 {
        return Ok(false);
    }
    let shift = match channel {
        Some((_, true)) => 2.0,
        Some((_, false)) => -3.0,
        None => 0.0,
    };
    let bands = out.len();
    let k = (n % 3) as f64;
    for (i, v) in out.iter_mut().enumerate() {
        let i_f = i as f64;
        *v = if i == bands - 1 {
            f64::NEG_INFINITY
        } else if mode == "voice" {
            if i == 10 || i == 11 {
                -20.0 - k
            } else {
                -80.0 + i_f * 0.25
            }
        } else {
            -20.0 - 0.37 * i_f - k * 1.5 + shift
        };
    }
    Ok(true)
}

impl AgentHost for FakeHost {
    fn state(&mut self) -> State {
        self.state.clone()
    }
    fn preset(&mut self, name: &str) -> Option<Preset> {
        self.log("preset", |a| {
            a.item().str(name);
        });
        self.library
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, p)| p.clone())
    }
    fn open_ear_test(&mut self) {
        self.log("openEarTest", |_| {});
    }
    fn start_comparison(&mut self, channel: &str, a: (&str, &Preset), b: (&str, &Preset)) {
        self.log("startComparison", |arr| {
            arr.item().str(channel);
            for (name, preset) in [a, b] {
                let mut o = arr.item().obj();
                o.key("name").str(name);
                write_preset(o.key("preset"), preset);
                o.end();
            }
        });
    }
    fn end_comparison(&mut self, keep: Option<u8>) -> Option<Ended> {
        self.log("endComparison", |a| match keep {
            Some(k) => {
                a.item().num(k as f64);
            }
            None => {
                a.item().null();
            }
        });
        self.comparison.as_ref().map(|(one, two)| Ended {
            one: one.clone(),
            two: two.clone(),
            kept: keep.map(|k| if k == 1 { one.clone() } else { two.clone() }),
        })
    }
    fn save_curve(&mut self, name: &str, preset: &Preset) {
        self.log("saveCurve", |a| {
            a.item().str(name);
            write_preset(a.item(), preset);
        });
    }
    fn set_device_preset(&mut self, channel: &str, name: Option<&str>) {
        self.log("setDevicePreset", |a| {
            a.item().str(channel);
            a.item().opt_str(name);
        });
    }
    fn set_sound(&mut self, channel: &str, name: &str, preset: &Preset) {
        self.log("setSound", |a| {
            a.item().str(channel);
            a.item().str(name);
            write_preset(a.item(), preset);
        });
    }
    fn use_preset(&mut self, channel: &str, name: &str) -> bool {
        self.log("usePreset", |a| {
            a.item().str(channel);
            a.item().str(name);
        });
        name == "Flat" || self.library.iter().any(|(n, _)| n == name)
    }
    fn save_preset(&mut self, channel: &str, name: &str) {
        self.log("savePreset", |a| {
            a.item().str(channel);
            a.item().str(name);
        });
    }
    fn spectrum(&mut self, out: &mut [f64], channel: Option<(&str, bool)>) -> Result<bool, Failed> {
        let bands = out.len();
        self.log("spectrum", |a| {
            a.item().num(bands as f64);
            match channel {
                Some((key, after_eq)) => {
                    let mut o = a.item().obj();
                    o.key("key").str(key);
                    o.key("afterEq").bool(after_eq);
                    o.end();
                }
                None => {
                    a.item().null();
                }
            }
        });
        let n = self.spectra;
        self.spectra += 1;
        fake_spectrum(&self.spectrum.clone(), n, out, channel)
    }
    fn search_headphones(&mut self, query: &str) -> Later<Result<Vec<String>, Failed>> {
        if self.pending() {
            return Later::Pending;
        }
        self.log("searchHeadphones", |a| {
            a.item().str(query);
        });
        if self.fail.iter().any(|f| f == "searchHeadphones") {
            return Later::Ready(Err("couldn't reach GitHub".into()));
        }
        let lower = query.to_lowercase();
        let words: Vec<&str> = lower
            .split(js::is_space)
            .filter(|w| !w.is_empty())
            .collect();
        Later::Ready(Ok(self
            .autoeq
            .iter()
            .filter(|n| words.iter().all(|w| n.to_lowercase().contains(w)))
            .take(20)
            .cloned()
            .collect()))
    }
    fn use_correction(&mut self, name: Option<&str>) -> Later<Result<bool, Failed>> {
        if self.pending() {
            return Later::Pending;
        }
        self.log("useCorrection", |a| {
            a.item().opt_str(name);
        });
        if self.fail.iter().any(|f| f == "useCorrection") {
            return Later::Ready(Err("couldn't reach GitHub".into()));
        }
        Later::Ready(Ok(match name {
            None => self.state.output.is_some(),
            Some(n) => self.autoeq.iter().any(|a| a == n),
        }))
    }
    fn mic(&mut self) -> Mic {
        self.log("mic", |_| {});
        self.mic.clone()
    }
    fn set_mic(&mut self, strength: Option<f64>, eq: Option<&Preset>) {
        self.log("setMic", |a| {
            let mut o = a.item().obj();
            if let Some(s) = strength {
                o.key("strength").num(s);
            }
            if let Some(p) = eq {
                write_preset(o.key("eq"), p);
            }
            o.end();
        });
    }
    fn mic_spectrum(&mut self, out: &mut [f64]) -> Result<bool, Failed> {
        let bands = out.len();
        self.log("micSpectrum", |a| {
            a.item().num(bands as f64);
        });
        let n = self.mic_spectra;
        self.mic_spectra += 1;
        fake_spectrum(&self.mic_spectrum.clone(), n, out, None)
    }
}
