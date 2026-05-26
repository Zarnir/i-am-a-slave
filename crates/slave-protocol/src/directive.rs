use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

use slave_core::Budget;

/// Frames slave sends to the host slash-command via stdout.
///
/// Every frame is JSON, one per line. The host parses each line, dispatches based on the
/// `directive` discriminator, and replies with the corresponding `Event` on slave's stdin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "directive", rename_all = "snake_case")]
pub enum Directive {
    /// Handshake — first frame slave emits. Reports its protocol version and capabilities.
    Hello {
        protocol_version: u32,
        slave_version: String,
        capabilities: Capabilities,
    },

    /// The host MUST invoke its native `Task` tool with the supplied agent prompt, tool
    /// allowlist, and cwd. After the task returns, reply with `Event::AgentComplete`
    /// (or `Event::AgentFailed`).
    RunAgent {
        request_id: String,
        agent_name: String,
        prompt: String,
        allowed_tools: Vec<String>,
        cwd: PathBuf,
        max_turns: u32,
        timeout_seconds: u64,
    },

    /// Informational — tell the host about a state machine transition. Not required to reply.
    StateUpdate {
        state: serde_json::Value,
        sprint: Option<u32>,
        active_count: usize,
        budget: Budget,
    },

    /// Ask the human a question (PlanReview gate, RFC resolution).
    PromptUser {
        request_id: String,
        message: String,
        allow_multiline: bool,
    },

    /// Run a real verify command (`cargo test`, `npm test`, ...).
    RunVerify {
        request_id: String,
        cwd: PathBuf,
        cmd: String,
        args: Vec<String>,
        env: HashMap<String, String>,
    },

    /// Run a shell command (e.g. `gh pr create`).
    RunShell {
        request_id: String,
        cwd: PathBuf,
        cmd: String,
        args: Vec<String>,
    },

    /// Heartbeat probe — host should reply with `Event::Heartbeat` quickly.
    Ping,

    /// Terminal frames.
    Done {
        pr_url: Option<String>,
        branch: String,
        spent_usd: Decimal,
    },
    BlockedRfc {
        reason: String,
        rfc_path: PathBuf,
    },
    Error {
        message: String,
        retriable: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Capabilities {
    pub recommended_parallel: u32,
    pub supports_shell: bool,
    pub supports_user_prompt: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            recommended_parallel: 3,
            supports_shell: true,
            supports_user_prompt: true,
        }
    }
}
