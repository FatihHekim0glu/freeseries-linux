//! owned by WP25: `AgentHost` over the daemon (plan §11.8, Stage 2).
//!
//! What App.tsx's `agentHost` does with React state, done with the settings file, the plan area, the
//! engine, the mic path, AutoEq and the UI launcher. Everything runs on the main loop and answers at once:
//! AutoEq answers that are not there yet come back as [`Later::Pending`] and the endpoint asks again after
//! `mcp::poke` (the download's end). Writes go through `settings::patch`, so the plan area applies them
//! to the engine exactly as it does a window's own.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use freeseries::engine::{DeviceInfo, Status};

use super::host::{
    AgentHost, Comparison, Device, EarPoint, EarTest, Ended, Failed, Headset, Later, Mic, Output,
    Preset, State,
};
use crate::daemon::Daemon;
use crate::policy::jsnum::{number_string, to_js_string};
use crate::policy::ordmap::OrdMap;
use crate::policy::settings::{self, Json, NamedPreset, Saved, SavedChannel};
use crate::policy::{autoeq, follow, microute, plan};
use crate::pw::{loopguard, registry::lock};
use crate::{headset_host, ui_launch};

/// App.tsx: the analyser runs for 1.5 s after the last tool that looked at it, unless a page keeps it on.
const ANALYSER_LINGER: Duration = Duration::from_millis(1500);

/// A measurement the correction tool asked AutoEq for (one at a time; a new name replaces it).
struct Fetch {
    name: String,
    result: Rc<RefCell<Option<Result<Preset, String>>>>,
}

/// Which analysers the tools turned on, and when one last looked.
#[derive(Default)]
struct Analysers {
    engine: Cell<Option<Instant>>,
    mic: Cell<Option<Instant>>,
}

pub struct DaemonHost {
    cx: Rc<Daemon>,
    fetch: Option<Fetch>,
    analysers: Rc<Analysers>,
}

impl DaemonHost {
    pub fn new(cx: &Rc<Daemon>) -> DaemonHost {
        let analysers = Rc::new(Analysers::default());
        let a = analysers.clone();
        // Turns an analyser off again when nobody looks (no timer while none is on).
        cx.on_iteration(move || {
            let now = Instant::now();
            let mut next = None;
            for (slot, off) in [(&a.engine, off_engine as fn()), (&a.mic, off_mic as fn())] {
                let Some(at) = slot.get() else { continue };
                let due = at + ANALYSER_LINGER;
                if now >= due {
                    slot.set(None);
                    off();
                } else {
                    next = Some(next.map_or(due, |n: Instant| n.min(due)));
                }
            }
            next
        });
        DaemonHost {
            cx: cx.clone(),
            fetch: None,
            analysers,
        }
    }

    fn devices(&self) -> Vec<DeviceInfo> {
        loopguard::outputs(&lock(&self.cx.pw.graph))
    }

    /// The output the engine plays on (App's `activeId`).
    fn active_id(&self) -> Option<String> {
        match self.cx.engine()?.status() {
            Status::Running { output } => Some(output),
            _ => None,
        }
    }

    fn saved<R>(&self, f: impl FnOnce(&Saved) -> R) -> Option<R> {
        settings::with(f)
    }

    fn write(&self, patch: Vec<(&str, Json)>) {
        let mut keys = OrdMap::new();
        for (k, v) in patch {
            keys.insert(k.to_owned(), v);
        }
        if let Err(e) = patch_and_announce(&Json::Obj(keys)) {
            log::warn!("agent: {e}");
        }
    }
}

/// Windows has no spatializer detection to be unsure of; Linux says what it found, else unknown.
fn spatial(d: Option<&DeviceInfo>) -> Option<bool> {
    d.map(|d| d.spatial)
}

fn off_engine() {
    if let Some(cx) = crate::daemon::try_cx()
        && !cx.ui.present()
        && let Some(e) = cx.engine()
    {
        e.dsp().set_analysing(false);
        // The rings and FFT scratch were just freed: hand the pages back (§13).
        // SAFETY: malloc_trim only returns free heap pages to the system.
        unsafe { libc::malloc_trim(0) };
    }
}

fn off_mic() {
    if let Some(cx) = crate::daemon::try_cx()
        && !cx.ui.present()
        && let Some(m) = crate::pw::mic::get()
    {
        m.set_analysing(false);
    }
}

fn to_json<T: serde::Serialize>(v: &T) -> Json {
    Json::parse(&to_js_string(v)).unwrap_or(Json::Null)
}

