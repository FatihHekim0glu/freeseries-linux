//! owned by WP23: AutoEq database logic of `app/src/api.ts` (`parseAutoEqIndex`, `githubAutoEq`) and the name search in
//! `App.tsx`/`views.tsx`, for a daemon that keeps NOTHING resident: the index text lives in a file under
//! `$XDG_CACHE_HOME`, and every lookup streams it line by line (4 KiB buffer, no entry list).
//! Network access is the `curl` binary (plan: no TLS stack in the daemon).

use std::cell::RefCell;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use freeseries::eq::Preset;

use super::jsnum::{encode_uri_component, is_js_space};
use crate::daemon::{Daemon, ExitStage, try_cx};

/// This area runs in the daemon (`hello.owns`, plan §15).
pub const OWNED: bool = true;

pub const DEFAULT_BASE: &str =
    "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results";
/// Tests point this at a `file://` directory.
pub const BASE_ENV: &str = "FREESERIES_AUTOEQ_BASE";

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Entry {
    pub name: String,
    /// Already percent-encoded in INDEX.md ("oratory1990/over-ear/Sennheiser%20HD%20650"); used as is.
    pub path: String,
    pub source: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EntryRef<'a> {
    pub name: &'a str,
    pub source: &'a str,
    pub path: &'a str,
}

impl EntryRef<'_> {
    pub fn to_owned(self) -> Entry {
        Entry {
            name: self.name.to_owned(),
            source: self.source.to_owned(),
            path: self.path.to_owned(),
        }
    }
}

fn is_term(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}')
}

/// One line against `/^- \[(.+?)\]\(\.\/(.+?)\)\s+by\s+(.+)$/` with JS backtracking order. `line` holds no terminator.
pub fn parse_line(line: &str) -> Option<EntryRef<'_>> {
    let body = line.strip_prefix("- [")?;
    let mut from = 0;
    // (.+?) lazily: the shortest name (at least one char) followed by "](./".
    while let Some(rel) = body[from..].find("](./") {
        let p = from + rel;
        from = p + 1;
        if p == 0 {
            continue;
        }
        let after = &body[p + 4..];
        // (.+?)\) lazily: the shortest path (>= 1 char) such that ")" is followed by \s+ by \s+ (.+) to the end.
        let mut q_from = 0;
        while let Some(qrel) = after[q_from..].find(')') {
            let q = q_from + qrel;
            q_from = q + 1;
            if q == 0 {
                continue;
            }
            let rest = &after[q + 1..];
            let ws = rest.len() - rest.trim_start_matches(is_js_space).len();
            if ws == 0 {
                continue;
            }
            let Some(tail) = rest[ws..].strip_prefix("by") else {
                continue;
            };
            let run = tail.len() - tail.trim_start_matches(is_js_space).len();
            if run == 0 {
                continue;
            }
            // (.+)$ needs one char: the text after the whitespace run, or (run >= 2) the run's last char.
            let raw = if run < tail.len() {
                &tail[run..]
            } else if run >= 2 {
                let last = tail.chars().next_back().unwrap();
                &tail[tail.len() - last.len_utf8()..]
            } else {
                continue;
            };
            let source = raw.trim_matches(is_js_space);
            return Some(EntryRef {
                name: &body[..p],
                path: &after[..q],
                source,
            });
        }
    }
    None
}

/// `parseAutoEqIndex` over text already in memory.
pub fn parse_index(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for line in text.split(is_term) {
        if let Some(e) = parse_line(line) {
            out.push(e.to_owned());
        }
    }
    out
}

