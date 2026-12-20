//! owned by WP16: about, open_log_folder, log_subscribe; event `log`.
//!
//! `log` events go to the clients that called `log_subscribe` (the window's Log page, `ctl`): first
//! what the 64 KiB ring still holds, then every new line. The tap exists only while someone is
//! subscribed, so an idle daemon posts nothing for its log lines.

use std::cell::RefCell;

use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::{Main, cx};
use crate::ipc::{self, ClientId};

thread_local! {
    /// Clients that get `log` events (main loop).
    static SUBSCRIBERS: RefCell<Vec<ClientId>> = const { RefCell::new(Vec::new()) };
}

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "about" => Handled::Now(Ok(
            json!({ "version": crate::VERSION, "commit": crate::COMMIT, "dev": cx().instance.is_dev() }),
        )),
        "open_log_folder" => open_log_folder().into(),
        "log_subscribe" => log_subscribe(call).into(),
        _ => Handled::NotMine,
    }
}

/// `xdg-open` on the logs folder (plan §13). No thread and no zombie: a short-lived `sh` starts the
/// opener in the background and exits at once, so it is reaped here in milliseconds and the opener
/// belongs to init/systemd --user (a subreaper), however long the file manager runs.
fn open_log_folder() -> Result<Value, String> {
    let dir = cx().paths.logs();
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let status = std::process::Command::new("/bin/sh")
        .args([
            "-c",
            r#"exec xdg-open "$1" </dev/null >/dev/null 2>&1 &"#,
            "xdg-open",
        ])
        .arg(&dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("couldn't run xdg-open: {e}"))?;
    if !status.success() {
        return Err("couldn't run xdg-open".into());
    }
    Ok(Value::Null)
}

fn log_subscribe(call: &Call) -> Result<Value, String> {
    let first = SUBSCRIBERS.with(|s| {
        let mut s = s.borrow_mut();
        if s.contains(&call.client) {
            return None;
        }
        s.push(call.client);
        Some(s.len() == 1)
    });
    let Some(first) = first else {
        return Ok(Value::Null);
    };
    if first {
        let main = cx().main.clone();
        crate::log::set_tap(Some(Box::new(move |line| tap(&main, line))));
    }
    // What the ring holds goes first, in order, to this client only.
    for line in crate::log::recent().lines() {
        ipc::send_event(call.client, "log", &entry(line));
    }
    Ok(Value::Null)
}

/// Called on whichever thread logged: hands the line to the main loop. Must not log.
fn tap(main: &Main, line: &str) {
    let line = line.to_string();
    main.post(move || {
        let data = entry(&line);
        SUBSCRIBERS.with(|s| {
            for client in s.borrow().iter() {
                ipc::send_event(*client, "log", &data);
            }
        });
    });
}

/// `[date][target][LEVEL] message` → `{level, message}`; the page has its own time column, so the
/// bracketed prefix is dropped as the Windows page does.
fn entry(line: &str) -> Value {
    let (mut message, mut last) = (line, "");
    while message.starts_with('[') {
        let Some(end) = message.find(']') else { break };
        last = &message[1..end];
        message = &message[end + 1..];
    }
    let level = match last {
        "ERROR" => "error",
        "WARN" => "warn",
        _ => "info",
    };
    json!({ "level": level, "message": message.trim_start() })
}

/// Start-up: forget a subscriber that left, and stop tapping when the last one has.
pub fn start() {
    ipc::on_disconnect(|client, _| {
        let empty = SUBSCRIBERS.with(|s| {
            let mut s = s.borrow_mut();
            let had = s.len();
            s.retain(|c| *c != client);
            had > 0 && s.is_empty()
        });
        if empty {
            crate::log::set_tap(None);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_become_level_and_message() {
        assert_eq!(
            entry("[2026-12-20][10:00:00][freeseriesd::pw][WARN] link lost"),
            json!({"level": "warn", "message": "link lost"})
        );
        assert_eq!(
            entry("[d][t][x][ERROR] boom [not a prefix]"),
            json!({"level": "error", "message": "boom [not a prefix]"})
        );
        assert_eq!(
            entry("[d][t][x][INFO] hi"),
            json!({"level": "info", "message": "hi"})
        );
        assert_eq!(entry("plain"), json!({"level": "info", "message": "plain"}));
    }
}
