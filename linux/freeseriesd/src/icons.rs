//! owned by WP10: App icons for `app_icon`: freedesktop icon-theme lookup, sent as data URLs.
//!
//! The key is what `audio_apps` reports as `path` (plan §7): `application.icon-name`, else the portal app
//! id (Flatpak), else `application.id`, else the binary, else the application name. Lookup order:
//! 1. the `.desktop` file, found in `applications/` of `XDG_DATA_HOME` and every `XDG_DATA_DIRS` entry
//!    (Flatpak and Snap exports included) by file name (the app id), then by `StartupWMClass`, then by the
//!    `Exec` basename, last by the `Name=` entry (a Flatpak app that sets only `application.name`); its
//!    `Icon=` is the icon name (or an absolute path);
//! 2. the icon name through the KDE icon theme (`[Icons] Theme` of the kdeglobals cascade: user, `kdedefaults/`, `XDG_CONFIG_DIRS`, else `breeze`; and that theme's `Inherits`),
//!    then `hicolor`, then `/usr/share/pixmaps`, at 32 px, then 48 px, then scalable, then whatever else
//!    the theme has (the UI scales it);
//! 3. with no `.desktop` file, the key itself is tried as an icon name.
//!
//! Deviation from §7: no lookup map is kept. A direct probe by file name finds almost every app; the
//! rare fallback scans the `.desktop` files once for that call and frees everything at its end, then
//! `malloc_trim`s. Nothing stays resident between calls, which is what dropping the map on UI disconnect
//! was for.
//!
//! The result is `data:image/png;base64,...` or `data:image/svg+xml;base64,...`. XPM is not read.

use std::fs;
use std::path::{Path, PathBuf};

/// Icons above this size are skipped (a scalable icon with embedded bitmaps can be megabytes).
const MAX_ICON_BYTES: u64 = 256 * 1024;
/// A `.desktop` file above this size is not an application entry.
const MAX_DESKTOP_BYTES: u64 = 64 * 1024;
/// Sizes tried in order: the plan's 32 then 48, then others as a last resort.
const SIZES: [u32; 8] = [32, 48, 24, 64, 128, 256, 22, 16];

/// Where to look. `from_env` is the real one; tests build their own.
#[derive(Debug, Clone, Default)]
pub struct Dirs {
    /// `$XDG_DATA_HOME` then `$XDG_DATA_DIRS`, with Flatpak's per-user export dir; each holds
    /// `applications/` and `icons/`.
    pub data: Vec<PathBuf>,
    /// Extra icon roots: `~/.icons`.
    pub icons: Vec<PathBuf>,
    /// `/usr/share/pixmaps` (and its siblings under the data dirs).
    pub pixmaps: Vec<PathBuf>,
    /// The KDE icon theme (`kdeglobals` cascade, else `breeze`).
    pub theme: Option<String>,
}

impl Dirs {
    pub fn from_env() -> Dirs {
        Dirs::with(&|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    }

    pub fn with(env: &dyn Fn(&str) -> Option<String>) -> Dirs {
        let home = env("HOME").map(PathBuf::from);
        let mut data = Vec::new();
        if let Some(d) = env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
        {
            data.push(d);
        }
        if let Some(h) = &home {
            data.push(h.join(".local/share/flatpak/exports/share"));
        }
        let system = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        data.extend(
            system
                .split(':')
                .filter(|d| !d.is_empty())
                .map(PathBuf::from),
        );
        data.push(PathBuf::from("/var/lib/flatpak/exports/share"));
        let mut seen = Vec::new();
        data.retain(|d| {
            let fresh = !seen.contains(d);
            seen.push(d.clone());
            fresh
        });
        // KConfig's cascade, first one that sets a theme wins: the user's kdeglobals, Plasma's
        // `kdedefaults/kdeglobals` (where the look-and-feel puts the theme), then `$XDG_CONFIG_DIRS`.
        let config = env("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home.as_ref().map(|h| h.join(".config")));
        let mut files: Vec<PathBuf> = config
            .iter()
            .flat_map(|c| [c.join("kdeglobals"), c.join("kdedefaults/kdeglobals")])
            .collect();
        files.extend(
            env("XDG_CONFIG_DIRS")
                .unwrap_or_else(|| "/etc/xdg".into())
                .split(':')
                .filter(|d| !d.is_empty())
                .map(|d| Path::new(d).join("kdeglobals")),
        );
        let theme = files
            .iter()
            .find_map(|f| {
                fs::read_to_string(f)
                    .ok()
                    .and_then(|t| ini_value(&t, "Icons", "Theme"))
            })
            .unwrap_or_else(|| "breeze".into());
        let mut pixmaps: Vec<PathBuf> = data.iter().map(|d| d.join("pixmaps")).collect();
        pixmaps.push(PathBuf::from("/usr/share/pixmaps"));
        Dirs {
            icons: home.map(|h| vec![h.join(".icons")]).unwrap_or_default(),
            data,
            pixmaps,
            theme: Some(theme),
        }
    }
}

/// The value of `key` in `[section]` of an ini-style text (`.desktop`, `kdeglobals`, `index.theme`).
/// Localised keys (`Name[de]`) are not matched, since `key` is exact.
fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            inside = name == section;
        } else if inside
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            let v = v.trim();
            return (!v.is_empty()).then(|| v.to_string());
        }
    }
    None
}

