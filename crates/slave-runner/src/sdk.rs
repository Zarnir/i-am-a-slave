//! `AnthropicSdkRunner` — M14 adapter that calls the Anthropic Messages API directly.
//!
//! Architecture per design plan §"AnthropicSdkRunner":
//! - One HTTP client per `run()` (vendored via reqwest); we re-use the `reqwest::Client`
//!   stored on the runner across calls so the connection pool is warm.
//! - Inline tool-use loop: each round-trip is a POST to `/v1/messages`. The model returns
//!   a mix of `text` and `tool_use` content blocks; we emit `RunnerEvent::AssistantText`
//!   per text block, execute each `tool_use` locally, then send the cumulative
//!   conversation back with a `user` turn carrying `tool_result` blocks. Loop until the
//!   model returns no `tool_use` blocks OR we hit `req.max_turns`.
//! - Cost: estimated from `usage.input_tokens` and `usage.output_tokens`. Default rates
//!   match Claude Sonnet 4 ($3/M input, $15/M output); other model strings get the same
//!   rate (estimation only — the orchestrator enforces hard caps).
//! - Watchdog: `tokio::time::timeout` wraps the entire loop so a misbehaving model can't
//!   exceed `req.timeout`.
//!
//! # Builtin tools
//!
//! Mirrors Claude Code's base set: `Read`, `Write`, `Edit`, `Grep`, `Glob`, `Bash`. All
//! file-path arguments are interpreted relative to `req.cwd` when not absolute. Bash runs
//! with `sh -c` and `current_dir = req.cwd`.
//!
//! # Limitation: no MCP / skills / sub-agents
//!
//! This adapter intentionally provides the BASE tool set only. Users who need MCP servers,
//! Claude Code skills, or sub-agent dispatch must use `ClaudeCliRunner` or
//! `OpenCodeRunner` — those adapters inherit the host's full tool surface. The SDK
//! adapter exists for headless / CI / Docker scenarios where no CLI is installed.

#![cfg(feature = "runner-sdk")]

use crate::error::{Result, RunnerError};
use crate::{RunOutcome, RunRequest, Runner, RunnerEvent, RuntimeConfig, RuntimeKind};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::{Duration, Instant};
use tracing::{debug, trace, warn};

/// Maximum size returned by the `Read` tool (256KiB). Larger files are truncated and
/// flagged in the tool result so the model knows.
const READ_TRUNCATE_BYTES: usize = 256 * 1024;

/// Output token cap per request. Anthropic Messages API requires `max_tokens`.
const MAX_TOKENS_PER_REQUEST: u32 = 4096;

/// Pricing in USD per token. Values reflect Claude Sonnet 4 list pricing as of late 2026
/// ($3/M input, $15/M output). The orchestrator enforces hard budget caps; this is an
/// estimate so the TUI / progress channel can show a running tally.
const INPUT_USD_PER_TOKEN: f64 = 3.0 / 1_000_000.0;
const OUTPUT_USD_PER_TOKEN: f64 = 15.0 / 1_000_000.0;

/// Anthropic API version header required on every `/v1/messages` POST.
const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Default base URL. Tests can construct the runner with `with_base_url` to point at a
/// mock server when needed (we don't unit-test the live API path itself; smoke test only).
const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

/// Short, neutral system prompt. Mirrors what we send to the CLI adapters minus the
/// CLI-specific tool hints — the SDK adapter's tool surface is fixed below.
const BUILTIN_SYSTEM: &str = "You are a coding agent. Use the provided tools to accomplish the user's task. \
Return JSON when the user asks for it.";

// ============================================================================
// Runner
// ============================================================================

/// Runner that calls Anthropic's Messages API directly via `reqwest`.
#[derive(Clone, Debug)]
pub struct AnthropicSdkRunner {
    client: reqwest::Client,
    api_key: String,
    model: String,
    base_url: String,
}