/// A daemon-side settings patch, told to the window as `settings-changed` with the effective values of
/// the keys it names (what `settings_patch` does for the window's own patches).
fn patch_and_announce(patch: &Json) -> Result<bool, String> {
    let changed = settings::patch(patch)?;
    if changed
        && let Json::Obj(keys) = patch
        && let Some(ui) = crate::ipc::ui_client()
        && let Some(Json::Obj(mut now)) =
            settings::with(|s| s.to_json()).and_then(|j| Json::parse(&j))
    {
        let mut out = OrdMap::new();
        for (k, _) in keys.iter() {
            if let Some(v) = now.remove(k) {
                out.insert(k.to_owned(), v);
            }
        }
        if let Ok(raw) = serde_json::value::RawValue::from_string(to_js_string(&Json::Obj(out))) {
            crate::ipc::send_event_raw(ui, "settings-changed", &raw);
        }
    }
    Ok(changed)
}

/// `Math.random()`: from the C library's entropy; only the A/B order depends on it.
fn random() -> f64 {
    let mut b = [0u8; 8];
    // SAFETY: a valid buffer of the length given; the flags only ask for the non-blocking pool.
    let n = unsafe { libc::getrandom(b.as_mut_ptr().cast(), b.len(), libc::GRND_NONBLOCK) };
    if n != 8 {
        return 0.0;
    }
    (u64::from_le_bytes(b) >> 11) as f64 / (1u64 << 53) as f64
}

fn named(name: &str, preset: &Preset) -> NamedPreset {
    NamedPreset {
        name: name.to_owned(),
        preset: preset.clone(),
    }
}

impl AgentHost for DaemonHost {
    fn state(&mut self) -> State {
        let devices = self.devices();
        let active = self.active_id();
        let headset = headset_report(self);
        let comparison = plan::comparison().map(|c| Comparison {
            channel: c.channel,
            playing: if c.playing == 0 { 1 } else { 2 },
            revealed: c.revealed,
        });
        let state = self.saved(|s| {
            let channels = plan::channels(&devices, s.source.as_deref())
                .into_iter()
                .map(|c| {
                    let m = s
                        .channels
                        .get(&c.key)
                        .unwrap_or_else(|| plan::default_channel());
                    super::host::Channel {
                        key: c.key,
                        label: c.label,
                        preset_name: m.preset_name.clone(),
                        preset: m.preset.clone(),
                        volume: m.volume,
                        muted: m.muted,
                    }
                })
                .collect();
            let output = plan::editing_output(&s.outputs, active.as_deref()).map(|o| {
                let found = devices.iter().find(|d| d.id == o.id);
                Output {
                    name: plan::short_name(found.map_or(
                        if o.name.is_empty() {
                            "Unknown device"
                        } else {
                            &o.name
                        },
                        |d| &d.name,
                    ))
                    .to_owned(),
                    correction: o
                        .correction
                        .as_ref()
                        .and_then(|c| c.as_ref())
                        .map(|c| (c.name.clone(), c.preset.clone())),
                    spatial: spatial(found),
                    presets: o
                        .presets
                        .as_ref()
                        .map(|p| p.iter().map(|(k, v)| (k.to_owned(), v.clone())).collect())
                        .unwrap_or_default(),
                    ear_test: o.ear_test.as_ref().map(|e| EarTest {
                        date: e.date.clone(),
                        correction: e.correction.clone(),
                        points: e
                            .points
                            .iter()
                            .map(|p| EarPoint {
                                hz: p.hz,
                                deviation_db: p.deviation_db,
                                limited: p.limited,
                            })
                            .collect(),
                    }),
                }
            });
            State {
                running: active.is_some(),
                bypass: s.bypass,
                channels,
                output,
                device: plan::find_virtual_device(&devices).map(|d| Device {
                    name: d.name.clone(),
                    spatial: Some(d.spatial),
                }),
                headset,
                presets: plan::sounds(&s.library).map(|n| n.name.clone()).collect(),
                comparison,
            }
        });
        state.unwrap_or(State {
            running: false,
            bypass: false,
            channels: Vec::new(),
            output: None,
            device: None,
            headset: None,
            presets: plan::builtin().iter().map(|n| n.name.clone()).collect(),
            comparison: None,
        })
    }

    fn preset(&mut self, name: &str) -> Option<Preset> {
        self.saved(|s| plan::find_sound(&s.library, name).cloned())
            .flatten()
    }

    fn open_ear_test(&mut self) {
        ui_launch::open(Some("ear"), None);
    }

    fn start_comparison(&mut self, channel: &str, a: (&str, &Preset), b: (&str, &Preset)) {
        let c = plan::start_comparison(channel, named(a.0, a.1), named(b.0, b.1), random());
        if let Err(e) = plan::begin_comparison(c) {
            log::warn!("agent: {e}");
            return;
        }
        ui_launch::open(Some("compare"), None);
    }

