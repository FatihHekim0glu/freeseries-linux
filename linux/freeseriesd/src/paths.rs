//! Where the daemon keeps things, per instance (plan §3 "a dev build runs next to the installed one",
//! §11.1, §11.8, §15), plus atomic 0600 writes and the write throttle that settings and state use.
//!
//! The installed instance uses `freeseries`, the dev instance (`FREESERIES_INSTANCE=dev`) uses
//! `freeseries-dev` everywhere: node names, the runtime dir with the UI socket, config, state, cache,
//! and the MCP port. The two never share a file. XDG rule: a variable counts only when it is an
//! absolute path; otherwise the `$HOME` fallback applies.
//!
//! `write_atomic`, `WriteThrottle`, `settings_path` and `autoeq_index_path` come from the verified
//! pre-work `policy-settings-tray` (crate/src/paths.rs).

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Which copy of FreeSeries this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Instance {
    /// The installed app.
    Release,
    /// A development build next to it: other names everywhere, no HID writes, never opens the mic path.
    Dev,
}

impl Instance {
    /// `FREESERIES_INSTANCE`: unset or empty is the installed app, `dev` the development one.
    pub fn from_env() -> Result<Instance, String> {
        Self::parse(std::env::var("FREESERIES_INSTANCE").ok().as_deref())
    }

    pub fn parse(value: Option<&str>) -> Result<Instance, String> {
        match value.unwrap_or("") {
            "" => Ok(Instance::Release),
            "dev" => Ok(Instance::Dev),
            other => Err(format!(
                "FREESERIES_INSTANCE={other}: only \"dev\" (or nothing) is known"
            )),
        }
    }

    /// Directory names under the XDG dirs, and the prefix of every PipeWire node we create.
    pub fn dir_name(self) -> &'static str {
        match self {
            Instance::Release => "freeseries",
            Instance::Dev => "freeseries-dev",
        }
    }

    /// `freeseries.main`, `freeseries-dev.mic`, ...
    pub fn node_name(self, role: &str) -> String {
        format!("{}.{role}", self.dir_name())
    }

    /// As `hello` reports it.
    pub fn as_str(self) -> &'static str {
        match self {
            Instance::Release => "release",
            Instance::Dev => "dev",
        }
    }

    pub fn is_dev(self) -> bool {
        self == Instance::Dev
    }

    /// The MCP endpoint's port (plan §11.8), so both instances can listen at once.
    ///
    /// `FREESERIES_AGENT_PORT=<n>` moves the pair to `n` (installed) and `n + 1` (dev). It exists so that
    /// concurrent test runs on one host network do not fight over 47630/47631; nothing sets it in production.
    pub fn agent_port(self) -> u16 {
        let base = std::env::var("FREESERIES_AGENT_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .filter(|p| (1024..65535).contains(p))
            .unwrap_or(47630);
        match self {
            Instance::Release => base,
            Instance::Dev => base + 1,
        }
    }
}

/// XDG Base Directory rule: the variable counts only when it is an absolute path.
fn xdg(env: &dyn Fn(&str) -> Option<String>, var: &str, fallback: &str) -> Option<PathBuf> {
    match env(var) {
        Some(v) if Path::new(&v).is_absolute() => Some(PathBuf::from(v)),
        _ => env("HOME")
            .filter(|h| Path::new(h).is_absolute())
            .map(|h| PathBuf::from(h).join(fallback)),
    }
}

/// Every directory of one instance, resolved once at start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// `$XDG_RUNTIME_DIR/freeseries[-dev]`: the UI socket, the headset-owner flag. Mode 0700.
    pub runtime: PathBuf,
    /// `$XDG_CONFIG_HOME/freeseries[-dev]`: settings.json.
    pub config: PathBuf,
    /// `$XDG_STATE_HOME/freeseries[-dev]`: state.json, handback.json, logs/.
    pub state: PathBuf,
    /// `$XDG_CACHE_HOME/freeseries[-dev]`: the AutoEq index.
    pub cache: PathBuf,
}

impl Paths {
    pub fn from_env(instance: Instance) -> Result<Paths, String> {
        Self::with(&|k| std::env::var(k).ok(), instance)
    }

