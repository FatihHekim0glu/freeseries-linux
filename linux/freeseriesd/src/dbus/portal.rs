//! The XDG GlobalShortcuts portal (plan §11.5; signatures from
//! `org.freedesktop.portal.GlobalShortcuts.xml` version 2 and `org.freedesktop.host.portal.Registry.xml`),
//! on the daemon's one libdbus connection. Every call is non-blocking and answered later.
//!
//! The flow, as verified against the real KDE portal (pre-work dbus-desktop):
//! 1. `Registry.Register("dev.freeseries.app")`, once per connection and before any other portal call (the
//!    daemon is a systemd service, not an `app-*.scope`, so the portal cannot infer the app id), and again
//!    whenever the portal name gets a new owner.
//! 2. `CreateSession` -> `Request.Response(0, {session_handle: s})`.
//! 3. `BindShortcuts(session, [(id, {description, preferred_trigger})], "", {handle_token})` ->
//!    `Response(0, {shortcuts: a(sa{sv})})`. On KDE the first call opens a dialog and the `Response` waits
//!    for the user with no timeout, so `set_hotkeys` must not block and switching off while it waits must
//!    answer the pending call. Closing the session cancels the dialog (`Response 1`).
//! 4. `Activated(session, id, timestamp, {})` -> the `hotkey` event (or, in Stage 2, the action).
//!
//! A shortcut is *refused* when the portal returned it unbound, or bound with an empty trigger: after a
//! cancelled dialog KDE keeps the shortcuts with key "none" and answers 0 with an empty
//! `trigger_description`. A key the user sets later arrives as `ShortcutsChanged`.
//!
//! The `Response` path is predicted from our unique name and the handle token, and its match rule is added
//! before the call, so the signal cannot race the reply.

use std::cell::RefCell;

use ::dbus::Message;
use ::dbus::arg::{ArgType, IterAppend, PropMap, Variant};
use ::dbus::strings::Signature;
use serde_json::{Value, json};

use super::conn::{add_match, conn, err_text, mcall, remove_match};
use crate::rpc::Responder;

pub const DEST: &str = "org.freedesktop.portal.Desktop";
pub const PATH: &str = "/org/freedesktop/portal/desktop";
pub const REGISTRY: &str = "org.freedesktop.host.portal.Registry";
pub const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
pub const REQUEST: &str = "org.freedesktop.portal.Request";
pub const SESSION: &str = "org.freedesktop.portal.Session";
pub const APP_ID: &str = "dev.freeseries.app";

/// (portal id = the Windows `hotkey` action, description, preferred trigger, the label `set_hotkeys`
/// reports when refused: byte-identical to the Windows `HOTKEYS` table).
pub const HOTKEYS: [(&str, &str, &str, &str); 3] = [
    (
        "previous-sound",
        "Previous sound",
        "CTRL+SHIFT+F9",
        "Ctrl+Shift+F9",
    ),
    (
        "next-sound",
        "Next sound",
        "CTRL+SHIFT+F10",
        "Ctrl+Shift+F10",
    ),
    ("bypass", "EQ on or off", "CTRL+SHIFT+F11", "Ctrl+Shift+F11"),
];

/// Where a refused shortcut gets its key.
pub const HINT: &str = "Set a key for FreeSeries in System Settings > Keyboard > Shortcuts (or bind `freeseriesd action <id>` to a key).";

/// `/org/freedesktop/portal/desktop/request/<sender>/<token>`, sender without ':' and with '.' -> '_'.
pub fn request_path(unique_name: &str, token: &str) -> String {
    format!(
        "{PATH}/request/{}/{token}",
        unique_name.trim_start_matches(':').replace('.', "_")
    )
}

pub fn response_rule(path: &str) -> String {
    format!("type='signal',interface='{REQUEST}',member='Response',path='{path}'")
}

pub fn shortcuts_rule() -> String {
    format!("type='signal',interface='{SHORTCUTS}'")
}

