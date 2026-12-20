//! owned by WP27: (optional) Level 2 spatial: a binaural filter-chain in front of a channel (plan §6.7).
//!
//! A per-channel "Virtual surround" switch. While it is on, `libpipewire-module-filter-chain` runs in a small
//! helper process (`pipewire -c <conf>`, the stock way to run a filter-chain as a client; one per channel).
//! Its capture side is an 8-channel (7.1) `Audio/Sink`, `freeseries-surround.<channel>`;
//! its stereo playback side is linked into the channel sink by the link reconciler, so the channel's monitor,
//! the engine and the EQ see the binaural signal. Because the playback stream is a stereo `node.link-group`
//! partner of an 8-channel sink, WP06's Level 1 detection (`Snapshot::spatial_into`) reports the channel as
//! `spatial=true` on its own: the "applied twice" warning keeps working with no code of ours.
//!
//! Deviation from §6.7's wording ("the 7.1 capture side becomes the channel sink"): the channel's own null
//! sink (WP07's, with its Props listener and the engine session bound to it) stays as it is, and the 7.1 sink
//! sits in front of it. Recreating the channel sink would drop the engine session, the apps' stored targets
//! and the user's volume. An app that wants surround plays into the 7.1 sink (`sink_name`).
//!
//! The HRIR is the user's: a HeSuVi 14-channel WAV (builtin convolver, the layout of PipeWire's
//! `sink-virtual-surround-7.1-hesuvi.conf`), or a SOFA file (the `sofa` plugin). None ships (licensing).
//!
//! Why a helper process and not `pw_context_load_module` in the daemon (the plan's wording; a deviation, with
//! measurements in docs/linux-measurements.md): PipeWire 1.6.12's filter-graph plugins leak on every load and
//! unload (a reviewer's `pw-cli` load/unload cycles of the same module kept about 770 kB after the first and
//! then about 20 kB per cycle; the `sofa` plugin was measured at about 3.3 MB per cycle on the daemon's heap),
//! so "memory returns when the switch goes off" can only hold when the graph lives in a process that ends.
//! The helper dies with the daemon (`PR_SET_PDEATHSIG`, with the fork race closed), its nodes go with it, and
//! nothing of it runs on the daemon's loop or in its real-time paths.
//!
//! Memory is spent only while a switch is on: switching off ends the helper (links first). Nothing runs on a
//! timer. The choice survives a restart in `spatial.json` next to `state.json`.
//!
//! An idle chain costs nothing: the stereo output is linked into the channel only while a stream is linked
//! into the 7.1 sink (the registry's links say so). While the link is absent the helper's graph is not
//! scheduled (no wakeups, no convolving of silence); with it present, the channel's sink would drive the
//! graph every quantum. A consequence: `spatial=true` (Level 1) shows for the channel only while something
//! plays into the 7.1 sink.
//!
//! A chain that cannot run (a bad HRIR, a missing plugin) is found out from the helper's stderr, which is
//! an `add_io` source of the main loop: an `[E]` line, or the end of the stream (the helper died). The
//! chain is then stopped, the reason kept for the UI, and the UI told with a `devices` event.
//!
//! Main thread only.

use std::cell::Cell;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::rc::Rc;

use pipewire as pw;
use pw::loop_::IoSource;
use pw::spa::support::system::IoFlags;

use freeseries::engine::DeviceRole;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::links::{self, LinkSet, Want};
use super::{Event, registry};
use crate::daemon::{Daemon, Fd, cx, try_cx};
use crate::paths::{self, Instance};
use crate::state::CHANNEL_ORDER;

/// The module that does the work (`/usr/lib/pipewire-0.3`).
pub const MODULE: &str = "libpipewire-module-filter-chain";
/// The subcommand that starts the helper (see [`exec_child`]).
pub const EXEC_CHILD: &str = "exec-child";
/// The program that hosts it.
const HOST: &str = "pipewire";
/// The SPA plugin files the graph needs, under `filter-graph/` in the SPA plugin directory
/// (package `pipewire-audio`; the module itself is in `libpipewire`).
const PLUGIN_BUILTIN: &str = "libspa-filter-graph-plugin-builtin.so";
const PLUGIN_SOFA: &str = "libspa-filter-graph-plugin-sofa.so";
/// A SOFA file is HDF5: this is its signature.
const HDF5_SIGNATURE: [u8; 8] = *b"\x89HDF\r\n\x1a\n";
/// A HeSuVi WAV has this many channels.
pub const HESUVI_CHANNELS: u16 = 14;

