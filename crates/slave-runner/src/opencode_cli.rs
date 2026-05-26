//! `OpenCodeRunner` — M13 adapter for the `opencode` CLI.
//!
//! Probed against `opencode` v1.15.10 (`/Users/goat/.opencode/bin/opencode`). Architecture
//! parallels `ClaudeCliRunner` (single subprocess, stdout reader + stderr capturer +
//! heartbeat ticker + watchdog) but the *event protocol* and *flag surface* differ
//! enough that we normalise here rather than touching the shared `stream.rs`/`cost.rs`.
//!
//! # Flag mapping (opencode vs claude)
//!
//! | concept            | claude                                          | opencode                                                |
//! |--------------------|-------------------------------------------------|---------------------------------------------------------|
//! | invocation         | `claude -p <prompt>`                            | `opencode run <prompt>`                                 |
//! | streaming JSON     | `--output-format stream-json --verbose`         | `--format json`                                         |
//! | text-only          | `--output-format text`                          | (default — pretty / formatted)                          |
//! | model              | (no flag — taken from claude config)            | `-m provider/model` (only if non-empty)                 |
//! | resume session     | `--resume <id>`                                 | `--session <id>`                                        |
//! | max turns          | `--max-turns N`                                 | (no equivalent — silently ignored, logged at debug)     |
//! | allowed tools      | `--allowed-tools Read,Bash(echo *)`             | (no allowlist — `--dangerously-skip-permissions` is the closest analogue, only enabled when the caller passes a non-empty list because that signals tool use is expected) |
//! | working directory  | `Command::current_dir`                          | `Command::current_dir` (opencode also accepts `--dir`) |
//!
//! # Event shape (opencode `--format json` NDJSON)
//!
//! Each line is one JSON object. Fields observed from real probes:
//! - `step_start` — `{type, timestamp, sessionID, part:{id, messageID, sessionID, type:"step-start"}}`
//! - `text`       — `{type:"text", part:{text:"...", time:{start,end}, ...}, sessionID, ...}`
//! - `step_finish`— `{type:"step_finish", part:{tokens:{...}, cost: <number>, reason:"stop", ...}, sessionID, ...}`
//!
//! Note that `sessionID` is camelCase (not snake_case like claude's `session_id`) and
//! lives at the top level. Cost is a plain `cost` field inside `part`. The terminal
//! frame is `step_finish` rather than claude's `result` — both signal "this turn is
//! done" and carry the cost.
//!
//! # Fallback to text mode
//!
//! If a caller requests `OutputFormat::Text`, we omit `--format json` and stream stdout
//! lines unchanged into a single `RunnerEvent::AssistantText(full_output)` plus a final
//! `Finished(...)`. opencode's default formatted output is human-targeted (ANSI), so
//! consumers should prefer `StreamJson` whenever possible.

use crate::cost::try_decimal_from_value;
use crate::error::{Result, RunnerError};
use crate::{
    OutputFormat, RunOutcome, RunRequest, Runner, RunnerEvent, RuntimeConfig, RuntimeKind,
};
use async_trait::async_trait;
use rust_decimal::Decimal;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::interval;
use tracing::{debug, trace, warn};

/// Runner that spawns `opencode run <prompt> --format json`.
#[derive(Clone, Debug)]
pub struct OpenCodeRunner {
    pub bin: PathBuf,
    pub model: String,
}

impl OpenCodeRunner {
    /// Locate the `opencode` binary.
    ///
    /// Order of precedence:
    /// 1. `cfg.bin` if provided (explicit override)
    /// 2. `which::which("opencode")` against `PATH`
    ///
    /// Returns `RunnerError::BinaryNotFound` when nothing usable is found.
    pub fn discover(cfg: &RuntimeConfig) -> Result<Self> {
        let bin = match cfg.bin.as_ref() {
            Some(p) => {
                if !p.exists() {
                    return Err(RunnerError::BinaryNotFound {
                        name: "opencode".into(),
                        searched: vec![p.clone()],
                    });
                }
                p.clone()
            }
            None => which::which("opencode").map_err(|_| RunnerError::BinaryNotFound {
                name: "opencode".into(),
                searched: std::env::var_os("PATH")
                    .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
                    .unwrap_or_default(),
            })?,
        };
        Ok(Self {
            bin,
            model: cfg.model.clone(),
        })
    }