pub fn session_rule() -> String {
    format!("type='signal',interface='{SESSION}',member='Closed'")
}

pub fn register() -> Message {
    let mut m = mcall(DEST, PATH, REGISTRY, "Register");
    let mut ia = IterAppend::new(&mut m);
    ia.append(APP_ID);
    ia.append_dict(&Signature::from("s"), &Signature::from("v"), |_| {});
    m
}

fn tokens(ia: &mut IterAppend, pairs: &[(&str, &str)]) {
    ia.append_dict(&Signature::from("s"), &Signature::from("v"), |d| {
        for (k, v) in pairs {
            d.append_dict_entry(|e| {
                e.append(*k);
                e.append(Variant(*v));
            });
        }
    });
}

pub fn create_session(token: &str) -> Message {
    let mut m = mcall(DEST, PATH, SHORTCUTS, "CreateSession");
    tokens(
        &mut IterAppend::new(&mut m),
        &[("handle_token", token), ("session_handle_token", token)],
    );
    m
}

pub fn bind_shortcuts(session: &str, token: &str) -> Message {
    let mut m = mcall(DEST, PATH, SHORTCUTS, "BindShortcuts");
    let mut ia = IterAppend::new(&mut m);
    ia.append(::dbus::Path::from(session));
    ia.append_array(&Signature::from("(sa{sv})"), |a| {
        for (id, desc, trigger, _) in HOTKEYS {
            a.append_struct(|s| {
                s.append(id);
                s.append_dict(&Signature::from("s"), &Signature::from("v"), |d| {
                    d.append_dict_entry(|e| {
                        e.append("description");
                        e.append(Variant(desc));
                    });
                    d.append_dict_entry(|e| {
                        e.append("preferred_trigger");
                        e.append(Variant(trigger));
                    });
                });
            });
        }
    });
    ia.append(""); // no parent window: the daemon has none
    tokens(&mut ia, &[("handle_token", token)]);
    m
}

pub fn close_session(session: &str) -> Message {
    mcall(DEST, session, SESSION, "Close")
}

/// `Response(u, a{sv})` -> (code, session_handle) for CreateSession. The handle is `s` per the portal
/// ("erroneously implemented as s"); `o` is accepted too.
pub fn parse_session(msg: &Message) -> Option<(u32, Option<String>)> {
    let (code, results): (u32, PropMap) = msg.read2().ok()?;
    // A handle that is not an object path would panic in `Path::from` later (panic=abort): a failed call.
    let handle = results
        .get("session_handle")
        .and_then(|v| v.0.as_str())
        .and_then(|s| ::dbus::Path::new(s).ok())
        .map(|p| p.to_string());
    Some((code, handle))
}

/// `Response(u, a{sv})` -> (code, [(id, trigger_description)]) for BindShortcuts.
pub fn parse_bound(msg: &Message) -> Option<(u32, Vec<(String, String)>)> {
    let mut it = msg.iter_init();
    let code: u32 = it.read().ok()?;
    let mut out = Vec::new();
    let mut dict = it.recurse(ArgType::Array)?;
    while dict.arg_type() == ArgType::DictEntry {
        let mut entry = dict.recurse(ArgType::DictEntry)?;
        let key: String = entry.read().ok()?;
        if key == "shortcuts" {
            let mut var = entry.recurse(ArgType::Variant)?;
            let list: Vec<(String, PropMap)> = var.read().ok()?;
            for (id, props) in list {
                out.push((id, trigger_of(&props)));
            }
        }
        dict.next();
    }
    Some((code, out))
}

fn trigger_of(props: &PropMap) -> String {
    props
        .get("trigger_description")
        .and_then(|v| v.0.as_str())
        .unwrap_or("")
        .to_string()
}

/// `Activated(o session, s id, t timestamp, a{sv})` -> (session, id).
pub fn parse_activated(msg: &Message) -> Option<(String, String)> {
    let (session, id): (::dbus::Path, String) = msg.read2().ok()?;
    Some((session.to_string(), id))
}

