//! `app/src/agent.ts` in Rust: the JSON-RPC/MCP dispatcher (`createAgent`) and every tool
//! (`call`), for Stage 2, where the daemon answers agents with no UI running (WP25).
//!
//! Byte-identical output to the TS for the same host state, checked against transcripts captured
//! by running the original agent.ts under Node (tests/transcripts.rs). The TS evaluates
//! arguments in a particular order (which error wins, which host call happens first); the code
//! below keeps that order, and the comments say where it matters.
//!
//! Non-blocking: `listen`/`listen_mic` average for 1 to 10 s, sampling every 100 ms from the
//! endpoint's timer instead of awaiting `setTimeout`; AutoEq answers that are not ready park the
//! request until `Endpoint::poke`.

use super::host::{self, AgentHost, Band, Channel, Kind, Later, Preset, State};
use super::js::{self, Js, Obj, W};
use crate::mcp::{Handler, Reply, Step, Ticket};
use crate::policy::eqmath::{self, DB_RANGE, F_MAX, F_MIN};
use crate::policy::fdlibm;

pub const VERSIONS: [&str; 3] = crate::mcp::PROTOCOL_VERSIONS; // keep in step with agent.rs
const MAX_BANDS: usize = 20;
const LISTEN_BANDS: usize = 30; // about third-octave
const PEAK_POINTS: usize = 120;
const SAMPLE_EVERY_MS: u64 = 100;

/// `JSON.stringify(TOOLS)` and `JSON.stringify(INSTRUCTIONS)`, exported from agent.ts (WP19's
/// exporter writes them; WP25 keeps them in `policy/agent/`). Rodata, never parsed at run time.
pub use super::instructions::{INSTRUCTIONS_JSON, TOOLS_JSON};
pub const TOOL_NAMES: [&str; 16] = [
    "get_state",
    "listen",
    "set_eq",
    "preview_eq",
    "get_preset",
    "use_preset",
    "ear_test",
    "compare_presets",
    "end_comparison",
    "set_device_preset",
    "save_preset",
    "search_headphones",
    "use_headphone_correction",
    "get_mic",
    "listen_mic",
    "set_mic",
];

/// Strings agent.ts builds in code (not in TOOLS): the Linux values of platform.ts's copy table
/// (`agentSpatialOn`, `agentNoMic`, `agentNoMicSet`).
mod copy {
    pub const SPATIAL_ON: &str = "on (a PipeWire spatial sound filter)";
    pub const NO_CABLE: &str = "not set up yet: the virtual microphone has not been created. The Mic page has a button that creates it.";
    pub const NO_CABLE_SET: &str = "the virtual microphone is not set up yet, there is no mic path to set. The Mic page creates it";
}

/// A tool's verdict before it is wrapped in a `tools/call` result.
enum Out {
    /// `JSON.stringify(value)` of the tool's answer.
    Value(String),
    /// A ToolError: the agent can fix its arguments, so it reads why.
    Tool(String),
    /// Anything else: `freeseries failed: …`.
    Failed(String),
    /// Ask again later (AutoEq is downloading); no side effect happened.
    Pending,
    /// A measurement started; the job is kept under the request's ticket.
    Measuring(Box<Measure>),
}

type R<T> = Result<T, Out>;

fn tool_error(message: impl Into<String>) -> Out {
    Out::Tool(message.into())
}

struct One {
    key: String,
    label: String,
    after_eq: bool,
}

/// agent.ts `average()` in flight.
struct Measure {
    mic: bool,
    one: Option<One>,
    seconds: f64,
    /// `Date.now() + seconds * 1000` at the start, in ms.
    until: f64,
    next: u64,
    power: [f64; LISTEN_BANDS],
    frames: u32,
}

enum Job {
    Measure {
        id: String,
        measure: Box<Measure>,
    },
    Again {
        id: String,
        name: &'static str,
        args: Js,
    },
}

/// The Stage 2 handler: one per daemon, alive while agent access is on.
pub struct Agent<H: AgentHost> {
    pub host: H,
    version: String,
    jobs: Vec<(Ticket, Job)>,
}

impl<H: AgentHost> Agent<H> {
    pub fn new(host: H, version: &str) -> Agent<H> {
        Agent {
            host,
            version: version.to_string(),
            jobs: Vec::new(),
        }
    }

    /// Requests still being worked on (for tests and budgets).
    pub fn pending(&self) -> usize {
        self.jobs.len()
    }

