//! owned by WP22: The dial: balance between channels; headset settings resent when the headset appears.
//!
//! The `dial` area (plan §15): the headset's ChatMix dial drives the balance between the main channel and
//! the second one, the dial is claimed only while there is a second channel to balance against, the
//! balance overlay the OLED shows while the dial turns (input to WP24's screen policy), and the user's
//! headset settings sent again whenever a headset appears (the device never reports them back).
//!
//! Adopted from the verified pre-work `policy-placement-dial` (ported from App.tsx lines 246-285 for the
//! effects, 425-435 for the agent's headset report, 726-733 for the Plugins page's `onHeadsetSetting`;
//! proven against the TypeScript by `tests/policy_placement_dial.rs`). Each React effect is a small state
//! machine that reproduces *when* the effect fires: on the first call, and whenever one of its
//! dependencies changes by `Object.is`. The pure part allocates nothing except `record_setting` (one key
//! string) and `headset_report` (the agent's map). Main loop only, never the audio thread or the
//! `headset` thread (which only posts the state to the main loop).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use freeseries::headset::{Features, SettingInfo, State};
use serde::Serialize;

use super::jsnum;
use super::ordmap::OrdMap;
use super::placement::patch_and_announce;
use super::plan::VirtualChannel;
use super::settings::{self, Json};
use crate::daemon::{Daemon, try_cx};
use crate::pw::registry::{Entry, Kind, Snapshot, lock};
use crate::pw::{Event, loopguard};

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
///
/// Stays false for the same reason as `plan::OWNED` and `placement::OWNED`: the window still runs the
/// dial effects against its own localStorage until the integrator moves it to the daemon's settings.
/// While false, [`start`] does nothing unless [`FORCE_ENV`] is set.
pub const OWNED: bool = false;

/// Environment switch that runs the area in the daemon although [`OWNED`] is false (sandbox tests).
pub const FORCE_ENV: &str = "FREESERIES_DIAL_FORCE";

fn enabled() -> bool {
    OWNED || std::env::var_os(FORCE_ENV).is_some()
}

/// `const hasBalance = channels.length > 1;`
pub fn has_balance(channels: usize) -> bool {
    channels > 1
}

/// App's `useEffect(() => void p.headset.setDial(dialOn && hasBalance), [p.headset, dialOn, hasBalance])`.
#[derive(Debug, Default, Clone)]
pub struct DialSwitch {
    last: Option<(bool, bool)>,
}

impl DialSwitch {
    /// `Some(wanted)`: call `Headset::set_dial(wanted)`. That happens on the first call and whenever
    /// `dial_on` or `has_balance` changed, even when `wanted` stays the same (as in the TS; the call
    /// is idempotent).
    pub fn update(&mut self, dial_on: bool, has_balance: bool) -> Option<bool> {
        if self.last == Some((dial_on, has_balance)) {
            return None;
        }
        self.last = Some((dial_on, has_balance));
        Some(dial_on && has_balance)
    }
}

/// The number the UI computes with for an `f32` the headset reported.
///
/// On Windows, Tauri sends `headset::State` through `serde_json::to_string` (tauri 2.11.6
/// `EmitArgs::new`, `IpcResponse::body`), which writes the shortest decimal that round-trips **as an
/// f32** ("0.91"), and the WebView parses that text as a double: 0.91, not
/// `0.91f32 as f64` = 0.9100000262260437. NaN and the infinities are written as `null`: `None`.
///
/// The text comes from serde_json's own writer (zmij), into a stack buffer, so this does not
/// allocate. Rust's `{:e}` is NOT a substitute: when the exact value lies halfway between two
/// shortest candidates (2^-12 = 0.000244140625, 2.00390625, ...) zmij picks the even digit
/// ("0.00024414062") and `{:e}` rounds up ("2.4414063e-4"), a different double. Checked for all
/// 2^32 bit patterns by `examples/f32_exhaustive.rs` (NOTES.md).
pub fn js_number_f32(v: f32) -> Option<f64> {
    if !v.is_finite() {
        return None;
    }
    let mut bytes = [0u8; 32];
    let mut rest = &mut bytes[..];
    serde_json::to_writer(&mut rest, &v).ok()?;
    let len = 32 - rest.len();
    std::str::from_utf8(&bytes[..len]).ok()?.parse().ok()
}

