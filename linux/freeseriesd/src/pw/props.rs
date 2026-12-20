//! owned by WP07: Props params: channel volumes and mute of our sinks, read and written as SPA pods.
//!
//! KDE's volume keys, the taskbar slider and `wpctl` all write `SPA_PARAM_Props` (`volume`,
//! `channelVolumes`, `mute`) on the channel sinks (D5, plan §6.4). A node param listener on the main loop
//! parses each update, and the result is stored in atomics the engine's RT thread reads without a lock:
//! `own(r) = mute ? 0 : volume x mean(channelVolumes)`, linear, the same scalar semantics as native.rs
//! `windows_gain`. Main's gain is `own(main)` alone; the other channels get `own(r) x own(main)`.
//!
//! Hand-off to the engine (WP09): a channel is `present` from the moment its node is created, with gain 1.0,
//! and the first Props events still say unity until WirePlumber has restored the saved volume (a few
//! hundred ms after a restart). A session that opens inside that window must not trust `GAINS` as the
//! user's setting: start each channel from gain 0 and ramp to `GAINS` (`chain::ramp`), so audio never
//! plays at full volume by accident.
//!
//! Everything here is allocation free on the reading side (`Gains`); the pod parser allocates and runs on
//! the main loop only.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use freeseries::engine::DeviceRole;
use libspa::pod::deserialize::PodDeserializer;
use libspa::pod::{Value, ValueArray};

// SPA_PROP_* (spa/param/props.h): the three keys the volume path uses.
const PROP_VOLUME: u32 = libspa_sys::SPA_PROP_volume;
const PROP_MUTE: u32 = libspa_sys::SPA_PROP_mute;
const PROP_CHANNEL_VOLUMES: u32 = libspa_sys::SPA_PROP_channelVolumes;

/// The most a gain may be: a slider above 100 % is allowed, an absurd value is not.
const MAX_GAIN: f32 = 4.0;

/// The channels whose volume the engine follows.
pub const CHANNELS: [DeviceRole; 3] = [DeviceRole::Main, DeviceRole::Media, DeviceRole::Chat];

fn slot(role: DeviceRole) -> Option<usize> {
    CHANNELS.iter().position(|r| *r == role)
}

/// What a Props param said. Only the fields it contained are `Some`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Update {
    pub volume: Option<f32>,
    pub mute: Option<bool>,
    /// The mean of `channelVolumes`.
    pub channel_volume: Option<f32>,
}

/// Parses a Props object pod. `None` when the bytes are not a pod or not an object.
pub fn parse(bytes: &[u8]) -> Option<Update> {
    let (_, value) = PodDeserializer::deserialize_any_from(bytes).ok()?;
    let Value::Object(object) = value else {
        return None;
    };
    let mut u = Update::default();
    for p in object.properties {
        match (p.key, p.value) {
            (PROP_VOLUME, Value::Float(v)) => u.volume = Some(v),
            (PROP_MUTE, Value::Bool(m)) => u.mute = Some(m),
            (PROP_CHANNEL_VOLUMES, Value::ValueArray(ValueArray::Float(v))) if !v.is_empty() => {
                u.channel_volume = Some(v.iter().sum::<f32>() / v.len() as f32);
            }
            _ => {}
        }
    }
    Some(u)
}

/// One sink's last known Props.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct State {
    pub volume: f32,
    pub mute: bool,
    pub channel_volume: f32,
}

impl Default for State {
    fn default() -> State {
        State {
            volume: 1.0,
            mute: false,
            channel_volume: 1.0,
        }
    }
}

fn clean(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, MAX_GAIN)
    } else {
        1.0
    }
}

impl State {
    pub fn apply(&mut self, u: Update) {
        if let Some(v) = u.volume {
            self.volume = clean(v);
        }
        if let Some(m) = u.mute {
            self.mute = m;
        }
        if let Some(v) = u.channel_volume {
            self.channel_volume = clean(v);
        }
    }

    /// The linear gain of this sink alone.
    pub fn own(&self) -> f32 {
        if self.mute {
            0.0
        } else {
            self.volume * self.channel_volume
        }
    }

    /// The slider position `wpctl` and KDE show: PipeWire's volumes are cubic.
    pub fn slider(&self) -> f32 {
        (self.volume * self.channel_volume).cbrt()
    }
}

/// The gains the engine reads. Lock free; written by the main loop only.
pub struct Gains {
    /// `volume x mean(channelVolumes)`, ignoring mute (f32 bits).
    level: [AtomicU32; 3],
    mute: [AtomicU32; 3],
    present: [AtomicU32; 3],
}

const ONE: u32 = 0x3F80_0000; // 1.0f32

/// The one set of gains (a channel that does not exist has gain 1.0 and is not `present`).
pub static GAINS: Gains = Gains::new();