/// The 7.1 order the capture side has, and so the order of the graph's inputs.
const POSITIONS: [&str; 8] = ["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"];

/// What an HRIR file is, by its extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A HeSuVi 14-channel WAV, through the builtin convolver.
    Wav,
    /// A SOFA file, through the `sofa` plugin.
    Sofa,
}

pub fn kind_of(path: &Path) -> Option<Kind> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "wav" => Some(Kind::Wav),
        "sofa" => Some(Kind::Sofa),
        _ => None,
    }
}

/// The channel count of a WAV's `fmt ` chunk (PCM, float and extensible alike).
pub fn wav_channels(bytes: &[u8]) -> Option<u16> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().ok()?) as usize;
        if &bytes[at..at + 4] == b"fmt " {
            let f = bytes.get(at + 8..at + 8 + 4)?;
            return Some(u16::from_le_bytes([f[2], f[3]]));
        }
        at = at.checked_add(8 + size + (size & 1))?;
    }
    None
}

/// Checks an HRIR file before it reaches the module (which would only fail later, inside the graph).
pub fn check_hrir(path: &Path) -> Result<Kind, String> {
    if !path.is_absolute() {
        return Err("the HRIR path must be absolute".into());
    }
    let kind =
        kind_of(path).ok_or("the HRIR must be a .wav (HeSuVi, 14 channels) or a .sofa file")?;
    let s = path.to_str().ok_or("the HRIR path is not text")?;
    if s.chars().any(char::is_control) {
        return Err("the HRIR path has a control character".into());
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let mut head = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(4096).read_to_end(&mut head))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    match kind {
        Kind::Wav => match wav_channels(&head) {
            Some(HESUVI_CHANNELS) => {}
            Some(n) => {
                return Err(format!(
                    "{} has {n} channels; a HeSuVi HRIR has {HESUVI_CHANNELS}",
                    path.display()
                ));
            }
            None => return Err(format!("{} is not a WAV file", path.display())),
        },
        Kind::Sofa => {
            if !head.starts_with(&HDF5_SIGNATURE) {
                return Err(format!("{} is not a SOFA file", path.display()));
            }
        }
    }
    Ok(kind)
}

/// `"..."` for the SPA-JSON the module parses.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// (capture node name, playback node name) of a channel's chain.
pub fn node_names(instance: Instance, role: DeviceRole) -> (String, String) {
    // Not `freeseries.<role>.surround`: a node of this instance's own namespace would be listed as an
    // output (and could be picked as one, which is a loop). With `freeseries.role` set it still counts as
    // FreeSeries's, so it is never an output, and as nobody's channel, so it is not listed at all.
    let base = format!("{}-surround.{}", instance.dir_name(), role.as_str());
    let out = format!("{base}.out");
    (base, out)
}

/// The sink an app plays into to get this channel's virtual surround, while it is on.
pub fn sink_name(role: DeviceRole) -> Option<String> {
    let cx = crate::daemon::try_cx()?;
    CHAINS
        .with(|c| c.borrow().iter().any(|c| c.role == role))
        .then(|| node_names(cx.instance, role).0)
}