/// `const turned = dialChat - dialGame; setBalance(Math.abs(turned) < 0.03 ? 0 : turned)`:
/// both sides are full in the middle and turning the dial takes one side down, so chat − game is
/// the balance (−1 all game, +1 all of the other channel), with a small dead zone around the middle.
pub fn balance_from_dial(game: f64, chat: f64) -> f64 {
    let turned = chat - game;
    if turned.abs() < 0.03 { 0.0 } else { turned }
}

/// App's dial effect, dependencies `[dialGame, dialChat, dialOn]`:
/// ```ts
/// const [dialGame, dialChat] = headset?.dial ?? [null, null];
/// useEffect(() => {
///   if (dialGame === null || dialChat === null || !dialOn) return;
///   const turned = dialChat - dialGame;
///   setBalance(Math.abs(turned) < 0.03 ? 0 : turned);
/// }, [dialGame, dialChat, dialOn]);
/// ```
/// A balance set by hand stays until the dial moves (or the dial is switched on again).
#[derive(Debug, Default, Clone)]
pub struct DialFollower {
    last: Option<(Option<f64>, Option<f64>, bool)>,
}

impl DialFollower {
    /// Call with every headset state and every change of the `dial` setting.
    /// `Some(balance)`: store it as the new balance (settings, plan, OLED overlay).
    pub fn update(&mut self, dial: Option<(f32, f32)>, dial_on: bool) -> Option<f64> {
        let (game, chat) = match dial {
            Some((g, c)) => (js_number_f32(g), js_number_f32(c)),
            None => (None, None),
        };
        if let Some((g0, c0, on0)) = self.last
            && object_is(g0, game)
            && object_is(c0, chat)
            && on0 == dial_on
        {
            return None;
        }
        self.last = Some((game, chat, dial_on));
        match (game, chat) {
            (Some(g), Some(c)) if dial_on => Some(balance_from_dial(g, c)),
            _ => None,
        }
    }
}

/// React compares dependencies with `Object.is` (`null` here is `None`).
fn object_is(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()),
        _ => false,
    }
}

/// What the OLED shows while the dial turns (useScreen's `balance` argument, WP24).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Overlay<'a> {
    pub value: f64,
    pub left: &'static str,
    pub right: &'a str,
}

/// `dialOn && displayOn && second ? { value: balance, left: "Game", right: second } : null`,
/// with `second = channels[1]?.label`.
pub fn overlay(
    dial_on: bool,
    display_on: bool,
    channels: &[VirtualChannel],
    balance: f64,
) -> Option<Overlay<'_>> {
    let second = channels
        .get(1)
        .map(|c| c.label.as_str())
        .filter(|l| !l.is_empty())?;
    (dial_on && display_on).then_some(Overlay {
        value: balance,
        left: "Game",
        right: second,
    })
}

/// What changed about the headset, for App's `useEffect(…, [p.headset, model])`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ModelChange {
    /// No headset (or an unnamed one): forget its features (`setFeatures(null)`).
    Gone,
    /// A headset appeared, or another one: ask it for its features, then send `resend(…)`.
    Appeared(&'static str),
}

/// App's headset effect, dependency `model = headset?.model ?? null`.
/// Fires on the first call and when the model's name changes, not when it goes offline and back
/// (the Nova Pro's base station stays plugged in; `online` changes, `model` does not).
#[derive(Debug, Default, Clone)]
pub struct Resend {
    last: Option<Option<&'static str>>,
}

impl Resend {
    pub fn update(&mut self, model: Option<&'static str>) -> Option<ModelChange> {
        if self.last == Some(model) {
            return None;
        }
        self.last = Some(model);
        Some(match model {
            Some(m) if !m.is_empty() => ModelChange::Appeared(m),
            _ => ModelChange::Gone,
        })
    }
}

