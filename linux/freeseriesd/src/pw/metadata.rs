//! The two metadata objects the daemon reads (plan §6.3, §8; pre-work routing-defaults):
//!
//! - `default`: `default.audio.sink` (what WirePlumber uses now), `default.configured.audio.sink`
//!   (what a user or tool asked for), the sources, and per-stream `target.object` / `target.node`.
//!   Values of the defaults are `Spa:String:JSON` `{"name":"<node.name>"}`; targets are serials
//!   (`target.object`, `Spa:Id`) or node ids (`target.node`), "-1" meaning "follow the default".
//! - `settings`: `clock.rate` and `clock.force-rate`, the graph rate every output reports.
//!
//! A `None` key clears every key of its subject; for subject 0 of `default` that is both defaults.
//! When the `default` global goes away (WirePlumber restarting), everything it said is forgotten and
//! `bound` is false until the new one arrives. Writes (`set_property`) belong to WP10 and WP11; the
//! proxies live in `pw/mod.rs`.

use super::registry::{Snapshot, StreamTargets, Target};

/// Which metadata object a global is, by its `metadata.name`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Which {
    Default,
    Settings,
}

impl Which {
    pub fn from_name(name: &str) -> Option<Which> {
        match name {
            "default" => Some(Which::Default),
            "settings" => Some(Which::Settings),
            _ => None,
        }
    }
}

/// What a property event changed, for the observers in `pw/mod.rs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// `default.audio.sink` or `default.configured.audio.sink` (or the sources).
    Defaults,
    /// A stream's target, by its node id.
    Target(u32),
    /// The graph rate.
    Rate,
    Nothing,
}

/// `{"name":"x"}` (whitespace allowed) is "x"; anything else is nothing.
pub fn parse_name_json(value: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(value).ok()?;
    v.get("name")?.as_str().map(str::to_string)
}

/// The value written for a default: `{"name":"x"}`, type `Spa:String:JSON`.
pub fn name_json(name: &str) -> String {
    serde_json::json!({ "name": name }).to_string()
}

/// One property event (`subject`, `key`, `value`), applied to the snapshot.
pub fn apply(
    snap: &mut Snapshot,
    which: Which,
    subject: u32,
    key: Option<&str>,
    value: Option<&str>,
) -> Change {
    match which {
        Which::Default => apply_default(snap, subject, key, value),
        Which::Settings => apply_settings(snap, subject, key, value),
    }
}

fn apply_default(
    snap: &mut Snapshot,
    subject: u32,
    key: Option<&str>,
    value: Option<&str>,
) -> Change {
    let before = (
        snap.defaults.sink.clone(),
        snap.defaults.configured_sink.clone(),
    );
    let change = apply_default_inner(snap, subject, key, value);
    // The window's Devices and Setup pages show whether FreeSeries is the system default: tell them (the `devices`
    // event, coalesced by the ipc loop) instead of making them poll.
    if change == Change::Defaults
        && before
            != (
                snap.defaults.sink.clone(),
                snap.defaults.configured_sink.clone(),
            )
    {
        snap.dirty_devices = true;
    }
    change
}

fn apply_default_inner(
    snap: &mut Snapshot,
    subject: u32,
    key: Option<&str>,
    value: Option<&str>,
) -> Change {
    let d = &mut snap.defaults;
    match key {
        None if subject == 0 => {
            d.sink = None;
            d.configured_sink = None;
            d.source = None;
            d.configured_source = None;
            Change::Defaults
        }
        None => match d.targets.remove(&subject) {
            Some(_) => Change::Target(subject),
            None => Change::Nothing,
        },
        Some(k @ ("target.object" | "target.node")) => {
            let t = value.map(|v| Target::parse(k, v));
            let e = d.targets.entry(subject).or_default();
            if k == "target.object" {
                e.object = t;
            } else {
                e.node = t;
            }
            if *e == StreamTargets::default() {
                d.targets.remove(&subject);
            }
            Change::Target(subject)
        }
        Some(k) if subject == 0 => {
            let name = value.and_then(parse_name_json);
            match k {
                "default.audio.sink" => d.sink = name,
                "default.configured.audio.sink" => {
                    d.configured_sink = name;
                    d.pending_sink = None;
                }
                "default.audio.source" => d.source = name,
                "default.configured.audio.source" => d.configured_source = name,
                _ => return Change::Nothing,
            }
            Change::Defaults
        }
        Some(_) => Change::Nothing,
    }
}