    /// `env` stands in for the environment (tests).
    pub fn with(env: &dyn Fn(&str) -> Option<String>, instance: Instance) -> Result<Paths, String> {
        let name = instance.dir_name();
        // No fallback for the runtime dir: a socket in a shared place would be worse than none, and every
        // systemd user session has it.
        let runtime = env("XDG_RUNTIME_DIR")
            .filter(|v| Path::new(v).is_absolute())
            .map(|v| PathBuf::from(v).join(name))
            .ok_or("XDG_RUNTIME_DIR is not set: freeseriesd needs a user session")?;
        let dir = |var, fallback| {
            xdg(env, var, fallback)
                .map(|d| d.join(name))
                .ok_or(format!("neither {var} nor HOME is set"))
        };
        Ok(Paths {
            runtime,
            config: dir("XDG_CONFIG_HOME", ".config")?,
            state: dir("XDG_STATE_HOME", ".local/state")?,
            cache: dir("XDG_CACHE_HOME", ".cache")?,
        })
    }

    /// The UI and CLI socket (plan §11.1).
    pub fn socket(&self) -> PathBuf {
        self.runtime.join("daemon.sock")
    }

    pub fn settings(&self) -> PathBuf {
        self.config.join("settings.json")
    }

    pub fn state_file(&self) -> PathBuf {
        self.state.join("state.json")
    }

    pub fn handback(&self) -> PathBuf {
        self.state.join("handback.json")
    }

    pub fn logs(&self) -> PathBuf {
        self.state.join("logs")
    }

    /// Written while this instance drives the headset; `headset-release` acts only when it exists (§10).
    pub fn headset_owner(&self) -> PathBuf {
        self.runtime.join("headset-owner")
    }

    pub fn autoeq_index(&self) -> PathBuf {
        self.cache.join("autoeq").join("INDEX.md")
    }
}

/// `$XDG_CONFIG_HOME/freeseries[-dev]/settings.json`, falling back to `$HOME/.config/...`.
pub fn settings_path_with(
    env: &dyn Fn(&str) -> Option<String>,
    instance: Instance,
) -> Option<PathBuf> {
    Some(
        xdg(env, "XDG_CONFIG_HOME", ".config")?
            .join(instance.dir_name())
            .join("settings.json"),
    )
}

/// `$XDG_CACHE_HOME/freeseries[-dev]/autoeq/INDEX.md`, falling back to `$HOME/.cache/...`.
pub fn autoeq_index_path_with(
    env: &dyn Fn(&str) -> Option<String>,
    instance: Instance,
) -> Option<PathBuf> {
    Some(
        xdg(env, "XDG_CACHE_HOME", ".cache")?
            .join(instance.dir_name())
            .join("autoeq")
            .join("INDEX.md"),
    )
}

pub fn settings_path(instance: Instance) -> Option<PathBuf> {
    settings_path_with(&|k| std::env::var(k).ok(), instance)
}

pub fn autoeq_index_path(instance: Instance) -> Option<PathBuf> {
    autoeq_index_path_with(&|k| std::env::var(k).ok(), instance)
}

/// Creates `dir` and its parents with mode 0700. An existing `dir` is narrowed to 0700 when it is ours.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    let meta = fs::metadata(dir)?;
    if meta.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Creates `path`'s directories with mode 0700.
pub fn ensure_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => {
            DirBuilder::new().recursive(true).mode(0o700).create(dir)
        }
        _ => Ok(()),
    }
}

/// Atomic replace: write a sibling temp file (mode 0600, `create_new`), fsync it, rename over `path`,
/// fsync the directory. A kill at any point leaves either the old or the new complete file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    ensure_parent(path)?;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("no file name"))?
        .to_string_lossy();
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = fs::remove_file(&tmp); // a leftover of a killed earlier run of the same pid
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(dir)?.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Removes the temp files `write_atomic` leaves when a writer is killed between create and rename
/// (`.settings.json.<pid>.tmp`, mode 0600; pre-work policy-settings-tray finding 10). Call once at start,
/// before the first write: the daemon is the only writer of its instance's files.
pub fn sweep_temps(path: &Path) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let prefix = format!(".{}.", name.to_string_lossy());
    let Ok(entries) = fs::read_dir(if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    }) else {
        return;
    };
    for e in entries.flatten() {
        let n = e.file_name();
        let n = n.to_string_lossy();
        let pid = n
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".tmp"));
        if pid.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
            let _ = fs::remove_file(e.path());
        }
    }
}

/// Coalesces bursts of changes into at most one write per `interval` (plan: 500 ms, so 30 patches/s cost
/// 2 writes/s). Pure bookkeeping: the daemon arms one main-loop timer for `deadline()`; no thread.
#[derive(Debug)]
pub struct WriteThrottle {
    interval: Duration,
    due: Option<Instant>,
}