/// `ShortcutsChanged(o session, a(sa{sv}))` -> (session, [(id, trigger_description)]).
pub fn parse_changed(msg: &Message) -> Option<(String, Vec<(String, String)>)> {
    let (session, list): (::dbus::Path, Vec<(String, PropMap)>) = msg.read2().ok()?;
    let list = list
        .into_iter()
        .map(|(id, p)| (id, trigger_of(&p)))
        .collect();
    Some((session.to_string(), list))
}

/// What a `Response` is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Session,
    Bind,
}

#[derive(Default)]
struct Hotkeys {
    want: bool,
    /// `Registry.Register` done on this connection for the current portal instance.
    registered: bool,
    /// A CreateSession or BindShortcuts flow is under way.
    busy: bool,
    /// Switched off while a call was outstanding (e.g. the KDE dialog was up): its answer is stale; when it
    /// arrives the session is dropped and, if hotkeys are wanted again, a new flow runs.
    stale: bool,
    session: Option<String>,
    seq: u32,
    /// Bumped whenever the portal gets a new owner: the callbacks of an older flow are ignored.
    generation: u32,
    waits: Vec<(String, Step)>,
    /// `set_hotkeys(true)` calls waiting for the flow to end.
    replies: Vec<Responder>,
    /// Bound with a key: (id, trigger_description).
    bound: Vec<(String, String)>,
    /// Bound without a key (KDE after a cancelled dialog): refused, with a hint.
    keyless: Vec<String>,
}

thread_local! {
    static HK: RefCell<Hotkeys> = RefCell::new(Hotkeys::default());
}

fn with<R>(f: impl FnOnce(&mut Hotkeys) -> R) -> R {
    HK.with(|h| f(&mut h.borrow_mut()))
}

/// Start-up (plan §4): `daemon::startup` calls it once, in order, after the registry roundtrips. Listens for
/// the portal's signals; nothing is asked of the portal until `set_hotkeys(true)`. Without a session bus
/// there is nothing to do (`set_hotkeys` then reports every shortcut refused).
pub fn start(_cx: &std::rc::Rc<crate::daemon::Daemon>) -> Result<(), String> {
    let Some(conn) = conn() else { return Ok(()) };
    conn.subscribe(&shortcuts_rule(), on_signal);
    conn.send(add_match(&session_rule()));
    conn.watch_owner(DEST, on_owner);
    Ok(())
}

/// The labels of the shortcuts that are not working, in `HOTKEYS` order.
fn refused(h: &Hotkeys) -> Vec<&'static str> {
    HOTKEYS
        .iter()
        .filter(|k| !h.bound.iter().any(|b| b.0 == k.0))
        .map(|k| k.3)
        .collect()
}

/// `set_hotkeys`: on opens (or keeps) a session and answers with the refused labels once the portal has
/// answered; off closes it and answers `[]` at once. Main loop only.
pub fn set_hotkeys(on: bool, reply: Responder) {
    if !on {
        with(|h| {
            h.want = false;
            // Closing the session also cancels a BindShortcuts dialog (KDE answers 1).
            if let (Some(s), Some(conn)) = (h.session.take(), conn()) {
                conn.call(close_session(&s), |_| {});
            }
            h.bound.clear();
            h.keyless.clear();
            h.stale = h.busy;
            // Earlier `on` calls still waiting for the portal are answered now, never lost.
            for r in std::mem::take(&mut h.replies) {
                r.err("hotkeys were switched off before the portal answered");
            }
        });
        reply.ok(json!([]));
        return;
    }
    let start = with(|h| {
        h.want = true;
        if h.busy {
            h.replies.push(reply);
            return false; // the running flow (or the restart after a stale one) answers
        }
        if h.session.is_some() {
            let refused = refused(h);
            reply.ok(json!(refused));
            return false;
        }
        h.replies.push(reply);
        h.busy = true;
        true
    });
    if start {
        flow_start();
    }
}