/// What a `.desktop` entry says about itself that the lookup needs.
struct Entry {
    icon: String,
}

/// (icon, StartupWMClass, Exec basename, Name)
type Parsed = (String, Option<String>, Option<String>, Option<String>);

fn read_entry(path: &Path) -> Option<Parsed> {
    if fs::metadata(path).ok()?.len() > MAX_DESKTOP_BYTES {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let icon = ini_value(&text, "Desktop Entry", "Icon")?;
    let wm_class = ini_value(&text, "Desktop Entry", "StartupWMClass");
    let exec = ini_value(&text, "Desktop Entry", "Exec").and_then(|e| exec_basename(&e));
    let name = ini_value(&text, "Desktop Entry", "Name");
    Some((icon, wm_class, exec, name))
}

/// `env FOO=1 /usr/bin/firefox %u` is "firefox": the first word that is not `env` or an assignment.
fn exec_basename(exec: &str) -> Option<String> {
    let mut words = exec.split_whitespace().map(|w| w.trim_matches('"'));
    let word = words.find(|w| *w != "env" && !w.contains('=') && !w.starts_with('-'))?;
    Path::new(word)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
}

/// The desktop entry for `key`, by file name first.
fn find_entry(dirs: &Dirs, key: &str) -> Option<Entry> {
    if key.is_empty() || key.contains('/') {
        return None;
    }
    for d in &dirs.data {
        let apps = d.join("applications");
        // `org.mozilla.firefox.desktop`, and a lowercase spelling (`Firefox` is saved as application.id on some apps).
        for name in [key.to_string(), key.to_lowercase()] {
            if let Some((icon, ..)) = read_entry(&apps.join(format!("{name}.desktop"))) {
                return Some(Entry { icon });
            }
        }
    }
    // Slow path: StartupWMClass or the Exec basename, across every entry (also subdirectories, which
    // KDE and GNOME use for vendor prefixes: `kde4/`, `org.kde.`).
    let lower = key.to_lowercase();
    let mut by_exec = None;
    let mut by_name = None;
    for d in &dirs.data {
        let mut stack = vec![d.join("applications")];
        let mut depth_guard = 0;
        while let Some(dir) = stack.pop() {
            depth_guard += 1;
            if depth_guard > 64 {
                break;
            }
            let Ok(read) = fs::read_dir(&dir) else {
                continue;
            };
            for e in read.flatten() {
                let path = e.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|x| x == "desktop")
                    && let Some((icon, wm, exec, name)) = read_entry(&path)
                {
                    if wm.is_some_and(|w| w.to_lowercase() == lower) {
                        return Some(Entry { icon });
                    }
                    if by_exec.is_none() && exec.is_some_and(|x| x.to_lowercase() == lower) {
                        by_exec = Some(Entry { icon });
                    } else if by_name.is_none() && name.is_some_and(|n| n.to_lowercase() == lower) {
                        by_name = Some(Entry { icon });
                    }
                }
            }
        }
    }
    by_exec.or(by_name)
}

/// The theme names to search: the KDE theme, its `Inherits`, then `hicolor`.
fn theme_chain(dirs: &Dirs) -> Vec<String> {
    let mut chain: Vec<String> = Vec::new();
    let mut queue: Vec<String> = dirs.theme.iter().cloned().collect();
    while let Some(t) = queue.pop() {
        if chain.contains(&t) || chain.len() > 8 {
            continue;
        }
        let inherits = roots(dirs)
            .find_map(|r| fs::read_to_string(r.join(&t).join("index.theme")).ok())
            .and_then(|text| ini_value(&text, "Icon Theme", "Inherits"));
        chain.push(t);
        // Pushed in reverse so that the first inherited theme is searched first.
        queue.extend(
            inherits
                .iter()
                .flat_map(|i| i.split(','))
                .rev()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        );
    }
    if !chain.iter().any(|t| t == "hicolor") {
        chain.push("hicolor".into());
    }
    chain
}

/// The directories that hold theme directories.
fn roots(dirs: &Dirs) -> impl Iterator<Item = PathBuf> + '_ {
    dirs.icons
        .iter()
        .cloned()
        .chain(dirs.data.iter().map(|d| d.join("icons")))
}