impl AnthropicSdkRunner {
    /// Construct from a `RuntimeConfig`. Pulls the API key from `cfg.api_key`, falling
    /// back to the `ANTHROPIC_API_KEY` environment variable. Returns
    /// `RunnerError::SdkUnavailable` when neither source yields a key.
    pub fn new(cfg: &RuntimeConfig) -> Result<Self> {
        let api_key = cfg
            .api_key
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok())
            .filter(|s| !s.is_empty())
            .ok_or(RunnerError::SdkUnavailable)?;

        // `RuntimeConfig::timeout_seconds` governs per-invocation budget at the orchestrator
        // layer; here we use it as the underlying HTTP client timeout so an upstream stall
        // can't hang the runner past the configured budget.
        let timeout = if cfg.timeout_seconds == 0 {
            Duration::from_secs(600)
        } else {
            Duration::from_secs(cfg.timeout_seconds)
        };

        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|e| RunnerError::Protocol(format!("reqwest client build failed: {e}")))?;

        let model = if cfg.model.is_empty() {
            "claude-sonnet-4-6".to_string()
        } else {
            cfg.model.clone()
        };

        Ok(Self {
            client,
            api_key,
            model,
            base_url: DEFAULT_BASE_URL.to_string(),
        })
    }

    /// Test-only constructor that points at a custom base URL. Not exposed publicly to
    /// keep the production surface small.
    #[cfg(test)]
    fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base_url = base.into();
        self
    }
}

#[async_trait]
impl Runner for AnthropicSdkRunner {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::AnthropicSdk
    }

    async fn run(&self, req: RunRequest) -> Result<RunOutcome> {
        let started_at = Instant::now();
        let _ = req.event_tx.send(RunnerEvent::Started { pid: 0 }).await;

        // The whole tool-use loop is wrapped in a single timeout future. We rely on this
        // (rather than per-request timeouts only) so a model that keeps emitting cheap
        // tool_use rounds still can't run past the orchestrator's deadline.
        let total_timeout = req.timeout;
        let work = self.run_loop(&req, started_at);
        let outcome = match tokio::time::timeout(total_timeout, work).await {
            Ok(res) => res?,
            Err(_) => {
                warn!(timeout_secs = total_timeout.as_secs(), "sdk run timed out");
                return Err(RunnerError::Timeout {
                    seconds: total_timeout.as_secs(),
                });
            }
        };

        let _ = req
            .event_tx
            .send(RunnerEvent::Finished(outcome.clone()))
            .await;
        Ok(outcome)
    }
}