/// Without a session bus: every shortcut is refused.
pub fn all_refused() -> Value {
    json!(HOTKEYS.iter().map(|k| k.3).collect::<Vec<_>>())
}

fn flow_start() {
    let Some(conn) = conn() else {
        return fail("no session bus".into());
    };
    if with(|h| h.registered) {
        return flow_session();
    }
    let generation = with(|h| h.generation);
    conn.call(register(), move |r| {
        if with(|h| h.generation != generation) {
            return; // the portal changed under it: a newer flow owns the state
        }
        match r {
            Ok(_) => {}
            Err(e) if e.name() == Some("org.freedesktop.DBus.Error.ServiceUnknown") => {
                return fail("no portal on the bus".into());
            }
            // Older portals have no host Registry; the session still works where the app id can be found
            // another way.
            Err(e) => log::info!("hotkeys: Register: {}", err_text(&e)),
        }
        with(|h| h.registered = true);
        flow_session();
    });
}

/// Predicts the next request's `Response` path and listens for it before the call goes out.
fn next_request(step: Step) -> Option<(String, String)> {
    let conn = conn()?;
    let (token, path) = with(|h| {
        h.seq += 1;
        let token = format!("freeseries{}", h.seq);
        let path = request_path(&conn.unique_name(), &token);
        h.waits.push((path.clone(), step));
        (token, path)
    });
    conn.send(add_match(&response_rule(&path)));
    Some((token, path))
}

/// The returned handle should equal the predicted path; very old portals differ, follow them.
fn follow_handle(predicted: &str, generation: u32, r: super::conn::Reply) {
    // An older flow's answer: its waits were already dropped (and their rules removed) by `on_owner`.
    if with(|h| h.generation != generation) {
        return;
    }
    match r {
        Ok(m) => {
            if let Ok(handle) = m.read1::<::dbus::Path>()
                && &*handle != predicted
            {
                let actual = handle.to_string();
                if let Some(conn) = conn() {
                    conn.send(add_match(&response_rule(&actual)));
                    conn.send(remove_match(&response_rule(predicted)));
                }
                with(|h| {
                    for w in &mut h.waits {
                        if w.0 == predicted {
                            w.0 = actual.clone();
                        }
                    }
                });
            }
        }
        Err(e) => {
            with(|h| h.waits.retain(|w| w.0 != predicted));
            if let Some(conn) = conn() {
                conn.send(remove_match(&response_rule(predicted)));
            }
            fail(err_text(&e));
        }
    }
}

fn flow_session() {
    let (Some(conn), Some((token, path))) = (conn(), next_request(Step::Session)) else {
        return fail("no session bus".into());
    };
    let generation = with(|h| h.generation);
    conn.call(create_session(&token), move |r| {
        follow_handle(&path, generation, r)
    });
}

fn flow_bind(session: &str) {
    let (Some(conn), Some((token, path))) = (conn(), next_request(Step::Bind)) else {
        return fail("no session bus".into());
    };
    let generation = with(|h| h.generation);
    conn.call(bind_shortcuts(session, &token), move |r| {
        follow_handle(&path, generation, r)
    });
}

fn on_response(path: &str, m: &Message) {
    let Some(step) = with(|h| {
        let i = h.waits.iter().position(|w| w.0 == path)?;
        Some(h.waits.swap_remove(i).1)
    }) else {
        return;
    };
    let conn = conn();
    if let Some(conn) = &conn {
        conn.send(remove_match(&response_rule(path)));
    }
    if with(|h| std::mem::take(&mut h.stale)) {
        // Switched off while this was outstanding: drop what it made, and start over if wanted again.
        if let (Step::Session, Some((0, Some(session))), Some(conn)) =
            (step, parse_session(m), &conn)
        {
            conn.call(close_session(&session), |_| {});
        }
        let again = with(|h| {
            h.busy = h.want;
            h.want
        });
        if again {
            flow_start();
        }
        return;
    }
    match step {
        Step::Session => match parse_session(m) {
            Some((0, Some(session))) => {
                with(|h| h.session = Some(session.clone()));
                flow_bind(&session);
            }
            other => fail(format!("CreateSession answered {other:?}")),
        },
        Step::Bind => {
            match parse_bound(m) {
                Some((0, bound)) => set_bound(bound),
                // 1 = the user cancelled the dialog: everything is refused.
                Some((code, _)) => {
                    log::info!("hotkeys: BindShortcuts answered {code}");
                    set_bound(Vec::new());
                }
                None => set_bound(Vec::new()),
            }
            answer();
        }
    }
}