/// The module's argument string for one channel: the 7.1 sink, the binaural graph and the stereo output.
pub fn module_args(instance: Instance, role: DeviceRole, hrir: &Path, kind: Kind) -> String {
    let (capture, playback) = node_names(instance, role);
    let desc = format!("{} Virtual Surround", super::nodes::description(role));
    let file = quote(&hrir.to_string_lossy());
    let mut nodes = String::new();
    let mut links = String::new();
    // HeSuVi's channel order: FL-L FL-R SL-L SL-R RL-L RL-R FC-L FR-R FR-L SR-R SR-L RR-R RR-L FC-R. The
    // `Some` entries of a position are (left ear, right ear); LFE is treated as FC, as upstream does.
    let hesuvi = |pos: &str| -> (u32, u32) {
        match pos {
            "FL" => (0, 1),
            "SL" => (2, 3),
            "RL" => (4, 5),
            "FC" | "LFE" => (6, 13),
            "FR" => (8, 7),
            "SR" => (10, 9),
            _ => (12, 11), // RR
        }
    };
    // SOFA azimuths, counter-clockwise from the front.
    let azimuth = |pos: &str| -> u32 {
        match pos {
            "FL" => 30,
            "FR" => 330,
            "SL" => 90,
            "SR" => 270,
            "RL" => 150,
            "RR" => 210,
            _ => 0,
        }
    };
    for (i, pos) in POSITIONS.iter().enumerate() {
        let n = i + 1; // the mixers' "In 1".."In 8"
        match kind {
            Kind::Wav => {
                let (l, r) = hesuvi(pos);
                let _ = write!(
                    nodes,
                    "{{ type = builtin label = copy name = cp{pos} }} \
                     {{ type = builtin label = convolver name = cv{pos}L config = {{ filename = {file} channel = {l} }} }} \
                     {{ type = builtin label = convolver name = cv{pos}R config = {{ filename = {file} channel = {r} }} }} "
                );
                let _ = write!(
                    links,
                    "{{ output = \"cp{pos}:Out\" input = \"cv{pos}L:In\" }} \
                     {{ output = \"cp{pos}:Out\" input = \"cv{pos}R:In\" }} \
                     {{ output = \"cv{pos}L:Out\" input = \"mixL:In {n}\" }} \
                     {{ output = \"cv{pos}R:Out\" input = \"mixR:In {n}\" }} "
                );
            }
            Kind::Sofa => {
                let az = azimuth(pos);
                let _ = write!(
                    nodes,
                    "{{ type = sofa label = spatializer name = sp{pos} config = {{ filename = {file} }} \
                     control = {{ \"Azimuth\" = {az} \"Elevation\" = 0 \"Radius\" = 3 }} }} "
                );
                let _ = write!(
                    links,
                    "{{ output = \"sp{pos}:Out L\" input = \"mixL:In {n}\" }} \
                     {{ output = \"sp{pos}:Out R\" input = \"mixR:In {n}\" }} "
                );
            }
        }
    }
    let prefix = match kind {
        Kind::Wav => "cp",
        Kind::Sofa => "sp",
    };
    let inputs: String = POSITIONS
        .iter()
        .map(|p| format!("\"{prefix}{p}:In\" "))
        .collect();
    let group = capture.as_str();
    format!(
        "{{ node.description = {desc} media.name = {desc} \
         filter.graph = {{ nodes = [ {nodes}\
         {{ type = builtin label = mixer name = mixL }} {{ type = builtin label = mixer name = mixR }} ] \
         links = [ {links}] inputs = [ {inputs}] outputs = [ \"mixL:Out\" \"mixR:Out\" ] }} \
         capture.props = {{ node.name = {cap} node.description = {desc} media.class = Audio/Sink \
         audio.channels = 8 audio.position = [ FL FR FC LFE RL RR SL SR ] node.link-group = {grp} \
         priority.session = 0 priority.driver = 0 node.virtual = true device.icon-name = dev.freeseries.app \
         object.linger = false node.dont-reconnect = true freeseries.role = surround }} \
         playback.props = {{ node.name = {play} node.description = {desc} audio.channels = 2 \
         audio.position = [ FL FR ] node.link-group = {grp} node.passive = true node.autoconnect = false \
         node.dont-reconnect = true stream.dont-remix = true object.linger = false freeseries.role = surround }} }}",
        desc = quote(&desc),
        cap = quote(&capture),
        play = quote(&playback),
        grp = quote(group),
    )
}

/// The wants that put a chain's stereo output into its channel sink.
pub fn wants(instance: Instance, role: DeviceRole) -> Vec<Want> {
    let (_, out) = node_names(instance, role);
    let sink = instance.node_name(role.as_str());
    ["FL", "FR"]
        .iter()
        .map(|p| {
            Want::new(
                &out,
                &format!("output_{p}"),
                &sink,
                &format!("playback_{p}"),
            )
        })
        .collect()
}