    fn end_comparison(&mut self, keep: Option<u8>) -> Option<Ended> {
        match plan::finish_comparison(keep.map(|k| usize::from(k) - 1)) {
            Ok(r) => r.map(|r| Ended {
                one: r.one,
                two: r.two,
                kept: r.kept,
            }),
            Err(e) => {
                log::warn!("agent: {e}");
                None
            }
        }
    }

    fn save_curve(&mut self, name: &str, preset: &Preset) {
        let Some(mut library) = self.saved(|s| s.library.clone()) else {
            return;
        };
        library.retain(|n| n.name != name);
        library.push(named(name, preset));
        self.write(vec![("library", to_json(&library))]);
    }

    fn set_device_preset(&mut self, channel: &str, name: Option<&str>) {
        let Some(active) = self.active_id() else {
            return; // `activeId && setRule(...)`
        };
        let Some(mut outputs) = self.saved(|s| s.outputs.clone()) else {
            return;
        };
        follow::set_rule(&mut outputs, &active, channel, name);
        self.write(vec![("outputs", to_json(&outputs))]);
    }

    fn set_sound(&mut self, channel: &str, name: &str, preset: &Preset) {
        self.replace(channel, name, preset.clone());
    }

    fn use_preset(&mut self, channel: &str, name: &str) -> bool {
        let Some(found) = self
            .saved(|s| plan::find_sound(&s.library, name).cloned())
            .flatten()
        else {
            return false;
        };
        self.replace(channel, name, found);
        true
    }

    fn save_preset(&mut self, channel: &str, name: &str) {
        let Some((mut library, mut mixer)) =
            self.saved(|s| (s.library.clone(), s.channels.clone()))
        else {
            return;
        };
        let current = mixer
            .get(channel)
            .unwrap_or_else(|| plan::default_channel())
            .clone();
        library.retain(|n| n.name != name);
        library.push(named(name, &current.preset));
        mixer.insert(
            channel.to_owned(),
            SavedChannel {
                preset_name: name.to_owned(),
                ..current
            },
        );
        self.write(vec![
            ("library", to_json(&library)),
            ("channels", to_json(&mixer)),
        ]);
    }

    fn spectrum(&mut self, out: &mut [f64], channel: Option<(&str, bool)>) -> Result<bool, Failed> {
        let engine = self
            .cx
            .engine()
            .ok_or_else(|| "the audio engine is not running".to_string())?;
        let dsp = engine.dsp();
        dsp.set_analysing(true);
        self.analysers.engine.set(Some(Instant::now()));
        let bands = out.len().clamp(8, 256);
        let got = match channel {
            Some((key, after)) => dsp.channel_spectrum(key, after, bands),
            None => dsp.spectrum(bands),
        };
        Ok(fill(out, got))
    }

    fn search_headphones(&mut self, query: &str) -> Later<Result<Vec<String>, Failed>> {
        match autoeq::index(&self.cx) {
            autoeq::Index::Downloading => Later::Pending,
            autoeq::Index::Failed(e) => Later::Ready(Err(failed_index(&e))),
            autoeq::Index::Ready => Later::Ready(autoeq::search_cached(&self.cx, query, 20)),
        }
    }

    fn use_correction(&mut self, name: Option<&str>) -> Later<Result<bool, Failed>> {
        let active = self.active_id();
        let Some(output) = self
            .saved(|s| plan::editing_output(&s.outputs, active.as_deref()).map(|o| o.id.clone()))
            .flatten()
        else {
            return Later::Ready(Ok(false)); // `if (!editing) return false`
        };
        let Some(name) = name else {
            self.set_correction(&output, None);
            return Later::Ready(Ok(true));
        };
        match autoeq::index(&self.cx) {
            autoeq::Index::Downloading => return Later::Pending,
            autoeq::Index::Failed(e) => return Later::Ready(Err(failed_index(&e))),
            autoeq::Index::Ready => {}
        }
        // A measurement that arrived for this name (or failed) is used up here.
        if let Some(f) = self.fetch.as_ref().filter(|f| f.name == name) {
            let done = f.result.borrow_mut().take();
            match done {
                Some(Ok(preset)) => {
                    self.fetch = None;
                    self.set_correction(&output, Some(named(name, &preset)));
                    return Later::Ready(Ok(true));
                }
                Some(Err(e)) => {
                    self.fetch = None;
                    return Later::Ready(Err(e));
                }
                None => return Later::Pending, // still downloading
            }
        }
        let entry = match autoeq::find_cached(&self.cx, name) {
            Ok(Some(e)) => e,
            Ok(None) => return Later::Ready(Ok(false)),
            Err(e) => return Later::Ready(Err(e)),
        };
        let result = Rc::new(RefCell::new(None));
        let slot = result.clone();
        autoeq::fetch_preset(&self.cx, &entry, move |r| *slot.borrow_mut() = Some(r));
        self.fetch = Some(Fetch {
            name: name.to_owned(),
            result: result.clone(),
        });
        // `fetch_preset` answers at once when curl cannot start.
        if result.borrow().is_some() {
            return self.use_correction(Some(name));
        }
        Later::Pending
    }