impl AnthropicSdkRunner {
    /// Main tool-use loop. Kept on its own so the outer `run()` can wrap it in a timeout.
    async fn run_loop(&self, req: &RunRequest, started_at: Instant) -> Result<RunOutcome> {
        let url = format!("{}/v1/messages", self.base_url);
        let tools = builtin_tools();
        let max_turns = req.max_turns.max(1);

        // Conversation history grows on each round-trip. Each entry is a {role, content}
        // object matching the Messages API schema.
        let mut messages: Vec<Value> = vec![json!({
            "role": "user",
            "content": req.prompt,
        })];

        let mut cumulative_cost = Decimal::ZERO;
        let mut session_id: Option<String> = None;
        let mut last_text = String::new();
        let mut turn: u32 = 0;
        let mut clean_break = false;

        while turn < max_turns {
            turn += 1;

            let body = json!({
                "model": self.model,
                "max_tokens": MAX_TOKENS_PER_REQUEST,
                "system": BUILTIN_SYSTEM,
                "tools": tools,
                "messages": messages,
            });

            trace!(turn, model = %self.model, "sdk POST /v1/messages");
            let resp = self
                .client
                .post(&url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .header("content-type", "application/json")
                .json(&body)
                .send()
                .await
                .map_err(|e| RunnerError::Protocol(format!("sdk request failed: {e}")))?;

            let status = resp.status();
            if !status.is_success() {
                let text = resp.text().await.unwrap_or_default();
                return Err(RunnerError::NonZeroExit {
                    code: status.as_u16() as i32,
                    stderr: format!("anthropic api {}: {}", status, text),
                });
            }

            let payload: Value = resp
                .json()
                .await
                .map_err(|e| RunnerError::Protocol(format!("sdk response parse: {e}")))?;

            if session_id.is_none() {
                session_id = payload
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(String::from);
            }

            // Update cumulative cost estimate.
            if let Some(usage) = payload.get("usage") {
                let in_tokens = usage.get("input_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let out_tokens = usage.get("output_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
                let est = (in_tokens as f64) * INPUT_USD_PER_TOKEN
                    + (out_tokens as f64) * OUTPUT_USD_PER_TOKEN;
                if est > 0.0 {
                    if let Ok(d) = Decimal::from_str(&format!("{est:.8}")) {
                        cumulative_cost += d;
                        let _ = req
                            .event_tx
                            .send(RunnerEvent::PartialCost(cumulative_cost))
                            .await;
                    }
                }
            }

            // Walk the content blocks: emit text events, queue tool_use blocks for local
            // execution, and accumulate the assistant content array for the next message.
            let content = payload
                .get("content")
                .and_then(|c| c.as_array())
                .cloned()
                .unwrap_or_default();

            let mut tool_uses: Vec<(String, String, Value)> = Vec::new();
            let mut assistant_content: Vec<Value> = Vec::new();
            for block in &content {
                let ty = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                match ty {
                    "text" => {
                        let text = block.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if !text.is_empty() {
                            last_text = text.to_string();
                            let _ = req
                                .event_tx
                                .send(RunnerEvent::AssistantText(text.to_string()))
                                .await;
                        }
                        assistant_content.push(block.clone());
                    }
                    "tool_use" => {
                        let id = block.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        let name = block
                            .get("name")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let input = block.get("input").cloned().unwrap_or(Value::Null);
                        let _ = req
                            .event_tx
                            .send(RunnerEvent::ToolUse {
                                name: name.clone(),
                                input: input.clone(),
                            })
                            .await;
                        tool_uses.push((id, name, input));
                        assistant_content.push(block.clone());
                    }
                    _ => {
                        // Forward-compat: preserve unknown block types so the conversation
                        // history stays consistent if Anthropic adds new shapes.
                        assistant_content.push(block.clone());
                    }
                }
            }

            // Always append the assistant turn before considering termination.
            messages.push(json!({
                "role": "assistant",
                "content": assistant_content,
            }));

            // Terminal condition #1: the model returned no tool_use blocks → conversation
            // is over and `last_text` is the final answer.
            if tool_uses.is_empty() {
                clean_break = true;
                break;
            }

            // Otherwise execute each tool locally and feed the results back.
            let mut user_content: Vec<Value> = Vec::with_capacity(tool_uses.len());
            for (id, name, input) in tool_uses {
                let (text, is_error) = match execute_tool(&name, &input, &req.cwd).await {
                    Ok(s) => (s, false),
                    Err(e) => (format!("error: {e}"), true),
                };
                user_content.push(json!({
                    "type": "tool_result",
                    "tool_use_id": id,
                    "content": text,
                    "is_error": is_error,
                }));
            }
            messages.push(json!({
                "role": "user",
                "content": user_content,
            }));

            debug!(turn, "sdk completed tool-use round, looping");
        }

        // Exit code: 0 if model produced a terminal answer; 1 if we exhausted max_turns
        // with the model still wanting to call more tools (partial completion).
        let exit_code = if clean_break { 0 } else { 1 };

        let final_text = last_text.trim().to_string();
        let final_json = serde_json::from_str::<Value>(&final_text).ok();

        Ok(RunOutcome {
            final_text,
            final_json,
            turns: turn,
            cost_usd: cumulative_cost,
            duration: started_at.elapsed(),
            session_id,
            exit_code,
        })
    }
}

// ============================================================================
// Builtin tool definitions sent to the Messages API
// ============================================================================

fn builtin_tools() -> Vec<Value> {
    vec![
        json!({
            "name": "Read",
            "description": "Read the contents of a file. Returns up to 256KiB; longer files are truncated.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "file_path": {"type": "string", "description": "Absolute or cwd-relative path."}
                },
                "required": ["file_path"]
            }
        }),
        json!({
            "name": "Write",
            "description": "Overwrite a file with the supplied content. Creates parent directories if needed.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "file_path": {"type": "string"},
                    "content": {"type": "string"}
                },
                "required": ["file_path", "content"]
            }
        }),
        json!({
            "name": "Edit",
            "description": "Replace an exact string in a file. Fails if `old_string` is not unique unless `replace_all` is true.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "file_path": {"type": "string"},
                    "old_string": {"type": "string"},
                    "new_string": {"type": "string"},
                    "replace_all": {"type": "boolean", "default": false}
                },
                "required": ["file_path", "old_string", "new_string"]
            }
        }),
        json!({
            "name": "Grep",
            "description": "Search files for a regex pattern using the system `grep`. Returns matching lines.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "description": "Directory to search (defaults to cwd)."},
                    "glob": {"type": "string", "description": "Optional filename glob (e.g. *.rs)."}
                },
                "required": ["pattern"]
            }
        }),
        json!({
            "name": "Glob",
            "description": "List files matching a glob pattern relative to a base directory.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "pattern": {"type": "string"},
                    "path": {"type": "string", "description": "Base directory (defaults to cwd)."}
                },
                "required": ["pattern"]
            }
        }),
        json!({
            "name": "Bash",
            "description": "Run a shell command via `sh -c` in the working directory. Returns merged stdout+stderr.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "command": {"type": "string"},
                    "timeout": {"type": "number", "description": "Per-command timeout in seconds (default 120)."}
                },
                "required": ["command"]
            }
        }),
    ]
}