/// A running chain: the helper process and, while a stream plays into the 7.1 sink, the links into the
/// channel. Dropping it destroys the links, then ends the helper (its nodes go with it) and removes its
/// config.
struct Chain {
    role: DeviceRole,
    child: Child,
    conf: PathBuf,
    links: Option<LinkSet>,
    /// The helper's stderr, watched by the main loop. Dropped (source first) with the chain.
    src: Option<IoSource<'static, Fd>>,
    stderr: Option<ChildStderr>,
    /// The first `[E]` line the helper logged: its graph cannot run.
    error: Option<String>,
    /// The helper closed its stderr: it is gone.
    eof: bool,
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.links = None;
        self.src = None;
        self.stderr = None;
        // SIGKILL, so that stopping never waits on the helper (it holds no state; the server removes its
        // nodes when its socket closes). `Child::kill` does nothing for a child that was already reaped,
        // so no pid that the kernel may have reused is ever signalled.
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.conf);
    }
}

/// The helper's config: the stock `filter-chain.conf` with our module and nothing else.
fn host_conf(args: &str) -> String {
    format!(
        "context.properties = {{ log.level = 1 }}\n\
         context.spa-libs = {{ audio.convert.* = audioconvert/libspa-audioconvert support.* = support/libspa-support }}\n\
         context.modules = [\n\
         \x20 {{ name = libpipewire-module-rt flags = [ ifexists nofail ] }}\n\
         \x20 {{ name = libpipewire-module-protocol-native }}\n\
         \x20 {{ name = libpipewire-module-client-node }}\n\
         \x20 {{ name = libpipewire-module-adapter }}\n\
         \x20 {{ name = {MODULE} args = {args} }}\n\
         ]\n"
    )
}

/// What `spatial.json` holds.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub hrir: Option<PathBuf>,
    /// The channels whose switch is on.
    pub channels: Vec<DeviceRole>,
}

thread_local! {
    static CHAINS: RefCell<Vec<Chain>> = const { RefCell::new(Vec::new()) };
    static CONFIG: RefCell<Config> = RefCell::new(Config::default());
    /// Why the last attempt to load a chain failed, for the UI.
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    /// A helper's stderr said something that needs the iteration hook's attention.
    static DIRTY: Cell<bool> = const { Cell::new(false) };
}

fn file(cx: &Daemon) -> PathBuf {
    cx.paths.state_file().with_file_name("spatial.json")
}

fn save(cx: &Daemon) {
    let bytes = CONFIG.with(|c| {
        let mut b = serde_json::to_vec_pretty(&*c.borrow()).expect("config serialises");
        b.push(b'\n');
        b
    });
    if let Err(e) = paths::write_atomic(&file(cx), &bytes) {
        log::warn!("spatial: cannot save {}: {e}", file(cx).display());
    }
}

/// Start-up (plan §4): reads `spatial.json` and loads the chains that were on. With nothing on, this costs
/// one failed `open`.
pub fn start(cx: &Rc<Daemon>) -> Result<(), String> {
    let path = file(cx);
    paths::sweep_temps(&path);
    let config: Config = match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
            log::warn!("{}: {e}; ignoring it", path.display());
            Config::default()
        }),
        Err(_) => Config::default(),
    };
    // Links come and go with the streams that play into a 7.1 sink: the chain's output follows them. A
    // helper that dies takes its nodes with it; the removal (or the end of its stderr) is how we find out.
    cx.pw.observe(|ev| {
        if CHAINS.with(|c| c.borrow().is_empty()) {
            return;
        }
        match ev {
            Event::Removed(registry::Entry::Node(_)) => sweep(),
            Event::Removed(registry::Entry::Link(_))
            | Event::Added {
                kind: registry::Kind::Link,
                ..
            } => follow_inputs(),
            _ => {}
        }
    });
    // Stopping a chain from inside its own stderr callback would destroy a source that is dispatching:
    // the callback only notes it, and this hook (after the iteration) acts.
    cx.on_iteration(|| {
        if DIRTY.replace(false) {
            sweep();
        }
        None
    });
    let wanted: Vec<DeviceRole> = CHANNEL_ORDER
        .into_iter()
        .filter(|r| config.channels.contains(r))
        .collect();
    CONFIG.with(|c| {
        *c.borrow_mut() = Config {
            channels: wanted.clone(),
            ..config
        }
    });
    let mut failed = Vec::new();
    for role in wanted {
        if let Err(e) = load(cx, role) {
            log::warn!("virtual surround for {}: {e}", role.as_str());
            failed.push(role.as_str());
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("could not load: {}", failed.join(", ")))
    }
}