/// Calls `f` for every entry of the stream, in file order, without keeping any of them. `f` returns false to stop.
pub fn for_each_entry(
    mut r: impl BufRead,
    mut f: impl FnMut(EntryRef<'_>) -> bool,
) -> io::Result<()> {
    let mut buf = String::new();
    loop {
        buf.clear();
        if r.read_line(&mut buf)? == 0 {
            return Ok(());
        }
        for line in buf.split(is_term) {
            if let Some(e) = parse_line(line)
                && !f(e)
            {
                return Ok(());
            }
        }
    }
}

/// `query.toLowerCase().split(/\s+/).filter(Boolean)`.
pub fn query_words(query: &str) -> Vec<String> {
    query
        .to_lowercase()
        .split(is_js_space)
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The names matching every word of `query` (case-insensitive substring), first `limit` in file order.
/// The agent tool uses 20, the Devices page 40. An empty query matches everything (as in the UI, which
/// gates on 2 typed characters before it searches).
pub fn search(r: impl BufRead, query: &str, limit: usize) -> io::Result<Vec<String>> {
    let words = query_words(query);
    let mut found = Vec::new();
    if limit == 0 {
        return Ok(found);
    }
    let mut lower = String::new();
    for_each_entry(r, |e| {
        lower.clear();
        lower.push_str(&e.name.to_lowercase());
        if words.iter().all(|w| lower.contains(w.as_str())) {
            found.push(e.name.to_owned());
        }
        found.len() < limit
    })?;
    Ok(found)
}

/// `index.find(e => e.name === name)`: the first entry with exactly this name.
pub fn find(r: impl BufRead, name: &str) -> io::Result<Option<Entry>> {
    let mut hit = None;
    for_each_entry(r, |e| {
        if e.name == name {
            hit = Some(e.to_owned());
            false
        } else {
            true
        }
    })?;
    Ok(hit)
}

pub fn base_url() -> String {
    std::env::var(BASE_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE.to_owned())
}

pub fn index_url(base: &str) -> String {
    format!("{base}/INDEX.md")
}

/// `${AUTOEQ}/${entry.path}/${encodeURIComponent(entry.name)}%20ParametricEQ.txt`
pub fn preset_url(base: &str, path: &str, name: &str) -> String {
    format!(
        "{base}/{path}/{}%20ParametricEQ.txt",
        encode_uri_component(name)
    )
}

// ---- downloads: `curl` as a child of the main loop ------------------------------------------------------

/// The index is refreshed weekly (the UI fetches it once per run).
pub const INDEX_TTL: Duration = Duration::from_secs(7 * 24 * 3600);
/// After a failed index download the next request waits this long before it tries again.
pub const RETRY_AFTER: Duration = Duration::from_secs(60);
/// A download that has not finished by then is killed (curl's own `--max-time` is 30 s).
pub const TIMEOUT: Duration = Duration::from_secs(40);
/// Slack after [`TIMEOUT`] before the loop wakes to kill an overdue download.
const KILL_SLACK: Duration = Duration::from_millis(50);
const INDEX_MAX: u64 = 16 << 20;
const PRESET_MAX: u64 = 1 << 20;

/// Is the cached index younger than `ttl`?
pub fn cache_fresh(path: &Path, ttl: Duration) -> bool {
    path.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age < ttl)
}

fn curl(url: &str, tmp: &Path, max_bytes: u64) -> Command {
    let mut c = Command::new("curl");
    // Only https and file URLs, redirects only to https; the body is bounded.
    // `-g` (--globoff): an index path with `[..]` or `{..}` is a path, not a URL range to expand.
    c.args([
        "-fsSLg",
        "--max-time",
        "30",
        "--proto",
        "=https,file",
        "--proto-redir",
        "=https",
        "--max-filesize",
        &max_bytes.to_string(),
        "-o",
    ])
    .arg(tmp)
    .arg(url)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::piped());
    c
}

/// Where `exec-child` lives: the daemon's own binary, or the test binary's stand-in set by [`set_exec_child_exe`].
static EXEC_CHILD_EXE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// For tests, whose own executable is not the daemon.
pub fn set_exec_child_exe(path: PathBuf) {
    let _ = EXEC_CHILD_EXE.set(path);
}

/// Wraps `cmd` as `<daemon> exec-child <ppid> -- <cmd>` (empty signal mask, parent-death signal). Without
/// a daemon binary to start through (a test or tool), `cmd` runs as it is.
fn trampoline(cmd: Command) -> Command {
    let exe = EXEC_CHILD_EXE.get().cloned().or_else(|| {
        std::env::current_exe()
            .ok()
            .filter(|p| p.file_name().is_some_and(|n| n == "freeseriesd"))
    });
    let Some(exe) = exe else {
        return cmd;
    };
    let mut c = Command::new(exe);
    c.arg(crate::pw::spatial::EXEC_CHILD)
        .arg(std::process::id().to_string())
        .arg("--")
        .arg(cmd.get_program())
        .args(cmd.get_args())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    c
}

