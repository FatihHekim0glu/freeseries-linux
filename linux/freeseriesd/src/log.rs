//! The daemon's log (plan §11.8): `$XDG_STATE_HOME/freeseries/logs/freeseries.log`, rotated at 1 MB
//! keeping 3 files as the Windows shell does, plus a 64 KiB in-memory ring of recent lines for the Log
//! page (`log_subscribe`, WP16). Stderr only when not under systemd (`JOURNAL_STREAM` unset), so a
//! service writes nothing twice.
//!
//! Nothing may log from the real-time thread: a line takes a lock, formats and writes a file.
//! The lines look like tauri-plugin-log's: `[2026-12-19][23:10:24][target][INFO] message`.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The file rotates once it would pass this size.
pub const MAX_FILE: u64 = 1_000_000;
/// `freeseries.log`, `.1` and `.2`.
pub const KEEP_FILES: usize = 3;
/// What the Log page can scroll back through.
pub const RING_BYTES: usize = 64 * 1024;
pub const FILE_NAME: &str = "freeseries.log";

type Tap = Box<dyn Fn(&str) + Send + Sync>;

struct Inner {
    dir: Option<PathBuf>,
    file: Option<File>,
    size: u64,
    /// `MAX_FILE`, smaller in tests.
    max: u64,
    /// Opening failed: say so once on stderr and stop trying.
    broken: bool,
    stderr: bool,
    ring: VecDeque<u8>,
}

struct Logger {
    level: log::LevelFilter,
    inner: Mutex<Inner>,
    tap: Mutex<Option<Tap>>,
}

static LOGGER: std::sync::OnceLock<Logger> = std::sync::OnceLock::new();

/// Starts logging for the daemon. `dir` is the logs directory (created 0700 on the first line); `None`
/// logs only to the ring and stderr. Level from `FREESERIES_LOG` (error, warn, info, debug, trace), info
/// by default. Call once, early, before threads exist.
pub fn init(dir: Option<&Path>) {
    let stderr = std::env::var_os("JOURNAL_STREAM").is_none();
    install(dir.map(Path::to_path_buf), stderr, level_from_env());
}

/// Short-lived command-line modes (`ctl`, `action`, `headset-release`): warnings and errors to stderr only.
pub fn init_cli() {
    install(None, true, log::LevelFilter::Warn);
}

fn level_from_env() -> log::LevelFilter {
    std::env::var("FREESERIES_LOG")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(log::LevelFilter::Info)
}

fn install(dir: Option<PathBuf>, stderr: bool, level: log::LevelFilter) {
    let logger = LOGGER.get_or_init(|| Logger {
        level,
        inner: Mutex::new(Inner {
            dir,
            file: None,
            size: 0,
            max: MAX_FILE,
            broken: false,
            stderr,
            ring: VecDeque::new(),
        }),
        tap: Mutex::new(None),
    });
    if log::set_logger(logger).is_ok() {
        log::set_max_level(level);
    }
    // A panic is the last thing worth having in the file (`panic=abort` in the packaged build).
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log::error!(target: "panic", "{info}");
        default(info);
    }));
}

/// Writes out anything buffered (the file is unbuffered today; this is the exit path's promise).
pub fn flush() {
    log::logger().flush();
}

/// Everything still in the ring, oldest first, one line per `\n`.
pub fn recent() -> String {
    let Some(l) = LOGGER.get() else {
        return String::new();
    };
    let inner = l.inner.lock().unwrap_or_else(|e| e.into_inner());
    let (a, b) = inner.ring.as_slices();
    let mut bytes = Vec::with_capacity(a.len() + b.len());
    bytes.extend_from_slice(a);
    bytes.extend_from_slice(b);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Called with every new line (without its `\n`) on the thread that logged it, after the line is
/// stored. WP16 posts it to the subscribed UI clients. `None` removes the tap. It must not log.
pub fn set_tap(tap: Option<Tap>) {
    if let Some(l) = LOGGER.get() {
        *l.tap.lock().unwrap_or_else(|e| e.into_inner()) = tap;
    }
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!(
            "[{}][{}][{}] {}",
            now_local(),
            record.target(),
            record.level(),
            record.args()
        );
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write(&line);
        if let Some(tap) = self.tap.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            tap(&line);
        }
    }

    fn flush(&self) {
        if let Some(f) = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .file
            .as_mut()
        {
            let _ = f.flush();
        }
    }
}

