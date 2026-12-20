//! owned by WP07: state.json: the channels, the mic setup, the last plan (Stage 1), written atomically.
//!
//! What exists in the graph is decided here: `install_device` and `add_channel_device` record what they
//! created, and every daemon start re-creates exactly that (plan §6.1, §9). Volumes are not stored: the
//! channel sinks' Props are restored by WirePlumber (D17).
//!
//! Main thread only. The file is small and changes rarely; the plan (Stage 1) can change at slider speed,
//! so its saves go through a `WriteThrottle` and one iteration hook.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use freeseries::engine::DeviceRole;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::daemon::{Daemon, ExitStage};
use crate::paths::{self, WriteThrottle};

const VERSION: u32 = 1;
/// The channel sinks in creation order: main first, then media, then chat (as on Windows).
pub const CHANNEL_ORDER: [DeviceRole; 3] = [DeviceRole::Main, DeviceRole::Media, DeviceRole::Chat];
/// At most one plan write per this long.
const PLAN_WRITE_INTERVAL: Duration = Duration::from_millis(500);

/// The file's content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Data {
    pub version: u32,
    /// The channel sinks that exist, in creation order.
    #[serde(deserialize_with = "known_channels")]
    pub channels: Vec<DeviceRole>,
    /// `freeseries.mic` is set up (the Mic page's "Create FreeSeries Mic").
    pub mic: bool,
    /// The last plan the UI computed (Stage 1; `null` once the daemon computes it itself).
    pub plan: Value,
}

/// Keeps the entries of "channels" that name a channel and drops the rest (a newer or hand-edited file).
fn known_channels<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<DeviceRole>, D::Error> {
    let raw: Vec<Value> = Deserialize::deserialize(d)?;
    Ok(raw
        .into_iter()
        .filter_map(|v| serde_json::from_value::<DeviceRole>(v).ok())
        .collect())
}

impl Default for Data {
    fn default() -> Data {
        Data {
            version: VERSION,
            channels: Vec::new(),
            mic: false,
            plan: Value::Null,
        }
    }
}

impl Data {
    /// Parses a file's bytes. Unknown fields are ignored; roles other than the three channels and
    /// duplicates are dropped, and the rest is put in `CHANNEL_ORDER`.
    pub fn parse(bytes: &[u8]) -> Result<Data, String> {
        let mut data: Data = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
        data.channels = CHANNEL_ORDER
            .into_iter()
            .filter(|r| data.channels.contains(r))
            .collect();
        data.version = VERSION;
        Ok(data)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = serde_json::to_vec_pretty(self).expect("state serialises");
        out.push(b'\n');
        out
    }

    /// The channel `add_channel_device` creates next: the first of main, media, chat that is missing.
    pub fn next_channel(&self) -> Option<DeviceRole> {
        CHANNEL_ORDER
            .into_iter()
            .find(|r| !self.channels.contains(r))
    }
}

struct Store {
    path: std::path::PathBuf,
    data: Data,
    throttle: WriteThrottle,
}

thread_local! {
    static STORE: RefCell<Option<Store>> = const { RefCell::new(None) };
}

/// Start-up (plan §4): loads the file; a missing one means nothing is set up yet, an unreadable one is
/// set aside as `state.json.bad` and replaced by an empty state.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let path = cx.paths.state_file();
    paths::sweep_temps(&path);
    let data = match std::fs::read(&path) {
        Ok(bytes) => Data::parse(&bytes).unwrap_or_else(|e| {
            log::warn!(
                "{}: {e}; keeping it as state.json.bad and starting empty",
                path.display()
            );
            let _ = std::fs::rename(&path, path.with_extension("json.bad"));
            Data::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::default(),
        Err(e) => {
            log::warn!("{}: {e}; starting empty", path.display());
            Data::default()
        }
    };
    log::info!(
        "state: channels {:?}, mic {}",
        data.channels.iter().map(|r| r.as_str()).collect::<Vec<_>>(),
        data.mic
    );
    STORE.with(|s| {
        *s.borrow_mut() = Some(Store {
            path,
            data,
            throttle: WriteThrottle::new(PLAN_WRITE_INTERVAL),
        })
    });

    cx.on_iteration(|| {
        STORE.with(|s| {
            let mut s = s.borrow_mut();
            let s = s.as_mut()?;
            if s.throttle.take_due(Instant::now()) {
                write(s);
            }
            s.throttle.deadline()
        })
    });
    cx.on_exit(ExitStage::Flush, |_| {
        STORE.with(|s| {
            if let Some(s) = s.borrow_mut().as_mut()
                && s.throttle.take_pending()
            {
                write(s);
            }
        })
    });
    Ok(())
}

fn write(s: &Store) {
    if let Err(e) = paths::write_atomic(&s.path, &s.data.to_bytes()) {
        log::error!("cannot write {}: {e}", s.path.display());
    }
}

/// Reads the state. Empty before `start`.
pub fn with<R>(f: impl FnOnce(&Data) -> R) -> R {
    STORE.with(|s| match s.borrow().as_ref() {
        Some(s) => f(&s.data),
        None => f(&Data::default()),
    })
}

/// Changes the state and writes it now (setup changes are rare and must survive a crash).
pub fn update(f: impl FnOnce(&mut Data)) {
    STORE.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(&mut s.data);
            write(s);
        }
    })
}

/// Records the last plan; written within `PLAN_WRITE_INTERVAL`.
pub fn set_plan(plan: Value) {
    STORE.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut()
            && s.data.plan != plan
        {
            s.data.plan = plan;
            s.throttle.touch(Instant::now());
        }
    })
}

pub fn plan() -> Value {
    with(|d| d.plan.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_normalising() {
        let d = Data {
            channels: vec![DeviceRole::Main, DeviceRole::Chat],
            mic: true,
            plan: serde_json::json!({"a": [1, 2.5]}),
            ..Data::default()
        };
        assert_eq!(Data::parse(&d.to_bytes()).unwrap(), d);
        let d = Data::parse(
            br#"{"channels":["chat","main","mic","main","media"],"mic":true,"extra":1}"#,
        )
        .unwrap();
        assert_eq!(
            d.channels,
            vec![DeviceRole::Main, DeviceRole::Media, DeviceRole::Chat]
        );
        assert_eq!(d.next_channel(), None);
        assert_eq!(Data::parse(b"{}").unwrap(), Data::default());
        assert!(Data::parse(b"{oops").is_err());
        let d = Data::parse(br#"{"channels":["bogus",7,"chat"],"mic":true}"#).unwrap();
        assert_eq!((d.channels, d.mic), (vec![DeviceRole::Chat], true));
    }

    #[test]
    fn next_channel_is_main_then_media_then_chat() {
        let mut d = Data::default();
        let mut seen = Vec::new();
        while let Some(r) = d.next_channel() {
            seen.push(r);
            d.channels.push(r);
        }
        assert_eq!(seen, CHANNEL_ORDER);
    }
}