impl Gains {
    const fn new() -> Gains {
        Gains {
            level: [
                AtomicU32::new(ONE),
                AtomicU32::new(ONE),
                AtomicU32::new(ONE),
            ],
            mute: [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)],
            present: [AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)],
        }
    }

    /// The channel's own volume, mute ignored (linear).
    pub fn level(&self, role: DeviceRole) -> f32 {
        slot(role).map_or(1.0, |i| f32::from_bits(self.level[i].load(Relaxed)))
    }

    pub fn muted(&self, role: DeviceRole) -> bool {
        slot(role).is_some_and(|i| self.mute[i].load(Relaxed) != 0)
    }

    /// The channel's own gain (linear): 0 when muted.
    pub fn own(&self, role: DeviceRole) -> f32 {
        if self.muted(role) {
            0.0
        } else {
            self.level(role)
        }
    }

    /// What the engine applies to the channel: main its own, the others own x main.
    pub fn effective(&self, role: DeviceRole) -> f32 {
        match role {
            DeviceRole::Main => self.own(role),
            _ => self.own(role) * self.own(DeviceRole::Main),
        }
    }

    pub fn present(&self, role: DeviceRole) -> bool {
        slot(role).is_some_and(|i| self.present[i].load(Relaxed) != 0)
    }

    pub(crate) fn set(&self, role: DeviceRole, s: &State) {
        if let Some(i) = slot(role) {
            self.level[i].store((s.volume * s.channel_volume).to_bits(), Relaxed);
            self.mute[i].store(s.mute as u32, Relaxed);
        }
    }

    pub(crate) fn set_present(&self, role: DeviceRole, present: bool) {
        if let Some(i) = slot(role) {
            self.present[i].store(present as u32, Relaxed);
            if !present {
                self.level[i].store(ONE, Relaxed);
                self.mute[i].store(0, Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libspa::pod::serialize::PodSerializer;
    use libspa::pod::{Object, Property};

    fn props(list: Vec<Property>) -> Vec<u8> {
        let object = Value::Object(Object {
            type_: libspa_sys::SPA_TYPE_OBJECT_Props,
            id: libspa_sys::SPA_PARAM_Props,
            properties: list,
        });
        PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &object)
            .unwrap()
            .0
            .into_inner()
    }

    #[test]
    fn parses_what_wireplumber_writes() {
        let bytes = props(vec![
            Property::new(PROP_VOLUME, Value::Float(1.0)),
            Property::new(PROP_MUTE, Value::Bool(true)),
            Property::new(
                PROP_CHANNEL_VOLUMES,
                Value::ValueArray(ValueArray::Float(vec![0.125, 0.375])),
            ),
            Property::new(
                libspa_sys::SPA_PROP_softVolumes,
                Value::ValueArray(ValueArray::Float(vec![1.0, 1.0])),
            ),
        ]);
        let u = parse(&bytes).unwrap();
        assert_eq!(
            u,
            Update {
                volume: Some(1.0),
                mute: Some(true),
                channel_volume: Some(0.25)
            }
        );
        let mut s = State::default();
        s.apply(u);
        assert_eq!(s.own(), 0.0, "mute gives 0");
        s.apply(Update {
            mute: Some(false),
            ..Update::default()
        });
        assert_eq!(s.own(), 0.25);
        assert!((s.slider() - 0.25f32.cbrt()).abs() < 1e-6);
    }

    #[test]
    fn partial_updates_keep_the_rest_and_junk_is_refused() {
        let mut s = State::default();
        s.apply(
            parse(&props(vec![Property::new(
                PROP_CHANNEL_VOLUMES,
                Value::ValueArray(ValueArray::Float(vec![0.5, 0.5])),
            )]))
            .unwrap(),
        );
        s.apply(parse(&props(vec![Property::new(PROP_VOLUME, Value::Float(0.5))])).unwrap());
        assert_eq!(s.own(), 0.25);
        s.apply(Update {
            volume: Some(f32::NAN),
            channel_volume: Some(1e9),
            mute: None,
        });
        assert_eq!((s.volume, s.channel_volume), (1.0, MAX_GAIN));
        assert_eq!(parse(&props(vec![])).unwrap(), Update::default());
        assert!(parse(b"not a pod").is_none());
        assert!(parse(&[]).is_none());
        let empty = props(vec![Property::new(
            PROP_CHANNEL_VOLUMES,
            Value::ValueArray(ValueArray::Float(vec![])),
        )]);
        assert_eq!(parse(&empty).unwrap().channel_volume, None);
    }

    #[test]
    fn main_is_master() {
        let g = Gains::new();
        let half = State {
            volume: 0.5,
            ..State::default()
        };
        g.set(DeviceRole::Main, &half);
        g.set(DeviceRole::Media, &half);
        assert_eq!(g.effective(DeviceRole::Main), 0.5);
        assert_eq!(g.effective(DeviceRole::Media), 0.25);
        assert_eq!(g.effective(DeviceRole::Chat), 0.5);
        assert_eq!(g.own(DeviceRole::Mic), 1.0);
        assert!(!g.present(DeviceRole::Main));
        g.set(DeviceRole::Main, &State { mute: true, ..half });
        assert_eq!(
            (
                g.effective(DeviceRole::Main),
                g.effective(DeviceRole::Media),
                g.level(DeviceRole::Main)
            ),
            (0.0, 0.0, 0.5)
        );
    }
}
