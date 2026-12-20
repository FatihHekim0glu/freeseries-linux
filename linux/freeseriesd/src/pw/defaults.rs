//! owned by WP11: The default output: `default_output`, `make_default`, hand-back writes of `default.configured.audio.sink`.
//!
//! `PwDefaults: DefaultOutput` (plan §8, D14). Adopted from the verified pre-work `routing-defaults`
//! (`handles.rs`), on top of WP06's snapshot.
//!
//! - `get(role)` is the *effective* default, `default.audio.sink`, as `pw:<node.name>`: what WirePlumber
//!   plays to now. All three roles read the same key (D14).
//! - `set(role, id)` writes `default.configured.audio.sink` = `{"name":"<node.name>"}` (`Spa:String:JSON`)
//!   on the `default` metadata: no `wpctl`, no `pactl`. `hand_back` and `take_back` call it once per role;
//!   a write that repeats the configured value, or one still on its way (`Defaults::pending_sink`), is
//!   not sent again, so three roles make one write.
//! - Writes happen on the main loop (the only thread that may touch proxies): at once when called there
//!   (also in the exit hooks, when `Main::post` is closed), otherwise posted.

use std::rc::Rc;

use freeseries::default_output::{DefaultOutput, Role};

use super::metadata::{Which, name_json};
use super::registry::{Defaults, ID_PREFIX, Shared, lock};
use crate::daemon::{Daemon, Main, cx, try_cx};

/// The metadata key every role maps to.
pub const CONFIGURED_KEY: &str = "default.configured.audio.sink";

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips.
/// Nothing to do: the handle is built where it is used, and `follow` owns what happens when.
pub fn start(_cx: &Rc<Daemon>) -> Result<(), String> {
    Ok(())
}

/// `PwDefaults: DefaultOutput`. Reads the shared snapshot, writes through the main loop. Cheap to build
/// and `Send + Sync`; build it on the main thread (`PwDefaults::new`).
#[derive(Clone)]
pub struct PwDefaults {
    graph: Shared,
    main: Main,
}

impl PwDefaults {
    /// Main thread, after start-up has begun.
    pub fn new() -> PwDefaults {
        let cx = cx();
        PwDefaults {
            graph: cx.pw.graph.clone(),
            main: cx.main.clone(),
        }
    }

    /// The effective default as a node name, for callers that do not want the `pw:` form.
    pub fn effective(&self) -> Option<String> {
        lock(&self.graph).defaults.sink.clone()
    }
}

impl Default for PwDefaults {
    fn default() -> PwDefaults {
        PwDefaults::new()
    }
}

/// Decides whether `set(name)` has to write, and notes the write as pending. `Err` when the `default`
/// metadata is not there; `Ok(false)` when the value is already (or about to be) the configured one.
pub fn plan_set(d: &mut Defaults, name: &str) -> Result<bool, String> {
    if !d.bound {
        return Err("WirePlumber's default metadata is not there (is WirePlumber running?)".into());
    }
    let current = d.pending_sink.as_deref().or(d.configured_sink.as_deref());
    if current == Some(name) {
        return Ok(false);
    }
    d.pending_sink = Some(name.to_string());
    Ok(true)
}

/// The 7.1 sink standing in for `name` when that is Main and Main's Virtual surround is on and its sink is
/// there. Main thread only (the chains live there): elsewhere nothing is substituted.
pub fn surround_for_main(
    g: &super::registry::Snapshot,
    name: &str,
    on_main_thread: bool,
) -> Option<String> {
    if !on_main_thread || name != format!("{}.main", g.prefix) {
        return None;
    }
    let sink = super::spatial::sink_name(freeseries::engine::DeviceRole::Main)?;
    g.node_by_name(&sink)
        .is_some_and(|n| n.is_sink())
        .then_some(sink)
}