fn part_of(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(".part");
    s.into()
}

fn finish(out: std::process::Output, tmp: &Path, dest: &Path) -> Result<(), String> {
    if !out.status.success() {
        let _ = std::fs::remove_file(tmp);
        return Err(format!(
            "curl {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    std::fs::rename(tmp, dest).map_err(|e| format!("{}: {e}", dest.display()))
}

/// Downloads `url` to `dest` through `curl` and waits (atomic: `dest.part`, then rename). For tools and
/// tests; the daemon uses [`Downloads`] and never blocks its loop.
pub fn curl_download(url: &str, dest: &Path, max_bytes: u64) -> io::Result<()> {
    crate::paths::ensure_parent(dest)?;
    let tmp = part_of(dest);
    let out = curl(url, &tmp, max_bytes).output()?;
    finish(out, &tmp, dest).map_err(io::Error::other)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Index,
    Preset,
}

struct Job {
    id: u64,
    kind: Kind,
    child: Child,
    tmp: PathBuf,
    dest: PathBuf,
    started: Instant,
}

/// What [`Downloads::poll`] reports for a finished download.
#[derive(Debug)]
pub struct Done {
    pub id: u64,
    pub kind: Kind,
    pub dest: PathBuf,
    pub result: Result<(), String>,
}

/// The running `curl` children. One child, one pipe, no thread, no timer: a child's exit is a SIGCHLD,
/// which the daemon already takes through its signalfd, and every wakeup runs the loop's iteration hooks,
/// which call [`Downloads::poll`]. The only deadline is the one for the kill ([`Downloads::deadline`]).
#[derive(Default)]
pub struct Downloads {
    jobs: Vec<Job>,
    next: u64,
}

impl Downloads {
    pub fn is_idle(&self) -> bool {
        self.jobs.is_empty()
    }

    pub fn running(&self, kind: Kind) -> bool {
        self.jobs.iter().any(|j| j.kind == kind)
    }

    pub fn start(&mut self, kind: Kind, url: &str, dest: &Path, now: Instant) -> io::Result<u64> {
        crate::paths::ensure_parent(dest)?;
        let tmp = part_of(dest);
        let cmd = curl(
            url,
            &tmp,
            if kind == Kind::Index {
                INDEX_MAX
            } else {
                PRESET_MAX
            },
        );
        // No `pre_exec` (it forces fork()). std's posix_spawn keeps the daemon's blocked signals, so
        // curl goes through the daemon's own binary, which clears the mask before it execs curl.
        let child = trampoline(cmd).spawn()?;
        self.next += 1;
        self.jobs.push(Job {
            id: self.next,
            kind,
            child,
            tmp,
            dest: dest.to_owned(),
            started: now,
        });
        Ok(self.next)
    }

    /// Reaps the finished and the overdue. Atomic: a finished body is renamed to its destination.
    pub fn poll(&mut self, now: Instant) -> Vec<Done> {
        let mut done = Vec::new();
        let mut i = 0;
        while i < self.jobs.len() {
            let job = &mut self.jobs[i];
            let over = now.saturating_duration_since(job.started) > TIMEOUT;
            let status = match job.child.try_wait() {
                Ok(s) => s,
                Err(_) => Some(Default::default()),
            };
            if status.is_none() && !over {
                i += 1;
                continue;
            }
            let mut job = self.jobs.swap_remove(i);
            let result = if status.is_none() {
                let _ = job.child.kill();
                let _ = job.child.wait();
                let _ = std::fs::remove_file(&job.tmp);
                Err("curl timed out".to_string())
            } else {
                match job.child.wait_with_output() {
                    Ok(out) => finish(out, &job.tmp, &job.dest),
                    Err(e) => Err(e.to_string()),
                }
            };
            done.push(Done {
                id: job.id,
                kind: job.kind,
                dest: job.dest,
                result,
            });
        }
        done
    }

    /// When the loop must look again even if no child exits: the earliest kill time.
    pub fn deadline(&self) -> Option<Instant> {
        self.jobs
            .iter()
            .map(|j| j.started + TIMEOUT + KILL_SLACK)
            .min()
    }

    pub fn kill_all(&mut self) {
        for mut j in self.jobs.drain(..) {
            let _ = j.child.kill();
            let _ = j.child.wait();
            let _ = std::fs::remove_file(&j.tmp);
        }
    }
}

// ---- the daemon side -------------------------------------------------------------------------------------

/// Where the cached index stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Index {
    /// Usable now (a refresh may be running behind it when it is old).
    Ready,
    /// Being downloaded: ask again after [`Main::post`]/`mcp::poke`.
    Downloading,
    /// The last download failed and nothing is cached.
    Failed(String),
}

type Waiter = Box<dyn FnOnce(Result<Preset, String>)>;

#[derive(Default)]
struct State {
    dl: Downloads,
    failed: Option<(Instant, String)>,
    waiters: Vec<(u64, Waiter)>,
    /// Run once when the index download ends (the window's search waits on it instead of asking again).
    index_waiters: Vec<Box<dyn FnOnce()>>,
    hook: Option<u64>,
    exit_hook: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// What the iteration hook does (main loop): reaps finished and overdue downloads, runs their
/// continuations. Returns when to look again (the earliest kill time; a child's exit wakes the loop by
/// SIGCHLD) and, when nothing runs any more, the hook to remove.
pub fn tick(now: Instant) -> (Option<Instant>, Option<u64>) {
    let done = STATE.with(|s| s.borrow_mut().dl.poll(now));
    if !done.is_empty() {
        finished(done);
    }
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        let next = s.dl.deadline();
        let hook = if next.is_none() { s.hook.take() } else { None };
        (next, hook)
    })
}

/// Runs `f` (main loop) once the running index download has ended, well or not.
pub fn on_index_done(f: impl FnOnce() + 'static) {
    STATE.with(|s| s.borrow_mut().index_waiters.push(Box::new(f)));
}

/// Is the iteration hook installed (a download is running)?
pub fn watching() -> bool {
    STATE.with(|s| s.borrow().hook.is_some())
}

/// Makes sure a download is being watched by the main loop.
fn watch(cx: &Rc<Daemon>) {
    let (first, install) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let first = !s.exit_hook;
        s.exit_hook = true;
        (first, s.hook.is_none())
    });
    if first {
        cx.on_exit(ExitStage::Flush, |_| {
            STATE.with(|s| s.borrow_mut().dl.kill_all())
        });
    }
    if install {
        let id = cx.on_iteration(|| {
            let (next, hook) = tick(Instant::now());
            if let (Some(h), Some(cx)) = (hook, try_cx()) {
                cx.remove_iteration_hook(h);
            }
            next
        });
        STATE.with(|s| s.borrow_mut().hook = Some(id));
    }
}

