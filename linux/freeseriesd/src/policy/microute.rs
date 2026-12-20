//! The mic route: App.tsx lines 117-145. Which mic feeds which cable input, where "hear yourself"
//! plays, and the mic following its name when the headset comes back under a new id.
//!
//! The cable checks are devices.ts's: on Linux (and for any device that has a `role`) the virtual
//! mic's two ends are told by role (`mic`, `micFeed`; D6/D16), on Windows by VB-CABLE's names.

use serde::{Deserialize, Serialize};

use super::follow::same_device;
use super::plan::{by_role, contains_ci, strip_prefix_ci};
use super::settings::{SavedMic, SavedOutput};
use freeseries::engine::{DeviceInfo, DeviceRole};

/// An end of VB-CABLE (`/vb-audio virtual cable/i`).
pub fn is_cable(d: &DeviceInfo) -> bool {
    if by_role(d) {
        matches!(d.role, Some(DeviceRole::Mic | DeviceRole::MicFeed))
    } else {
        contains_ci(&d.name, "vb-audio virtual cable")
    }
}

/// The end the cleaned-up mic goes into; not its 16-channel twin.
pub fn is_cable_input(d: &DeviceInfo) -> bool {
    if by_role(d) {
        d.role == Some(DeviceRole::MicFeed)
    } else {
        is_cable(d) && !contains_ci(&d.name, "16ch")
    }
}

/// Still under VB-Audio's names (`/^cable /i`): setup hasn't named the cable yet.
pub fn is_cable_unnamed(d: &DeviceInfo) -> bool {
    !by_role(d) && strip_prefix_ci(&d.name, "cable ").is_some()
}

/// `devices.find(isCableInput)`
pub fn cable(devices: &[DeviceInfo]) -> Option<&DeviceInfo> {
    devices.iter().find(|d| is_cable_input(d))
}

/// The output in use, or the one that would be: the playing one, else the hand-picked, else the first.
pub fn listening<'a>(
    running: Option<&'a str>,
    outputs: &'a [SavedOutput],
    chosen: Option<&str>,
) -> Option<&'a str> {
    match running {
        Some(o) => Some(o),
        None => outputs
            .iter()
            .find(|o| Some(o.id.as_str()) == chosen)
            .or(outputs.first())
            .map(|o| o.id.as_str()),
    }
}

/// "Hear yourself" plays on the output in use.
pub fn monitor<'a>(mic: &SavedMic, listening: Option<&'a str>) -> Option<&'a str> {
    if mic.monitor { listening } else { None }
}

/// What `mic.setMic` gets: `from` a microphone `into` the cable's input, `monitor` an output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MicRoute {
    pub from: String,
    pub into: String,
    pub monitor: Option<String>,
}

/// The route, or None to stop: the mic is on, one is picked, and the cable exists.
pub fn route(
    mic: &SavedMic,
    cable: Option<&DeviceInfo>,
    monitor: Option<&str>,
) -> Option<MicRoute> {
    let from = mic.device.as_deref().filter(|d| !d.is_empty())?;
    let cable = cable?;
    mic.on.then(|| MicRoute {
        from: from.into(),
        into: cable.id.clone(),
        monitor: monitor.map(Into::into),
    })
}

/// Everything at once, from the same state App reads.
pub fn derive(
    mic: &SavedMic,
    devices: &[DeviceInfo],
    running: Option<&str>,
    outputs: &[SavedOutput],
    chosen: Option<&str>,
) -> Option<MicRoute> {
    let listening = listening(running, outputs, chosen);
    route(mic, cable(devices), monitor(mic, listening))
}

/// What the mic list says about the picked mic.
#[derive(Debug, Clone, PartialEq)]
pub enum MicFollow {
    /// Nothing to change.
    Keep,
    /// Listed under a new name: remember it.
    Name(String),
    /// Gone, but a non-cable mic of the same name (modulo the counter) is listed: switch to it.
    Device { id: String, name: String },
}

/// App's mics effect: follow a re-detected headset ("8-" for "7-") by name.
pub fn follow_mic(mic: &SavedMic, mics: &[DeviceInfo]) -> MicFollow {
    if let Some(listed) = mics
        .iter()
        .find(|d| mic.device.as_deref() == Some(d.id.as_str()))
    {
        return if mic.device_name.as_deref() != Some(listed.name.as_str()) {
            MicFollow::Name(listed.name.clone())
        } else {
            MicFollow::Keep
        };
    }
    let picked = mic.device.as_deref().is_some_and(|d| !d.is_empty());
    let was = mic.device_name.as_deref().filter(|w| !w.is_empty());
    match was.filter(|_| picked).and_then(|was| {
        mics.iter()
            .find(|d| !is_cable(d) && same_device(&d.name, was))
    }) {
        Some(same) => MicFollow::Device {
            id: same.id.clone(),
            name: same.name.clone(),
        },
        None => MicFollow::Keep,
    }
}

impl MicFollow {
    /// Applies the change to the settings; true when something changed.
    pub fn apply(self, mic: &mut SavedMic) -> bool {
        match self {
            MicFollow::Keep => false,
            MicFollow::Name(n) => {
                mic.device_name = Some(n);
                true
            }
            MicFollow::Device { id, name } => {
                mic.device = Some(id);
                mic.device_name = Some(name);
                true
            }
        }
    }
}