/// The `p.headset.set(key, value)` calls App makes once the features arrived, in the order of the
/// model's settings: every setting with a stored choice under `"<features.model>:<key>"`.
/// Pass each value through [`to_u8`] before `Headset::set` (which clamps to min..=max).
pub fn resend<'a>(
    features: Option<&'a Features>,
    chosen: &'a OrdMap<f64>,
) -> impl Iterator<Item = (&'static str, f64)> + 'a {
    features.into_iter().flat_map(move |f| {
        f.settings
            .iter()
            .filter_map(move |s| choice(chosen, f.model, s.key).map(|v| (s.key, v)))
    })
}

/// `chosen[`${model}:${key}`]` without building the key string.
fn choice(chosen: &OrdMap<f64>, model: &str, key: &str) -> Option<f64> {
    chosen
        .iter()
        .find(|(k, _)| {
            k.len() == model.len() + 1 + key.len()
                && k.starts_with(model)
                && k.as_bytes()[model.len()] == b':'
                && k.ends_with(key)
        })
        .map(|(_, v)| *v)
}

/// What `headset_set(key, value: u8)` accepts after the JSON round trip (`JSON.stringify`, then
/// serde): a whole number 0..=255; `-0` is written "0". Anything else is refused there, and the
/// TS ignores the refusal, so the daemon skips it.
pub fn to_u8(v: f64) -> Option<u8> {
    (v.fract() == 0.0 && (0.0..=255.0).contains(&v)).then_some(v as u8)
}

/// The Plugins page's `onHeadsetSetting(key, value)`:
/// `if (!features) return; setHeadsetSettings({ ...headsetSettings, [`${features.model}:${key}`]: value }); p.headset.set(key, value)`.
/// `true`: remembered, now send it.
pub fn record_setting(
    features: Option<&Features>,
    chosen: &mut OrdMap<f64>,
    key: &str,
    value: f64,
) -> bool {
    let Some(f) = features else { return false };
    chosen.insert(format!("{}:{key}", f.model), value);
    true
}

/// The agent's `get_state().headset` (for WP25): the model and each stored setting by its label,
/// named as the Plugins page names it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HeadsetReport<'a> {
    pub model: &'a str,
    pub settings: OrdMap<String>,
}

/// ```ts
/// features && headset?.online ? { model: features.model, settings: Object.fromEntries(features.settings.flatMap((s) => {
///   const value = headsetSettings[`${features.model}:${s.key}`];
///   return value === undefined ? [] : [[s.label, s.names[value - s.min] ?? String(value)]];
/// })) } : null
/// ```
pub fn headset_report<'a>(
    features: Option<&'a Features>,
    online: Option<bool>,
    chosen: &OrdMap<f64>,
) -> Option<HeadsetReport<'a>> {
    let f = features.filter(|_| online == Some(true))?;
    let mut settings = OrdMap::new();
    for s in &f.settings {
        if let Some(v) = choice(chosen, f.model, s.key) {
            let name = setting_name(s, v).map_or_else(|| jsnum::number_string(v), str::to_owned);
            settings.insert(s.label.to_owned(), name);
        }
    }
    Some(HeadsetReport {
        model: f.model,
        settings,
    })
}

/// `s.names[value - s.min]`: JS looks the number up by its string, so only a whole number in
/// range names a value (`-0` is "0", the first name).
fn setting_name(s: &SettingInfo, value: f64) -> Option<&'static str> {
    let i = value - f64::from(s.min);
    if i.fract() != 0.0 || !(0.0..s.names.len() as f64).contains(&i) {
        return None;
    }
    s.names.get(i as usize).copied()
}

// ---------------------------------------------------------------------------------------------------
// The daemon side.

/// The headset as the dial policy drives it (`freeseries::headset::Headset`; tests use a fake).
pub trait HeadsetIo {
    fn set_dial(&self, wanted: bool);
    fn features(&self) -> Option<Features>;
    fn set(&self, key: &str, value: u8) -> Result<(), String>;
}