    fn envelope(id: &str, f: impl FnOnce(&mut W)) -> String {
        let mut w = W::with_capacity(256);
        w.raw("{\"jsonrpc\":\"2.0\",\"id\":").raw(id).raw(",");
        f(&mut w);
        w.raw("}");
        w.s
    }

    fn error(id: &str, code: i32, message: &str) -> String {
        Self::envelope(id, |w| {
            w.raw("\"error\":{\"code\":")
                .raw(&code.to_string())
                .raw(",\"message\":")
                .str(message)
                .raw("}");
        })
    }

    fn result(id: &str, value: &str) -> String {
        Self::envelope(id, |w| {
            w.raw("\"result\":").raw(value);
        })
    }

    fn tool_result(id: &str, text: &str, is_error: bool) -> String {
        Self::envelope(id, |w| {
            w.raw("\"result\":{\"content\":[{\"type\":\"text\",\"text\":")
                .str(text)
                .raw("}],\"isError\":")
                .bool(is_error)
                .raw("}");
        })
    }

    /// The tools/call answer for a finished `Out`; None: not finished.
    fn finish(id: &str, out: Out) -> Option<String> {
        match out {
            Out::Value(text) => Some(Self::tool_result(id, &text, false)),
            Out::Tool(message) => Some(Self::tool_result(id, &message, true)),
            Out::Failed(message) => Some(Self::tool_result(
                id,
                &format!("freeseries failed: {message}"),
                true,
            )),
            Out::Pending | Out::Measuring(_) => None,
        }
    }

    /// `createAgent(host, version)(message)`, plus the ticket to park a slow tool under.
    pub fn answer(&mut self, ticket: Ticket, message: &str, now: u64) -> Step {
        let Ok(request) = js::parse(message) else {
            return Step::Done(Reply::Json(
                r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}"#
                    .into(),
            ));
        };
        let method = match (&request, request.get("method")) {
            (Js::Obj(_), Some(Js::Str(method))) => method.as_str(),
            _ => return Step::Done(Reply::Json(r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request"}}"#.into())),
        };
        let id = match request.get("id") {
            None | Some(Js::Null) => return Step::Done(Reply::Accepted),
            Some(id) => {
                let mut w = W::default();
                w.value(id);
                w.s
            }
        };
        let params = request.get("params");
        let param = |key: &str| params.and_then(|p| p.get(key));
        let json = match method {
            "initialize" => {
                let asked = param("protocolVersion")
                    .and_then(Js::as_str)
                    .filter(|v| VERSIONS.contains(v))
                    .unwrap_or(VERSIONS[0]);
                let mut w = W::with_capacity(INSTRUCTIONS_JSON.len() + 200);
                w.raw("{\"protocolVersion\":").str(asked).raw(",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"freeseries\",\"title\":\"FreeSeries\",\"version\":");
                w.str(&self.version)
                    .raw("},\"instructions\":")
                    .raw(INSTRUCTIONS_JSON)
                    .raw("}");
                Self::result(&id, &w.s)
            }
            "ping" => Self::result(&id, "{}"),
            "tools/list" => {
                let mut w = W::with_capacity(TOOLS_JSON.len() + 64);
                w.raw("{\"tools\":").raw(TOOLS_JSON).raw("}");
                Self::result(&id, &w.s)
            }
            "tools/call" => {
                let name = param("name");
                let Some(name) = name
                    .and_then(Js::as_str)
                    .and_then(|n| TOOL_NAMES.iter().find(|t| **t == n))
                else {
                    return Step::Done(Reply::Json(Self::error(
                        &id,
                        -32602,
                        &format!("Unknown tool: {}", js::to_string(name)),
                    )));
                };
                // `request.params?.arguments ?? {}`
                let args = match param("arguments") {
                    None | Some(Js::Null) => Js::Obj(Vec::new()),
                    Some(args) => args.clone(),
                };
                return self.start(ticket, id, name, args, now);
            }
            other => Self::error(&id, -32601, &format!("Method not found: {other}")),
        };
        Step::Done(Reply::Json(json))
    }

    fn start(
        &mut self,
        ticket: Ticket,
        id: String,
        name: &'static str,
        args: Js,
        now: u64,
    ) -> Step {
        match call(&mut self.host, name, &args, now) {
            Out::Pending => {
                self.jobs.push((ticket, Job::Again { id, name, args }));
                Step::Wait(None)
            }
            Out::Measuring(measure) => {
                let wake = measure.next;
                self.jobs.push((ticket, Job::Measure { id, measure }));
                Step::Wait(Some(wake))
            }
            out => Step::Done(Reply::Json(Self::finish(&id, out).expect("finished"))),
        }
    }
}

impl<H: AgentHost> Handler for Agent<H> {
    fn handle(&mut self, ticket: Ticket, message: String, now: u64) -> Step {
        self.answer(ticket, &message, now)
    }