impl Inner {
    fn write(&mut self, line: &str) {
        push_ring(&mut self.ring, line, RING_BYTES);
        if self.stderr {
            let _ = writeln!(std::io::stderr().lock(), "{line}");
        }
        let len = line.len() as u64 + 1;
        if self.file.is_some() && self.size + len > self.max {
            self.file = None;
            if let Some(dir) = &self.dir {
                rotate(dir, KEEP_FILES);
            }
        }
        if self.file.is_none()
            && !self.broken
            && let Some(dir) = &self.dir
        {
            match open(dir) {
                Ok((f, size)) => {
                    self.file = Some(f);
                    self.size = size;
                }
                Err(e) => {
                    self.broken = true;
                    eprintln!(
                        "freeseriesd: cannot write the log in {}: {e}",
                        dir.display()
                    );
                }
            }
        }
        if let Some(f) = self.file.as_mut()
            && writeln!(f, "{line}").is_ok()
        {
            self.size += len;
        }
    }
}

fn open(dir: &Path) -> std::io::Result<(File, u64)> {
    crate::paths::ensure_private_dir(dir)?;
    let f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(dir.join(FILE_NAME))?;
    let size = f.metadata()?.len();
    Ok((f, size))
}

/// `freeseries.log` becomes `.1`, `.1` becomes `.2`, and so on; the oldest of `keep` files goes.
pub fn rotate(dir: &Path, keep: usize) {
    let name = |i: usize| {
        if i == 0 {
            dir.join(FILE_NAME)
        } else {
            dir.join(format!("{FILE_NAME}.{i}"))
        }
    };
    let _ = std::fs::remove_file(name(keep - 1));
    for i in (0..keep - 1).rev() {
        let _ = std::fs::rename(name(i), name(i + 1));
    }
}

/// Appends `line` and drops whole lines from the front until the ring holds at most `cap` bytes.
fn push_ring(ring: &mut VecDeque<u8>, line: &str, cap: usize) {
    let line = &line.as_bytes()[..line.len().min(cap - 1)];
    ring.extend(line);
    ring.push_back(b'\n');
    while ring.len() > cap {
        match ring.iter().position(|&b| b == b'\n') {
            Some(i) => drop(ring.drain(..=i)),
            None => ring.clear(),
        }
    }
}

/// `2026-12-19][23:10:24` in local time (the brackets between come from the caller's format).
fn now_local() -> String {
    // SAFETY: localtime_r only writes the tm we pass; time(NULL) has no preconditions.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}][{:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_whole_recent_lines_within_its_size() {
        let mut ring = VecDeque::new();
        for i in 0..100 {
            push_ring(&mut ring, &format!("line {i:03} {}", "x".repeat(20)), 200);
        }
        let text = String::from_utf8(ring.iter().copied().collect()).unwrap();
        assert!(text.len() <= 200, "{}", text.len());
        assert!(text.ends_with(&format!("line 099 {}\n", "x".repeat(20))));
        assert!(text.starts_with("line "), "only whole lines stay: {text:?}");
        // A line longer than the ring is cut, never kept beyond the cap.
        push_ring(&mut ring, &"y".repeat(500), 200);
        assert!(ring.len() <= 200);
    }

    #[test]
    fn rotation_keeps_three_files() {
        let dir = std::env::temp_dir().join(format!("fsd-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut inner = Inner {
            dir: Some(dir.clone()),
            file: None,
            size: 0,
            max: 1000,
            broken: false,
            stderr: false,
            ring: VecDeque::new(),
        };
        let line = "z".repeat(99); // 100 bytes with its newline: 10 per file
        for _ in 0..45 {
            inner.write(&line);
        }
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["freeseries.log", "freeseries.log.1", "freeseries.log.2"]
        );
        for n in &names {
            let size = std::fs::metadata(dir.join(n)).unwrap().len();
            assert!(size <= 1000, "{n}: {size}");
        }
        assert_eq!(
            std::fs::metadata(dir.join("freeseries.log")).unwrap().len(),
            500
        );
        assert_eq!(
            std::fs::metadata(dir.join("freeseries.log.2"))
                .unwrap()
                .len(),
            1000
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
