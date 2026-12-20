//! owned by WP16: set_agent, agent_reply (`UiBus::answer`); event `agent-request`.
//!
//! Stage 1 (§11.8): the daemon owns the MCP door and the UI still owns the tools. Every message the
//! door accepts goes to the window as the `agent-request` event `{id, message}`, as the Windows
//! `UiBridge` emits it; the window's `agent_reply {id, message}` finishes the waiting request (no
//! message: it was a notification, 202). No window connected: 503 at once. No reply in 30 s: 503.

use serde_json::{Value, json};

use super::{Call, Handled};
use crate::daemon::cx;
use crate::ipc;
use crate::mcp::{self, Handler, Reply, Step, Ticket};

/// The shortest token Windows accepts (`set_agent`).
const MIN_TOKEN: usize = 16;

/// Stage 1's handler: forwards to the window.
pub struct Bridge;

impl Handler for Bridge {
    fn handle(&mut self, ticket: Ticket, message: String, _now: u64) -> Step {
        let sent = ipc::ui_client().is_some_and(|ui| {
            ipc::send_event(
                ui,
                "agent-request",
                &json!({ "id": ticket, "message": message }),
            );
            true
        });
        if sent {
            Step::Wait(None)
        } else {
            Step::Done(Reply::Unavailable)
        }
    }

    fn ui_left(&mut self) -> bool {
        true
    }
}

pub fn handle(call: &Call) -> Handled {
    match call.cmd {
        "set_agent" => set_agent(call).into(),
        "agent_reply" => agent_reply(call).into(),
        _ => Handled::NotMine,
    }
}

/// Opens or closes the MCP endpoint. Returns its URL while open, `null` when closed.
fn set_agent(call: &Call) -> Result<Value, String> {
    let enabled: bool = call.get("enabled")?;
    let token: String = call.get("token")?;
    if !enabled {
        mcp::disable(); // waiting requests get 503, the port is free
        return Ok(Value::Null);
    }
    if token.len() < MIN_TOKEN {
        mcp::disable();
        return Err("agent access needs a token".into());
    }
    let cx = cx();
    let port = cx.instance.agent_port();
    if mcp::is_open_with(port, &token) {
        // Nothing changed: leave the requests in flight alone, as Windows' detached threads do.
        return Ok(Value::String(format!("http://127.0.0.1:{port}/mcp")));
    }
    let url = mcp::enable(&cx, port, token, Box::new(Bridge))
        .map_err(|e| format!("Couldn't open port {port} for agents: {e}"))?;
    log::info!("agent access on at {url}");
    Ok(Value::String(url))
}

/// The window's answer to an `agent-request`. A ticket that is gone (503 already sent) is ignored.
fn agent_reply(call: &Call) -> Result<Value, String> {
    let id: Ticket = call.get("id")?;
    let message: Option<String> = call.get("message")?;
    mcp::complete(
        id,
        if let Some(json) = message {
            Reply::Json(json)
        } else {
            Reply::Accepted
        },
    );
    Ok(Value::Null)
}
