//! xdg-desktop-portal FileChooser (open / save) over D-Bus without GTK: libdbus like the daemon, on a short-lived
//! thread that blocks in the D-Bus socket until the user answers (no timer, no polling). The answer comes back to
//! the UI thread: `portal::open("Import preset", |path| ..)`, `portal::save("Export", "preset.txt", |path| ..)`.
use dbus::arg::{PropMap, RefArg, Variant};
use dbus::blocking::Connection;
use dbus::message::MatchRule;
use dbus::Message;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

type Done = Box<dyn FnOnce(Option<PathBuf>)>;
thread_local! { static DONE: RefCell<HashMap<u64, Done>> = RefCell::new(HashMap::new()); }
static NEXT: AtomicU64 = AtomicU64::new(1);

/// Pick one file to read. `done(None)` when cancelled or when there is no portal.
pub fn open(title: &str, done: impl FnOnce(Option<PathBuf>) + 'static) {
    run("OpenFile", title, None, Box::new(done));
}
/// Pick where to write `name`.
pub fn save(title: &str, name: &str, done: impl FnOnce(Option<PathBuf>) + 'static) {
    run("SaveFile", title, Some(name.to_string()), Box::new(done));
}

fn run(method: &'static str, title: &str, name: Option<String>, done: Done) {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    DONE.with(|d| d.borrow_mut().insert(id, done));
    let title = title.to_string();
    let spawned = std::thread::Builder::new().name("fs-portal".into()).spawn(move || {
        let res = ask(method, &title, name.as_deref()).ok().flatten();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(cb) = DONE.with(|d| d.borrow_mut().remove(&id)) {
                cb(res);
            }
        });
    });
    if spawned.is_err() {
        if let Some(cb) = DONE.with(|d| d.borrow_mut().remove(&id)) {
            cb(None);
        }
    }
}

/// `file:///a%20b` -> /a b
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    let b = rest.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 3 <= b.len() {
            if let Ok(v) = u8::from_str_radix(&rest[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).ok().map(PathBuf::from)
}

fn ask(method: &str, title: &str, name: Option<&str>) -> Result<Option<PathBuf>, dbus::Error> {
    let conn = Connection::new_session()?;
    let sender = conn.unique_name().trim_start_matches(':').replace('.', "_");
    let token = format!("fsui{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let request = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let answer: std::sync::Arc<std::sync::Mutex<Option<Option<PathBuf>>>> = Default::default();
    let a = answer.clone();
    // Subscribe before the call: the portal may answer at once.
    conn.add_match(MatchRule::new_signal("org.freedesktop.portal.Request", "Response").with_path(request.clone()), move |_: (), _, msg| {
        let mut it = msg.iter_init();
        let code: u32 = it.read().unwrap_or(2);
        let results: PropMap = it.read().unwrap_or_default();
        let path = (code == 0)
            .then(|| results.get("uris").and_then(|v| v.0.as_iter().and_then(|mut i| i.next().and_then(|s| s.as_str().and_then(uri_to_path)))))
            .flatten();
        *a.lock().unwrap() = Some(path);
        false
    })?;
    let mut options: PropMap = HashMap::new();
    options.insert("handle_token".into(), Variant(Box::new(token) as Box<dyn RefArg>));
    if let Some(n) = name {
        options.insert("current_name".into(), Variant(Box::new(n.to_string()) as Box<dyn RefArg>));
    }
    let msg = Message::new_method_call("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.FileChooser", method)
        .map_err(|e| dbus::Error::new_custom("org.freedesktop.DBus.Error.Failed", &e))?
        .append3("", title, options);
    conn.channel().send_with_reply_and_block(msg, Duration::from_secs(10))?;
    // Block until the answer: the user may take minutes; process() sleeps in poll() meanwhile.
    while answer.lock().unwrap().is_none() {
        conn.process(Duration::from_secs(3600))?;
    }
    let got = answer.lock().unwrap().take().flatten();
    Ok(got)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uris_become_paths() {
        assert_eq!(uri_to_path("file:///home/a%20b/x.txt"), Some(PathBuf::from("/home/a b/x.txt")));
        assert_eq!(uri_to_path("http://x"), None);
    }
}
