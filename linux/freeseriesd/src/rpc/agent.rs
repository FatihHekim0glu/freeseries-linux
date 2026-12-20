//! owned by WP16: set_agent, agent_reply (`UiBus::answer`); event `agent-request`.

use super::{Call, Handled};

pub fn handle(_call: &Call) -> Handled {
    Handled::NotMine
}