fn finished(done: Vec<Done>) {
    for d in done {
        match d.kind {
            Kind::Index => {
                STATE.with(|s| {
                    s.borrow_mut().failed = d.result.as_ref().err().map(|e| {
                        log::warn!("autoeq: index download failed: {e}");
                        (Instant::now(), e.clone())
                    })
                });
                let waiting = STATE.with(|s| std::mem::take(&mut s.borrow_mut().index_waiters));
                for w in waiting {
                    w();
                }
            }
            Kind::Preset => {
                let waiter = STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    let at = s.waiters.iter().position(|(id, _)| *id == d.id)?;
                    Some(s.waiters.swap_remove(at).1)
                });
                let result = d.result.and_then(|()| {
                    let text = std::fs::read_to_string(&d.dest).map_err(|e| e.to_string());
                    let _ = std::fs::remove_file(&d.dest);
                    let p = freeseries::eq::parse(&text?);
                    if p.bands.is_empty() {
                        Err("the file has no filters".to_string())
                    } else {
                        Ok(p)
                    }
                });
                if let Some(w) = waiter {
                    w(result);
                }
            }
        }
    }
    // Requests waiting on the index or a preset (the agent's tools) look again.
    crate::mcp::poke();
}

/// The cached index's state; starts a download when the cache is missing or old (and none is running).
pub fn index(cx: &Rc<Daemon>) -> Index {
    index_at(
        &cx.paths.autoeq_index(),
        &base_url(),
        Instant::now(),
        || watch(cx),
    )
}

