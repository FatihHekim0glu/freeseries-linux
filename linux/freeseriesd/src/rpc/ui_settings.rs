//! UI helpers for the native window's Settings page (package P8), so the window holds no logic of its own:
//! the agent token and the connect line are the daemon's.
//!
//! | Command | Request | Response |
//! |---|---|---|
//! | `agent_enable` | `{enabled}` | the same object as `agent_connect`, after the change |
//! | `agent_connect` | `{}` | `{on, url, token, connect}`; `url` and `connect` are `null` while the endpoint is closed |
//!
//! `agent_enable {enabled: true}` makes a token (32 hex characters from the kernel's random source) when
//! the settings hold none, then patches `agent` and `agentToken` like the React window did
//! (`crypto.randomUUID()` without dashes); the endpoint follows the settings (`rpc/agent.rs`). A token that
//! cannot be made is an error and nothing is patched, so the switch stays off. `connect` is the full
//! `claude mcp add --transport http freeseries <url> --header "Authorization: Bearer <token>"` line
//! (views.tsx Settings). No thread, no timer, nothing kept between calls.

use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::ipc::Peer;
use crate::mcp;
use crate::policy::settings::{self, Json};

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "agent_enable" => agent_enable(call).into(),
        "agent_connect" => Handled::Now(Ok(view())),
        _ => Handled::NotMine,
    }
}

/// 32 lowercase hex characters from 16 random bytes.
fn new_token() -> Result<String, String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("Could not create a secure agent token: {e}"))?;
    Ok(hex(&b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The line that adds the endpoint to Claude Code.
fn connect_line(url: &str, token: &str) -> String {
    format!(
        "claude mcp add --transport http freeseries {url} --header \"Authorization: Bearer {token}\""
    )
}

/// `{on, url, token, connect}` as the settings and the endpoint are now.
fn view() -> Value {
    let (on, token) = settings::with(|s| (s.agent, s.agent_token.clone())).unwrap_or_default();
    let port = cx().instance.agent_port();
    let url = (on && !token.is_empty() && mcp::is_open_with(port, &token))
        .then(|| format!("http://127.0.0.1:{port}/mcp"));
    let connect = url.as_deref().map(|u| connect_line(u, &token));
    json!({ "on": on, "url": url, "token": token, "connect": connect })
}

/// The settings patch for the agent switch: a token is made only when none is stored; a token that cannot be
/// made is an error (nothing is patched, the switch stays off).
fn enable_patch(
    enabled: bool,
    token_empty: bool,
    mk_token: impl FnOnce() -> Result<String, String>,
) -> Result<Value, String> {
    let mut patch = json!({ "agent": enabled });
    if enabled && token_empty {
        patch["agentToken"] = json!(mk_token()?);
    }
    Ok(patch)
}

fn agent_enable(call: &Call) -> Result<Value, String> {
    let enabled: bool = call.get("enabled")?;
    let empty = settings::with(|s| s.agent_token.is_empty()).unwrap_or(true);
    let patch = enable_patch(enabled, empty, new_token)?;
    let j = Json::parse(&patch.to_string()).ok_or("could not build the settings patch")?;
    // The window's own write counts as its first write (a reopened window then gets the settings from state_get).
    if matches!(call.peer(), Some((Peer::Ui, _))) {
        settings::patch_from_ui(&j)?;
    } else {
        settings::patch(&j)?;
    }
    Ok(view())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_32_hex_and_differ() {
        let a = new_token().unwrap();
        let b = new_token().unwrap();
        assert_eq!(a.len(), 32);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        );
        assert_ne!(a, b);
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }

    #[test]
    fn connect_line_is_the_claude_code_command() {
        assert_eq!(
            connect_line("http://127.0.0.1:7777/mcp", "abc"),
            "claude mcp add --transport http freeseries http://127.0.0.1:7777/mcp --header \"Authorization: Bearer abc\""
        );
    }

    #[test]
    fn enable_patch_makes_a_token_only_when_none_is_stored() {
        let p = enable_patch(true, true, || Ok("tok".into())).unwrap();
        assert_eq!(p, json!({"agent": true, "agentToken": "tok"}));
        let p = enable_patch(true, false, || panic!("token must be kept")).unwrap();
        assert_eq!(p, json!({"agent": true}));
    }

    #[test]
    fn enable_patch_keeps_the_token_when_switching_off() {
        let p = enable_patch(false, true, || panic!("no token when off")).unwrap();
        assert_eq!(p, json!({"agent": false}));
    }

    #[test]
    fn enable_patch_fails_without_a_token() {
        assert_eq!(
            enable_patch(true, true, || Err("no random".into())),
            Err("no random".into())
        );
    }
}