// ============================================================================
// Local tool execution
// ============================================================================

/// Dispatch a single tool_use to its local implementation and return the textual result.
async fn execute_tool(name: &str, input: &Value, cwd: &Path) -> Result<String> {
    match name {
        "Read" => tool_read(input, cwd),
        "Write" => tool_write(input, cwd),
        "Edit" => tool_edit(input, cwd),
        "Grep" => tool_grep(input, cwd).await,
        "Glob" => tool_glob(input, cwd),
        "Bash" => tool_bash(input, cwd).await,
        other => Err(RunnerError::Protocol(format!("unknown tool: {other}"))),
    }
}

fn resolve_path(arg: &str, cwd: &Path) -> PathBuf {
    let p = Path::new(arg);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

pub(crate) fn tool_read(input: &Value, cwd: &Path) -> Result<String> {
    let path = input
        .get("file_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Read: missing file_path".into()))?;
    let abs = resolve_path(path, cwd);
    let bytes = std::fs::read(&abs).map_err(RunnerError::Io)?;
    if bytes.len() > READ_TRUNCATE_BYTES {
        let truncated = String::from_utf8_lossy(&bytes[..READ_TRUNCATE_BYTES]);
        Ok(format!(
            "{truncated}\n\n[truncated: file was {} bytes, showed first {READ_TRUNCATE_BYTES}]",
            bytes.len()
        ))
    } else {
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

pub(crate) fn tool_write(input: &Value, cwd: &Path) -> Result<String> {
    let path = input
        .get("file_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Write: missing file_path".into()))?;
    let content = input
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Write: missing content".into()))?;
    let abs = resolve_path(path, cwd);
    if let Some(parent) = abs.parent() {
        std::fs::create_dir_all(parent).map_err(RunnerError::Io)?;
    }
    std::fs::write(&abs, content).map_err(RunnerError::Io)?;
    Ok(format!("wrote {} bytes to {}", content.len(), abs.display()))
}

pub(crate) fn tool_edit(input: &Value, cwd: &Path) -> Result<String> {
    let path = input
        .get("file_path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Edit: missing file_path".into()))?;
    let old = input
        .get("old_string")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Edit: missing old_string".into()))?;
    let new = input
        .get("new_string")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Edit: missing new_string".into()))?;
    let replace_all = input
        .get("replace_all")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let abs = resolve_path(path, cwd);
    let original = std::fs::read_to_string(&abs).map_err(RunnerError::Io)?;
    let count = original.matches(old).count();
    if count == 0 {
        return Err(RunnerError::Protocol(format!(
            "Edit: old_string not found in {}",
            abs.display()
        )));
    }
    if count > 1 && !replace_all {
        return Err(RunnerError::Protocol(format!(
            "Edit: old_string occurs {count} times in {}; pass replace_all=true to replace all",
            abs.display()
        )));
    }
    let updated = if replace_all {
        original.replace(old, new)
    } else {
        // Exactly one occurrence — use replacen(_, _, 1) for safety.
        original.replacen(old, new, 1)
    };
    std::fs::write(&abs, &updated).map_err(RunnerError::Io)?;
    Ok(format!(
        "edited {}: {count} replacement(s) made",
        abs.display()
    ))
}

