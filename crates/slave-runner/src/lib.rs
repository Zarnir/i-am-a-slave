//! Multi-adapter LLM runner abstraction.
//!
//! Every concrete `Runner` impl produces the same `RunnerEvent` stream so the orchestrator
//! is adapter-agnostic. Feature-gated implementations:
//! - `runner-claude` (default) → shell out to `claude -p` (M2)
//! - `runner-opencode`         → shell out to `opencode -p` (M13)
//! - `runner-sdk`              → call Anthropic API directly (M14)
//!
//! Always-on impls (no feature gate, zero extra deps):
//! - `MockRunner` — replays canned event sequences for tests (M1)
//! - `HostRpcRunner` — for `slave serve` mode (M11)

pub mod cost;
pub mod error;
pub mod host_rpc;
pub mod mock;
pub mod stream;

#[cfg(feature = "runner-claude")]
pub mod claude_cli;

#[cfg(feature = "runner-opencode")]
pub mod opencode_cli;

#[cfg(feature = "runner-sdk")]
pub mod sdk;

pub use error::{Result, RunnerError};
pub use host_rpc::HostRpcRunner;
pub use mock::{MockRunner, ScriptBuilder};

use async_trait::async_trait;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

// ============================================================================
// Runtime selection
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    /// Shell out to `claude -p` (default).
    ClaudeCli,
    /// Shell out to `opencode -p`.
    OpenCodeCli,
    /// Call Anthropic API directly via `anthropic-ai-sdk`.
    AnthropicSdk,
    /// Replay canned events; tests only.
    Mock,
    /// Delegate to host slash-command via stdio JSON-RPC.
    HostRpc,
}

impl std::fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            RuntimeKind::ClaudeCli    => "claude",
            RuntimeKind::OpenCodeCli  => "opencode",
            RuntimeKind::AnthropicSdk => "sdk",
            RuntimeKind::Mock         => "mock",
            RuntimeKind::HostRpc      => "host-rpc",
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeConfig {
    pub kind: RuntimeKind,
    /// Override the binary path (otherwise `which` is used).
    #[serde(default)]
    pub bin: Option<PathBuf>,
    /// API key for SDK adapter.
    #[serde(default)]
    pub api_key: Option<String>,
    /// Model identifier — interpretation depends on adapter (e.g. `claude-sonnet-4-6`).
    #[serde(default = "default_model")]
    pub model: String,
    /// Max conversation turns per agent invocation.
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
    /// Per-invocation timeout (seconds). Watchdog kills the runner on expiry.
    #[serde(default = "default_timeout_seconds")]
    pub timeout_seconds: u64,
}

fn default_model() -> String { "claude-sonnet-4-6".to_string() }
fn default_max_turns() -> u32 { 25 }
fn default_timeout_seconds() -> u64 { 600 }

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            kind: RuntimeKind::ClaudeCli,
            bin: None,
            api_key: None,
            model: default_model(),
            max_turns: default_max_turns(),
            timeout_seconds: default_timeout_seconds(),
        }
    }
}

// ============================================================================
// Run request / outcome / events
// ============================================================================

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    /// NDJSON event stream (preferred — enables mid-call progress + cost telemetry).
    StreamJson,
    /// Final text only.
    Text,
}

#[allow(clippy::derivable_impls)]
impl Default for OutputFormat {
    // Kept manual rather than derived so future variants don't silently change the
    // default just by re-ordering the enum.
    fn default() -> Self { Self::StreamJson }
}