/// [`index`] with its inputs given (the sandbox and unit tests drive it with `file://` bases and a clock
/// of their own): `watch` runs once a download has been started.
pub fn index_at(path: &Path, base: &str, now: Instant, watch: impl FnOnce()) -> Index {
    let path = path.to_owned();
    let have = path.is_file();
    if have && cache_fresh(&path, INDEX_TTL) {
        return Index::Ready;
    }
    let (running, failed) = STATE.with(|s| {
        let s = s.borrow();
        (s.dl.running(Kind::Index), s.failed.clone())
    });
    let usable = |failed: Option<String>| match (have, failed) {
        (true, _) => Index::Ready,
        (false, Some(e)) => Index::Failed(e),
        (false, None) => Index::Downloading,
    };
    if running {
        return usable(None);
    }
    if let Some((at, e)) = failed
        && now.saturating_duration_since(at) < RETRY_AFTER
    {
        return usable(Some(e));
    }
    let url = index_url(base);
    let started = STATE.with(|s| s.borrow_mut().dl.start(Kind::Index, &url, &path, now));
    match started {
        Ok(_) => {
            watch();
            usable(None)
        }
        Err(e) => {
            let e = format!("curl: {e}");
            STATE.with(|s| s.borrow_mut().failed = Some((now, e.clone())));
            usable(Some(e))
        }
    }
}

pub(crate) fn open_index(cx: &Rc<Daemon>) -> Result<io::BufReader<std::fs::File>, String> {
    match index(cx) {
        Index::Ready => {
            let f = std::fs::File::open(cx.paths.autoeq_index()).map_err(|e| e.to_string())?;
            Ok(io::BufReader::with_capacity(4096, f))
        }
        Index::Downloading => Err("the AutoEq index is being downloaded".into()),
        Index::Failed(e) => Err(format!("the AutoEq index could not be downloaded: {e}")),
    }
}

/// Names matching every word of `query`, from the cached index, streamed (nothing stays in memory).
/// `Err` while the index is not there: the caller waits for `mcp::poke` and asks again.
pub fn search_cached(cx: &Rc<Daemon>, query: &str, limit: usize) -> Result<Vec<String>, String> {
    search(open_index(cx)?, query, limit).map_err(|e| e.to_string())
}

/// The first entry named exactly `name`.
pub fn find_cached(cx: &Rc<Daemon>, name: &str) -> Result<Option<Entry>, String> {
    find(open_index(cx)?, name).map_err(|e| e.to_string())
}

/// Downloads `entry`'s ParametricEQ text and parses it (`freeseries::eq::parse`); `done` runs on the main
/// loop when it arrives. Nothing is kept.
pub fn fetch_preset(
    cx: &Rc<Daemon>,
    entry: &Entry,
    done: impl FnOnce(Result<Preset, String>) + 'static,
) {
    fetch_preset_at(
        &cx.paths.autoeq_index(),
        &base_url(),
        entry,
        Instant::now(),
        done,
        || watch(cx),
    );
}

/// [`fetch_preset`] with its inputs given; the preset's scratch file is next to `index_path`.
pub fn fetch_preset_at(
    index_path: &Path,
    base: &str,
    entry: &Entry,
    now: Instant,
    done: impl FnOnce(Result<Preset, String>) + 'static,
    watch: impl FnOnce(),
) {
    let url = preset_url(base, &entry.path, &entry.name);
    let id = STATE.with(|s| s.borrow().dl.next + 1);
    let dest = index_path.with_file_name(format!("preset-{id}.txt"));
    let started = STATE.with(|s| s.borrow_mut().dl.start(Kind::Preset, &url, &dest, now));
    match started {
        Ok(id) => {
            STATE.with(|s| s.borrow_mut().waiters.push((id, Box::new(done))));
            watch();
        }
        Err(e) => done(Err(format!("curl: {e}"))),
    }
}
