//! What a line on the UI socket means (plan §11.1): `hello`, `quit`, and every Tauri command, each in
//! the file of the work package that implements it (the table in §11.1). A handler answers at once
//! (`Handled::Now`), later from any thread (`Call::later`, then `Handled::Later`), or says the command
//! is not its own (`Handled::NotMine`), and the next file is asked.
//!
//! Arguments: the UI sends Tauri's camelCase names (`afterEq`) and only those count (the contract WP18
//! recorded: no snake_case alias). Handlers ask with the Rust name (`after_eq`); `Call::arg` looks up its
//! camelCase form. Typed structs use `#[serde(rename_all = "camelCase")]` with no alias.

pub mod agent;
pub mod apps;
pub mod compare;
pub mod defaults;
pub mod desktop;
pub mod engine;
pub mod headset;
pub mod info;
pub mod input;
pub mod mic;
pub mod settings;
pub mod setup;
pub mod spatial;
pub mod ui_devices;
pub mod ui_headset;
pub mod ui_s0;
pub mod ui_presets;
pub mod ui_s7;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use serde_json::{Value, json};

use crate::daemon::{ExitReason, Main, cx};
use crate::ipc::{self, ClientId, Peer};

/// The protocol `hello` reports; the thin client refuses a daemon it does not know.
pub const PROTOCOL: u32 = 1;

/// One request.
pub struct Call<'a> {
    pub cmd: &'a str,
    /// The `args` object (`Value::Null` when the request had none).
    pub args: &'a Value,
    pub client: ClientId,
    /// The `args` text as the client wrote it, key order and number spelling intact (`serde_json::Value`
    /// sorts keys). `None` when the request had no args or the `Call` was built by hand (tests).
    pub raw_args: Option<&'a RawValue>,
    id: &'a Value,
}

/// A handler's answer.
pub enum Handled {
    /// Not this file's command.
    NotMine,
    /// The reply.
    Now(Result<Value, String>),
    /// The reply, as JSON text that is sent unparsed (stored JSON keeps its key order).
    Raw(Result<Box<RawValue>, String>),
    /// A `Responder` from `Call::later` will reply.
    Later,
}

impl From<Result<Value, String>> for Handled {
    fn from(r: Result<Value, String>) -> Handled {
        Handled::Now(r)
    }
}

/// `after_eq` → `afterEq`, as Tauri renames command arguments.
pub fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for ch in name.chars() {
        if ch == '_' {
            upper = true;
        } else if upper {
            out.extend(ch.to_uppercase());
            upper = false;
        } else {
            out.push(ch);
        }
    }
    out
}

impl<'a> Call<'a> {
    pub fn new(cmd: &'a str, args: &'a Value, client: ClientId, id: &'a Value) -> Call<'a> {
        Call {
            cmd,
            args,
            client,
            raw_args: None,
            id,
        }
    }

    /// An argument by its Rust name, looked up as Tauri's camelCase form of it (`after_eq` finds
    /// `afterEq`; a snake_case key sent by a client is not an alias). `null` counts as absent.
    pub fn arg(&self, name: &str) -> Option<&'a Value> {
        let v = if name.contains('_') {
            self.args.get(camel(name))
        } else {
            self.args.get(name)
        };
        v.filter(|v| !v.is_null())
    }

    /// An argument converted to `T`; a missing one is an error unless `T` accepts `null` (`Option`).
    pub fn get<T: DeserializeOwned>(&self, name: &str) -> Result<T, String> {
        let v = self.arg(name).cloned().unwrap_or(Value::Null);
        serde_json::from_value(v).map_err(|e| format!("{}: argument {name}: {e}", self.cmd))
    }

    /// Who sent it, and its pid.
    pub fn peer(&self) -> Option<(Peer, u32)> {
        ipc::peer(self.client)
    }

    /// Replies later, from any thread. Return `Handled::Later` after taking it. A client that shuts
    /// down its side meanwhile still gets the reply (it stays until every `Responder` has answered).
    pub fn later(&self) -> Responder {
        ipc::owe(self.client);
        Responder {
            main: cx().main.clone(),
            client: self.client,
            id: self.id.clone(),
            sent: false,
        }
    }
}

/// A reply that comes later. Dropping it unanswered replies with an error, so the caller never hangs.
pub struct Responder {
    main: Main,
    client: ClientId,
    id: Value,
    sent: bool,
}

impl Responder {
    pub fn send(mut self, result: Result<Value, String>) {
        self.sent = true;
        let (client, id) = (self.client, std::mem::take(&mut self.id));
        if self.main.is_main_thread() {
            ipc::reply_owed(client, &id, result);
        } else {
            self.main.post(move || ipc::reply_owed(client, &id, result));
        }
    }

    pub fn ok(self, value: Value) {
        self.send(Ok(value))
    }

    pub fn err(self, error: impl Into<String>) {
        self.send(Err(error.into()))
    }
}