#[derive(Debug)]
pub struct RunRequest {
    /// Already-rendered prompt (post-minijinja).
    pub prompt: String,
    /// Working directory for the agent — typically a per-story git worktree.
    pub cwd: PathBuf,
    /// Tool allowlist passed to claude/opencode CLI (`--allowed-tools`).
    /// Ignored by `AnthropicSdkRunner` (uses fixed tool defs).
    pub allowed_tools: Vec<String>,
    pub output_format: OutputFormat,
    pub max_turns: u32,
    pub timeout: Duration,
    /// Resume an existing session for context continuity (CLI adapters only).
    pub session_id: Option<String>,
    /// Remaining USD budget; watchdog kills subprocess when cumulative cost exceeds.
    pub remaining_budget_usd: Decimal,
    /// Where to emit live progress events.
    pub event_tx: mpsc::Sender<RunnerEvent>,
    /// Optional extra env vars merged into subprocess (e.g. `RUST_LOG`).
    pub extra_env: HashMap<String, String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunOutcome {
    /// Last assistant text the agent produced.
    pub final_text: String,
    /// Parsed JSON if `final_text` is a valid JSON document.
    pub final_json: Option<serde_json::Value>,
    pub turns: u32,
    pub cost_usd: Decimal,
    pub duration: Duration,
    pub session_id: Option<String>,
    pub exit_code: i32,
}

/// Live events streamed during a single `run()` invocation. Consumers (TUI, log mode,
/// budget tracker, host slash command) subscribe via `RunRequest::event_tx`.
#[derive(Clone, Debug, PartialEq)]
pub enum RunnerEvent {
    /// Subprocess spawned (or mock started). Reports pid where applicable.
    Started { pid: u32 },
    /// Agent invoked a tool. `input` is the raw tool input JSON.
    ToolUse { name: String, input: serde_json::Value },
    /// Streaming assistant text chunk.
    AssistantText(String),
    /// Cumulative cost observed so far (best-effort — adapters that don't emit
    /// per-message cost will only emit a final figure inside `Finished`).
    PartialCost(Decimal),
    /// Periodic liveness ping — keeps TUI spinner alive during long calls.
    Heartbeat,
    /// Terminal event. Always the last event in a successful stream.
    Finished(RunOutcome),
}

// ============================================================================
// Runner trait
// ============================================================================

#[async_trait]
pub trait Runner: Send + Sync {
    async fn run(&self, req: RunRequest) -> Result<RunOutcome>;
    fn kind(&self) -> RuntimeKind;
}

// ============================================================================
// build_runner — feature-gated dispatch
// ============================================================================

/// Construct a `Runner` from a `RuntimeConfig`. Returns `RunnerError::AdapterDisabled`
/// if the requested adapter wasn't compiled in.
///
/// Note: as of M1, only `Mock` is implemented. The CLI / SDK / HostRpc adapters arrive
/// in M2 / M11 / M13 / M14, and each adds an arm here.
pub fn build_runner(cfg: &RuntimeConfig) -> Result<Box<dyn Runner>> {
    match &cfg.kind {
        RuntimeKind::Mock => Ok(Box::new(MockRunner::new())),
        RuntimeKind::HostRpc => Ok(Box::new(host_rpc::HostRpcRunner::from_process_io())),
        #[cfg(feature = "runner-claude")]
        RuntimeKind::ClaudeCli => Ok(Box::new(claude_cli::ClaudeCliRunner::discover(cfg)?)),
        #[cfg(not(feature = "runner-claude"))]
        RuntimeKind::ClaudeCli => Err(RunnerError::AdapterDisabled(RuntimeKind::ClaudeCli)),
        #[cfg(feature = "runner-opencode")]
        RuntimeKind::OpenCodeCli => Ok(Box::new(opencode_cli::OpenCodeRunner::discover(cfg)?)),
        #[cfg(not(feature = "runner-opencode"))]
        RuntimeKind::OpenCodeCli => Err(RunnerError::AdapterDisabled(RuntimeKind::OpenCodeCli)),
        #[cfg(feature = "runner-sdk")]
        RuntimeKind::AnthropicSdk => Ok(Box::new(sdk::AnthropicSdkRunner::new(cfg)?)),
        #[cfg(not(feature = "runner-sdk"))]
        RuntimeKind::AnthropicSdk => Err(RunnerError::AdapterDisabled(RuntimeKind::AnthropicSdk)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_kind_display() {
        assert_eq!(RuntimeKind::ClaudeCli.to_string(), "claude");
        assert_eq!(RuntimeKind::OpenCodeCli.to_string(), "opencode");
        assert_eq!(RuntimeKind::AnthropicSdk.to_string(), "sdk");
        assert_eq!(RuntimeKind::Mock.to_string(), "mock");
        assert_eq!(RuntimeKind::HostRpc.to_string(), "host-rpc");
    }

    #[test]
    fn runtime_config_serde_round_trip() {
        let cfg = RuntimeConfig {
            kind: RuntimeKind::ClaudeCli,
            bin: Some(PathBuf::from("/usr/local/bin/claude")),
            api_key: None,
            model: "claude-opus-4-7".into(),
            max_turns: 50,
            timeout_seconds: 900,
        };
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"kind\":\"claude_cli\""));
        let back: RuntimeConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.model, "claude-opus-4-7");
        assert_eq!(back.max_turns, 50);
    }