fn apply_settings(
    snap: &mut Snapshot,
    subject: u32,
    key: Option<&str>,
    value: Option<&str>,
) -> Change {
    if subject != 0 {
        return Change::Nothing;
    }
    let rate = || value.and_then(|v| v.trim().trim_matches('"').parse::<u32>().ok());
    let before = snap.rate();
    match key {
        None => {
            snap.clock_rate = None;
            snap.clock_force_rate = None;
        }
        Some("clock.rate") => snap.clock_rate = rate(),
        Some("clock.force-rate") => snap.clock_force_rate = rate(),
        Some(_) => return Change::Nothing,
    }
    if snap.rate() != before {
        snap.dirty_devices = true;
        Change::Rate
    } else {
        Change::Nothing
    }
}

/// The metadata global went away: forget what it said.
pub fn removed(snap: &mut Snapshot, which: Which) {
    match which {
        // A pending write goes too: the new object will not echo what the old one was sent.
        Which::Default => {
            snap.dirty_devices |=
                snap.defaults.sink.is_some() || snap.defaults.configured_sink.is_some();
            snap.defaults = Default::default();
        }
        Which::Settings => {
            snap.clock_rate = None;
            snap.clock_force_rate = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_targets_and_clearing() {
        let mut s = Snapshot::new("freeseries");
        s.defaults.bound = true;
        assert_eq!(
            apply(
                &mut s,
                Which::Default,
                0,
                Some("default.audio.sink"),
                Some(r#"{ "name": "alsa_output.x" }"#)
            ),
            Change::Defaults
        );
        assert_eq!(
            s.take_dirty(),
            (true, false),
            "a new default sink is one `devices` nudge"
        );
        assert_eq!(
            apply(
                &mut s,
                Which::Default,
                0,
                Some("default.audio.source"),
                Some(r#"{ "name": "mic" }"#)
            ),
            Change::Defaults
        );
        assert_eq!(
            s.take_dirty(),
            (false, false),
            "a default source is not an output change"
        );
        s.defaults.pending_sink = Some("freeseries.main".into());
        apply(
            &mut s,
            Which::Default,
            0,
            Some("default.configured.audio.sink"),
            Some(&name_json("freeseries.main")),
        );
        assert_eq!(s.defaults.sink.as_deref(), Some("alsa_output.x"));
        assert_eq!(
            s.defaults.configured_sink.as_deref(),
            Some("freeseries.main")
        );
        assert_eq!(
            s.defaults.pending_sink, None,
            "the echo clears the pending write"
        );

        assert_eq!(
            apply(
                &mut s,
                Which::Default,
                77,
                Some("target.object"),
                Some("1234")
            ),
            Change::Target(77)
        );
        apply(&mut s, Which::Default, 77, Some("target.node"), Some("-1"));
        assert_eq!(
            s.defaults.targets[&77],
            StreamTargets {
                object: Some(Target::Serial(1234)),
                node: Some(Target::FollowDefault)
            }
        );
        apply(
            &mut s,
            Which::Default,
            78,
            Some("target.object"),
            Some("alsa_output.x"),
        );
        assert_eq!(
            s.defaults.targets[&78].object,
            Some(Target::Name("alsa_output.x".into()))
        );
        // Clearing one key keeps the other; clearing the subject drops it.
        apply(&mut s, Which::Default, 77, Some("target.object"), None);
        assert_eq!(s.defaults.targets[&77].object, None);
        assert_eq!(
            apply(&mut s, Which::Default, 77, None, None),
            Change::Target(77)
        );
        assert!(!s.defaults.targets.contains_key(&77));
        // A None key on subject 0 clears both defaults, not the targets.
        apply(&mut s, Which::Default, 0, None, None);
        assert_eq!(
            (s.defaults.sink.clone(), s.defaults.configured_sink.clone()),
            (None, None)
        );
        assert!(s.defaults.targets.contains_key(&78));
        // WirePlumber restarting forgets everything.
        removed(&mut s, Which::Default);
        assert!(!s.defaults.bound && s.defaults.targets.is_empty());
    }

    #[test]
    fn the_graph_rate_honours_a_forced_rate() {
        let mut s = Snapshot::new("freeseries");
        assert_eq!(s.rate(), 48_000);
        assert_eq!(
            apply(
                &mut s,
                Which::Settings,
                0,
                Some("clock.rate"),
                Some("44100")
            ),
            Change::Rate
        );
        assert_eq!(s.rate(), 44_100);
        apply(
            &mut s,
            Which::Settings,
            0,
            Some("clock.force-rate"),
            Some("96000"),
        );
        assert_eq!(s.rate(), 96_000);
        apply(
            &mut s,
            Which::Settings,
            0,
            Some("clock.force-rate"),
            Some("0"),
        );
        assert_eq!(s.rate(), 44_100, "0 means not forced");
        assert_eq!(
            apply(
                &mut s,
                Which::Settings,
                0,
                Some("clock.quantum"),
                Some("1024")
            ),
            Change::Nothing
        );
        removed(&mut s, Which::Settings);
        assert_eq!(s.rate(), 48_000);
    }
}