impl Drop for Responder {
    fn drop(&mut self) {
        if !self.sent {
            let (client, id) = (self.client, std::mem::take(&mut self.id));
            let error = Err("the command was dropped without a reply".to_string());
            if self.main.is_main_thread() {
                ipc::reply_owed(client, &id, error);
            } else {
                self.main.post(move || ipc::reply_owed(client, &id, error));
            }
        }
    }
}

/// Inert test hook: every area is owned now (Stage 2), so `hello` reports them all without it. It once needed all seven
/// `FREESERIES_*_FORCE` variables too (see `everything_forced`); alone it does nothing.
pub const OWNS_ALL_ENV: &str = "FREESERIES_OWNS_ALL";

/// How many areas there are (§15). The daemon owns them all in Stage 2; `app/src-tauri/src/linux_client.rs`
/// counts the same number in `hello.owns` to turn close into exit.
pub const AREAS: usize = 9;

/// True in Stage 2: the daemon runs every area, so the UI is only a window (started on demand, close = exit,
/// never launched hidden at login).
pub fn owns_all() -> bool {
    owns().len() == AREAS
}

/// The areas of the policy the daemon runs (§15): the UI skips its own code for these. Each flag is
/// its work package's `OWNED` constant; Stage 1 has none.
pub fn owns() -> Vec<&'static str> {
    use crate::policy;
    let all: [(&str, bool); AREAS] = [
        ("settings", policy::settings::OWNED),
        ("plan", policy::plan::OWNED),
        ("placement", policy::placement::OWNED),
        ("dial", policy::dial::OWNED),
        ("tray", policy::tray::OWNED),
        ("hotkeys", policy::actions::OWNED),
        ("screen", policy::screen::OWNED),
        ("agent", policy::agent::OWNED),
        ("autoeq", policy::autoeq::OWNED),
    ];
    // Tests of the finished Stage 2 (the real window closing for good, the budgets) run the daemon with
    // every area forced and this set, so what the UI sees is what the flipped daemon will say.
    let everything = everything_forced();
    all.into_iter()
        .filter(|(_, owned)| *owned || everything)
        .map(|(area, _)| area)
        .collect()
}

/// The test hook, honoured only when every area is really running: `FREESERIES_OWNS_ALL` AND each area's
/// `FREESERIES_<AREA>_FORCE` are set (so `hello.owns` can never claim areas that do not run, and the rule
/// that tray, hotkeys and agent need plan keeps holding). Read once, in a one-byte static.
fn everything_forced() -> bool {
    static FORCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| {
        std::env::var_os(OWNS_ALL_ENV).is_some()
            && [
                "PLAN",
                "AGENT",
                "PLACEMENT",
                "DIAL",
                "TRAY",
                "HOTKEYS",
                "SCREEN",
            ]
            .iter()
            .all(|a| std::env::var_os(format!("FREESERIES_{a}_FORCE")).is_some())
    })
}

/// One line from `client`. Returns the request id and the reply, or `None` when a `Responder` answers.
pub fn dispatch_line(client: ClientId, line: &[u8]) -> Option<(Value, Result<Value, String>)> {
    /// The envelope; `args` stays text until a handler asks for it (as `Value` below, or raw).
    #[derive(Deserialize)]
    struct Envelope<'a> {
        id: Option<Value>,
        cmd: Option<Value>,
        #[serde(borrow)]
        args: Option<&'a RawValue>,
    }
    let env: Envelope = match serde_json::from_slice(line) {
        Ok(v) => v,
        Err(e) => {
            // Valid JSON that is not an object (or has a bad `args`) is "no cmd", as before.
            return Some(match serde_json::from_slice::<Value>(line) {
                Ok(_) => (Value::Null, Err("no cmd".into())),
                Err(_) => (Value::Null, Err(format!("not JSON: {e}"))),
            });
        }
    };
    let id = env.id.unwrap_or(Value::Null);
    let Some(cmd) = env.cmd.as_ref().and_then(Value::as_str) else {
        return Some((id, Err("no cmd".into())));
    };
    let args: Value = match env.args {
        Some(raw) => serde_json::from_str(raw.get()).unwrap_or(Value::Null),
        None => Value::Null,
    };
    let mut call = Call::new(cmd, &args, client, &id);
    call.raw_args = env.args;
    match dispatch(&call) {
        Handled::Now(r) => Some((id, r)),
        Handled::Raw(r) => {
            ipc::reply_raw(client, &id, r);
            None
        }
        Handled::Later => None,
        Handled::NotMine => Some((id, Err(format!("unknown command: {cmd}")))),
    }
}