    fn resume(&mut self, ticket: Ticket, now: u64) -> Step {
        let Some(at) = self.jobs.iter().position(|(t, _)| *t == ticket) else {
            return Step::Wait(None);
        };
        let (_, job) = self.jobs.swap_remove(at);
        match job {
            Job::Again { id, name, args } => self.start(ticket, id, name, args, now),
            Job::Measure { id, mut measure } => match measure.tick(&mut self.host, now) {
                None => {
                    let wake = measure.next;
                    self.jobs.push((ticket, Job::Measure { id, measure }));
                    Step::Wait(Some(wake))
                }
                Some(out) => Step::Done(Reply::Json(Self::finish(&id, out).expect("finished"))),
            },
        }
    }

    fn cancel(&mut self, ticket: Ticket) {
        self.jobs.retain(|(t, _)| *t != ticket);
    }
}

// ---- the tools ----

fn peak_db(preset: &Preset) -> f64 {
    js_max((0..PEAK_POINTS).map(|i| eqmath::total_gain_db(preset, frequency(i, PEAK_POINTS))))
}

/// `tidy(round(v))`.
fn tr(v: f64) -> f64 {
    js::tidy(js::round_step(v))
}

/// `combine(correction, sound)`.
fn combine(correction: Option<&Preset>, sound: &Preset) -> Preset {
    match correction {
        None => sound.clone(),
        Some(c) => Preset {
            preamp_db: js::math_round((c.preamp_db + sound.preamp_db) * 10.0) / 10.0,
            bands: c.bands.iter().chain(&sound.bands).cloned().collect(),
        },
    }
}

/// `...describe(preset)` spread into an object being written.
fn describe(o: &mut Obj, preset: &Preset) {
    o.key("preamp_db").num(preset.preamp_db);
    let mut bands = o.key("bands").arr();
    for b in &preset.bands {
        let mut band = bands.item().obj();
        band.key("type").str(host::kind_agent(b.kind));
        band.key("fc").num(b.fc);
        band.key("gain_db").num(b.gain_db);
        band.key("q").num(b.q);
        band.end();
    }
    bands.end();
}

fn describe_obj(w: &mut W, preset: &Preset) {
    let mut o = w.obj();
    describe(&mut o, preset);
    o.end();
}

/// `curve(preset)`: dB at the listen frequencies, preamp included.
fn curve(w: &mut W, preset: &Preset) {
    let mut a = w.arr();
    for i in 0..LISTEN_BANDS {
        let hz = frequency(i, LISTEN_BANDS);
        let mut p = a.item().obj();
        p.key("hz").num(js::math_round(hz));
        p.key("db").num(tr(eqmath::total_gain_db(preset, hz)));
        p.end();
    }
    a.end();
}

fn spatial(on: Option<bool>) -> &'static str {
    match on {
        None => "unknown",
        Some(true) => copy::SPATIAL_ON,
        Some(false) => "off",
    }
}

/// `channel()`: by key or label, case-insensitive.
fn channel<'s>(state: &'s State, args: &Js) -> R<&'s Channel> {
    let raw = args.get("channel");
    let wanted = match raw {
        None | Some(Js::Null) => String::new(),
        Some(v) => js::to_string(Some(v)),
    }
    .to_lowercase();
    if let Some(found) = state
        .channels
        .iter()
        .find(|c| c.key == wanted || c.label.to_lowercase() == wanted)
    {
        return Ok(found);
    }
    let list: Vec<String> = state
        .channels
        .iter()
        .map(|c| format!("{} ({})", c.key, c.label))
        .collect();
    Err(tool_error(format!(
        "no channel \"{}\". There {}: {}",
        js::to_string(raw),
        if state.channels.len() == 1 {
            "is"
        } else {
            "are"
        },
        list.join(", ")
    )))
}

/// `text(key)`: a non-empty string, trimmed, at most 80 UTF-16 units.
fn text(args: &Js, key: &str) -> R<String> {
    match args.get(key) {
        Some(Js::Str(value)) if !js::trim(value).is_empty() => {
            Ok(js::slice_utf16(js::trim(value), 80).to_string())
        }
        _ => Err(tool_error(format!("{key} must be a non-empty string"))),
    }
}

