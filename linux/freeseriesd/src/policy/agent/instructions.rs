//! owned by WP25: the agent's `tools/list` and `initialize` instructions.
//!
//! `JSON.stringify(TOOLS)` and `JSON.stringify(INSTRUCTIONS)` exactly as `app/src/agent.ts` produces them
//! under the Linux copy table (WP19's exporter calls `setPlatform("linux")` first), kept as rodata and
//! never parsed at run time.

pub const TOOLS_JSON: &str =
    include_str!("../../../tests/fixtures/policy/agent/linux/tools_list.json");
pub const INSTRUCTIONS_JSON: &str =
    include_str!("../../../tests/fixtures/policy/agent/linux/instructions.json");
