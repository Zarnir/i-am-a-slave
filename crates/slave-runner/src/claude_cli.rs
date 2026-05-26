//! `ClaudeCliRunner` — the default M2 runner. Shells out to `claude -p`.
//!
//! Architecture per design plan §"`claude -p` runner":
//! - Single subprocess per `run()` invocation, `kill_on_drop(true)` so cancellation is
//!   always clean.
//! - Three concurrent sub-tasks:
//!   1. **stdout reader** — line-buffered, feeds `stream::parse_line`, folds via
//!      `StreamAccumulator`, forwards `RunnerEvent`s on `req.event_tx`.
//!   2. **stderr capturer** — drains stderr into a `String` for diagnostic context on
//!      non-zero exits.
//!   3. **watchdog** — `tokio::select!` between the `req.timeout` and a `done` channel
//!      the stdout reader closes on EOF. Timeout → kill child → `RunnerError::Timeout`.
//! - A 500ms `Heartbeat` ticker emits liveness events so the TUI spinner stays alive
//!   even when claude is silent mid-tool-use.

use crate::error::{Result, RunnerError};
use crate::stream::{parse_line, StreamAccumulator};
use crate::{
    OutputFormat, RunOutcome, RunRequest, Runner, RunnerEvent, RuntimeConfig, RuntimeKind,
};
use async_trait::async_trait;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;
use tokio::time::interval;
use tracing::{debug, trace, warn};

/// Runner that spawns `claude -p` with stream-json output.
#[derive(Clone, Debug)]
pub struct ClaudeCliRunner {
    bin: PathBuf,
    #[allow(dead_code)]
    model: Option<String>,
}

impl ClaudeCliRunner {
    /// Locate the `claude` binary.
    ///
    /// Order of precedence:
    /// 1. `cfg.bin` if provided (explicit override from `~/.config/slave/config.toml`)
    /// 2. `which::which("claude")` against `PATH`
    ///
    /// Returns `RunnerError::BinaryNotFound` when nothing usable is found.
    pub fn discover(cfg: &RuntimeConfig) -> Result<Self> {
        let bin = match cfg.bin.as_ref() {
            Some(p) => {
                if !p.exists() {
                    return Err(RunnerError::BinaryNotFound {
                        name: "claude".into(),
                        searched: vec![p.clone()],
                    });
                }
                p.clone()
            }
            None => which::which("claude").map_err(|_| RunnerError::BinaryNotFound {
                name: "claude".into(),
                searched: std::env::var_os("PATH")
                    .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
                    .unwrap_or_default(),
            })?,
        };
        // Treat the configured model as informational — the model is selected by the
        // user's claude CLI config, not via a `-p` flag. We still keep it on the struct
        // so future versions (if claude grows a `--model` flag) can wire it in.
        let model = if cfg.model.is_empty() {
            None
        } else {
            Some(cfg.model.clone())
        };
        Ok(Self { bin, model })
    }

    /// Construct directly from an explicit binary path. Intended for tests.
    pub fn with_bin(bin: PathBuf) -> Self {
        Self { bin, model: None }
    }

    /// Build the argv for one invocation. Pulled out so unit tests can assert flag
    /// composition without spawning a subprocess.
    fn build_args(&self, req: &RunRequest) -> Vec<String> {
        let mut args: Vec<String> = vec![
            "-p".into(),
            req.prompt.clone(),
            "--output-format".into(),
            match req.output_format {
                OutputFormat::StreamJson => "stream-json",
                OutputFormat::Text => "text",
            }
            .into(),
            "--max-turns".into(),
            req.max_turns.to_string(),
        ];
        if !req.allowed_tools.is_empty() {
            args.push("--allowed-tools".into());
            args.push(req.allowed_tools.join(","));
        }
        if let Some(sid) = req.session_id.as_ref() {
            args.push("--resume".into());
            args.push(sid.clone());
        }
        // `--verbose` is required by claude when stream-json + `-p` are combined; it
        // doesn't add cost but enables the per-frame emission we depend on.
        if matches!(req.output_format, OutputFormat::StreamJson) {
            args.push("--verbose".into());
        }
        args
    }
}

