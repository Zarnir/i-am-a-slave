//! Runner that delegates LLM execution to a host slash-command via stdio JSON-RPC.
//!
//! Used by `slave serve` mode: instead of spawning a `claude -p` subprocess,
//! this runner writes a `Directive::RunAgent` to stdout and awaits a corresponding
//! `Event::AgentComplete` on stdin. The host (Claude Code or OpenCode slash command)
//! is responsible for invoking its native Task tool with the supplied prompt.
//!
//! Out-of-band events from the host (`Pause`, `Resume`, `Cancel`, etc.) are ignored
//! here in M11a; the M11b `slave serve` server handler dispatches those into the
//! orchestrator's control plane.

use async_trait::async_trait;
use slave_protocol::{decode_line, encode_line, Directive, Event};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::{Result, RunOutcome, RunRequest, Runner, RunnerError, RunnerEvent, RuntimeKind};

/// Boxed async writer used to deliver `Directive` frames to the host.
type BoxWriter = Box<dyn AsyncWrite + Send + Unpin>;
/// Boxed async reader used to receive `Event` frames from the host.
type BoxReader = Box<dyn AsyncRead + Send + Unpin>;

/// Runner adapter that pipes a `RunRequest` over stdio JSON-RPC to a slash-command host.
///
/// Concurrency: stdin/stdout are wrapped in `tokio::sync::Mutex` so multiple parallel
/// `run()` calls (M9) serialize their writes/reads cleanly across `.await` points. Only
/// one directive is in flight at a time per runner instance.
pub struct HostRpcRunner {
    // We write directives to the HOST via OUR process stdout, and the HOST writes
    // events back to OUR process stdin. So `writer` here corresponds to process stdout,
    // and `reader` corresponds to process stdin.
    writer: Arc<AsyncMutex<BoxWriter>>,
    reader: Arc<AsyncMutex<BufReader<BoxReader>>>,
}

impl HostRpcRunner {
    /// Bind to the process's own stdin/stdout. Used by `slave serve`.
    pub fn from_process_io() -> Self {
        let writer: BoxWriter = Box::new(tokio::io::stdout());
        let reader: BoxReader = Box::new(tokio::io::stdin());
        Self {
            writer: Arc::new(AsyncMutex::new(writer)),
            reader: Arc::new(AsyncMutex::new(BufReader::new(reader))),
        }
    }

    /// Constructor that takes arbitrary `AsyncWrite` + `AsyncRead` — used by tests
    /// (typically with `tokio::io::duplex` pipes) to drive a scripted host.
    pub fn from_io(writer: BoxWriter, reader: BoxReader) -> Self {
        Self {
            writer: Arc::new(AsyncMutex::new(writer)),
            reader: Arc::new(AsyncMutex::new(BufReader::new(reader))),
        }
    }
}

#[async_trait]
impl Runner for HostRpcRunner {
    async fn run(&self, req: RunRequest) -> Result<RunOutcome> {
        let request_id = Uuid::now_v7().to_string();
        let directive = Directive::RunAgent {
            request_id: request_id.clone(),
            agent_name: infer_agent_name(&req.prompt),
            prompt: req.prompt.clone(),
            allowed_tools: req.allowed_tools.clone(),
            cwd: req.cwd.clone(),
            max_turns: req.max_turns,
            timeout_seconds: req.timeout.as_secs(),
        };

        // Emit Started event to local subscribers (pid=0 since no subprocess).
        let _ = req.event_tx.send(RunnerEvent::Started { pid: 0 }).await;

        // Write directive line.
        let line = encode_line(&directive).map_err(|e| RunnerError::Protocol(e.to_string()))?;
        {
            let mut w = self.writer.lock().await;
            w.write_all(line.as_bytes()).await?;
            w.flush().await?;
        }

        // Read events from host until we see one matching our request_id.
        loop {
            let mut buf = String::new();
            let n = {
                let mut r = self.reader.lock().await;
                r.read_line(&mut buf).await?
            };
            if n == 0 {
                return Err(RunnerError::Protocol(
                    "host closed stdin before AgentComplete".into(),
                ));
            }
            let event: Event =
                decode_line(&buf).map_err(|e| RunnerError::Protocol(e.to_string()))?;
            match event {
                Event::AgentComplete {
                    request_id: rid,
                    final_text,
                    final_json,
                    cost_usd,
                    session_id,
                    turns,
                } if rid == request_id => {
                    let outcome = RunOutcome {
                        final_text: final_text.clone(),
                        final_json,
                        turns: turns.unwrap_or(0),
                        cost_usd: cost_usd.unwrap_or(rust_decimal::Decimal::ZERO),
                        // Host doesn't report duration; orchestrator measures wall-clock
                        // around the `run()` future if it needs that figure.
                        duration: std::time::Duration::ZERO,
                        session_id,
                        exit_code: 0,
                    };
                    let _ = req
                        .event_tx
                        .send(RunnerEvent::AssistantText(final_text))
                        .await;
                    let _ = req
                        .event_tx
                        .send(RunnerEvent::Finished(outcome.clone()))
                        .await;
                    return Ok(outcome);
                }
                Event::AgentFailed {
                    request_id: rid,
                    error,
                    cost_usd: _,
                } if rid == request_id => {
                    return Err(RunnerError::Protocol(error));
                }
                Event::Heartbeat => {
                    let _ = req.event_tx.send(RunnerEvent::Heartbeat).await;
                }
                // Out-of-band events (Pause/Resume/Cancel from host, replies for other
                // request_ids) are not handled in M11a; the M11b `slave serve` handler
                // will demux them. For now, ignore unrelated frames.
                _ => {}
            }
        }
    }