/// KDE answers 0 with an EMPTY `trigger_description` for shortcuts it registered without a key (the first
/// dialog was cancelled; later sessions get no dialog). Those never fire: refused, with a hint.
fn set_bound(bound: Vec<(String, String)>) {
    let (keyed, keyless): (Vec<_>, Vec<_>) = bound.into_iter().partition(|(_, t)| !t.is_empty());
    if !keyless.is_empty() {
        let ids: Vec<&str> = keyless.iter().map(|(id, _)| id.as_str()).collect();
        log::info!(
            "hotkeys: registered without a key ({}): {HINT}",
            ids.join(",")
        );
    }
    with(|h| {
        h.bound = keyed;
        h.keyless = keyless.into_iter().map(|(id, _)| id).collect();
    });
}

/// `ShortcutsChanged` carries the shortcuts whose properties changed, not all of them.
fn merge_changed(changed: Vec<(String, String)>) {
    with(|h| {
        for (id, trigger) in changed {
            if !HOTKEYS.iter().any(|k| k.0 == id) {
                continue;
            }
            h.bound.retain(|b| b.0 != id);
            h.keyless.retain(|k| *k != id);
            if trigger.is_empty() {
                h.keyless.push(id);
            } else {
                h.bound.push((id, trigger));
            }
        }
    });
}

/// The `hotkeys` event: what is bound (with the real `trigger_description`) and what is refused.
fn announce() {
    crate::ipc::emit("hotkeys", &state());
}

/// The payload of the `hotkeys` event as of now (`hotkeys_state`): a window that opens after the bind
/// never saw the event. Built from the same state `announce` reads, so it is always the last announced.
pub fn state() -> Value {
    let (bound, refused, hint) = with(|h| {
        let bound: Vec<Value> = h
            .bound
            .iter()
            .map(|(id, t)| json!({ "id": id, "trigger": t }))
            .collect();
        (bound, refused(h), !h.keyless.is_empty())
    });
    let mut data = json!({ "bound": bound, "refused": refused });
    if hint {
        data["hint"] = json!(HINT);
    }
    data
}

/// The flow ended: answer every waiting `set_hotkeys(true)` with the refused labels.
fn answer() {
    let (replies, refused) = with(|h| {
        h.busy = false;
        h.stale = false;
        (std::mem::take(&mut h.replies), refused(h))
    });
    for r in replies {
        r.ok(json!(refused));
    }
    announce();
}

fn fail(why: String) {
    log::info!("hotkeys: {why}");
    with(|h| {
        h.session = None;
        h.bound.clear();
        h.keyless.clear();
    });
    answer();
}

/// The portal name got a new owner (or none): a new instance knows nothing about us.
fn on_owner(old: &str, new: &str) {
    // D-Bus activation: the bus announces the new owner before the activated portal answers our queued
    // `Register`. That flow is still the right one; a second would bind twice and leak a session.
    if old.is_empty() && !new.is_empty() && with(|h| h.busy) {
        return;
    }
    let (stale_waits, want) = with(|h| {
        h.generation = h.generation.wrapping_add(1);
        h.registered = false;
        h.session = None;
        h.busy = false;
        h.stale = false;
        (std::mem::take(&mut h.waits), h.want)
    });
    if let Some(conn) = conn() {
        for (path, _) in stale_waits {
            conn.send(remove_match(&response_rule(&path)));
        }
    }
    if !want {
        return;
    }
    if new.is_empty() {
        // Gone with no successor (yet): nothing is bound any more, and a `set_hotkeys` waiting for a
        // Response would otherwise never be answered.
        fail("the portal went away".into());
    } else {
        with(|h| h.busy = true);
        flow_start();
    }
}

