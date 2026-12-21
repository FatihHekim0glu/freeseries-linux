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

/// What the dialog came to: a pick (`None` = cancelled), or no portal on this session at all.
pub enum Outcome {
    Picked(Option<PathBuf>),
    NoPortal,
}
type Done = Box<dyn FnOnce(Outcome)>;
thread_local! { static DONE: RefCell<HashMap<u64, Done>> = RefCell::new(HashMap::new()); }
static NEXT: AtomicU64 = AtomicU64::new(1);

/// A file-type filter of the dialog: a label and glob patterns (`*.txt`).
#[derive(Clone, Copy)]
pub struct Filter(pub &'static str, pub &'static [&'static str]);

/// Equalizer APO / Peace / AutoEq preset text, as the React import's `accept` list (`.txt`, any case).
pub const PRESET_FILES: Filter = Filter("Equalizer APO presets (.txt)", &["*.txt", "*.TXT"]);
/// A virtual-surround impulse response (HeSuVi layout wav, or SOFA).
pub const HRIR_FILES: Filter = Filter("Impulse responses (.wav, .sofa)", &["*.wav", "*.WAV", "*.sofa", "*.SOFA"]);

/// Pick one file to read, any type. `done(None)` when cancelled or when there is no portal.
pub fn open(title: &str, done: impl FnOnce(Option<PathBuf>) + 'static) {
    run("OpenFile", title, None, &[], Box::new(move |o| done(picked(o))));
}
fn picked(o: Outcome) -> Option<PathBuf> {
    match o {
        Outcome::Picked(p) => p,
        Outcome::NoPortal => None,
    }
}
/// Like `open_with`, but tells "there is no portal" (no bus, or nobody owns the portal's name) from a cancel.
pub fn open_checked(title: &str, filters: &[Filter], done: impl FnOnce(Outcome) + 'static) {
    run("OpenFile", title, None, filters, Box::new(done));
}
/// Pick one file to read, the dialog offering `filters` (the first is the one selected) and then "All files".
pub fn open_with(title: &str, filters: &[Filter], done: impl FnOnce(Option<PathBuf>) + 'static) {
    run("OpenFile", title, None, filters, Box::new(move |o| done(picked(o))));
}
/// Pick where to write `name`.
pub fn save(title: &str, name: &str, done: impl FnOnce(Option<PathBuf>) + 'static) {
    run("SaveFile", title, Some(name.to_string()), &[], Box::new(move |o| done(picked(o))));
}
/// The portal's `filters` option, `a(sa(us))`: (label, [(0 = glob, pattern)]), then the catch-all.
fn filter_list(filters: &[Filter]) -> Vec<(String, Vec<(u32, String)>)> {
    if filters.is_empty() {
        return Vec::new();
    }
    filters
        .iter()
        .map(|f| (f.0.to_string(), f.1.iter().map(|g| (0u32, g.to_string())).collect()))
        .chain(std::iter::once(("All files".to_string(), vec![(0u32, "*".to_string())])))
        .collect()
}

fn run(method: &'static str, title: &str, name: Option<String>, filters: &[Filter], done: Done) {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    DONE.with(|d| d.borrow_mut().insert(id, done));
    let title = title.to_string();
    let filters = filter_list(filters);
    let spawned = std::thread::Builder::new().name("fs-portal".into()).spawn(move || {
        let res = match ask(method, &title, name.as_deref(), filters) {
            Ok(p) => Outcome::Picked(p),
            Err(e) if no_portal(&e) => Outcome::NoPortal,
            Err(_) => Outcome::Picked(None),
        };
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(cb) = DONE.with(|d| d.borrow_mut().remove(&id)) {
                cb(res);
            }
        });
    });
    if spawned.is_err() {
        if let Some(cb) = DONE.with(|d| d.borrow_mut().remove(&id)) {
            cb(Outcome::Picked(None));
        }
    }
}

/// The D-Bus error of a missing portal (or a missing session bus): the dialog can never open here.
fn no_portal(e: &dbus::Error) -> bool {
    matches!(e.name(), Some("org.freedesktop.DBus.Error.ServiceUnknown" | "org.freedesktop.DBus.Error.NameHasNoOwner" | "org.freedesktop.DBus.Error.NoServer" | "org.freedesktop.DBus.Error.FileNotFound"))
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

fn ask(method: &str, title: &str, name: Option<&str>, filters: Vec<(String, Vec<(u32, String)>)>) -> Result<Option<PathBuf>, dbus::Error> {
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
    if !filters.is_empty() {
        options.insert("filters".into(), Variant(Box::new(filters) as Box<dyn RefArg>));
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
    fn filters_end_with_all_files() {
        assert!(filter_list(&[]).is_empty());
        let l = filter_list(&[PRESET_FILES]);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].1[0], (0, "*.txt".to_string()));
        assert_eq!(l[1].0, "All files");
    }

    #[test]
    fn uris_become_paths() {
        assert_eq!(uri_to_path("file:///home/a%20b/x.txt"), Some(PathBuf::from("/home/a b/x.txt")));
        assert_eq!(uri_to_path("http://x"), None);
    }
}