    /// Construct directly from an explicit binary path. Intended for tests.
    pub fn with_bin(bin: PathBuf) -> Self {
        Self {
            bin,
            model: String::new(),
        }
    }

    /// Build the argv for one invocation. Pulled out so unit tests can assert flag
    /// composition without spawning a subprocess.
    fn build_args(&self, req: &RunRequest) -> Vec<String> {
        let mut args: Vec<String> = vec!["run".into()];

        // opencode treats `run [message..]` as a positional vararg; we pass the
        // entire rendered prompt as a single token so embedded whitespace/newlines
        // survive shell quoting.
        args.push(req.prompt.clone());

        if matches!(req.output_format, OutputFormat::StreamJson) {
            args.push("--format".into());
            args.push("json".into());
        }
        // OutputFormat::Text → omit --format entirely; opencode's default is the
        // human-formatted output, which we'll surface as a single AssistantText event.

        if !self.model.is_empty() {
            args.push("-m".into());
            args.push(self.model.clone());
        }
        if let Some(sid) = req.session_id.as_ref() {
            args.push("--session".into());
            args.push(sid.clone());
        }
        // opencode has no per-call max-turns flag. We log at debug so operators can
        // still see what was requested, but the value has no effect on the spawn.
        if req.max_turns > 0 {
            debug!(
                requested_max_turns = req.max_turns,
                "opencode has no --max-turns flag; value is informational only"
            );
        }
        // When the caller passes any allowed_tools, treat that as "tool use is expected
        // in this run". opencode doesn't ship an allowlist surface comparable to
        // claude's; the closest analogue is the global skip-permissions flag, which we
        // only opt into when the caller has already vetted tool exposure.
        if !req.allowed_tools.is_empty() {
            args.push("--dangerously-skip-permissions".into());
        }
        args
    }
}