impl HeadsetIo for freeseries::headset::Headset {
    fn set_dial(&self, wanted: bool) {
        freeseries::headset::Headset::set_dial(self, wanted)
    }
    fn features(&self) -> Option<Features> {
        freeseries::headset::Headset::features(self)
    }
    fn set(&self, key: &str, value: u8) -> Result<(), String> {
        freeseries::headset::Headset::set(self, key, value)
    }
}

/// What the effects read: the settings and the world as they are now.
pub struct Input<'a> {
    /// The headset's state (the dial in it is masked unless we own the dial).
    pub state: &'a State,
    /// The `dial` setting.
    pub dial_on: bool,
    /// `channels.length`.
    pub channels: usize,
    /// The `headsetSettings` setting.
    pub chosen: &'a OrdMap<f64>,
}

/// App's three dial effects in one place (the daemon's and the tests' entry point). Call [`settle`]
/// whenever any input changed; changes that arrive together count as one, as React batches them.
///
/// [`settle`]: DialPolicy::settle
#[derive(Debug, Default, Clone)]
pub struct DialPolicy {
    switch: DialSwitch,
    follower: DialFollower,
    resend: Resend,
    features: Option<Features>,
}

impl DialPolicy {
    /// Claims or releases the dial, sends the stored settings when a headset appeared, and returns the
    /// new balance when the dial moved (or was switched on): store it as the `balance` setting.
    pub fn settle(&mut self, i: &Input, headset: Option<&dyn HeadsetIo>) -> Option<f64> {
        if let Some(on) = self.switch.update(i.dial_on, has_balance(i.channels))
            && let Some(h) = headset
        {
            h.set_dial(on);
        }
        match self.resend.update(i.state.model) {
            Some(ModelChange::Gone) => self.features = None,
            Some(ModelChange::Appeared(_)) => {
                self.features = headset.and_then(|h| h.features());
                if let Some(h) = headset {
                    for (key, value) in resend(self.features.as_ref(), i.chosen) {
                        if let Some(v) = to_u8(value) {
                            let _ = h.set(key, v);
                        }
                    }
                }
            }
            None => {}
        }
        self.follower.update(i.state.dial, i.dial_on)
    }

    /// What the headset can do, once it appeared.
    pub fn features(&self) -> Option<&Features> {
        self.features.as_ref()
    }
}

struct Runtime {
    policy: DialPolicy,
    /// The last headset state (the dial in it is masked unless we own the dial).
    state: State,
    /// What the settings said when last looked at.
    dial_on: bool,
    source: Option<String>,
}

thread_local! {
    static RT: RefCell<Option<Runtime>> = const { RefCell::new(None) };
    static DIRTY: Cell<bool> = const { Cell::new(false) };
}

fn mark() {
    DIRTY.with(|d| d.set(true));
}

/// Start-up (plan §4 step 6, called by `policy::start`): from now on the dial drives the balance and
/// the settings are sent again when a headset appears.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }
    let (dial_on, source) = settings::with(|s| (s.dial, s.source.clone())).unwrap_or((true, None));
    RT.with(|r| {
        *r.borrow_mut() = Some(Runtime {
            policy: DialPolicy::default(),
            state: crate::headset_host::state(),
            dial_on,
            source,
        })
    });
    // The headset thread only posts: the state is looked at on the main loop.
    let main = cx.main.clone();
    crate::headset_host::on_state(move |state| {
        let state = state.clone();
        main.post(move || {
            RT.with(|r| {
                if let Some(rt) = r.borrow_mut().as_mut() {
                    rt.state = state;
                }
            });
            mark();
        });
    });
    settings::on_change(|s| {
        RT.with(|r| {
            if let Some(rt) = r.borrow_mut().as_mut()
                && (rt.dial_on != s.dial || rt.source != s.source)
            {
                mark();
            }
        });
    });
    // The channel count (`hasBalance`) follows our channel sinks.
    cx.pw.observe(|ev| {
        let ours = match ev {
            Event::Added {
                kind: Kind::Node, ..
            }
            | Event::Info {
                kind: Kind::Node, ..
            } => false, // checked against the graph in `settle`, which is cheap when nothing changed
            Event::Removed(Entry::Node(n)) => Snapshot::is_freeseries(n),
            Event::Synced => true,
            _ => false,
        };
        if ours {
            mark();
        }
    });
    let graph = cx.pw.graph.clone();
    cx.pw.observe(move |ev| {
        if let Event::Added {
            kind: Kind::Node,
            id,
        } = ev
            && lock(&graph)
                .nodes
                .get(id)
                .is_some_and(Snapshot::is_freeseries)
        {
            mark();
        }
    });
    mark();
    cx.on_iteration(|| {
        let cx = try_cx()?;
        settle(&cx);
        None
    });
    Ok(())
}

