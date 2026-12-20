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
//! measurements in docs/linux-port-status.md): PipeWire 1.6.12's filter-graph plugins leak on every load and
//! unload (the builtin convolver about 230 kB per switch cycle, the `sofa` plugin about 3.3 MB, measured on
//! the daemon's heap in the sandbox), so "memory returns when the switch goes off" can only hold when the
//! graph lives in a process that ends. The helper dies with the daemon (`PR_SET_PDEATHSIG`), its nodes go
//! with it, and nothing of it runs on the daemon's loop or in its real-time paths.
//!
//! Memory is spent only while a switch is on: switching off ends the helper (links first). Nothing runs on a timer. The choice survives a restart in `spatial.json` next to `state.json`.
//!
//! Main thread only.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use freeseries::engine::DeviceRole;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::links::{self, LinkSet, Want};
use super::{Event, registry};
use crate::daemon::{Daemon, cx};
use crate::paths::{self, Instance};
use crate::state::CHANNEL_ORDER;

/// The module that does the work (`/usr/lib/pipewire-0.3`).
pub const MODULE: &str = "libpipewire-module-filter-chain";
/// The program that hosts it.
pub const HOST: &str = "pipewire";
/// How long the helper has to end after SIGTERM before it is killed.
const STOP_PATIENCE: Duration = Duration::from_millis(500);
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
    if kind == Kind::Wav {
        use std::io::Read;
        let mut head = Vec::new();
        std::fs::File::open(path)
            .and_then(|f| f.take(4096).read_to_end(&mut head))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        match wav_channels(&head) {
            Some(HESUVI_CHANNELS) => {}
            Some(n) => {
                return Err(format!(
                    "{} has {n} channels; a HeSuVi HRIR has {HESUVI_CHANNELS}",
                    path.display()
                ));
            }
            None => return Err(format!("{} is not a WAV file", path.display())),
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

/// A running chain: the helper process and the links into the channel. Dropping it destroys the links, then
/// ends the helper (its nodes go with it) and removes its config.
struct Chain {
    role: DeviceRole,
    child: Child,
    conf: PathBuf,
    links: Option<LinkSet>,
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.links = None;
        // SAFETY: plain kill(2) on our own child, which has not been reaped (`try_wait` said so or was
        // never asked).
        unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        let until = Instant::now() + STOP_PATIENCE;
        while Instant::now() < until && self.child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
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
    // A helper that dies takes its nodes with it; the removal is how the daemon finds out.
    cx.pw.observe(|ev| {
        if let Event::Removed(registry::Entry::Node(_)) = ev
            && CHAINS.with(|c| !c.borrow().is_empty())
        {
            reap();
        }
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
        return Err(format!("{MODULE} is not installed"));
    }
    let conf = cx
        .paths
        .runtime
        .join(format!("spatial-{}.conf", role.as_str()));
    paths::write_atomic(
        &conf,
        host_conf(&module_args(cx.instance, role, &hrir, kind)).as_bytes(),
    )
    .map_err(|e| format!("{}: {e}", conf.display()))?;
    let mut cmd = Command::new(HOST);
    cmd.arg("-c")
        .arg(&conf)
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    // SAFETY: only async-signal-safe calls (prctl, sigemptyset, sigprocmask) between fork and exec. The
    // daemon blocks its stop signals in every thread and the mask is inherited: the helper must be able to
    // take SIGTERM, and must die with the daemon.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong);
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            libc::sigprocmask(libc::SIG_SETMASK, &set, std::ptr::null_mut());
            Ok(())
        });
    }
    let child = cmd.spawn().map_err(|e| {
        let _ = std::fs::remove_file(&conf);
        format!("cannot start {HOST}: {e}")
    })?;
    let links = links::get().map(|l| l.add(wants(cx.instance, role), None));
    CHAINS.with(|c| {
        c.borrow_mut().push(Chain {
            role,
            child,
            conf,
            links,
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

fn unload(role: DeviceRole) -> bool {
    let gone: Vec<Chain> = CHAINS.with(|c| {
        let mut c = c.borrow_mut();
        let (gone, keep) = c.drain(..).partition(|c| c.role == role);
        *c = keep;
        gone
    });
    !gone.is_empty()
}

/// Forgets the chains whose helper has exited (a bad HRIR, a crash, someone's `kill`): their nodes are
/// gone, so the switch is off, and the reason is kept for the UI. The config keeps the channel, so the
/// next start tries again.
fn reap() {
    let dead: Vec<(DeviceRole, std::process::ExitStatus)> = CHAINS.with(|c| {
        c.borrow_mut()
            .iter_mut()
            .filter_map(|c| c.child.try_wait().ok().flatten().map(|st| (c.role, st)))
            .collect()
    });
    for (role, st) in dead {
        let msg = format!("the {} virtual surround stopped ({st})", role.as_str());
        log::warn!("{msg}");
        LAST_ERROR.with(|l| *l.borrow_mut() = Some(msg));
        unload(role);
    }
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

/// Is the module installed? (`spatial_state` tells the UI to hide the switch when it is not.)
fn module_present() -> bool {
    let dir = std::env::var_os("PIPEWIRE_MODULE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/lib/pipewire-0.3"));
    dir.join(format!("{MODULE}.so")).exists()
}

/// The reply to `spatial_state`.
pub fn state_json() -> Value {
    reap();
    let live: Vec<DeviceRole> = CHAINS.with(|c| c.borrow().iter().map(|c| c.role).collect());
    let cfg = CONFIG.with(|c| c.borrow().clone());
    let channels: serde_json::Map<String, Value> = CHANNEL_ORDER
        .into_iter()
        .filter(|r| super::nodes::exists(*r))
        .map(|r| (r.as_str().to_string(), json!(live.contains(&r))))
        .collect();
    json!({
        "available": module_present(),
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