#[async_trait]
impl Runner for OpenCodeRunner {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::OpenCodeCli
    }

    async fn run(&self, req: RunRequest) -> Result<RunOutcome> {
        let started_at = Instant::now();
        let args = self.build_args(&req);
        debug!(bin = %self.bin.display(), ?args, "spawning opencode");

        let mut cmd = Command::new(&self.bin);
        cmd.args(&args)
            .current_dir(&req.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, v) in &req.extra_env {
            cmd.env(k, v);
        }

        let mut child = cmd.spawn().map_err(|e| RunnerError::Subprocess {
            cmd: format!("{} {:?}", self.bin.display(), args),
            source: e,
        })?;
        let pid = child.id().unwrap_or(0);
        let _ = req.event_tx.send(RunnerEvent::Started { pid }).await;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RunnerError::Protocol("opencode child has no piped stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| RunnerError::Protocol("opencode child has no piped stderr".into()))?;

        let (acc_tx, acc_rx) = oneshot::channel::<OpenCodeAccumulator>();
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let event_tx = req.event_tx.clone();
        let output_format = req.output_format.clone();

        // --- stdout reader task ----------------------------------------------------
        let stdout_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            let mut acc = OpenCodeAccumulator::new();
            match output_format {
                OutputFormat::StreamJson => {
                    while let Ok(Some(line)) = reader.next_line().await {
                        match parse_opencode_line(&line) {
                            Ok(Some(ev)) => {
                                if let Some(forward) = acc.observe(&ev) {
                                    let _ = event_tx.send(forward).await;
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                trace!(err = %e, "skipping unparseable opencode stream line");
                            }
                        }
                    }
                }
                OutputFormat::Text => {
                    let mut full = String::new();
                    while let Ok(Some(line)) = reader.next_line().await {
                        if !full.is_empty() {
                            full.push('\n');
                        }
                        full.push_str(&line);
                    }
                    if !full.is_empty() {
                        let _ = event_tx
                            .send(RunnerEvent::AssistantText(full.clone()))
                            .await;
                        acc.text_final = full;
                    }
                }
            }
            let _ = acc_tx.send(acc);
            let _ = done_tx.send(());
        });

        // --- stderr capturer task --------------------------------------------------
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            let mut captured = String::new();
            while let Ok(Some(line)) = reader.next_line().await {
                captured.push_str(&line);
                captured.push('\n');
                trace!(target: "slave_runner::opencode_cli::stderr", "{line}");
            }
            captured
        });

        // --- heartbeat ticker ------------------------------------------------------
        let hb_tx = req.event_tx.clone();
        let (hb_stop_tx, mut hb_stop_rx) = oneshot::channel::<()>();
        let heartbeat_task = tokio::spawn(async move {
            let mut tick = interval(Duration::from_millis(500));
            tick.tick().await; // consume immediate first tick
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        if hb_tx.send(RunnerEvent::Heartbeat).await.is_err() {
                            break;
                        }
                    }
                    _ = &mut hb_stop_rx => break,
                }
            }
        });

        // --- watchdog: wait for either child exit or req.timeout -------------------
        let wait_fut = async {
            let _ = done_rx.await;
            child.wait().await
        };

        let exit_status = tokio::select! {
            res = wait_fut => res.map_err(|e| RunnerError::Subprocess {
                cmd: format!("{} (wait)", self.bin.display()),
                source: e,
            })?,
            _ = tokio::time::sleep(req.timeout) => {
                warn!(timeout_secs = req.timeout.as_secs(), "opencode run timed out, killing");
                let _ = hb_stop_tx.send(());
                stdout_task.abort();
                stderr_task.abort();
                heartbeat_task.abort();
                return Err(RunnerError::Timeout { seconds: req.timeout.as_secs() });
            }
        };

        let _ = hb_stop_tx.send(());

        if let Err(e) = stdout_task.await {
            return Err(RunnerError::Protocol(format!(
                "opencode stdout task join failed: {e}"
            )));
        }
        let stderr_captured = stderr_task.await.unwrap_or_default();
        let _ = heartbeat_task.await;

        let acc = acc_rx.await.map_err(|_| {
            RunnerError::Protocol("opencode stdout accumulator never delivered".into())
        })?;

        let exit_code = exit_status.code().unwrap_or(-1);
        if !exit_status.success() {
            return Err(RunnerError::NonZeroExit {
                code: exit_code,
                stderr: stderr_captured,
            });
        }

        let outcome = acc.finish(exit_code, started_at.elapsed());
        let _ = req
            .event_tx
            .send(RunnerEvent::Finished(outcome.clone()))
            .await;
        Ok(outcome)
    }
}

// ============================================================================
// OpenCode stream-json event model
// ============================================================================

/// A single parsed opencode NDJSON frame, post-classification.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum OpenCodeEvent {
    /// Start of a model step. May carry a session id at the top-level `sessionID`.
    StepStart { session_id: Option<String> },
    /// Assistant text part. `part.text` is the chunk content.
    Text {
        text: String,
        session_id: Option<String>,
    },
    /// Tool invocation. opencode's exact shape isn't 100% locked across versions;
    /// we accept any frame whose `type` matches `tool`/`tool-invocation`/`tool_use` and
    /// surface name + raw input.
    ToolUse {
        name: String,
        input: Value,
        session_id: Option<String>,
    },
    /// Terminal `step_finish` frame; carries `tokens` (ignored) and `cost`.
    StepFinish {
        cost_usd: Decimal,
        session_id: Option<String>,
    },
    /// Anything else — preserved for downstream observers and counted as a turn so
    /// `RunOutcome::turns` stays meaningful even if opencode adds new frame types.
    Other(Value),
}