pub(crate) async fn tool_grep(input: &Value, cwd: &Path) -> Result<String> {
    let pattern = input
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Grep: missing pattern".into()))?;
    let search_path = input
        .get("path")
        .and_then(|v| v.as_str())
        .map(|p| resolve_path(p, cwd))
        .unwrap_or_else(|| cwd.to_path_buf());
    let glob = input.get("glob").and_then(|v| v.as_str());

    let mut cmd = tokio::process::Command::new("grep");
    cmd.arg("-rEn").arg(pattern);
    if let Some(g) = glob {
        cmd.arg("--include").arg(g);
    }
    cmd.arg(&search_path);
    cmd.kill_on_drop(true);
    let output = cmd
        .output()
        .await
        .map_err(|e| RunnerError::Protocol(format!("grep spawn: {e}")))?;
    // grep returns 1 when no matches — surface as an empty result, not an error.
    let exit = output.status.code().unwrap_or(-1);
    if exit == 0 || exit == 1 {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(RunnerError::NonZeroExit {
            code: exit,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

pub(crate) fn tool_glob(input: &Value, cwd: &Path) -> Result<String> {
    let pattern = input
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Glob: missing pattern".into()))?;
    let base = input
        .get("path")
        .and_then(|v| v.as_str())
        .map(|p| resolve_path(p, cwd))
        .unwrap_or_else(|| cwd.to_path_buf());

    let glob = globset::Glob::new(pattern)
        .map_err(|e| RunnerError::Protocol(format!("Glob: invalid pattern: {e}")))?
        .compile_matcher();

    let mut matches: Vec<String> = Vec::new();
    walk_dir(&base, &base, &glob, &mut matches, 0)?;
    matches.sort();
    Ok(matches.join("\n"))
}

fn walk_dir(
    base: &Path,
    dir: &Path,
    matcher: &globset::GlobMatcher,
    out: &mut Vec<String>,
    depth: usize,
) -> Result<()> {
    // Cap recursion to keep tool calls bounded.
    if depth > 16 {
        return Ok(());
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let rel = path.strip_prefix(base).unwrap_or(&path);
        if matcher.is_match(rel) {
            out.push(path.display().to_string());
        }
        if path.is_dir() {
            walk_dir(base, &path, matcher, out, depth + 1)?;
        }
    }
    Ok(())
}

pub(crate) async fn tool_bash(input: &Value, cwd: &Path) -> Result<String> {
    let command = input
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RunnerError::Protocol("Bash: missing command".into()))?;
    let timeout_secs = input
        .get("timeout")
        .and_then(|v| v.as_f64())
        .map(|f| f as u64)
        .unwrap_or(120);

    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c").arg(command).current_dir(cwd).kill_on_drop(true);

    let fut = cmd.output();
    let output = match tokio::time::timeout(Duration::from_secs(timeout_secs), fut).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(RunnerError::Protocol(format!("bash spawn: {e}"))),
        Err(_) => {
            return Err(RunnerError::Timeout {
                seconds: timeout_secs,
            })
        }
    };

    let mut combined = String::new();
    combined.push_str(&String::from_utf8_lossy(&output.stdout));
    if !output.stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str("[stderr]\n");
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    let code = output.status.code().unwrap_or(-1);
    if code != 0 {
        combined.push_str(&format!("\n[exit {code}]"));
    }
    Ok(combined)
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn cfg_with_key(key: Option<&str>) -> RuntimeConfig {
        RuntimeConfig {
            kind: RuntimeKind::AnthropicSdk,
            bin: None,
            api_key: key.map(String::from),
            model: String::new(),
            max_turns: 3,
            timeout_seconds: 30,
        }
    }

    #[test]
    fn new_succeeds_with_explicit_api_key() {
        let r = AnthropicSdkRunner::new(&cfg_with_key(Some("sk-test-123")))
            .expect("explicit key should succeed");
        assert_eq!(r.api_key, "sk-test-123");
        assert_eq!(r.model, "claude-sonnet-4-6");
        assert_eq!(r.base_url, DEFAULT_BASE_URL);
    }

    #[test]
    fn new_succeeds_from_env_var() {
        // Save & restore env to avoid bleeding between tests.
        let prev = std::env::var("ANTHROPIC_API_KEY").ok();
        std::env::set_var("ANTHROPIC_API_KEY", "sk-env-456");
        let r = AnthropicSdkRunner::new(&cfg_with_key(None)).expect("env key should succeed");
        assert_eq!(r.api_key, "sk-env-456");
        match prev {
            Some(v) => std::env::set_var("ANTHROPIC_API_KEY", v),
            None => std::env::remove_var("ANTHROPIC_API_KEY"),
        }
    }

    #[test]
    fn new_errors_when_no_key_anywhere() {
        let prev = std::env::var("ANTHROPIC_API_KEY").ok();
        std::env::remove_var("ANTHROPIC_API_KEY");
        let err = AnthropicSdkRunner::new(&cfg_with_key(None)).unwrap_err();
        assert!(matches!(err, RunnerError::SdkUnavailable), "got {err:?}");
        if let Some(v) = prev {
            std::env::set_var("ANTHROPIC_API_KEY", v);
        }
    }

    #[test]
    fn kind_reports_sdk() {
        let r = AnthropicSdkRunner::new(&cfg_with_key(Some("x"))).unwrap();
        assert_eq!(r.kind(), RuntimeKind::AnthropicSdk);
    }

    #[test]
    fn builtin_tools_cover_expected_set() {
        let tools = builtin_tools();
        let names: Vec<&str> = tools
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        for expected in ["Read", "Write", "Edit", "Grep", "Glob", "Bash"] {
            assert!(names.contains(&expected), "missing builtin tool: {expected}");
        }
    }

    #[test]
    fn with_base_url_overrides_default() {
        let r = AnthropicSdkRunner::new(&cfg_with_key(Some("x")))
            .unwrap()
            .with_base_url("http://127.0.0.1:9999");
        assert_eq!(r.base_url, "http://127.0.0.1:9999");
    }

    // ------------------ tool unit tests ------------------------------------

    #[test]
    fn tool_read_returns_file_contents() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("hello.txt");
        std::fs::write(&p, b"hello world").unwrap();
        let out = tool_read(&json!({"file_path": "hello.txt"}), dir.path()).unwrap();
        assert_eq!(out, "hello world");
    }

    #[test]
    fn tool_read_truncates_large_files() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("big.bin");
        // Write 300KiB of 'a' to force truncation.
        let big = vec![b'a'; 300 * 1024];
        std::fs::write(&p, &big).unwrap();
        let out = tool_read(&json!({"file_path": "big.bin"}), dir.path()).unwrap();
        assert!(out.contains("[truncated: file was 307200 bytes"));
    }

    #[test]
    fn tool_read_errors_on_missing_arg() {
        let dir = tempdir().unwrap();
        let err = tool_read(&json!({}), dir.path()).unwrap_err();
        assert!(matches!(err, RunnerError::Protocol(_)));
    }

    #[test]
    fn tool_write_creates_file_and_parents() {
        let dir = tempdir().unwrap();
        let out = tool_write(
            &json!({"file_path": "a/b/c.txt", "content": "ok"}),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("wrote 2 bytes"));
        let body = std::fs::read_to_string(dir.path().join("a/b/c.txt")).unwrap();
        assert_eq!(body, "ok");
    }

    #[test]
    fn tool_edit_replaces_unique_substring() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("src.rs");
        std::fs::write(&p, "fn foo() {}\nfn bar() {}\n").unwrap();
        let out = tool_edit(
            &json!({"file_path": "src.rs", "old_string": "fn foo", "new_string": "fn FOO"}),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("1 replacement(s)"));
        let body = std::fs::read_to_string(&p).unwrap();
        assert!(body.contains("fn FOO"));
        assert!(body.contains("fn bar"));
    }

    #[test]
    fn tool_edit_errors_on_non_unique_without_replace_all() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("src.rs");
        std::fs::write(&p, "x\nx\nx\n").unwrap();
        let err = tool_edit(
            &json!({"file_path": "src.rs", "old_string": "x", "new_string": "y"}),
            dir.path(),
        )
        .unwrap_err();
        match err {
            RunnerError::Protocol(m) => assert!(m.contains("occurs 3 times")),
            other => panic!("expected Protocol, got {other:?}"),
        }
    }

    #[test]
    fn tool_edit_replace_all_succeeds() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("src.rs");
        std::fs::write(&p, "x\nx\nx\n").unwrap();
        let out = tool_edit(
            &json!({
                "file_path": "src.rs",
                "old_string": "x",
                "new_string": "y",
                "replace_all": true,
            }),
            dir.path(),
        )
        .unwrap();
        assert!(out.contains("3 replacement(s)"));
        let body = std::fs::read_to_string(&p).unwrap();
        assert_eq!(body, "y\ny\ny\n");
    }

    #[test]
    fn tool_edit_errors_when_substring_absent() {
        let dir = tempdir().unwrap();
        let p = dir.path().join("src.rs");
        std::fs::write(&p, "alpha").unwrap();
        let err = tool_edit(
            &json!({"file_path": "src.rs", "old_string": "missing", "new_string": "z"}),
            dir.path(),
        )
        .unwrap_err();
        match err {
            RunnerError::Protocol(m) => assert!(m.contains("not found")),
            other => panic!("expected Protocol, got {other:?}"),
        }
    }

    #[test]
    fn tool_glob_finds_matching_files() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.rs"), "").unwrap();
        std::fs::write(dir.path().join("b.rs"), "").unwrap();
        std::fs::write(dir.path().join("c.txt"), "").unwrap();
        let out = tool_glob(&json!({"pattern": "*.rs"}), dir.path()).unwrap();
        assert!(out.contains("a.rs"));
        assert!(out.contains("b.rs"));
        assert!(!out.contains("c.txt"));
    }

    #[tokio::test]
    async fn tool_bash_runs_in_cwd() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "found").unwrap();
        let out = tool_bash(&json!({"command": "ls"}), dir.path()).await.unwrap();
        assert!(out.contains("marker.txt"));
    }

    #[tokio::test]
    async fn tool_bash_surfaces_nonzero_exit() {
        let dir = tempdir().unwrap();
        let out = tool_bash(&json!({"command": "exit 7"}), dir.path()).await.unwrap();
        assert!(out.contains("[exit 7]"));
    }

    #[tokio::test]
    async fn tool_grep_returns_matching_lines() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "alpha\nbeta\nalpha2\n").unwrap();
        let out = tool_grep(&json!({"pattern": "alpha"}), dir.path()).await.unwrap();
        assert!(out.contains("alpha"));
        assert!(out.contains("alpha2"));
        assert!(!out.contains("beta"));
    }

    #[tokio::test]
    async fn tool_grep_empty_when_no_matches() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "nothing here").unwrap();
        let out = tool_grep(&json!({"pattern": "missing"}), dir.path()).await.unwrap();
        assert!(out.trim().is_empty());
    }

    #[tokio::test]
    async fn execute_tool_unknown_errors() {
        let dir = tempdir().unwrap();
        let err = execute_tool("Mystery", &json!({}), dir.path()).await.unwrap_err();
        match err {
            RunnerError::Protocol(m) => assert!(m.contains("unknown tool")),
            other => panic!("expected Protocol, got {other:?}"),
        }
    }
}