    fn mic(&mut self) -> Mic {
        let (on, device, strength, eq) = self
            .saved(|s| {
                (
                    s.mic.on,
                    s.mic.device.clone(),
                    s.mic.strength,
                    s.mic.eq.clone(),
                )
            })
            .unwrap_or((false, None, 1.0, Preset::default()));
        let path = crate::pw::mic::get();
        let all = path.as_ref().map(|m| m.list_mics()).unwrap_or_default();
        // On Linux the cable's input is `freeseries.mic` seen once more as role `micFeed` (plan §9).
        let cable = {
            let g = lock(&self.cx.pw.graph);
            crate::pw::mic::own_mic_in(&g, self.cx.instance).is_some()
        };
        let list: Vec<&DeviceInfo> = all.iter().filter(|d| !microute::is_cable(d)).collect();
        let (running, error) = path.as_ref().map_or((false, None), |m| m.snapshot());
        Mic {
            cable,
            on,
            running,
            error,
            device: list
                .iter()
                .find(|d| Some(&d.id) == device.as_ref())
                .map(|d| d.name.clone()),
            devices: list.iter().map(|d| d.name.clone()).collect(),
            strength,
            eq,
        }
    }

    fn set_mic(&mut self, strength: Option<f64>, eq: Option<&Preset>) {
        let Some(mut mic) = self.saved(|s| s.mic.clone()) else {
            return;
        };
        if let Some(s) = strength {
            mic.strength = s;
        }
        if let Some(eq) = eq {
            mic.eq = eq.clone();
        }
        self.write(vec![("mic", to_json(&mic))]);
    }

    fn mic_spectrum(&mut self, out: &mut [f64]) -> Result<bool, Failed> {
        let Some(m) = crate::pw::mic::get() else {
            return Ok(false);
        };
        m.set_analysing(true);
        self.analysers.mic.set(Some(Instant::now()));
        Ok(fill(out, m.spectrum(out.len())))
    }
}

impl DaemonHost {
    /// App's `replaceSound`: the channel takes the sound; an unsaved edit is kept in the library first.
    fn replace(&mut self, channel: &str, name: &str, preset: Preset) {
        let Some((mut mixer, mut library)) =
            self.saved(|s| (s.channels.clone(), s.library.clone()))
        else {
            return;
        };
        plan::replace_sound(&mut mixer, &mut library, channel, name, preset);
        self.write(vec![
            ("library", to_json(&library)),
            ("channels", to_json(&mixer)),
        ]);
    }

    /// `applyCorrection`: stored on the output; the plan area applies it live when it is the playing one.
    fn set_correction(&mut self, output: &str, correction: Option<NamedPreset>) {
        let Some(mut outputs) = self.saved(|s| s.outputs.clone()) else {
            return;
        };
        let active = self.active_id();
        follow::apply_correction(&mut outputs, output, Some(correction), active.as_deref());
        self.write(vec![("outputs", to_json(&outputs))]);
    }
}

fn failed_index(e: &str) -> String {
    e.to_owned()
}

/// Copies an analyser answer (dBFS, f32) into the tools' buffer. False: nothing yet.
fn fill(out: &mut [f64], got: Option<Vec<f32>>) -> bool {
    match got {
        Some(v) if v.len() == out.len() => {
            for (o, v) in out.iter_mut().zip(v) {
                *o = f64::from(v);
            }
            true
        }
        _ => false,
    }
}

/// `headsetReport`: the model and what FreeSeries set on it, by label, while a headset is online.
fn headset_report(host: &DaemonHost) -> Option<Headset> {
    let features = headset_host::handle()?.features()?;
    if headset_host::state().online != Some(true) {
        return None;
    }
    let chosen = host.saved(|s| s.headset_settings.clone())?;
    let mut settings = Vec::new();
    for s in &features.settings {
        let Some(&value) = chosen.get(&format!("{}:{}", features.model, s.key)) else {
            continue;
        };
        let at = value - f64::from(s.min);
        let label = if at >= 0.0 && at.fract() == 0.0 && (at as usize) < s.names.len() {
            s.names[at as usize].to_owned()
        } else {
            number_string(value)
        };
        settings.push((s.label.to_owned(), label));
    }
    Some(Headset {
        model: features.model.to_owned(),
        settings,
    })
}

/// Start-up (plan §4, called by `policy::start`): with the area run by the daemon, its tools answer the
/// MCP endpoint instead of the window.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    if !super::enabled() {
        return Ok(());
    }
    crate::mcp::set_handler(Box::new(super::Agent::new(
        DaemonHost::new(cx),
        crate::VERSION,
    )));
    Ok(())
}
