//! Thin wrappers around pw-link / pw-cat / pw-record. Everything honours the environment, so inside
//! tools/pw-sandbox/run.sh these talk to the sandbox server only (XDG_RUNTIME_DIR is a temp dir).
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub fn ports(dir_flag: &str) -> Vec<String> {
    // "-o" outputs, "-i" inputs
    let o = Command::new("pw-link")
        .arg(dir_flag)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    o.lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect()
}

/// First port of `node` that is an output usable as a tap: monitor_FL (sinks), capture_FL/capture_MONO (sources), output_FL/output_MONO.
pub fn tap_port(node: &str) -> Option<String> {
    let p = ports("-o");
    for suffix in [
        "monitor_FL",
        "monitor_MONO",
        "capture_FL",
        "capture_MONO",
        "output_FL",
        "output_MONO",
    ] {
        let want = format!("{node}:{suffix}");
        if p.contains(&want) {
            return Some(want);
        }
    }
    None
}

pub fn wait_port(full: &str, dir_flag: &str, secs: u64) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if ports(dir_flag).iter().any(|p| p == full) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

pub fn link(out: &str, inp: &str) -> Result<(), String> {
    let o = Command::new("pw-link")
        .args([out, inp])
        .output()
        .map_err(|e| e.to_string())?;
    if o.status.success() {
        Ok(())
    } else {
        Err(format!(
            "pw-link {out} {inp}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// Refuses to run against what looks like the user's live session unless FS_ALLOW_LIVE=1.
pub fn guard_live() -> Result<(), String> {
    let rd = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let remote = std::env::var("PIPEWIRE_REMOTE").unwrap_or_default();
    // libpipewire looks for its socket in PIPEWIRE_RUNTIME_DIR first, then XDG_RUNTIME_DIR: check both.
    let pw_rd = std::env::var("PIPEWIRE_RUNTIME_DIR").unwrap_or_default();
    let live = [&rd, &remote, &pw_rd]
        .iter()
        .any(|v| v.starts_with("/run/user/"));
    if live && std::env::var("FS_ALLOW_LIVE").as_deref() != Ok("1") {
        return Err("XDG_RUNTIME_DIR, PIPEWIRE_RUNTIME_DIR or PIPEWIRE_REMOTE points at a live session: run inside tools/pw-sandbox/run.sh (or set FS_ALLOW_LIVE=1 to measure the live graph on purpose)".into());
    }
    Ok(())
}

pub fn spawn(cmd: &str, args: &[String], stdin: Stdio, stdout: Stdio) -> Result<Child, String> {
    Command::new(cmd)
        .args(args)
        .stdin(stdin)
        .stdout(stdout)
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|e| format!("{cmd}: {e}"))
}