#[async_trait]
impl Runner for ClaudeCliRunner {
    fn kind(&self) -> RuntimeKind { RuntimeKind::ClaudeCli }

    async fn run(&self, req: RunRequest) -> Result<RunOutcome> {
        let started_at = Instant::now();
        let args = self.build_args(&req);
        debug!(bin = %self.bin.display(), ?args, "spawning claude");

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

        let stdout = child.stdout.take().ok_or_else(|| {
            RunnerError::Protocol("claude child has no piped stdout".into())
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            RunnerError::Protocol("claude child has no piped stderr".into())
        })?;

        // Channel the stdout parser uses to forward parsed outcome state back here.
        let (acc_tx, acc_rx) = oneshot::channel::<StreamAccumulator>();
        let (done_tx, done_rx) = oneshot::channel::<()>();
        let event_tx = req.event_tx.clone();

        // --- stdout reader task ----------------------------------------------------
        let stdout_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            let mut acc = StreamAccumulator::new();
            while let Ok(Some(line)) = reader.next_line().await {
                match parse_line(&line) {
                    Ok(Some(ev)) => {
                        if let Some(forward) = acc.observe(&ev) {
                            let _ = event_tx.send(forward).await;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        // Permissive: log and skip non-JSON noise rather than abort.
                        trace!(err = %e, "skipping unparseable stream line");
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
                trace!(target: "slave_runner::claude_cli::stderr", "{line}");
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
            // Coordinate: wait for stdout EOF (via done_rx) AND child exit status.
            let _ = done_rx.await;
            child.wait().await
        };

        let exit_status = tokio::select! {
            res = wait_fut => res.map_err(|e| RunnerError::Subprocess {
                cmd: format!("{} (wait)", self.bin.display()),
                source: e,
            })?,
            _ = tokio::time::sleep(req.timeout) => {
                warn!(timeout_secs = req.timeout.as_secs(), "claude run timed out, killing");
                let _ = hb_stop_tx.send(());
                stdout_task.abort();
                stderr_task.abort();
                heartbeat_task.abort();
                return Err(RunnerError::Timeout { seconds: req.timeout.as_secs() });
            }
        };

        // Stop heartbeat now that child has exited.
        let _ = hb_stop_tx.send(());

        // Join the stdout task (and therefore receive the accumulator). If it panicked
        // or was cancelled, treat as protocol error.
        if let Err(e) = stdout_task.await {
            return Err(RunnerError::Protocol(format!("stdout task join failed: {e}")));
        }
        let stderr_captured = stderr_task.await.unwrap_or_default();
        let _ = heartbeat_task.await;

        let acc = acc_rx
            .await
            .map_err(|_| RunnerError::Protocol("stdout accumulator never delivered".into()))?;

        let exit_code = exit_status.code().unwrap_or(-1);
        if !exit_status.success() {
            // Non-zero from `claude -p` typically means auth/config issue or model error.
            // Surface stderr so the caller (orchestrator / TUI) can show useful context.
            return Err(RunnerError::NonZeroExit {
                code: exit_code,
                stderr: stderr_captured,
            });
        }

        let outcome = acc.finish(exit_code, started_at.elapsed());
        let _ = req.event_tx.send(RunnerEvent::Finished(outcome.clone())).await;
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ScriptBuilder;
    use rust_decimal::Decimal;
    use std::collections::HashMap;
    use std::str::FromStr;
    use tokio::sync::mpsc;

    fn cfg(bin: Option<PathBuf>) -> RuntimeConfig {
        RuntimeConfig {
            kind: RuntimeKind::ClaudeCli,
            bin,
            api_key: None,
            model: "claude-sonnet-4-6".into(),
            max_turns: 5,
            timeout_seconds: 30,
        }
    }

    #[test]
    fn discover_errors_when_bin_missing() {
        let bogus = PathBuf::from("/this/path/does/not/exist/claude");
        let err = ClaudeCliRunner::discover(&cfg(Some(bogus))).unwrap_err();
        match err {
            RunnerError::BinaryNotFound { name, .. } => assert_eq!(name, "claude"),
            other => panic!("expected BinaryNotFound, got {other:?}"),
        }
    }

    #[test]
    fn build_args_composes_flags() {
        let runner = ClaudeCliRunner::with_bin(PathBuf::from("/bin/echo"));
        let (tx, _rx) = mpsc::channel(8);
        let req = RunRequest {
            prompt: "hi".into(),
            cwd: PathBuf::from("/tmp"),
            allowed_tools: vec!["Read".into(), "Bash(echo *)".into()],
            output_format: OutputFormat::StreamJson,
            max_turns: 7,
            timeout: Duration::from_secs(5),
            session_id: Some("sess-9".into()),
            remaining_budget_usd: Decimal::from(1),
            event_tx: tx,
            extra_env: HashMap::new(),
        };
        let args = runner.build_args(&req);
        assert!(args.windows(2).any(|w| w == ["-p", "hi"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--output-format", "stream-json"]));
        assert!(args.windows(2).any(|w| w == ["--max-turns", "7"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--allowed-tools", "Read,Bash(echo *)"]));
        assert!(args.windows(2).any(|w| w == ["--resume", "sess-9"]));
        assert!(args.iter().any(|a| a == "--verbose"));
    }

    #[test]
    fn build_args_omits_optional_flags_when_absent() {
        let runner = ClaudeCliRunner::with_bin(PathBuf::from("/bin/echo"));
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
        assert!(!args.iter().any(|a| a == "--allowed-tools"));
        assert!(!args.iter().any(|a| a == "--resume"));
        assert!(!args.iter().any(|a| a == "--verbose"));
        assert!(args
            .windows(2)
            .any(|w| w == ["--output-format", "text"]));
    }

    /// Drive the StreamAccumulator the same way the runner does, to prove a fake
    /// fixture-line iterator produces the expected RunOutcome. Exercises the parser +
    /// folding contract without spawning a child.
    #[test]
    fn accumulator_assembles_runoutcome_from_fixture_lines() {
        let fixture = [
            r#"{"type":"system","subtype":"init","session_id":"sess-T"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"working..."}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"ls"}}]}}"#,
            r#"{"type":"user","message":{"content":"a\nb"}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}"#,
            r#"{"type":"result","subtype":"success","total_cost_usd":0.10,"num_turns":2,"result":"done","session_id":"sess-T"}"#,
        ];

        let mut acc = StreamAccumulator::new();
        let mut forwarded: Vec<RunnerEvent> = Vec::new();
        for l in fixture {
            let ev = parse_line(l).unwrap().unwrap();
            if let Some(forward) = acc.observe(&ev) {
                forwarded.push(forward);
            }
        }
        let outcome = acc.finish(0, Duration::from_millis(50));
        assert_eq!(outcome.final_text, "done");
        assert_eq!(outcome.session_id, Some("sess-T".into()));
        assert_eq!(outcome.turns, 2);
        assert_eq!(outcome.cost_usd, Decimal::from_str("0.10").unwrap());

        assert!(forwarded
            .iter()
            .any(|e| matches!(e, RunnerEvent::AssistantText(t) if t == "done")));
        assert!(forwarded
            .iter()
            .any(|e| matches!(e, RunnerEvent::ToolUse { name, .. } if name == "Bash")));
    }

    /// Sanity check that `ScriptBuilder` from the existing MockRunner module is still
    /// in scope from this test file — keeps the M1/M2 surface consistent.
    #[test]
    fn script_builder_is_reachable() {
        let s = ScriptBuilder::simple("ok").build();
        assert_eq!(s.outcome.final_text, "ok");
    }
}