/// Candidate files for `name` in one theme directory, in preference order.
fn theme_candidates(theme: &Path, name: &str) -> Vec<PathBuf> {
    fn sized(out: &mut Vec<PathBuf>, theme: &Path, name: &str, size: u32) {
        // hicolor and Adwaita: `32x32/apps/x.png`; Breeze: `apps/32/x.svg`; some: `32/apps/x.png`.
        for ext in ["png", "svg"] {
            out.push(theme.join(format!("{size}x{size}/apps/{name}.{ext}")));
            out.push(theme.join(format!("apps/{size}/{name}.{ext}")));
            out.push(theme.join(format!("{size}/apps/{name}.{ext}")));
        }
    }
    let mut out = Vec::new();
    for size in &SIZES[..2] {
        sized(&mut out, theme, name, *size);
    }
    out.push(theme.join(format!("scalable/apps/{name}.svg")));
    out.push(theme.join(format!("apps/scalable/{name}.svg")));
    for size in &SIZES[2..] {
        sized(&mut out, theme, name, *size);
    }
    out
}

/// A readable icon file of a supported kind and size.
fn usable(path: &Path) -> Option<&'static str> {
    let mime = match path.extension()?.to_str()? {
        "png" => "image/png",
        "svg" => "image/svg+xml",
        _ => return None,
    };
    let meta = fs::metadata(path).ok()?;
    (meta.is_file() && meta.len() > 0 && meta.len() <= MAX_ICON_BYTES).then_some(mime)
}

/// The icon file for an icon name (or an absolute path).
fn find_icon(dirs: &Dirs, name: &str) -> Option<(PathBuf, &'static str)> {
    if name.starts_with('/') {
        let path = PathBuf::from(name);
        if let Some(mime) = usable(&path) {
            return Some((path, mime));
        }
        // `Icon=/usr/share/pixmaps/x` without an extension, or an XPM: fall through to the base name.
        let stem = path.file_stem()?.to_str()?.to_string();
        return find_icon(dirs, &stem);
    }
    if name.contains("..") {
        return None;
    }
    for theme in theme_chain(dirs) {
        for root in roots(dirs) {
            for candidate in theme_candidates(&root.join(&theme), name) {
                if let Some(mime) = usable(&candidate) {
                    return Some((candidate, mime));
                }
            }
        }
    }
    for dir in &dirs.pixmaps {
        for ext in ["png", "svg"] {
            let candidate = dir.join(format!("{name}.{ext}"));
            if let Some(mime) = usable(&candidate) {
                return Some((candidate, mime));
            }
        }
    }
    None
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard base64 with padding (the only user of it in the daemon, so no crate).
pub fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(B64[(n >> 18) as usize & 63] as char);
        out.push(B64[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            B64[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// The data URL of the icon for `key`, or `None` when nothing was found.
pub fn lookup_in(dirs: &Dirs, key: &str) -> Option<String> {
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    let found = match find_entry(dirs, key) {
        Some(entry) => find_icon(dirs, &entry.icon).or_else(|| find_icon(dirs, key)),
        None => find_icon(dirs, key),
    };
    let (path, mime) = found?;
    let bytes = fs::read(path).ok()?;
    Some(format!("data:{mime};base64,{}", base64(&bytes)))
}

/// `lookup_in` with the environment's directories; returns the freed memory to the OS afterwards.
pub fn lookup(key: &str) -> Option<String> {
    let url = lookup_in(&Dirs::from_env(), key);
    // SAFETY: plain libc call; the lookup's scratch (file lists, the file's bytes) is freed by now.
    unsafe { libc::malloc_trim(0) };
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_vectors() {
        for (input, want) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64(input.as_bytes()), want);
        }
    }

    #[test]
    fn a_desktop_name_finds_the_entry_when_nothing_else_matches() {
        let root = std::env::temp_dir().join(format!("fs-icons-name-{}", std::process::id()));
        let apps = root.join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(
            apps.join("org.x.Player.desktop"),
            "[Desktop Entry]\nName=Cool Player\nIcon=player-icon\nExec=flatpak run org.x.Player\n",
        )
        .unwrap();
        let hit = find_entry(
            &Dirs {
                data: vec![root.clone()],
                ..Dirs::default()
            },
            "cool player",
        );
        assert_eq!(hit.map(|e| e.icon).as_deref(), Some("player-icon"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn exec_lines_give_the_program() {
        assert_eq!(
            exec_basename("/usr/bin/firefox %u").as_deref(),
            Some("firefox")
        );
        assert_eq!(
            exec_basename("env GDK_BACKEND=x11 \"/opt/Discord/Discord\"").as_deref(),
            Some("Discord")
        );
        assert_eq!(
            exec_basename("flatpak run --branch=stable org.x.App").as_deref(),
            Some("flatpak")
        );
    }

    #[test]
    fn ini_values_come_from_their_section() {
        let t = "[Other]\nIcon=no\n[Desktop Entry]\nName=A\nName[de]=B\nIcon = yes\n";
        assert_eq!(
            ini_value(t, "Desktop Entry", "Icon").as_deref(),
            Some("yes")
        );
        assert_eq!(ini_value(t, "Desktop Entry", "Name").as_deref(), Some("A"));
        assert_eq!(ini_value(t, "Desktop Entry", "Missing"), None);
    }
}
