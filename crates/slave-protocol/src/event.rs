use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Frames the host slash-command sends back to slave via stdin.
///
/// Replies that correspond to outstanding directives carry the originating `request_id`
/// so slave can correlate async responses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// Handshake reply. Host advertises its protocol version + actual concurrency cap.
    /// If `protocol_version` doesn't match slave's `PROTOCOL_VERSION`, slave exits with
    /// `Directive::Error { retriable: false }`.
    Hello {
        protocol_version: u32,
        host_name: String,
        host_version: String,
        max_concurrent_agents: u32,
    },

    /// Successful `Task` reply for a `RunAgent` directive.
    AgentComplete {
        request_id: String,
        final_text: String,
        final_json: Option<serde_json::Value>,
        cost_usd: Option<Decimal>,
        session_id: Option<String>,
        turns: Option<u32>,
    },

    AgentFailed {
        request_id: String,
        error: String,
        cost_usd: Option<Decimal>,
    },

    UserResponse {
        request_id: String,
        response: String,
    },

    VerifyResult {
        request_id: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
        duration_ms: u64,
    },

    ShellResult {
        request_id: String,
        exit_code: i32,
        stdout: String,
        stderr: String,
    },

    Heartbeat,
    Pause { reason: String },
    Resume,
    Cancel,
}