fn on_signal(m: &Message) {
    let iface = m.interface();
    let member = m.member();
    let (Some(iface), Some(member)) = (iface.as_deref(), member.as_deref()) else {
        return;
    };
    match (iface, member) {
        (REQUEST, "Response") => {
            if let Some(path) = m.path() {
                on_response(&path, m);
            }
        }
        (SHORTCUTS, "Activated") => {
            if let Some((session, id)) = parse_activated(m) {
                let ours = with(|h| h.want && h.session.as_deref() == Some(session.as_str()));
                if ours {
                    crate::rpc::input::fire(&id);
                }
            }
        }
        (SHORTCUTS, "ShortcutsChanged") => {
            if let Some((session, list)) = parse_changed(m)
                && with(|h| h.session.as_deref() == Some(session.as_str()))
            {
                // A key the user set later (or removed) in the system settings. The portal sends only the
                // shortcuts that changed, so they are merged into what is known.
                merge_changed(list);
                announce();
            }
        }
        (SESSION, "Closed") => {
            if let Some(path) = m.path() {
                let ours = with(|h| {
                    let ours = h.session.as_deref() == Some(&*path);
                    if ours {
                        h.session = None;
                        h.bound.clear();
                    }
                    ours
                });
                if ours {
                    log::info!("hotkeys: the portal closed the session");
                    announce();
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbus::conn::signature_of;

    #[test]
    fn the_request_path_follows_the_portal_rules() {
        assert_eq!(
            request_path(":1.42", "freeseries1"),
            "/org/freedesktop/portal/desktop/request/1_42/freeseries1"
        );
    }

    #[test]
    fn the_calls_have_the_portal_signatures() {
        assert_eq!(signature_of(&register()), "sa{sv}");
        assert_eq!(signature_of(&create_session("t")), "a{sv}");
        assert_eq!(
            signature_of(&bind_shortcuts("/org/x/session/1", "t")),
            "oa(sa{sv})sa{sv}"
        );
        assert_eq!(create_session("t").destination().as_deref(), Some(DEST));
    }

    #[test]
    fn the_labels_are_the_windows_table() {
        let labels: Vec<&str> = HOTKEYS.iter().map(|k| k.3).collect();
        assert_eq!(
            labels,
            ["Ctrl+Shift+F9", "Ctrl+Shift+F10", "Ctrl+Shift+F11"]
        );
        let ids: Vec<&str> = HOTKEYS.iter().map(|k| k.0).collect();
        assert_eq!(ids, ["previous-sound", "next-sound", "bypass"]);
    }

    #[test]
    fn an_empty_trigger_is_refused_with_a_hint() {
        set_bound(vec![
            ("previous-sound".into(), "Ctrl+Shift+F9".into()),
            ("next-sound".into(), String::new()),
        ]);
        let (refused, keyless) = with(|h| (refused(h), h.keyless.clone()));
        assert_eq!(refused, ["Ctrl+Shift+F10", "Ctrl+Shift+F11"]);
        assert_eq!(keyless, ["next-sound"]);
        set_bound(Vec::new());
    }

    #[test]
    fn a_changed_shortcut_is_merged_without_replacing_the_others() {
        set_bound(vec![
            ("next-sound".into(), "Ctrl+Shift+F10".into()),
            ("bypass".into(), String::new()),
        ]);
        merge_changed(vec![
            ("bypass".into(), "Meta+B".into()),
            ("not-ours".into(), "X".into()),
        ]);
        assert_eq!(with(|h| refused(h)), ["Ctrl+Shift+F9"]);
        merge_changed(vec![("next-sound".into(), String::new())]);
        assert_eq!(with(|h| refused(h)), ["Ctrl+Shift+F9", "Ctrl+Shift+F10"]);
        set_bound(Vec::new());
    }
}