/// Parse a single line of opencode `--format json` output.
pub(crate) fn parse_opencode_line(line: &str) -> Result<Option<OpenCodeEvent>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let raw: Value = serde_json::from_str(trimmed)
        .map_err(|e| RunnerError::ParseStream(format!("{e}: {trimmed}")))?;
    Ok(Some(classify_opencode(raw)))
}

fn classify_opencode(raw: Value) -> OpenCodeEvent {
    let ty = raw.get("type").and_then(|v| v.as_str()).unwrap_or("");
    // Top-level session id is camelCase; fall back to snake_case for robustness.
    let session_id = raw
        .get("sessionID")
        .or_else(|| raw.get("session_id"))
        .and_then(|v| v.as_str())
        .map(String::from);

    match ty {
        "step_start" | "step-start" => OpenCodeEvent::StepStart { session_id },
        "text" => {
            let text = raw
                .get("part")
                .and_then(|p| p.get("text"))
                .and_then(|v| v.as_str())
                // Some opencode versions may place `text` at the top level.
                .or_else(|| raw.get("text").and_then(|v| v.as_str()))
                .unwrap_or("")
                .to_string();
            OpenCodeEvent::Text { text, session_id }
        }
        "tool" | "tool-invocation" | "tool_use" | "tool-use" => {
            let part = raw.get("part").cloned().unwrap_or(Value::Null);
            let name = part
                .get("tool")
                .and_then(|v| v.as_str())
                .or_else(|| part.get("name").and_then(|v| v.as_str()))
                .or_else(|| raw.get("name").and_then(|v| v.as_str()))
                .unwrap_or("")
                .to_string();
            let input = part
                .get("input")
                .cloned()
                .or_else(|| part.get("args").cloned())
                .or_else(|| raw.get("input").cloned())
                .unwrap_or(Value::Null);
            OpenCodeEvent::ToolUse {
                name,
                input,
                session_id,
            }
        }
        "step_finish" | "step-finish" => {
            // Cost lives inside `part.cost` per the probed v1.15.10 shape; fall back
            // to top-level `cost`/`cost_usd`/`total_cost_usd` for forward compat.
            let cost_usd = raw
                .get("part")
                .and_then(|p| p.get("cost"))
                .and_then(try_decimal_from_value)
                .or_else(|| raw.get("cost").and_then(try_decimal_from_value))
                .or_else(|| raw.get("cost_usd").and_then(try_decimal_from_value))
                .or_else(|| raw.get("total_cost_usd").and_then(try_decimal_from_value))
                .unwrap_or(Decimal::ZERO);
            OpenCodeEvent::StepFinish {
                cost_usd,
                session_id,
            }
        }
        _ => OpenCodeEvent::Other(raw),
    }
}

// ============================================================================
// OpenCodeAccumulator — fold opencode events into a RunOutcome
// ============================================================================

#[derive(Clone, Debug, Default)]
pub(crate) struct OpenCodeAccumulator {
    pub session_id: Option<String>,
    /// Concatenation of all text frames; serves as `final_text` since opencode doesn't
    /// emit a discrete "result" frame the way claude does.
    pub text_final: String,
    pub cost_usd: Decimal,
    /// Counts `step_finish` frames as turns (closest analogue to claude's `num_turns`).
    pub turns: u32,
}