    fn kind(&self) -> RuntimeKind {
        RuntimeKind::HostRpc
    }
}

/// Heuristic agent-name extractor.
///
/// Looks for the first `@<name>` token in the prompt and returns the longest run of
/// `alphanumeric | '-' | '_'` characters that follows. Falls back to `"unknown"`.
/// Mirrors the `prompt_mentions_agent` heuristic used by `MockRunner`.
fn infer_agent_name(prompt: &str) -> String {
    if let Some(rest) = prompt.split('@').nth(1) {
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !name.is_empty() {
            return name;
        }
    }
    "unknown".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OutputFormat;
    use rust_decimal::Decimal;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::io::duplex;
    use tokio::sync::mpsc;

    fn extract_request_id(directive_line: &str) -> String {
        // Cheap JSON dig — find "request_id":"<value>"
        let key = "\"request_id\":\"";
        let start = directive_line.find(key).expect("directive should embed request_id") + key.len();
        let end = directive_line[start..]
            .find('"')
            .expect("request_id should be a quoted string")
            + start;
        directive_line[start..end].to_string()
    }

    #[tokio::test]
    async fn round_trips_a_scripted_host() {
        // Build duplex pipes: runner writes to pipe_a, reads from pipe_b
        let (writer, mut host_reader) = duplex(4096); // runner → host
        let (mut host_writer, reader) = duplex(4096); // host → runner

        let runner = HostRpcRunner::from_io(Box::new(writer), Box::new(reader));

        let (tx, mut rx) = mpsc::channel(64);
        let req = RunRequest {
            prompt: "@test write tests".into(),
            cwd: PathBuf::from("/tmp"),
            allowed_tools: vec!["Read".into()],
            output_format: OutputFormat::StreamJson,
            max_turns: 5,
            timeout: Duration::from_secs(60),
            session_id: None,
            remaining_budget_usd: Decimal::from(1),
            event_tx: tx,
            extra_env: HashMap::new(),
        };

        // Spawn the runner.
        let handle = tokio::spawn(async move { runner.run(req).await });

        // Read the directive line from the host's side.
        let mut host_buf_reader = BufReader::new(&mut host_reader);
        let mut buf = String::new();
        host_buf_reader.read_line(&mut buf).await.unwrap();
        assert!(
            buf.contains("\"directive\":\"run_agent\""),
            "got: {buf}"
        );
        assert!(buf.contains("\"agent_name\":\"test\""), "got: {buf}");

        // Send AgentComplete back.
        let response = Event::AgentComplete {
            request_id: extract_request_id(&buf),
            final_text: "wrote 3 tests".into(),
            final_json: None,
            cost_usd: Some(Decimal::new(5, 2)), // 0.05
            session_id: None,
            turns: Some(2),
        };
        let line = encode_line(&response).unwrap();
        host_writer.write_all(line.as_bytes()).await.unwrap();
        host_writer.flush().await.unwrap();

        let outcome = handle.await.unwrap().unwrap();
        assert_eq!(outcome.final_text, "wrote 3 tests");
        assert_eq!(outcome.cost_usd, Decimal::new(5, 2));
        assert_eq!(outcome.turns, 2);
        assert_eq!(outcome.exit_code, 0);

        // Drain the event channel — we expect Started, AssistantText, Finished.
        let mut kinds = vec![];
        while let Ok(e) = rx.try_recv() {
            kinds.push(match e {
                RunnerEvent::Started { .. } => "started",
                RunnerEvent::AssistantText(_) => "text",
                RunnerEvent::Finished(_) => "fin",
                RunnerEvent::Heartbeat => "hb",
                RunnerEvent::ToolUse { .. } => "tool",
                RunnerEvent::PartialCost(_) => "cost",
            });
        }
        assert_eq!(kinds, vec!["started", "text", "fin"]);
    }

    #[tokio::test]
    async fn forwards_heartbeats_then_completes() {
        let (writer, mut host_reader) = duplex(4096);
        let (mut host_writer, reader) = duplex(4096);
        let runner = HostRpcRunner::from_io(Box::new(writer), Box::new(reader));

        let (tx, mut rx) = mpsc::channel(64);
        let req = RunRequest {
            prompt: "@guard check scope".into(),
            cwd: PathBuf::from("/tmp"),
            allowed_tools: vec![],
            output_format: OutputFormat::StreamJson,
            max_turns: 1,
            timeout: Duration::from_secs(10),
            session_id: None,
            remaining_budget_usd: Decimal::from(1),
            event_tx: tx,
            extra_env: HashMap::new(),
        };

        let handle = tokio::spawn(async move { runner.run(req).await });

        // Read directive.
        let mut host_buf_reader = BufReader::new(&mut host_reader);
        let mut buf = String::new();
        host_buf_reader.read_line(&mut buf).await.unwrap();
        let rid = extract_request_id(&buf);

        // Emit a heartbeat first, then the completion.
        let hb = encode_line(&Event::Heartbeat).unwrap();
        host_writer.write_all(hb.as_bytes()).await.unwrap();
        host_writer.flush().await.unwrap();

        let done = encode_line(&Event::AgentComplete {
            request_id: rid,
            final_text: "scope ok".into(),
            final_json: None,
            cost_usd: None,
            session_id: None,
            turns: None,
        })
        .unwrap();
        host_writer.write_all(done.as_bytes()).await.unwrap();
        host_writer.flush().await.unwrap();

        let outcome = handle.await.unwrap().unwrap();
        assert_eq!(outcome.final_text, "scope ok");
        assert_eq!(outcome.cost_usd, Decimal::ZERO);
        assert_eq!(outcome.turns, 0);

        let mut saw_hb = false;
        while let Ok(e) = rx.try_recv() {
            if matches!(e, RunnerEvent::Heartbeat) {
                saw_hb = true;
            }
        }
        assert!(saw_hb, "heartbeat from host should be forwarded to subscribers");
    }

    #[tokio::test]
    async fn agent_failed_surfaces_as_protocol_error() {
        let (writer, mut host_reader) = duplex(4096);
        let (mut host_writer, reader) = duplex(4096);
        let runner = HostRpcRunner::from_io(Box::new(writer), Box::new(reader));

        let (tx, _rx) = mpsc::channel(8);
        let req = RunRequest {
            prompt: "@make implement".into(),
            cwd: PathBuf::from("/tmp"),
            allowed_tools: vec![],
            output_format: OutputFormat::StreamJson,
            max_turns: 1,
            timeout: Duration::from_secs(10),
            session_id: None,
            remaining_budget_usd: Decimal::from(1),
            event_tx: tx,
            extra_env: HashMap::new(),
        };

        let handle = tokio::spawn(async move { runner.run(req).await });

        let mut host_buf_reader = BufReader::new(&mut host_reader);
        let mut buf = String::new();
        host_buf_reader.read_line(&mut buf).await.unwrap();
        let rid = extract_request_id(&buf);

        let failed = encode_line(&Event::AgentFailed {
            request_id: rid,
            error: "task tool unavailable".into(),
            cost_usd: None,
        })
        .unwrap();
        host_writer.write_all(failed.as_bytes()).await.unwrap();
        host_writer.flush().await.unwrap();

        let err = handle.await.unwrap().unwrap_err();
        match err {
            RunnerError::Protocol(msg) => assert!(msg.contains("task tool unavailable")),
            other => panic!("expected RunnerError::Protocol, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn host_eof_before_completion_errors() {
        let (writer, _host_reader) = duplex(4096);
        let (host_writer, reader) = duplex(4096);
        let runner = HostRpcRunner::from_io(Box::new(writer), Box::new(reader));

        let (tx, _rx) = mpsc::channel(8);
        let req = RunRequest {
            prompt: "@test foo".into(),
            cwd: PathBuf::from("/tmp"),
            allowed_tools: vec![],
            output_format: OutputFormat::StreamJson,
            max_turns: 1,
            timeout: Duration::from_secs(10),
            session_id: None,
            remaining_budget_usd: Decimal::from(1),
            event_tx: tx,
            extra_env: HashMap::new(),
        };

        // Close the host side immediately.
        drop(host_writer);

        let err = runner.run(req).await.unwrap_err();
        match err {
            RunnerError::Protocol(msg) => {
                assert!(msg.contains("host closed stdin"), "got: {msg}")
            }
            other => panic!("expected Protocol error, got {other:?}"),
        }
    }

    #[test]
    fn infer_agent_name_handles_at_form() {
        assert_eq!(infer_agent_name("@test write tests"), "test");
        assert_eq!(infer_agent_name("hey @make-things go"), "make-things");
        assert_eq!(infer_agent_name("@under_score and"), "under_score");
    }

    #[test]
    fn infer_agent_name_falls_back_to_unknown() {
        assert_eq!(infer_agent_name("no markers here"), "unknown");
        assert_eq!(infer_agent_name("@"), "unknown");
        assert_eq!(infer_agent_name("@ space first"), "unknown");
    }
}
