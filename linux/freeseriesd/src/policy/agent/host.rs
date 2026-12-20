//! What the tools need from the daemon: the Rust shape of `agent.ts`'s `AgentHost`. In
//! freeseriesd (WP25) it is implemented over the settings store (WP20), the plan and follow
//! policy (WP21), the engine handle (WP09), the mic (WP12), AutoEq (WP23) and ui_launch (WP14).
//! Everything is called on the main loop; nothing here may block.

pub use freeseries::eq::{Band, Kind, Preset};

/// The name in `api.ts`'s `Preset` (what the host stores and the call log shows).
pub fn kind_ts(k: Kind) -> &'static str {
    match k {
        Kind::Peak => "peak",
        Kind::LowShelf => "lowShelf",
        Kind::HighShelf => "highShelf",
    }
}

pub fn kind_from_ts(s: &str) -> Option<Kind> {
    match s {
        "peak" => Some(Kind::Peak),
        "lowShelf" => Some(Kind::LowShelf),
        "highShelf" => Some(Kind::HighShelf),
        _ => None,
    }
}

/// The name an agent uses (`KINDS` in agent.ts).
pub fn kind_agent(k: Kind) -> &'static str {
    match k {
        Kind::Peak => "peak",
        Kind::LowShelf => "low_shelf",
        Kind::HighShelf => "high_shelf",
    }
}

/// `KINDS[String(raw?.type)]`, minus a bug: the TS object literal also "finds" inherited names such
/// as "constructor" or "toString" (pre-work mcp-agent, correction 4); those are refused here.
pub fn kind_from_agent(s: &str) -> Option<Kind> {
    match s {
        "peak" => Some(Kind::Peak),
        "low_shelf" => Some(Kind::LowShelf),
        "high_shelf" => Some(Kind::HighShelf),
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub struct Channel {
    pub key: String,
    pub label: String,
    pub preset_name: String,
    pub preset: Preset,
    /// Linear, 0 to 1.
    pub volume: f64,
    pub muted: bool,
}

#[derive(Clone, Debug)]
pub struct EarPoint {
    pub hz: f64,
    pub deviation_db: f64,
    pub limited: bool,
}

#[derive(Clone, Debug)]
pub struct EarTest {
    pub date: String,
    pub correction: Option<String>,
    pub points: Vec<EarPoint>,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub name: String,
    /// The headphone correction: its AutoEq name and curve.
    pub correction: Option<(String, Preset)>,
    /// A spatializer is in front of FreeSeries (Linux, §6.7) or Windows spatial sound is on; None: unknown.
    pub spatial: Option<bool>,
    /// Per-output preset rules, channel key → preset name, in the stored (JS property) order.
    pub presets: Vec<(String, String)>,
    pub ear_test: Option<EarTest>,
}

#[derive(Clone, Debug)]
pub struct Device {
    pub name: String,
    pub spatial: Option<bool>,
}

#[derive(Clone, Debug)]
pub struct Headset {
    pub model: String,
    /// Setting label → value name, in the order the plugin lists them.
    pub settings: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct Comparison {
    pub channel: String,
    /// 1 or 2: the one the person hears now.
    pub playing: u8,
    pub revealed: bool,
}

/// `AgentHost.state()`.
#[derive(Clone, Debug)]
pub struct State {
    pub running: bool,
    pub bypass: bool,
    pub channels: Vec<Channel>,
    pub output: Option<Output>,
    pub device: Option<Device>,
    pub headset: Option<Headset>,
    pub presets: Vec<String>,
    pub comparison: Option<Comparison>,
}

/// `AgentHost.mic()`. `cable`: the mic path exists (always true on Linux once set up).
#[derive(Clone, Debug)]
pub struct Mic {
    pub cable: bool,
    pub on: bool,
    pub running: bool,
    pub error: Option<String>,
    pub device: Option<String>,
    pub devices: Vec<String>,
    pub strength: f64,
    pub eq: Preset,
}

/// `endComparison`'s answer.
#[derive(Clone, Debug)]
pub struct Ended {
    pub one: String,
    pub two: String,
    pub kept: Option<String>,
}

/// A host answer that may not be there yet (AutoEq over curl). `Pending` must come before any
/// side effect: the tool is simply asked again after `Endpoint::poke`.
pub enum Later<T> {
    Ready(T),
    Pending,
}

/// A failure of the host itself, reported to the agent as `freeseries failed: …`.
pub type Failed = String;

pub trait AgentHost {
    fn state(&mut self) -> State;
    /// A built-in or saved preset by name, without loading it.
    fn preset(&mut self, name: &str) -> Option<Preset>;
    /// Puts the ear test on the person's screen (Stage 2: launches the UI with `--page ear`).
    fn open_ear_test(&mut self);
    /// Opens the channel page with a blind A/B of the two, in a random order.
    fn start_comparison(&mut self, channel: &str, a: (&str, &Preset), b: (&str, &Preset));
    /// `keep`: 1, 2 or None. None from the host: there was no comparison.
    fn end_comparison(&mut self, keep: Option<u8>) -> Option<Ended>;
    fn save_curve(&mut self, name: &str, preset: &Preset);
    fn set_device_preset(&mut self, channel: &str, name: Option<&str>);
    fn set_sound(&mut self, channel: &str, name: &str, preset: &Preset);
    /// False: there is no preset by that name.
    fn use_preset(&mut self, channel: &str, name: &str) -> bool;
    fn save_preset(&mut self, channel: &str, name: &str);
    /// dBFS per log-spaced band into `out` (its length is the band count) of the mix, or of one
    /// channel `(key, after_eq)`. Ok(false): silence or the analyser has nothing yet. Turning
    /// the analyser on for a while is the host's business, as App.tsx does.
    fn spectrum(&mut self, out: &mut [f64], channel: Option<(&str, bool)>) -> Result<bool, Failed>;
    fn search_headphones(&mut self, query: &str) -> Later<Result<Vec<String>, Failed>>;
    /// None removes the correction. Ok(false): no measurement by that name.
    fn use_correction(&mut self, name: Option<&str>) -> Later<Result<bool, Failed>>;
    fn mic(&mut self) -> Mic;
    fn set_mic(&mut self, strength: Option<f64>, eq: Option<&Preset>);
    fn mic_spectrum(&mut self, out: &mut [f64]) -> Result<bool, Failed>;
}