/// Starts the helper of `role` (the HRIR is set) and its links. Main loop only.
fn load(cx: &Rc<Daemon>, role: DeviceRole) -> Result<(), String> {
    if CHAINS.with(|c| c.borrow().iter().any(|c| c.role == role)) {
        return Ok(());
    }
    let hrir = CONFIG
        .with(|c| c.borrow().hrir.clone())
        .ok_or("choose an HRIR file first")?;
    let kind = check_hrir(&hrir)?;
    if cx.pw.is_gone() {
        return Err("PipeWire is gone".into());
    }
    if !module_present() {
        return Err(format!("{MODULE} is not installed (package libpipewire)"));
    }
    plugins_present(kind)?;
    let conf = cx
        .paths
        .runtime
        .join(format!("spatial-{}.conf", role.as_str()));
    paths::write_atomic(
        &conf,
        host_conf(&module_args(cx.instance, role, &hrir, kind)).as_bytes(),
    )
    .map_err(|e| format!("{}: {e}", conf.display()))?;
    // No `pre_exec`: that makes std fork(), which write-protects every private page of the daemon and
    // makes the data thread fault on its stack and heap afterwards. Without it std uses posix_spawn
    // (which keeps the caller's signal mask, so the daemon's blocked set would be inherited). The helper
    // is started through the daemon's own binary, which clears the mask, sets the parent-death signal
    // and does the race check first.
    let mut cmd = Command::new("/proc/self/exe");
    cmd.arg(EXEC_CHILD)
        .arg(std::process::id().to_string())
        .arg("--")
        .arg(HOST)
        .arg("-c")
        .arg(&conf)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_file(&conf);
        format!("cannot start {HOST}: {e}")
    })?;
    let stderr = child.stderr.take().expect("stderr was piped");
    let fd = stderr.as_raw_fd();
    // SAFETY: fcntl on a pipe fd this function owns.
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
    let src = cx.lp.add_io(Fd(fd), IoFlags::IN, move |_| on_stderr(role));
    CHAINS.with(|c| {
        c.borrow_mut().push(Chain {
            role,
            child,
            conf,
            links: None,
            src: Some(src),
            stderr: Some(stderr),
            error: None,
            eof: false,
        })
    });
    log::info!(
        "virtual surround on for {} ({} through {})",
        role.as_str(),
        node_names(cx.instance, role).0,
        hrir.display()
    );
    Ok(())
}

/// The subcommand `freeseriesd exec-child <ppid> -- <program> [args]`: dies with the daemon, then becomes
/// the program. Runs in the helper's own process, before anything else: clears the signal mask (std's
/// posix_spawn passes on the daemon's blocked set, and a child would ignore SIGTERM), sets the
/// parent-death signal, and if the daemon already died (the parent is no longer `ppid`) exits instead of running it.
pub fn exec_child(args: &[String]) -> i32 {
    let (Some(ppid), Some(prog)) = (
        args.first().and_then(|p| p.parse::<libc::pid_t>().ok()),
        args.get(2),
    ) else {
        return 2;
    };
    // SAFETY: plain syscalls on this process.
    unsafe {
        let mut none: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut none);
        libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong);
        if libc::getppid() != ppid {
            return 0;
        }
    }
    let err = Command::new(prog).args(&args[3..]).exec();
    // `[E]` so the daemon reports it as a start failure (see `error_line`).
    eprintln!("[E] cannot start {prog}: {err}");
    127
}

fn unload(role: DeviceRole) -> bool {
    let gone: Vec<Chain> = CHAINS.with(|c| {
        let mut c = c.borrow_mut();
        let (gone, keep) = c.drain(..).partition(|c| c.role == role);
        *c = keep;
        gone
    });
    !gone.is_empty()
}

/// The first `[E]` line in a chunk of the helper's stderr.
fn error_line(chunk: &[u8]) -> Option<String> {
    String::from_utf8_lossy(chunk)
        .lines()
        .find(|l| l.contains("[E]"))
        .map(|l| l.trim().chars().take(240).collect())
}