/// Sends the write. Main thread only. False when the metadata is not bound; the pending note is dropped then.
fn write(cx: &Daemon, name: &str) -> bool {
    let sent = cx
        .pw
        .with_metadata(Which::Default, |md| {
            md.set_property(
                0,
                CONFIGURED_KEY,
                Some("Spa:String:JSON"),
                Some(&name_json(name)),
            );
        })
        .is_some();
    if !sent {
        let mut g = lock(&cx.pw.graph);
        if g.defaults.pending_sink.as_deref() == Some(name) {
            g.defaults.pending_sink = None;
        }
    }
    sent
}

impl DefaultOutput for PwDefaults {
    fn get(&self, _role: Role) -> Option<String> {
        // Main's 7.1 sink is still Main to everything above this layer (the window's "Default" badge,
        // `list_outputs`, the hand-back compare): the surround is how Main plays, not another device.
        let g = lock(&self.graph);
        let n = g.defaults.sink.clone()?;
        let n = match super::routing::surround_channel(&g, &n) {
            Some(ch) if ch == format!("{}.main", g.prefix) => ch,
            _ => n,
        };
        Some(format!("{ID_PREFIX}{n}"))
    }

    fn set(&self, _role: Role, device: &str) -> Result<(), String> {
        let mut name = device
            .strip_prefix(ID_PREFIX)
            .ok_or_else(|| format!("{device} is not a PipeWire output"))?
            .to_string();
        {
            // Never to an output that is not there: WirePlumber would keep its history's pick (ours,
            // for it outranks a real sink) while `moved_to` claimed a hand-back (Windows' IPolicyConfig
            // refuses an inactive endpoint the same way).
            let mut g = lock(&self.graph);
            if !g.node_by_name(&name).is_some_and(|n| n.is_sink()) {
                return Err(format!("{device} is not an output that is present"));
            }
            // Main with its Virtual surround on: apps that follow the default play into the 7.1 sink, as
            // Windows' Atmos on the FreeSeries device covers every default app.
            if let Some(sink) = surround_for_main(&g, &name, self.main.is_main_thread()) {
                name = sink;
            }
            if !plan_set(&mut g.defaults, &name)? {
                return Ok(());
            }
        }
        if self.main.is_main_thread() {
            return if write(&cx(), &name) {
                Ok(())
            } else {
                Err("WirePlumber's default metadata is not there".into())
            };
        }
        let posted = self.main.post(move || {
            if let Some(cx) = try_cx()
                && !write(&cx, &name)
            {
                log::warn!(
                    "default output: the default metadata is gone, the write of {name} was dropped"
                );
            }
        });
        if posted {
            Ok(())
        } else {
            Err("the PipeWire main loop is gone".into())
        }
    }
}

#[allow(dead_code)]
fn _assert_handle_is_send_sync() {
    fn is<T: Send + Sync>() {}
    is::<PwDefaults>();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound() -> Defaults {
        Defaults {
            bound: true,
            ..Default::default()
        }
    }

    #[test]
    fn three_roles_make_one_write() {
        let mut d = bound();
        d.configured_sink = Some("test.headphones".into());
        assert_eq!(plan_set(&mut d, "freeseries.main"), Ok(true));
        assert_eq!(plan_set(&mut d, "freeseries.main"), Ok(false), "pending");
        assert_eq!(plan_set(&mut d, "freeseries.main"), Ok(false), "pending");
        // The echo arrives: the pending note is cleared by metadata.rs and the configured value is the same.
        d.pending_sink = None;
        d.configured_sink = Some("freeseries.main".into());
        assert_eq!(plan_set(&mut d, "freeseries.main"), Ok(false), "already so");
        assert_eq!(plan_set(&mut d, "test.speakers"), Ok(true));
    }

    #[test]
    fn no_metadata_no_write() {
        let mut d = Defaults::default();
        assert!(plan_set(&mut d, "x").is_err());
        assert_eq!(d.pending_sink, None);
    }
}
