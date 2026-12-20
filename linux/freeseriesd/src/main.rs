//! `freeseriesd`: the FreeSeries daemon and its command line (plan §5.1).
//!
//! - `freeseriesd [run]`: the daemon (the systemd user service runs this).
//! - `freeseriesd ctl <cmd> [json]`: one command over the UI socket, the reply printed as JSON. Exit 0;
//!   1 when the daemon answered `err`; 2 for a usage error; 3 when the daemon is not running.
//! - `freeseriesd action <id>`: a tray or hotkey action (`ctl action {"id":…}`), for desktop shortcuts.
//! - `freeseriesd headset-release`: `ExecStopPost`, frees the headset if this instance owned it.
//!
//! `FREESERIES_INSTANCE=dev` selects the development instance everywhere.

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("freeseriesd runs on Linux only; on Windows, FreeSeries is the Tauri app");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
fn main() {
    use freeseriesd::{daemon, headset_host, ipc, paths};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let run = || {
        // While this is still the only thread: the signal mask is inherited by every thread created
        // later (pre-work C1), and the environment must not change once threads exist. Only the daemon
        // blocks signals; Ctrl-C still stops a waiting `ctl`.
        daemon::block_signals();
        daemon::limit_arenas();
        let early = daemon::take_early_env();
        daemon::run(early)
    };
    let socket = || -> Result<std::path::PathBuf, String> {
        let instance = paths::Instance::from_env()?;
        Ok(paths::Paths::from_env(instance)?.socket())
    };
    let ctl = |cmd: &str, json: Result<serde_json::Value, String>| -> i32 {
        freeseriesd::log::init_cli();
        match socket().and_then(|s| json.map(|j| (s, j))) {
            Ok((socket, json)) => ipc::client::ctl(&socket, cmd, json),
            Err(e) => {
                eprintln!("freeseriesd: {e}");
                2
            }
        }
    };
    let code = match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [] | ["run"] => run(),
        ["ctl", cmd] => ctl(cmd, Ok(serde_json::json!({}))),
        ["ctl", cmd, json] => ctl(cmd, ipc::client::parse_args(Some(json))),
        ["action", id] => ctl("action", Ok(serde_json::json!({ "id": id }))),
        // The helper launcher of the surround path (pw/spatial.rs): runs before anything else.
        ["exec-child", ..] => freeseriesd::pw::spatial::exec_child(&args[1..]),
        ["headset-release"] => {
            freeseriesd::log::init_cli();
            headset_host::release_cli()
        }
        ["--version" | "-V" | "version"] => {
            println!(
                "freeseriesd {} ({})",
                freeseriesd::VERSION,
                freeseriesd::COMMIT
            );
            0
        }
        ["--help" | "-h" | "help"] => {
            println!("{USAGE}");
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    };
    std::process::exit(code);
}

#[cfg(target_os = "linux")]
const USAGE: &str = "usage: freeseriesd [run]
       freeseriesd ctl <command> [json-object]
       freeseriesd action <id>
       freeseriesd headset-release
       freeseriesd --version";
