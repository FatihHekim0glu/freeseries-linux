//! owned by WP16: set_agent, agent_reply (`UiBus::answer`); event `agent-request`.
//!
//! Stage 1 (§11.8): the daemon owns the MCP door and the UI still owns the tools. Every message the
//! door accepts goes to the window as the `agent-request` event `{id, message}`, as the Windows
//! `UiBridge` emits it; the window's `agent_reply {id, message}` finishes the waiting request (no
//! message: it was a notification, 202). No window connected: 503 at once. No reply in 30 s: 503.

use std::cell::RefCell;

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
        "agent_status" => Handled::Now(Ok(status_json())),
        "agent_reply" => agent_reply(call).into(),
        _ => Handled::NotMine,
    }
}

// ---- Stage 2: the endpoint follows the settings ----------------------------------------------------

/// What the endpoint last did, as `agent_status` and the `agent` event report it.
#[derive(Default, Clone, PartialEq)]
struct Status {
    url: Option<String>,
    error: Option<String>,
}

thread_local! {
    static STATUS: RefCell<Status> = RefCell::new(Status::default());
    /// The `(agent, agentToken)` the endpoint was last set up for: only a change of these touches the
    /// endpoint (a tool that patches the settings from inside a request must not find it borrowed).
    static APPLIED: RefCell<Option<(bool, String)>> = const { RefCell::new(None) };
}

fn status_json() -> Value {
    STATUS.with(|s| {
        let s = s.borrow();
        json!({ "url": s.url, "error": s.error })
    })
}

fn set_status(now: Status) {
    let changed = STATUS.with(|s| s.replace(now.clone()) != now);
    if changed {
        ipc::emit("agent", &status_json());
    }
}

/// Stage 2 (`policy::agent::start`, the area is on): agent access is `settings.agent` with a token of 16
/// characters or more, at start and after every settings change; the window's `set_agent` is not needed.
/// A failure to open the port is kept as `error` (`agent_status`, event `agent`).
pub fn follow_settings() {
    crate::policy::settings::on_change(|s| apply(s.agent, &s.agent_token));
    if let Some((on, token)) = crate::policy::settings::with(|s| (s.agent, s.agent_token.clone())) {
        apply(on, &token);
    }
}

fn apply(agent: bool, token: &str) {
    let unchanged = APPLIED.with(|a| {
        a.borrow()
            .as_ref()
            .is_some_and(|(on, t)| *on == agent && t == token)
    });
    if unchanged {
        return;
    }
    APPLIED.with(|a| *a.borrow_mut() = Some((agent, token.to_owned())));
    if agent && token.len() >= MIN_TOKEN {
        let cx = cx();
        let port = cx.instance.agent_port();
        if mcp::is_open_with(port, token) {
            return;
        }
        set_status(
            match mcp::enable(&cx, port, token.to_owned(), Box::new(Bridge)) {
                Ok(url) => {
                    log::info!("agent access on at {url}");
                    Status {
                        url: Some(url),
                        error: None,
                    }
                }
                Err(e) => Status {
                    url: None,
                    error: Some(format!("Couldn't open port {port} for agents: {e}")),
                },
            },
        );
    } else {
        mcp::disable();
        set_status(Status {
            url: None,
            error: agent.then(|| "agent access needs a token".to_string()),
        });
    }
}

/// Opens or closes the MCP endpoint. Returns its URL while open, `null` when closed.
fn set_agent(call: &Call) -> Result<Value, String> {
    let r = set_agent_inner(call);
    set_status(Status {
        url: r.as_ref().ok().and_then(|v| v.as_str().map(str::to_owned)),
        error: r.as_ref().err().cloned(),
    });
    r
}

fn set_agent_inner(call: &Call) -> Result<Value, String> {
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