/// The channel count: `channels.length` of App.
fn channel_count(cx: &Daemon, source: Option<&str>) -> usize {
    let devices = loopguard::outputs(&lock(&cx.pw.graph));
    super::plan::channels(&devices, source).len()
}

/// Runs the effects once (the changes since the last iteration are coalesced, as React batches them).
fn settle(cx: &Rc<Daemon>) {
    if !DIRTY.with(|d| d.replace(false)) {
        return;
    }
    let Some((dial_on, source, chosen)) =
        settings::with(|s| (s.dial, s.source.clone(), s.headset_settings.clone()))
    else {
        return;
    };
    let count = channel_count(cx, source.as_deref());
    let headset = crate::headset_host::handle();
    let mut balance = None;
    RT.with(|r| {
        let mut r = r.borrow_mut();
        let Some(rt) = r.as_mut() else { return };
        rt.dial_on = dial_on;
        rt.source = source;
        let input = Input {
            state: &rt.state,
            dial_on,
            channels: count,
            chosen: &chosen,
        };
        balance = rt
            .policy
            .settle(&input, headset.as_ref().map(|h| h as &dyn HeadsetIo));
    });
    if let Some(b) = balance {
        let mut patch = OrdMap::new();
        patch.insert("balance".to_owned(), Json::Num(b));
        if let Err(e) = patch_and_announce(&Json::Obj(patch)) {
            log::warn!("dial: {e}");
        }
    }
}

/// The Plugins page's `onHeadsetSetting(key, value)` for the daemon: remembers the choice under
/// `"<model>:<key>"` and sends it. Nothing happens without a headset's features. Main loop.
pub fn on_headset_setting(key: &str, value: f64) -> Result<(), String> {
    let features = RT.with(|r| {
        r.borrow()
            .as_ref()
            .and_then(|rt| rt.policy.features().cloned())
    });
    let Some(mut chosen) = settings::with(|s| s.headset_settings.clone()) else {
        return Err("settings are not loaded yet".into());
    };
    if !record_setting(features.as_ref(), &mut chosen, key, value) {
        return Ok(());
    }
    let mut map = OrdMap::new();
    for (k, v) in chosen.iter() {
        map.insert(k.to_owned(), Json::Num(*v));
    }
    let mut patch = OrdMap::new();
    patch.insert("headsetSettings".to_owned(), Json::Obj(map));
    patch_and_announce(&Json::Obj(patch))?;
    if let (Some(h), Some(v)) = (crate::headset_host::handle(), to_u8(value)) {
        let _ = h.set(key, v);
    }
    Ok(())
}

/// The agent's `get_state().headset` (WP25): `null` without features or while the headset is offline.
pub fn report_json() -> serde_json::Value {
    let chosen = settings::with(|s| s.headset_settings.clone()).unwrap_or_default();
    RT.with(|r| {
        let r = r.borrow();
        let rt = r.as_ref()?;
        let report = headset_report(rt.policy.features(), rt.state.online, &chosen)?;
        serde_json::to_value(report).ok()
    })
    .unwrap_or(serde_json::Value::Null)
}