/// Asks the core, then every handler file in turn.
pub fn dispatch(call: &Call) -> Handled {
    type Handler = fn(&Call) -> Handled;
    const HANDLERS: &[Handler] = &[
        core,
        engine::handle,
        compare::handle,
        defaults::handle,
        setup::handle,
        apps::handle,
        mic::handle,
        headset::handle,
        input::handle,
        desktop::handle,
        agent::handle,
        info::handle,
        settings::handle,
        spatial::handle,
        ui_devices::handle,
        ui_presets::handle,
        ui_s7::handle,
        ui_headset::handle,
    ];
    for h in HANDLERS {
        match h(call) {
            Handled::NotMine => continue,
            done => return done,
        }
    }
    Handled::NotMine
}

/// `hello` and `quit`. `quit` is not in plan §11.1 (a recorded deviation, as in the ipc-protocol
/// pre-work): `freeseriesd ctl quit` ends the daemon the way the tray's Quit does (reply `null`, the
/// `quit` event to the window, the exit hooks, exit 0).
fn core(call: &Call) -> Handled {
    match call.cmd {
        "hello" => hello(call).into(),
        "quit" => {
            cx().exit(ExitReason::Quit);
            Handled::Now(Ok(Value::Null))
        }
        _ => Handled::NotMine,
    }
}

fn hello(call: &Call) -> Result<Value, String> {
    let peer = match call.arg("client").and_then(Value::as_str) {
        Some("ui") => Peer::Ui,
        Some("ctl") | None => Peer::Ctl,
        Some(other) => return Err(format!("hello: unknown client kind {other:?}")),
    };
    if let Err(first) = ipc::set_peer(call.client, peer) {
        // One window: the second launch raises the first (with the launcher's activation token).
        let token = call.arg("token").cloned().unwrap_or(Value::Null);
        let page = call.arg("page").cloned().unwrap_or(Value::Null);
        ipc::send_event(first, "raise", &json!({ "token": token, "page": page }));
        return Err("already-open".into());
    }
    let cx = cx();
    Ok(json!({
        "protocol": PROTOCOL,
        "platform": "linux",
        "instance": cx.instance.as_str(),
        "version": crate::VERSION,
        "commit": crate::COMMIT,
        "owns": owns(),
        "virtualMic": true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_found_by_their_tauri_name_only() {
        assert_eq!(camel("after_eq"), "afterEq");
        assert_eq!(camel("sample_rate_hz"), "sampleRateHz");
        assert_eq!(camel("id"), "id");
        let args = json!({ "afterEq": true, "id": "x", "gone": null, "both_ways": 1, "bothWays": 2, "snake_only": 3 });
        let id = json!(1);
        let call = Call::new("channel_spectrum", &args, 1, &id);
        assert_eq!(call.arg("after_eq"), Some(&json!(true)));
        assert_eq!(call.arg("id"), Some(&json!("x")));
        assert_eq!(call.arg("gone"), None);
        assert_eq!(
            call.arg("both_ways"),
            Some(&json!(2)),
            "the camelCase key is the argument"
        );
        assert_eq!(
            call.arg("snake_only"),
            None,
            "a snake_case key is refused (WP18 contract)"
        );
        assert_eq!(call.get::<bool>("after_eq"), Ok(true));
        assert_eq!(call.get::<Option<u32>>("missing"), Ok(None));
        assert!(
            call.get::<u32>("missing")
                .unwrap_err()
                .contains("argument missing")
        );
        let none = Value::Null;
        assert_eq!(Call::new("x", &none, 1, &id).arg("a"), None);
    }

    #[test]
    fn the_daemon_owns_the_areas_that_have_moved() {
        use crate::policy;
        // Const-driven, so flipping an area's `OWNED` (the Stage 2 flip) does not edit this test:
        // `owns()` is exactly the areas whose flag is true (no test env sets `FREESERIES_OWNS_ALL`).
        let flags = [
            ("settings", policy::settings::OWNED),
            ("plan", policy::plan::OWNED),
            ("placement", policy::placement::OWNED),
            ("dial", policy::dial::OWNED),
            ("tray", policy::tray::OWNED),
            ("hotkeys", policy::actions::OWNED),
            ("screen", policy::screen::OWNED),
            ("agent", policy::agent::OWNED),
            ("autoeq", policy::autoeq::OWNED),
        ];
        assert_eq!(flags.len(), AREAS);
        let owned: Vec<&str> = flags.iter().filter(|f| f.1).map(|f| f.0).collect();
        assert_eq!(owns(), owned);
        // Stage 2 proper is all nine: only then does the UI stop launching hidden.
        assert_eq!(owns_all(), owned.len() == AREAS);
    }

    #[test]
    fn bad_lines_get_error_replies() {
        let (id, r) = dispatch_line(1, b"{oops").unwrap();
        assert_eq!(id, Value::Null);
        assert!(r.unwrap_err().starts_with("not JSON"));
        let (id, r) = dispatch_line(1, br#"{"id":7,"args":{}}"#).unwrap();
        assert_eq!((id, r), (json!(7), Err("no cmd".to_string())));
    }
}