/// The helper's stderr is readable (or closed). Main loop; only notes what it sees.
fn on_stderr(role: DeviceRole) {
    let note = CHAINS.with(|c| {
        let mut c = c.borrow_mut();
        let Some(ch) = c.iter_mut().find(|c| c.role == role && !c.eof) else {
            return false;
        };
        let Some(err) = ch.stderr.as_mut() else {
            return false;
        };
        let mut buf = [0u8; 2048];
        for _ in 0..8 {
            match err.read(&mut buf) {
                Ok(0) => {
                    ch.eof = true;
                    break;
                }
                Ok(n) => {
                    if ch.error.is_none() {
                        ch.error = error_line(&buf[..n]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        ch.eof || ch.error.is_some()
    });
    if note {
        DIRTY.set(true);
    }
}

/// Stops and forgets the chains that cannot run: a helper that exited (a crash, someone's `kill`) or that
/// logged an error (a graph that did not start: an HRIR the plugin cannot read, a plugin it cannot make).
/// Their switch is off, and the reason is kept for the UI. An exit leaves the channel in the config, so
/// the next start tries again; a graph that failed is taken out of it, as it would fail again.
fn sweep() {
    let found: Vec<(DeviceRole, Result<String, String>)> = CHAINS.with(|c| {
        c.borrow_mut()
            .iter_mut()
            .filter_map(|c| {
                if let Some(e) = c.error.clone() {
                    return Some((c.role, Err(e)));
                }
                let st = if c.eof {
                    c.child.wait().ok()
                } else {
                    c.child.try_wait().ok().flatten()
                };
                st.map(|st| (c.role, Ok(st.to_string())))
            })
            .collect()
    });
    if found.is_empty() {
        return;
    }
    for (role, why) in found {
        let msg = match &why {
            Ok(st) => format!("the {} virtual surround stopped ({st})", role.as_str()),
            Err(e) => format!(
                "the {} virtual surround could not start: {e}",
                role.as_str()
            ),
        };
        log::warn!("{msg}");
        LAST_ERROR.with(|l| *l.borrow_mut() = Some(msg));
        unload(role);
        if why.is_err() {
            CONFIG.with(|c| c.borrow_mut().channels.retain(|r| *r != role));
            if let Some(cx) = try_cx() {
                save(&cx);
            }
        }
    }
    crate::ipc::emit("devices", &Value::Null);
}

/// Links each chain's output into its channel while a stream is linked into its 7.1 sink, and only then:
/// an unlinked graph is not scheduled, so an idle chain wakes nothing.
fn follow_inputs() {
    let Some(cx) = try_cx() else {
        return;
    };
    let busy: Vec<(DeviceRole, bool)> = {
        let g = registry::lock(&cx.pw.graph);
        CHAINS.with(|c| {
            c.borrow()
                .iter()
                .map(|c| {
                    let id = g.node_by_name(&node_names(cx.instance, c.role).0);
                    let busy = id.is_some_and(|n| g.links.values().any(|l| l.in_node == n.id));
                    (c.role, busy)
                })
                .collect()
        })
    };
    CHAINS.with(|c| {
        for (ch, (_, busy)) in c.borrow_mut().iter_mut().zip(busy) {
            if busy && ch.links.is_none() {
                ch.links = links::get().map(|l| l.add(wants(cx.instance, ch.role), None));
            } else if !busy {
                ch.links = None;
            }
        }
    });
}

fn channel_role(name: &str) -> Result<DeviceRole, String> {
    CHANNEL_ORDER
        .into_iter()
        .find(|r| r.as_str() == name)
        .ok_or_else(|| format!("unknown channel {name:?}"))
}

/// Turns the switch of `channel` on or off.
pub fn set(channel: &str, on: bool) -> Result<(), String> {
    let role = channel_role(channel)?;
    let cx = cx();
    if on {
        if !super::nodes::exists(role) {
            return Err(format!("the {channel} channel has not been set up"));
        }
        if let Err(e) = load(&cx, role) {
            LAST_ERROR.with(|l| *l.borrow_mut() = Some(e.clone()));
            return Err(e);
        }
        LAST_ERROR.with(|l| *l.borrow_mut() = None);
        CONFIG.with(|c| {
            let mut c = c.borrow_mut();
            if !c.channels.contains(&role) {
                c.channels.push(role);
            }
        });
    } else {
        unload(role);
        CONFIG.with(|c| c.borrow_mut().channels.retain(|r| *r != role));
        LAST_ERROR.with(|l| *l.borrow_mut() = None);
    }
    save(&cx);
    Ok(())
}

/// Chooses the HRIR (or forgets it with `None`, which switches every chain off). Chains that are on are
/// reloaded with the new file.
pub fn set_hrir(path: Option<&str>) -> Result<(), String> {
    let cx = cx();
    let live: Vec<DeviceRole> = CHAINS.with(|c| c.borrow().iter().map(|c| c.role).collect());
    match path {
        None => {
            for r in &live {
                unload(*r);
            }
            CONFIG.with(|c| *c.borrow_mut() = Config::default());
        }
        Some(p) => {
            let path = PathBuf::from(p);
            check_hrir(&path)?;
            for r in &live {
                unload(*r);
            }
            CONFIG.with(|c| c.borrow_mut().hrir = Some(path));
            for r in live {
                if let Err(e) = load(&cx, r) {
                    log::warn!("virtual surround for {}: {e}", r.as_str());
                    LAST_ERROR.with(|l| *l.borrow_mut() = Some(e));
                    CONFIG.with(|c| c.borrow_mut().channels.retain(|x| *x != r));
                }
            }
        }
    }
    save(&cx);
    Ok(())
}

/// Is the module installed?
fn module_present() -> bool {
    let dir = std::env::var_os("PIPEWIRE_MODULE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/lib/pipewire-0.3"));
    dir.join(format!("{MODULE}.so")).exists()
}

/// The filter-graph plugins `kind` needs: the builtin one always (copy, mixer, convolver), `sofa` for SOFA.
/// Both come from `pipewire-audio`, not from the package that has the module.
fn plugins_present(kind: Kind) -> Result<(), String> {
    let dir = std::env::var_os("SPA_PLUGIN_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/lib/spa-0.2"));
    plugins_in(&dir, kind)
}

fn plugins_in(spa_dir: &Path, kind: Kind) -> Result<(), String> {
    let dir = spa_dir.join("filter-graph");
    let need: &[&str] = match kind {
        Kind::Wav => &[PLUGIN_BUILTIN],
        Kind::Sofa => &[PLUGIN_BUILTIN, PLUGIN_SOFA],
    };
    for f in need {
        if !dir.join(f).exists() {
            return Err(format!(
                "the PipeWire filter-graph plugin {f} is missing (package pipewire-audio)"
            ));
        }
    }
    Ok(())
}

/// Can virtual surround work here at all? (`spatial_state` tells the UI to hide the switch when not.)
fn available() -> bool {
    module_present() && plugins_present(Kind::Wav).is_ok()
}

/// The reply to `spatial_state`.
pub fn state_json() -> Value {
    sweep();
    let live: Vec<DeviceRole> = CHAINS.with(|c| c.borrow().iter().map(|c| c.role).collect());
    let cfg = CONFIG.with(|c| c.borrow().clone());
    let channels: serde_json::Map<String, Value> = CHANNEL_ORDER
        .into_iter()
        .filter(|r| super::nodes::exists(*r))
        .map(|r| (r.as_str().to_string(), json!(live.contains(&r))))
        .collect();
    json!({
        "available": available(),
        "hrir": cfg.hrir,
        "kind": cfg.hrir.as_deref().and_then(kind_of).map(|k| match k { Kind::Wav => "wav", Kind::Sofa => "sofa" }),
        "channels": channels,
        "error": LAST_ERROR.with(|l| l.borrow().clone()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_channels() {
        let mut h = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x03\0".to_vec();
        h.extend_from_slice(&14u16.to_le_bytes());
        assert_eq!(wav_channels(&h), Some(14));
        assert_eq!(wav_channels(b"RIFF"), None);
        assert_eq!(wav_channels(b"not a wav file at all"), None);
    }

    #[test]
    fn a_sofa_file_must_be_hdf5() {
        let dir = std::env::temp_dir().join(format!("fs-spatial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let junk = dir.join("junk.sofa");
        std::fs::write(&junk, "this is not a SOFA file").unwrap();
        assert!(check_hrir(&junk).unwrap_err().contains("not a SOFA"));
        let hdf = dir.join("hdf.sofa");
        std::fs::write(&hdf, b"\x89HDF\r\n\x1a\nrest").unwrap();
        assert_eq!(check_hrir(&hdf), Ok(Kind::Sofa));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_plugin_names_its_package() {
        let dir = std::env::temp_dir().join(format!("fs-spa-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("filter-graph")).unwrap();
        let e = plugins_in(&dir, Kind::Wav).unwrap_err();
        assert!(
            e.contains(PLUGIN_BUILTIN) && e.contains("pipewire-audio"),
            "{e}"
        );
        std::fs::write(dir.join("filter-graph").join(PLUGIN_BUILTIN), "").unwrap();
        assert_eq!(plugins_in(&dir, Kind::Wav), Ok(()));
        assert!(
            plugins_in(&dir, Kind::Sofa)
                .unwrap_err()
                .contains(PLUGIN_SOFA)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stderr_errors_are_found() {
        assert_eq!(error_line(b"[W] a\n[I] b\n"), None);
        assert_eq!(
            error_line(b"[W] a\n[E] 12:3 filter-graph.c: cannot create plugin\n").as_deref(),
            Some("[E] 12:3 filter-graph.c: cannot create plugin")
        );
    }

    #[test]
    fn hrir_kind_by_extension() {
        assert_eq!(kind_of(Path::new("/a/b.WAV")), Some(Kind::Wav));
        assert_eq!(kind_of(Path::new("/a/b.sofa")), Some(Kind::Sofa));
        assert_eq!(kind_of(Path::new("/a/b.flac")), None);
        assert!(check_hrir(Path::new("relative.wav")).is_err());
        assert!(check_hrir(Path::new("/nonexistent/h.wav")).is_err());
        assert!(check_hrir(Path::new("/etc/passwd")).is_err());
    }

    #[test]
    fn names_and_wants_follow_the_instance() {
        let (c, p) = node_names(Instance::Dev, DeviceRole::Media);
        assert_eq!(
            (c.as_str(), p.as_str()),
            (
                "freeseries-dev-surround.media",
                "freeseries-dev-surround.media.out"
            )
        );
        let w = wants(Instance::Release, DeviceRole::Main);
        assert_eq!(w.len(), 2);
        assert_eq!(
            w[1],
            Want::new(
                "freeseries-surround.main.out",
                "output_FR",
                "freeseries.main",
                "playback_FR"
            )
        );
    }

    #[test]
    fn the_graph_is_complete_for_both_kinds() {
        let wav = module_args(
            Instance::Release,
            DeviceRole::Main,
            Path::new("/h/my \"hrir\".wav"),
            Kind::Wav,
        );
        assert_eq!(wav.matches("label = convolver").count(), 16);
        assert_eq!(wav.matches("label = copy").count(), 8);
        assert!(wav.contains(r#"filename = "/h/my \"hrir\".wav" channel = 13"#));
        assert!(wav.contains("\"mixL:In 8\"") && wav.contains("\"mixR:In 8\""));
        assert!(wav.contains("node.name = \"freeseries-surround.main\""));
        assert!(wav.contains("audio.position = [ FL FR FC LFE RL RR SL SR ]"));
        assert!(wav.contains("node.autoconnect = false"));
        let sofa = module_args(
            Instance::Release,
            DeviceRole::Chat,
            Path::new("/h/k.sofa"),
            Kind::Sofa,
        );
        assert_eq!(sofa.matches("label = spatializer").count(), 8);
        assert!(sofa.contains("\"Azimuth\" = 150"));
        assert!(
            sofa.contains(
                "inputs = [ \"spFL:In\" \"spFR:In\" \"spFC:In\" \"spLFE:In\" \"spRL:In\""
            )
        );
        assert!(sofa.contains("FreeSeries Chat Virtual Surround"));
        // Braces balance.
        for s in [&wav, &sofa] {
            assert_eq!(s.matches('{').count(), s.matches('}').count());
            assert_eq!(s.matches('[').count(), s.matches(']').count());
        }
    }

    #[test]
    fn the_host_config_is_the_stock_client_setup_plus_our_module() {
        let c = host_conf("{ x = 1 }");
        assert!(c.contains("libpipewire-module-protocol-native"));
        assert!(c.contains("name = libpipewire-module-filter-chain args = { x = 1 }"));
        assert_eq!(c.matches('{').count(), c.matches('}').count());
        assert_eq!(c.matches('[').count(), c.matches(']').count());
    }

    #[test]
    fn config_roundtrips_and_ignores_unknowns() {
        let c: Config =
            serde_json::from_str(r#"{"hrir":"/x.wav","channels":["main","chat"],"future":1}"#)
                .unwrap();
        assert_eq!(c.channels, [DeviceRole::Main, DeviceRole::Chat]);
        let c: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(c, Config::default());
    }
}