fn seconds(args: &Js) -> f64 {
    js::clamp(
        args.get("seconds").and_then(Js::finite).unwrap_or(4.0),
        1.0,
        10.0,
    )
}

fn no_preset(state: &State, name: &str) -> Out {
    tool_error(format!(
        "no preset \"{name}\". There are: Flat, {}",
        state.presets.join(", ")
    ))
}

/// `toPreset(args)`: checked, clamped, with a preamp that keeps the loudest point at 0 dB.
pub fn to_preset(args: &Js) -> Result<Preset, String> {
    let Some(Js::Arr(raw_bands)) = args.get("bands") else {
        return Err("bands must be an array".into());
    };
    if raw_bands.len() > MAX_BANDS {
        return Err(format!(
            "at most {MAX_BANDS} bands, got {}",
            raw_bands.len()
        ));
    }
    let mut bands = Vec::with_capacity(raw_bands.len());
    for (i, raw) in raw_bands.iter().enumerate() {
        let Some(kind) = host::kind_from_agent(&js::to_string(raw.get("type"))) else {
            return Err(format!(
                "band {}: type must be one of peak, low_shelf, high_shelf",
                i + 1
            ));
        };
        let number = |key: &str, fallback: Option<f64>| -> Result<f64, String> {
            let value = match raw.get(key) {
                None | Some(Js::Null) => fallback.map(Js::Num),
                Some(v) => Some(v.clone()),
            };
            value
                .as_ref()
                .and_then(Js::finite)
                .ok_or_else(|| format!("band {}: {key} must be a number", i + 1))
        };
        let fc = js::math_round(js::clamp(number("fc", None)?, F_MIN, F_MAX));
        let gain_db = js::tidy(js::clamp(number("gain_db", None)?, -DB_RANGE, DB_RANGE));
        let q = js::tidy(js::clamp(
            number("q", Some(if kind == Kind::Peak { 1.41 } else { 0.71 }))?,
            0.1,
            10.0,
        ));
        bands.push(Band {
            kind,
            fc,
            gain_db,
            q,
        });
    }
    let preamp = match args.get("preamp_db") {
        None => None,
        Some(v) => Some(v.finite().ok_or("preamp_db must be a number")?),
    };
    let preamp_db = match preamp {
        None => -js_max(
            [
                0.0,
                peak_db(&Preset {
                    preamp_db: 0.0,
                    bands: bands.clone(),
                }),
            ]
            .into_iter(),
        ),
        Some(p) => js::clamp(p, -DB_RANGE, DB_RANGE),
    };
    Ok(Preset {
        preamp_db: tr(preamp_db),
        bands,
    })
}

fn preset_arg(args: &Js) -> R<Preset> {
    to_preset(args).map_err(Out::Tool)
}

fn call(host: &mut dyn AgentHost, name: &str, args: &Js, now: u64) -> Out {
    match run(host, name, args, now) {
        Ok(out) | Err(out) => out,
    }
}

fn value(f: impl FnOnce(&mut W)) -> R<Out> {
    let mut w = W::with_capacity(512);
    f(&mut w);
    Ok(Out::Value(w.s))
}