impl OpenCodeAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, ev: &OpenCodeEvent) -> Option<RunnerEvent> {
        match ev {
            OpenCodeEvent::StepStart { session_id } => {
                if let Some(sid) = session_id.as_ref() {
                    self.session_id.get_or_insert_with(|| sid.clone());
                }
                None
            }
            OpenCodeEvent::Text { text, session_id } => {
                if let Some(sid) = session_id.as_ref() {
                    self.session_id.get_or_insert_with(|| sid.clone());
                }
                if !text.is_empty() {
                    self.text_final.push_str(text);
                    Some(RunnerEvent::AssistantText(text.clone()))
                } else {
                    None
                }
            }
            OpenCodeEvent::ToolUse {
                name,
                input,
                session_id,
            } => {
                if let Some(sid) = session_id.as_ref() {
                    self.session_id.get_or_insert_with(|| sid.clone());
                }
                Some(RunnerEvent::ToolUse {
                    name: name.clone(),
                    input: input.clone(),
                })
            }
            OpenCodeEvent::StepFinish {
                cost_usd,
                session_id,
            } => {
                if let Some(sid) = session_id.as_ref() {
                    self.session_id.get_or_insert_with(|| sid.clone());
                }
                self.turns = self.turns.saturating_add(1);
                self.cost_usd += *cost_usd;
                if *cost_usd > Decimal::ZERO {
                    Some(RunnerEvent::PartialCost(self.cost_usd))
                } else {
                    None
                }
            }
            OpenCodeEvent::Other(_) => None,
        }
    }

    pub fn finish(self, exit_code: i32, duration: Duration) -> RunOutcome {
        let final_text = self.text_final.trim().to_string();
        let final_json = serde_json::from_str::<Value>(&final_text).ok();
        RunOutcome {
            final_text,
            final_json,
            turns: self.turns,
            cost_usd: self.cost_usd,
            duration,
            session_id: self.session_id,
            exit_code,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::collections::HashMap;
    use std::str::FromStr;
    use tokio::sync::mpsc;

    fn cfg(bin: Option<PathBuf>) -> RuntimeConfig {
        RuntimeConfig {
            kind: RuntimeKind::OpenCodeCli,
            bin,
            api_key: None,
            model: "anthropic/claude-sonnet-4-6".into(),
            max_turns: 5,
            timeout_seconds: 30,
        }
    }

    #[test]
    fn discover_succeeds_with_explicit_bin() {
        // /bin/sh exists on every POSIX host the test will ever run on, so we use it
        // as a stand-in for "any present executable" — discover only checks existence.
        let runner = OpenCodeRunner::discover(&cfg(Some(PathBuf::from("/bin/sh"))))
            .expect("explicit existing bin should succeed");
        assert_eq!(runner.bin, PathBuf::from("/bin/sh"));
        assert_eq!(runner.model, "anthropic/claude-sonnet-4-6");
    }

    #[test]
    fn discover_errors_when_bin_missing() {
        let bogus = PathBuf::from("/this/path/does/not/exist/opencode");
        let err = OpenCodeRunner::discover(&cfg(Some(bogus))).unwrap_err();
        match err {
            RunnerError::BinaryNotFound { name, .. } => assert_eq!(name, "opencode"),
            other => panic!("expected BinaryNotFound, got {other:?}"),
        }
    }

    #[test]
    fn build_args_composes_flags() {
        let mut runner = OpenCodeRunner::with_bin(PathBuf::from("/bin/echo"));
        runner.model = "anthropic/claude-sonnet-4-6".into();
        let (tx, _rx) = mpsc::channel(8);
        let req = RunRequest {
            prompt: "hello world".into(),
            cwd: PathBuf::from("/tmp"),
            allowed_tools: vec!["Read".into(), "Bash(echo *)".into()],
            output_format: OutputFormat::StreamJson,
            max_turns: 7,
            timeout: Duration::from_secs(5),
            session_id: Some("ses_abc".into()),
            remaining_budget_usd: Decimal::from(1),
            event_tx: tx,
            extra_env: HashMap::new(),
        };
        let args = runner.build_args(&req);
        // First two positionals: "run" then the prompt.
        assert_eq!(args[0], "run");
        assert_eq!(args[1], "hello world");
        assert!(args.windows(2).any(|w| w == ["--format", "json"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-m", "anthropic/claude-sonnet-4-6"]));
        assert!(args.windows(2).any(|w| w == ["--session", "ses_abc"]));
        assert!(args.iter().any(|a| a == "--dangerously-skip-permissions"));
        // No --max-turns or --allowed-tools flag in opencode.
        assert!(!args.iter().any(|a| a == "--max-turns"));
        assert!(!args.iter().any(|a| a == "--allowed-tools"));
    }

    #[test]
    fn build_args_omits_optional_flags_when_absent() {
        let runner = OpenCodeRunner::with_bin(PathBuf::from("/bin/echo"));
        let (tx, _rx) = mpsc::channel(8);
        let req = RunRequest {
            prompt: "hi".into(),
            cwd: PathBuf::from("/tmp"),
            allowed_tools: vec![],
            output_format: OutputFormat::Text,
            max_turns: 1,
            timeout: Duration::from_secs(5),
            session_id: None,
            remaining_budget_usd: Decimal::from(1),
            event_tx: tx,
            extra_env: HashMap::new(),
        };
        let args = runner.build_args(&req);
        assert_eq!(args[0], "run");
        assert_eq!(args[1], "hi");
        assert!(!args.iter().any(|a| a == "--format"));
        assert!(!args.iter().any(|a| a == "-m"));
        assert!(!args.iter().any(|a| a == "--session"));
        assert!(!args.iter().any(|a| a == "--dangerously-skip-permissions"));
    }

    #[test]
    fn parses_step_start() {
        let line = r#"{"type":"step_start","timestamp":1779770957906,"sessionID":"ses_19d627","part":{"id":"prt_e6","messageID":"msg_e6","sessionID":"ses_19d627","type":"step-start"}}"#;
        let ev = parse_opencode_line(line).unwrap().unwrap();
        assert_eq!(
            ev,
            OpenCodeEvent::StepStart {
                session_id: Some("ses_19d627".into())
            }
        );
    }

    #[test]
    fn parses_text_part() {
        let line = r#"{"type":"text","timestamp":1779770958150,"sessionID":"ses_X","part":{"id":"prt","messageID":"msg","sessionID":"ses_X","type":"text","text":"\n\nOK","time":{"start":1,"end":2}}}"#;
        let ev = parse_opencode_line(line).unwrap().unwrap();
        assert_eq!(
            ev,
            OpenCodeEvent::Text {
                text: "\n\nOK".into(),
                session_id: Some("ses_X".into()),
            }
        );
    }

    #[test]
    fn parses_step_finish_with_cost() {
        let line = r#"{"type":"step_finish","timestamp":1779770969043,"sessionID":"ses_Y","part":{"id":"prt","reason":"stop","messageID":"msg","sessionID":"ses_Y","type":"step-finish","tokens":{"total":35867,"input":35795,"output":21,"reasoning":0,"cache":{"write":0,"read":51}},"cost":0.123}}"#;
        let ev = parse_opencode_line(line).unwrap().unwrap();
        match ev {
            OpenCodeEvent::StepFinish { cost_usd, session_id } => {
                assert_eq!(cost_usd, Decimal::from_str("0.123").unwrap());
                assert_eq!(session_id, Some("ses_Y".into()));
            }
            other => panic!("expected StepFinish, got {other:?}"),
        }
    }

    #[test]
    fn parses_tool_use_variants() {
        let line = r#"{"type":"tool","sessionID":"ses_T","part":{"tool":"Bash","input":{"command":"ls"}}}"#;
        let ev = parse_opencode_line(line).unwrap().unwrap();
        match ev {
            OpenCodeEvent::ToolUse { name, input, .. } => {
                assert_eq!(name, "Bash");
                assert_eq!(input["command"], "ls");
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn unknown_type_becomes_other() {
        let line = r#"{"type":"mystery","foo":1}"#;
        let ev = parse_opencode_line(line).unwrap().unwrap();
        assert!(matches!(ev, OpenCodeEvent::Other(_)));
    }

    #[test]
    fn blank_line_is_none() {
        assert_eq!(parse_opencode_line("").unwrap(), None);
        assert_eq!(parse_opencode_line("   \n").unwrap(), None);
    }

    #[test]
    fn invalid_json_errors() {
        let err = parse_opencode_line("not json at all").unwrap_err();
        assert!(matches!(err, RunnerError::ParseStream(_)));
    }

    #[test]
    fn accumulator_assembles_runoutcome_from_fixture_lines() {
        // Real probed fixture from `opencode run --format json "What is 2+2? Reply with just the number."`
        let fixture = [
            r#"{"type":"step_start","timestamp":1,"sessionID":"ses_F","part":{"id":"p1","messageID":"m1","sessionID":"ses_F","type":"step-start"}}"#,
            r#"{"type":"text","timestamp":2,"sessionID":"ses_F","part":{"id":"p2","messageID":"m1","sessionID":"ses_F","type":"text","text":"\n\n4","time":{"start":1,"end":2}}}"#,
            r#"{"type":"step_finish","timestamp":3,"sessionID":"ses_F","part":{"id":"p3","reason":"stop","messageID":"m1","sessionID":"ses_F","type":"step-finish","tokens":{"total":100,"input":80,"output":20,"reasoning":0,"cache":{"write":0,"read":0}},"cost":0.05}}"#,
        ];

        let mut acc = OpenCodeAccumulator::new();
        let mut forwarded: Vec<RunnerEvent> = Vec::new();
        for l in fixture {
            let ev = parse_opencode_line(l).unwrap().unwrap();
            if let Some(forward) = acc.observe(&ev) {
                forwarded.push(forward);
            }
        }
        let outcome = acc.finish(0, Duration::from_millis(50));
        assert_eq!(outcome.final_text, "4");
        assert_eq!(outcome.session_id, Some("ses_F".into()));
        assert_eq!(outcome.turns, 1);
        assert_eq!(outcome.cost_usd, Decimal::from_str("0.05").unwrap());
        assert_eq!(outcome.exit_code, 0);

        assert!(forwarded
            .iter()
            .any(|e| matches!(e, RunnerEvent::AssistantText(t) if t == "\n\n4")));
        assert!(forwarded
            .iter()
            .any(|e| matches!(e, RunnerEvent::PartialCost(_))));
    }

    #[test]
    fn accumulator_falls_back_to_text_when_no_step_finish() {
        let mut acc = OpenCodeAccumulator::new();
        let ev = parse_opencode_line(
            r#"{"type":"text","sessionID":"ses","part":{"text":"fallback"}}"#,
        )
        .unwrap()
        .unwrap();
        acc.observe(&ev);
        let outcome = acc.finish(0, Duration::from_millis(1));
        assert_eq!(outcome.final_text, "fallback");
        assert_eq!(outcome.turns, 0);
        assert_eq!(outcome.cost_usd, Decimal::ZERO);
    }

    #[test]
    fn camel_and_snake_session_id_both_supported() {
        let camel = r#"{"type":"step_start","sessionID":"ses_camel"}"#;
        let snake = r#"{"type":"step_start","session_id":"ses_snake"}"#;
        assert_eq!(
            parse_opencode_line(camel).unwrap().unwrap(),
            OpenCodeEvent::StepStart {
                session_id: Some("ses_camel".into())
            }
        );
        assert_eq!(
            parse_opencode_line(snake).unwrap().unwrap(),
            OpenCodeEvent::StepStart {
                session_id: Some("ses_snake".into())
            }
        );
    }

    #[test]
    fn step_finish_with_zero_cost_does_not_emit_partial_cost() {
        let mut acc = OpenCodeAccumulator::new();
        let line = r#"{"type":"step_finish","sessionID":"ses_Z","part":{"cost":0}}"#;
        let ev = parse_opencode_line(line).unwrap().unwrap();
        let forwarded = acc.observe(&ev);
        assert!(forwarded.is_none());
        assert_eq!(acc.turns, 1);
        assert_eq!(acc.cost_usd, Decimal::ZERO);
    }

    #[test]
    fn kind_reports_opencode_cli() {
        let r = OpenCodeRunner::with_bin(PathBuf::from("/bin/echo"));
        assert_eq!(r.kind(), RuntimeKind::OpenCodeCli);
    }
}