    #[test]
    fn runtime_config_defaults_apply() {
        let json = r#"{"kind":"claude_cli"}"#;
        let cfg: RuntimeConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.model, "claude-sonnet-4-6");
        assert_eq!(cfg.max_turns, 25);
        assert_eq!(cfg.timeout_seconds, 600);
    }

    #[test]
    fn build_runner_mock_works() {
        let cfg = RuntimeConfig { kind: RuntimeKind::Mock, ..Default::default() };
        let r = build_runner(&cfg).expect("mock must always be available");
        assert_eq!(r.kind(), RuntimeKind::Mock);
    }

    /// `OpenCodeCli` is wired in M13 under the `runner-opencode` feature.
    /// - Without the feature: `build_runner` returns `AdapterDisabled(OpenCodeCli)`.
    /// - With the feature: `build_runner` resolves to a real `OpenCodeRunner` (or
    ///   `BinaryNotFound` if `opencode` isn't on PATH and no `bin` override is given).
    #[cfg(not(feature = "runner-opencode"))]
    #[test]
    fn build_runner_opencode_adapter_disabled_without_feature() {
        let cfg = RuntimeConfig { kind: RuntimeKind::OpenCodeCli, ..Default::default() };
        match build_runner(&cfg) {
            Err(RunnerError::AdapterDisabled(RuntimeKind::OpenCodeCli)) => {}
            Err(other) => panic!("expected AdapterDisabled(OpenCodeCli), got {other:?}"),
            Ok(_) => panic!("expected error, got Ok"),
        }
    }

    /// With `runner-opencode` compiled in, dispatch must NOT return `AdapterDisabled`.
    /// We point at a non-existent path so we deterministically get `BinaryNotFound`
    /// regardless of whether `opencode` is on the host's PATH.
    #[cfg(feature = "runner-opencode")]
    #[test]
    fn build_runner_opencode_dispatch_under_feature() {
        let cfg = RuntimeConfig {
            kind: RuntimeKind::OpenCodeCli,
            bin: Some(PathBuf::from("/definitely/not/a/real/path/opencode")),
            ..Default::default()
        };
        match build_runner(&cfg) {
            Err(RunnerError::BinaryNotFound { name, .. }) => assert_eq!(name, "opencode"),
            Err(RunnerError::AdapterDisabled(_)) => {
                panic!("OpenCodeCli should NOT be AdapterDisabled when runner-opencode is on")
            }
            Err(other) => panic!("expected BinaryNotFound, got error {other:?}"),
            Ok(r) => panic!("expected BinaryNotFound, got Ok with kind={:?}", r.kind()),
        }
    }

    /// When `runner-claude` is compiled in (the default), `build_runner` should accept
    /// the request and return a real `ClaudeCliRunner` (so long as `claude` is on PATH
    /// or `bin` points at something — when neither is true we expect `BinaryNotFound`,
    /// not `AdapterDisabled`).
    #[cfg(feature = "runner-claude")]
    #[test]
    fn build_runner_claude_dispatch_under_default_features() {
        let cfg = RuntimeConfig {
            kind: RuntimeKind::ClaudeCli,
            bin: Some(PathBuf::from("/definitely/not/a/real/path/claude")),
            ..Default::default()
        };
        match build_runner(&cfg) {
            Err(RunnerError::BinaryNotFound { name, .. }) => assert_eq!(name, "claude"),
            Err(RunnerError::AdapterDisabled(_)) => {
                panic!("ClaudeCli should NOT be AdapterDisabled when runner-claude is on")
            }
            Err(other) => panic!("expected BinaryNotFound, got error {other:?}"),
            Ok(r) => panic!("expected BinaryNotFound, got Ok with kind={:?}", r.kind()),
        }
    }
}