impl WriteThrottle {
    pub fn new(interval: Duration) -> Self {
        Self {
            interval,
            due: None,
        }
    }
    /// A change happened. The first one after a write schedules the next write `interval` later.
    pub fn touch(&mut self, now: Instant) {
        self.due.get_or_insert(now + self.interval);
    }
    /// When to write next, if anything is pending.
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }
    /// True once, when the pending write is due. Call from the timer; then write the latest state.
    pub fn take_due(&mut self, now: Instant) -> bool {
        match self.due {
            Some(t) if now >= t => {
                self.due = None;
                true
            }
            _ => false,
        }
    }
    /// Shutdown: is there anything unwritten?
    pub fn take_pending(&mut self) -> bool {
        self.due.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn each_instance_has_its_own_names_everywhere() {
        let e = env(&[
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
            ("HOME", "/home/u"),
            ("XDG_STATE_HOME", "relative/is/ignored"),
        ]);
        let release = Paths::with(&e, Instance::Release).unwrap();
        assert_eq!(
            release.socket(),
            PathBuf::from("/run/user/1000/freeseries/daemon.sock")
        );
        assert_eq!(
            release.settings(),
            PathBuf::from("/home/u/.config/freeseries/settings.json")
        );
        assert_eq!(
            release.logs(),
            PathBuf::from("/home/u/.local/state/freeseries/logs")
        );
        assert_eq!(
            release.autoeq_index(),
            PathBuf::from("/home/u/.cache/freeseries/autoeq/INDEX.md")
        );
        let dev = Paths::with(&e, Instance::Dev).unwrap();
        assert_eq!(
            dev.socket(),
            PathBuf::from("/run/user/1000/freeseries-dev/daemon.sock")
        );
        assert_eq!(
            dev.handback(),
            PathBuf::from("/home/u/.local/state/freeseries-dev/handback.json")
        );
        assert_eq!(
            (Instance::Release.agent_port(), Instance::Dev.agent_port()),
            (47630, 47631)
        );
        assert_eq!(
            (
                Instance::Release.node_name("main"),
                Instance::Dev.node_name("mic")
            ),
            ("freeseries.main".into(), "freeseries-dev.mic".into())
        );
        assert_eq!(settings_path_with(&e, Instance::Dev), Some(dev.settings()));
        assert_eq!(
            autoeq_index_path_with(&e, Instance::Release),
            Some(release.autoeq_index())
        );
    }

    #[test]
    fn atomic_writes_are_private_and_leftovers_are_swept() {
        let dir = std::env::temp_dir().join(format!("fsd-paths-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let file = dir.join("sub").join("settings.json");
        write_atomic(&file, b"{}").unwrap();
        write_atomic(&file, b"{\"a\":1}").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"{\"a\":1}");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(file.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        for leftover in [".settings.json.123.tmp", ".settings.json.9.tmp"] {
            fs::write(file.with_file_name(leftover), b"secret").unwrap();
        }
        fs::write(file.with_file_name(".settings.json.x.tmp"), b"not ours").unwrap();
        fs::write(file.with_file_name(".state.json.5.tmp"), b"another file's").unwrap();
        sweep_temps(&file);
        let mut left: Vec<String> = fs::read_dir(file.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [".settings.json.x.tmp", ".state.json.5.tmp", "settings.json"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_throttle_writes_at_most_once_per_interval() {
        let t0 = Instant::now();
        let mut w = WriteThrottle::new(Duration::from_millis(500));
        assert_eq!(w.deadline(), None);
        for i in 0..30 {
            w.touch(t0 + Duration::from_millis(i * 33));
        }
        assert_eq!(
            w.deadline(),
            Some(t0 + Duration::from_millis(500)),
            "the first change of a burst sets the time"
        );
        assert!(!w.take_due(t0 + Duration::from_millis(499)));
        assert!(w.take_due(t0 + Duration::from_millis(500)));
        assert!(!w.take_due(t0 + Duration::from_millis(501)), "once");
        w.touch(t0 + Duration::from_millis(600));
        assert!(w.take_pending());
        assert!(!w.take_pending());
    }

    #[test]
    fn no_runtime_dir_no_daemon() {
        assert!(Paths::with(&env(&[("HOME", "/home/u")]), Instance::Release).is_err());
        assert!(
            Paths::with(
                &env(&[("XDG_RUNTIME_DIR", "run"), ("HOME", "/home/u")]),
                Instance::Release
            )
            .is_err()
        );
    }

    #[test]
    fn the_instance_comes_from_one_variable() {
        assert_eq!(Instance::parse(None), Ok(Instance::Release));
        assert_eq!(Instance::parse(Some("")), Ok(Instance::Release));
        assert_eq!(Instance::parse(Some("dev")), Ok(Instance::Dev));
        assert!(Instance::parse(Some("prod")).is_err());
    }
}
