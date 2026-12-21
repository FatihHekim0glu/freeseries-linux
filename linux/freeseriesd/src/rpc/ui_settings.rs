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
    format!("claude mcp add --transport http freeseries {url} --header \"Authorization: Bearer {token}\"")
}

/// `{on, url, token, connect}` as the settings and the endpoint are now.
fn view() -> Value {
    let (on, token) = settings::with(|s| (s.agent, s.agent_token.clone())).unwrap_or_default();
    let port = cx().instance.agent_port();
    let url = (on && !token.is_empty() && mcp::is_open_with(port, &token)).then(|| format!("http://127.0.0.1:{port}/mcp"));
    let connect = url.as_deref().map(|u| connect_line(u, &token));
    json!({ "on": on, "url": url, "token": token, "connect": connect })
}

fn agent_enable(call: &Call) -> Result<Value, String> {
    let enabled: bool = call.get("enabled")?;
    let mut patch = json!({ "agent": enabled });
    if enabled && settings::with(|s| s.agent_token.is_empty()).unwrap_or(true) {
        patch["agentToken"] = json!(new_token()?);
    }
    let j = Json::parse(&patch.to_string()).ok_or("could not build the settings patch")?;
    settings::patch(&j)?;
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
        assert!(a.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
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
}