fn run(host: &mut dyn AgentHost, name: &str, args: &Js, now: u64) -> R<Out> {
    let state = host.state();
    let correction = state
        .output
        .as_ref()
        .and_then(|o| o.correction.as_ref())
        .map(|(_, p)| p);
    // What reaches the output is the correction with the sound on top, so that is what may clip.
    let headroom = |sound: &Preset| tr(peak_db(&combine(correction, sound)));

    match name {
        "preview_eq" => {
            let preset = preset_arg(args)?;
            if args.get("channel").is_some() {
                channel(&state, args)?; // a wrong name is an error, not a silent "no correction"
            }
            let loudest = if args.get("channel").is_none() {
                tr(peak_db(&preset))
            } else {
                headroom(&preset)
            };
            value(|w| {
                let mut o = w.obj();
                describe(&mut o, &preset);
                o.key("loudest_point_db").num(loudest);
                curve(o.key("curve"), &preset);
                o.key("note").str("Nothing was applied.");
                o.end();
            })
        }
        "get_preset" => {
            let wanted = text(args, "name")?;
            let preset = if wanted == "Flat" {
                Some(Preset::default())
            } else {
                host.preset(&wanted)
            };
            let Some(preset) = preset else {
                return Err(no_preset(&state, &wanted));
            };
            value(|w| {
                let mut o = w.obj();
                o.key("name").str(&wanted);
                describe(&mut o, &preset);
                o.key("loudest_point_db").num(tr(peak_db(&preset)));
                curve(o.key("curve"), &preset);
                o.end();
            })
        }
        "get_state" => value(|w| {
            let mut o = w.obj();
            o.key("audio").str(match (state.running, state.bypass) {
                (true, true) => "running, but the user has the EQ bypassed",
                (true, false) => "running",
                _ => "stopped: changes are saved but nobody hears them",
            });
            let mut channels = o.key("channels").arr();
            for c in &state.channels {
                let mut ch = channels.item().obj();
                ch.key("key").str(&c.key);
                ch.key("label").str(&c.label);
                ch.key("sound").str(&c.preset_name);
                describe(&mut ch, &c.preset);
                ch.key("loudest_point_db").num(headroom(&c.preset));
                if c.muted || c.volume <= 0.0 {
                    ch.key("volume_db").str("muted");
                } else {
                    ch.key("volume_db").num(tr(40.0 * fdlibm::log10(c.volume)));
                }
                ch.end();
            }
            channels.end();
            match &state.output {
                Some(out) => {
                    let mut x = o.key("output").obj();
                    x.key("device").str(&out.name);
                    x.key("headphone_correction")
                        .opt_str(out.correction.as_ref().map(|(n, _)| n.as_str()));
                    x.key("spatial_sound").str(spatial(out.spatial));
                    x.key("presets")
                        .record(out.presets.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                    x.end();
                }
                None => {
                    o.key("output").null();
                }
            }
            match &state.device {
                Some(d) => {
                    let mut x = o.key("freeseries_device").obj();
                    x.key("device").str(&d.name);
                    x.key("spatial_sound").str(spatial(d.spatial));
                    x.end();
                }
                None => {
                    o.key("freeseries_device").null();
                }
            }
            match &state.headset {
                Some(h) => {
                    let mut x = o.key("headset").obj();
                    x.key("model").str(&h.model);
                    x.key("set_by_freeseries")
                        .record(h.settings.iter().map(|(k, v)| (k.as_str(), v.as_str())));
                    x.key("own_eq").str("unknown: FreeSeries can't read the headset's onboard EQ. Ask the person whether it is flat; with a correction on top it should be.");
                    x.end();
                }
                None => {
                    o.key("headset").null();
                }
            }
            let mut presets = o.key("presets").arr();
            presets.item().str("Flat");
            for p in &state.presets {
                presets.item().str(p);
            }
            presets.end();
            match &state.comparison {
                Some(c) => {
                    let mut x = o.key("comparison").obj();
                    x.key("channel").str(&c.channel);
                    x.key("playing").num(c.playing as f64);
                    x.key("revealed").bool(c.revealed);
                    x.key("note")
                        .str("Blind: which preset is which is told when it ends.");
                    x.end();
                }
                None => {
                    o.key("comparison").null();
                }
            }
            o.end();
        }),
        "listen" => {
            if !state.running {
                return Err(tool_error("audio is stopped, there is nothing to measure"));
            }
            let stage = args.get("stage");
            if stage.is_some()
                && !matches!(stage, Some(Js::Str(s)) if s == "before_eq" || s == "after_eq")
            {
                return Err(tool_error("stage must be \"before_eq\" or \"after_eq\""));
            }
            if stage.is_some() && args.get("channel").is_none() {
                return Err(tool_error(
                    "stage needs a channel; without one, listen measures the whole mix",
                ));
            }
            let one = match args.get("channel") {
                None => None,
                Some(_) => {
                    let c = channel(&state, args)?;
                    Some(One {
                        key: c.key.clone(),
                        label: c.label.clone(),
                        after_eq: !matches!(stage, Some(Js::Str(s)) if s == "before_eq"),
                    })
                }
            };
            Measure::start(host, false, one, seconds(args), now)
        }
        "get_mic" => {
            let mic = host.mic();
            if !mic.cable {
                return value(|w| {
                    let mut o = w.obj();
                    o.key("virtual_microphone").str(copy::NO_CABLE);
                    o.end();
                });
            }
            let error = mic.error.as_deref().filter(|e| !e.is_empty()); // JS truthiness
            value(|w| {
                let mut o = w.obj();
                let status = if !mic.on {
                    "off: switch it on in the Mic page".to_string()
                } else if let Some(e) = error {
                    format!("failing: {e}")
                } else if mic.running {
                    "running: apps record from FreeSeries Mic".to_string()
                } else {
                    "starting".to_string()
                };
                o.key("virtual_microphone").str(&status);
                o.key("microphone").opt_str(mic.device.as_deref());
                let mut list = o.key("microphones").arr();
                for d in &mic.devices {
                    list.item().str(d);
                }
                list.end();
                o.key("noise_removal_strength").num(mic.strength);
                describe_obj(o.key("eq"), &mic.eq);
                o.key("loudest_point_db").num(tr(peak_db(&mic.eq)));
                o.end();
            })
        }
        "listen_mic" => {
            let mic = host.mic();
            if !mic.cable || !mic.on || !mic.running {
                return Err(tool_error(
                    "the mic is off (see get_mic), there is nothing to measure",
                ));
            }
            Measure::start(host, true, None, seconds(args), now)
        }
        "set_mic" => {
            let mic = host.mic();
            if !mic.cable {
                return Err(tool_error(copy::NO_CABLE_SET));
            }
            let strength = match args.get("strength") {
                None => None,
                Some(v) => Some(js::tidy(js::clamp(
                    v.finite()
                        .ok_or_else(|| tool_error("strength must be a number from 0 to 1"))?,
                    0.0,
                    1.0,
                ))),
            };
            let eq = match args.get("bands") {
                None => None,
                Some(_) => Some(preset_arg(args)?),
            };
            if strength.is_none() && eq.is_none() {
                return Err(tool_error("nothing to change: give strength and/or bands"));
            }
            host.set_mic(strength, eq.as_ref());
            let eq = eq.as_ref().unwrap_or(&mic.eq);
            value(|w| {
                let mut o = w.obj();
                o.key("noise_removal_strength")
                    .num(strength.unwrap_or(mic.strength));
                describe_obj(o.key("eq"), eq);
                o.key("loudest_point_db").num(tr(peak_db(eq)));
                o.end();
            })
        }
        "set_eq" => {
            let preset = preset_arg(args)?;
            let key = channel(&state, args)?.key.clone(); // before the name: its error wins
            let name = if args.get("name").is_none() {
                "Agent".to_string()
            } else {
                text(args, "name")?
            };
            host.set_sound(&key, &name, &preset);
            let loudest = headroom(&preset);
            value(|w| {
                let mut o = w.obj();
                describe_obj(o.key("applied"), &preset);
                o.key("loudest_point_db").num(loudest);
                if loudest > 0.5 {
                    let with = if correction.is_some() {
                        " together with the headphone correction"
                    } else {
                        ""
                    };
                    o.key("warning").str(&format!("the loudest point is {} dB over full scale{with}: the limiter will catch it, but lower preamp_db", js::number_string(loudest)));
                }
                o.end();
            })
        }
        "ear_test" => {
            let Some(output) = &state.output else {
                return Err(tool_error("no output is set up yet"));
            };
            let open = matches!(args.get("open"), Some(Js::Bool(true)));
            if open {
                if !state.running {
                    return Err(tool_error(
                        "audio is stopped: the test plays through the output, so ask the person to start audio first",
                    ));
                }
                host.open_ear_test();
            }
            value(|w| {
                let mut o = w.obj();
                o.key("output").str(&output.name);
                if open {
                    o.key("opened").str("The test is on the person's screen. Ask them to run it, then call ear_test again for the result.");
                }
                match &output.ear_test {
                    Some(last) => {
                        let mut run = o.key("last_run").obj();
                        run.key("date").str(&last.date);
                        run.key("with_correction")
                            .str(last.correction.as_deref().unwrap_or("none"));
                        let mut bands = run.key("bands").arr();
                        for p in &last.points {
                            let mut b = bands.item().obj();
                            b.key("hz").num(p.hz);
                            b.key("vs_typical_db").num(p.deviation_db);
                            if p.limited {
                                b.key("note").str("never matched: at least this far off");
                            }
                            b.end();
                        }
                        bands.end();
                        run.key("reading").str("vs_typical_db > 0: they needed more of that band than a typical ear (the headset is weak there on them); < 0: strong.");
                        run.end();
                    }
                    None => {
                        o.key("last_run").null();
                    }
                }
                o.end();
            })
        }
        "compare_presets" => {
            let c = channel(&state, args)?;
            let (a, b) = (text(args, "a")?, text(args, "b")?);
            let mut lookup = |name: &str| -> R<Preset> {
                let preset = if name == "Flat" {
                    Some(Preset::default())
                } else {
                    host.preset(name)
                };
                preset.ok_or_else(|| no_preset(&state, name))
            };
            let pa = lookup(&a)?;
            let pb = lookup(&b)?;
            if a == b {
                return Err(tool_error("a and b are the same preset"));
            }
            host.start_comparison(&c.key, (&a, &pa), (&b, &pb));
            value(|w| {
                let mut o = w.obj();
                o.key("started").str(&format!(
                    "{a} and {b} on {}, as 1 and 2 in a random order, equally loud",
                    c.label
                ));
                o.key("note").str(if state.running {
                    "Ask which number they prefer, then call end_comparison."
                } else {
                    "Audio is stopped: ask the person to start it, or they hear nothing."
                });
                o.end();
            })
        }
        "end_comparison" => {
            let keep = match args.get("keep") {
                Some(Js::Null) => None,
                Some(Js::Num(n)) if *n == 1.0 => Some(1),
                Some(Js::Num(n)) if *n == 2.0 => Some(2),
                _ => return Err(tool_error("keep must be 1, 2 or null")),
            };
            let Some(ended) = host.end_comparison(keep) else {
                return Err(tool_error("no comparison is running"));
            };
            value(|w| {
                let mut o = w.obj();
                o.key("1").str(&ended.one);
                o.key("2").str(&ended.two);
                o.key("kept").str(
                    ended
                        .kept
                        .as_deref()
                        .unwrap_or("neither: the channel's own sound is back"),
                );
                o.end();
            })
        }
        "set_device_preset" => {
            let c = channel(&state, args)?;
            let output = match (&state.output, state.running) {
                (Some(output), true) => output,
                _ => {
                    return Err(tool_error(
                        "audio is stopped: a rule belongs to the output that is playing. Ask the person to start audio first.",
                    ));
                }
            };
            let wanted = if matches!(args.get("name"), Some(Js::Null)) {
                None
            } else {
                Some(text(args, "name")?)
            };
            if let Some(w) = wanted.as_deref()
                && w != "Flat"
                && host.preset(w).is_none()
            {
                return Err(no_preset(&state, w));
            }
            host.set_device_preset(&c.key, wanted.as_deref());
            value(|w| {
                let mut o = w.obj();
                match &wanted {
                    None => {
                        o.key("removed")
                            .str(&format!("{} no longer changes {}", output.name, c.label));
                    }
                    Some(name) => {
                        o.key("rule").str(&format!(
                            "{} loads {name} whenever {} starts playing",
                            c.label, output.name
                        ));
                        o.key("note").str("Nothing changed for now.");
                    }
                }
                o.end();
            })
        }
        "use_preset" => {
            let key = channel(&state, args)?.key.clone();
            let name = text(args, "name")?;
            if !host.use_preset(&key, &name) {
                // The untrimmed argument, as agent.ts writes it.
                return Err(tool_error(format!(
                    "no preset \"{}\". There are: Flat, {}",
                    js::to_string(args.get("name")),
                    state.presets.join(", ")
                )));
            }
            let label = &channel(&state, args)?.label;
            value(|w| {
                let mut o = w.obj();
                o.key("loaded").str(&name);
                o.key("into").str(label);
                o.end();
            })
        }
        "save_preset" => {
            if args.get("bands").is_some() {
                let preset = preset_arg(args)?;
                let name = text(args, "name")?;
                host.save_curve(&name, &preset);
                return value(|w| {
                    let mut o = w.obj();
                    o.key("saved").str(&name);
                    describe(&mut o, &preset);
                    o.key("applied").bool(false);
                    o.end();
                });
            }
            let c = channel(&state, args)?;
            let name = text(args, "name")?;
            host.save_preset(&c.key, &name);
            value(|w| {
                let mut o = w.obj();
                o.key("saved").str(&name);
                o.key("from").str(&c.label);
                o.end();
            })
        }
        "search_headphones" => {
            let query = text(args, "query")?;
            match host.search_headphones(&query) {
                Later::Pending => Ok(Out::Pending),
                Later::Ready(Err(e)) => Err(Out::Failed(e)),
                Later::Ready(Ok(matches)) => value(|w| {
                    let mut o = w.obj();
                    let mut list = o.key("matches").arr();
                    for m in &matches {
                        list.item().str(m);
                    }
                    list.end();
                    o.end();
                }),
            }
        }
        "use_headphone_correction" => {
            let Some(output) = &state.output else {
                return Err(tool_error(
                    "the user has not added an output device yet (Devices page)",
                ));
            };
            let wanted = match args.get("name") {
                None | Some(Js::Null) => None,
                Some(_) => Some(text(args, "name")?),
            };
            match host.use_correction(wanted.as_deref()) {
                Later::Pending => Ok(Out::Pending),
                Later::Ready(Err(e)) => Err(Out::Failed(e)),
                Later::Ready(Ok(false)) => Err(tool_error(format!(
                    "no measurement called \"{}\". Use search_headphones for the exact name.",
                    wanted.as_deref().unwrap_or("null")
                ))),
                Later::Ready(Ok(true)) => value(|w| {
                    let mut o = w.obj();
                    o.key("output").str(&output.name);
                    o.key("headphone_correction").opt_str(wanted.as_deref());
                    o.end();
                }),
            }
        }
        _ => unreachable!("tools/call checked the name against TOOL_NAMES"),
    }
}

impl Measure {
    /// The first sample is taken at once, as `average()` does before its first sleep.
    fn start(
        host: &mut dyn AgentHost,
        mic: bool,
        one: Option<One>,
        seconds: f64,
        now: u64,
    ) -> R<Out> {
        let mut m = Box::new(Measure {
            mic,
            one,
            seconds,
            until: now as f64 + seconds * 1000.0,
            next: now,
            power: [0.0; LISTEN_BANDS],
            frames: 0,
        });
        match m.tick(host, now) {
            None => Ok(Out::Measuring(m)),
            Some(out) => Err(out),
        }
    }

    /// One turn of `while (Date.now() < until) { sample; await sleep(100) }`. Some: finished.
    fn tick(&mut self, host: &mut dyn AgentHost, now: u64) -> Option<Out> {
        if now < self.next {
            return None; // woken early (poke): keep the 100 ms rhythm
        }
        if (now as f64) < self.until {
            let mut sample = [0.0; LISTEN_BANDS];
            let got = if self.mic {
                host.mic_spectrum(&mut sample)
            } else {
                host.spectrum(
                    &mut sample,
                    self.one.as_ref().map(|o| (o.key.as_str(), o.after_eq)),
                )
            };
            match got {
                Err(e) => return Some(Out::Failed(e)),
                Ok(true) => {
                    for (p, db) in self.power.iter_mut().zip(sample) {
                        *p += fdlibm::pow(10.0, db / 10.0);
                    }
                    self.frames += 1;
                }
                Ok(false) => {}
            }
            self.next = now + SAMPLE_EVERY_MS;
            return None;
        }
        Some(self.result())
    }

    fn result(&self) -> Out {
        if self.frames == 0 {
            return tool_error(match (&self.one, self.mic) {
                (_, true) => "the mic went quiet or off while listening".to_string(),
                (Some(one), false) => format!("nothing is playing on {}. Ask the person to start their game or music, then listen again.", one.label),
                (None, false) => "nothing is playing. Ask the person to start their game or music, then listen again.".to_string(),
            });
        }
        let frames = self.frames as f64;
        let db = |p: f64| tr(10.0 * fdlibm::log10(p / frames));
        let mut w = W::with_capacity(1200);
        let mut o = w.obj();
        o.key("seconds").num(self.seconds);
        if self.mic {
            o.key("note")
                .str("dBFS of the voice as it leaves: noise removed, EQ applied.");
            o.key("level_db")
                .num(db(self.power.iter().fold(0.0, |a, b| a + b)));
        } else {
            if let Some(one) = &self.one {
                o.key("channel").str(&one.key);
                o.key("stage").str(if one.after_eq {
                    "after_eq"
                } else {
                    "before_eq"
                });
                o.key("note").str(&format!("dBFS of {} alone, {}, before its volume, the headphone correction and the limiter.", one.label, if one.after_eq { "after its EQ" } else { "before its EQ" }));
            } else {
                o.key("note")
                    .str("dBFS of the whole mix after EQ. Shows the content, not the headphones.");
            }
        }
        let mut bands = o.key("bands").arr();
        for (i, p) in self.power.iter().enumerate() {
            let mut b = bands.item().obj();
            b.key("hz").num(js::math_round(frequency(i, LISTEN_BANDS)));
            b.key("db").num(db(*p));
            b.end();
        }
        bands.end();
        o.end();
        Out::Value(w.s)
    }
}

/// `frequencies(count)[i]`.
fn frequency(i: usize, count: usize) -> f64 {
    F_MIN * fdlibm::pow(F_MAX / F_MIN, i as f64 / (count - 1) as f64)
}

/// `Math.max(...values)`: NaN wins.
fn js_max(values: impl Iterator<Item = f64>) -> f64 {
    let mut m = f64::NEG_INFINITY;
    for v in values {
        if v.is_nan() {
            return v;
        }
        if v > m || (v == 0.0 && m == 0.0 && m.is_sign_negative()) {
            m = v;
        }
    }
    m
}
