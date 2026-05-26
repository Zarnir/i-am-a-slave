//! `slave serve` stdio JSON-RPC handler.
//!
//! Bootstraps the Hello handshake on a pair of NDJSON pipes, constructs an
//! `Orchestrator` backed by a host-RPC `Runner` impl that uses the same pipes,
//! drives the state machine to completion, and emits the terminal `Directive`
//! (`Done`, `BlockedRfc`, or `Error`).
//!
//! ## IO ownership
//!
//! The server and the `Runner` both need to write `Directive` frames to stdout
//! and read `Event` frames from stdin. `slave_runner::HostRpcRunner::from_io`
//! takes ownership of the IO handles, which would deny the server the ability
//! to emit its own framing (Hello + terminal frames) on the same channel.
//!
//! To resolve this without forking process stdout — important so that tests with
//! `tokio::io::duplex` can observe every frame on the same pipe — we use an
//! internal `ServeRunner` that holds `Arc<AsyncMutex<...>>` IO handles and hand
//! the server a clone of those `Arc`s. All writes go through the same mutex; a
//! single owner of the raw handles exists; the framing is correctly serialized.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rust_decimal::Decimal;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use slave_agents::AgentRegistry;
use slave_core::{Spec, State};
use slave_protocol::{
    decode_line, directive::Capabilities, encode_line, Directive, Event, PROTOCOL_VERSION,
};
use slave_runner::{RunOutcome, RunRequest, Runner, RunnerError, RunnerEvent, RuntimeKind};

use crate::error::OrchError;
use crate::orchestrator::{Orchestrator, OrchestratorConfig};

/// Boxed async writer used for `Directive` frames.
type BoxWriter = Box<dyn AsyncWrite + Send + Unpin>;
/// Boxed async reader used for `Event` frames.
type BoxReader = Box<dyn AsyncRead + Send + Unpin>;

/// Shared, mutex-guarded NDJSON writer.
type SharedWriter = Arc<AsyncMutex<BoxWriter>>;
/// Shared, mutex-guarded NDJSON reader.
type SharedReader = Arc<AsyncMutex<BufReader<BoxReader>>>;

/// Outcome of one serve session — what the caller sees when `serve()` returns.
///
/// The terminal `Directive` has already been emitted on the writer by the time
/// `serve()` returns; this enum is a structured echo of that frame for callers
/// that want to inspect the result without re-parsing the wire.
#[derive(Debug, Clone, PartialEq)]
pub enum ServeOutcome {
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

/// Drive the `slave serve` loop on the supplied IO.
///
/// `project_root` is the directory whose `.slave/` subtree owns the spec, lock,
/// progress, and agent overrides. `max_cost_usd` overrides the default budget
/// cap on `OrchestratorConfig`.
///
/// Frame flow:
/// 1. Server writes `Directive::Hello` and reads a matching `Event::Hello`.
/// 2. On version mismatch or unexpected first frame, writes `Directive::Error`
///    and returns `ServeOutcome::Error` without spinning up the orchestrator.
/// 3. Loads `Spec` + `AgentRegistry`, constructs an `Orchestrator` whose runner
///    pipes per-agent traffic over the same pipes via `ServeRunner`.
/// 4. Drives `Orchestrator::run_to_done`; on completion writes the terminal
///    `Directive` and returns the matching `ServeOutcome`.
pub async fn serve(
    project_root: &Path,
    max_cost_usd: Option<Decimal>,
    writer: BoxWriter,
    reader: BoxReader,
) -> Result<ServeOutcome, OrchError> {
    let writer: SharedWriter = Arc::new(AsyncMutex::new(writer));
    let reader: SharedReader = Arc::new(AsyncMutex::new(BufReader::new(reader)));

    // --- 1. Send our Hello ---------------------------------------------------
    let our_hello = Directive::Hello {
        protocol_version: PROTOCOL_VERSION,
        slave_version: env!("CARGO_PKG_VERSION").to_string(),
        capabilities: Capabilities::default(),
    };
    if let Err(err) = write_directive(&writer, &our_hello).await {
        return Ok(emit_error(
            &writer,
            format!("failed to write Hello: {err}"),
            false,
        )
        .await);
    }

    // --- 2. Read host Hello --------------------------------------------------
    let host_hello = match read_event(&reader).await {
        Ok(Some(ev)) => ev,
        Ok(None) => {
            return Ok(emit_error(
                &writer,
                "host closed stdin before sending Hello".into(),
                false,
            )
            .await);
        }
        Err(err) => {
            return Ok(emit_error(
                &writer,
                format!("failed to read host Hello: {err}"),
                false,
            )
            .await);
        }
    };
    match &host_hello {
        Event::Hello { protocol_version, .. } if *protocol_version != PROTOCOL_VERSION => {
            return Ok(emit_error(
                &writer,
                format!(
                    "protocol version mismatch: host={}, slave={}",
                    protocol_version, PROTOCOL_VERSION
                ),
                false,
            )
            .await);
        }
        Event::Hello { .. } => {}
        other => {
            return Ok(emit_error(
                &writer,
                format!("expected Event::Hello first, got {other:?}"),
                false,
            )
            .await);
        }
    }

    // --- 3. Load spec + agent registry --------------------------------------
    let spec = match load_spec(project_root) {
        Ok(s) => s,
        Err(err) => {
            return Ok(emit_error(
                &writer,
                format!("failed to load spec: {err}"),
                false,
            )
            .await);
        }
    };
    let registry = match load_registry(project_root) {
        Ok(r) => r,
        Err(err) => {
            return Ok(emit_error(
                &writer,
                format!("failed to load agent registry: {err}"),
                false,
            )
            .await);
        }
    };

    // --- 4. Build orchestrator with the shared-IO host runner ---------------
    let runner = Box::new(ServeRunner {
        writer: Arc::clone(&writer),
        reader: Arc::clone(&reader),
    });
    let mut cfg = OrchestratorConfig::new(project_root);
    if let Some(cap) = max_cost_usd {
        cfg.max_cost_usd = cap;
    }
    let mut orch = match Orchestrator::load_or_init(cfg, runner, registry, spec) {
        Ok(o) => o,
        Err(err) => {
            return Ok(emit_error(
                &writer,
                format!("orchestrator init failed: {err}"),
                false,
            )
            .await);
        }
    };

    // --- 5. Drive ------------------------------------------------------------
    let run_result = orch.run_to_done().await;

    // --- 6. Terminal frame ---------------------------------------------------
    let final_state = orch.current_state().clone();
    let spent = orch.budget.snapshot().spent_usd;
    let rfcs_dir = orch.paths.rfcs_dir();

    let outcome = match (run_result, final_state) {
        (Ok(()), State::Done { pr_url, branch }) => ServeOutcome::Done {
            pr_url,
            branch,
            spent_usd: spent,
        },
        (Ok(()), State::BlockedRfc { reason, context }) => ServeOutcome::BlockedRfc {
            reason,
            rfc_path: extract_rfc_path(&context).unwrap_or(rfcs_dir),
        },
        (Err(err), _) => ServeOutcome::Error {
            message: err.to_string(),
            retriable: false,
        },
        (Ok(()), other) => ServeOutcome::Error {
            message: format!("orchestrator halted in non-terminal state: {}", other.kind()),
            retriable: false,
        },
    };

    let final_directive = match &outcome {
        ServeOutcome::Done {
            pr_url,
            branch,
            spent_usd,
        } => Directive::Done {
            pr_url: pr_url.clone(),
            branch: branch.clone(),
            spent_usd: *spent_usd,
        },
        ServeOutcome::BlockedRfc { reason, rfc_path } => Directive::BlockedRfc {
            reason: reason.clone(),
            rfc_path: rfc_path.clone(),
        },
        ServeOutcome::Error { message, retriable } => Directive::Error {
            message: message.clone(),
            retriable: *retriable,
        },
    };
    let _ = write_directive(&writer, &final_directive).await;
    Ok(outcome)
}

// ============================================================================
// internal: shared-IO host runner
// ============================================================================

/// `Runner` impl that bridges `RunRequest` calls to the host over the same
/// pipes the server uses for its framing. Behaviour mirrors
/// `slave_runner::HostRpcRunner` but operates on borrowed `Arc<AsyncMutex<...>>`
/// handles instead of owning them.
struct ServeRunner {
    writer: SharedWriter,
    reader: SharedReader,
}

#[async_trait]
impl Runner for ServeRunner {
    async fn run(&self, req: RunRequest) -> Result<RunOutcome, RunnerError> {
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

        let _ = req.event_tx.send(RunnerEvent::Started { pid: 0 }).await;

        write_directive(&self.writer, &directive)
            .await
            .map_err(|e| RunnerError::Protocol(e.to_string()))?;

        loop {
            let event = match read_event(&self.reader).await {
                Ok(Some(ev)) => ev,
                Ok(None) => {
                    return Err(RunnerError::Protocol(
                        "host closed stdin before AgentComplete".into(),
                    ));
                }
                Err(err) => return Err(RunnerError::Protocol(err.to_string())),
            };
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
                        cost_usd: cost_usd.unwrap_or(Decimal::ZERO),
                        duration: Duration::ZERO,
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
                _ => {
                    // Out-of-band events ignored at the runner layer.
                }
            }
        }
    }

    fn kind(&self) -> RuntimeKind {
        RuntimeKind::HostRpc
    }
}

// ============================================================================
// internal helpers
// ============================================================================

async fn write_directive(
    writer: &SharedWriter,
    directive: &Directive,
) -> Result<(), std::io::Error> {
    let line = encode_line(directive)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    let mut w = writer.lock().await;
    w.write_all(line.as_bytes()).await?;
    w.flush().await?;
    Ok(())
}

/// Read one `Event` line; `Ok(None)` on clean EOF.
async fn read_event(reader: &SharedReader) -> Result<Option<Event>, std::io::Error> {
    let mut buf = String::new();
    let n = {
        let mut r = reader.lock().await;
        r.read_line(&mut buf).await?
    };
    if n == 0 {
        return Ok(None);
    }
    let event: Event = decode_line(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    Ok(Some(event))
}

/// Try to write an `Error` directive; return the matching `ServeOutcome` in
/// any case so callers can fold the outcome cleanly into their return value.
async fn emit_error(writer: &SharedWriter, message: String, retriable: bool) -> ServeOutcome {
    let directive = Directive::Error {
        message: message.clone(),
        retriable,
    };
    let _ = write_directive(writer, &directive).await;
    ServeOutcome::Error { message, retriable }
}

fn load_spec(project_root: &Path) -> Result<Spec, OrchError> {
    let spec_path = project_root.join(".slave").join("spec.lock.json");
    let json = std::fs::read_to_string(&spec_path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => OrchError::MissingSpec(spec_path.clone()),
        _ => OrchError::Io(e),
    })?;
    let spec: Spec = serde_json::from_str(&json)?;
    Ok(spec)
}

fn load_registry(project_root: &Path) -> Result<AgentRegistry, OrchError> {
    let project_agents = project_root.join(".slave").join("agents");
    let project_opt = if project_agents.is_dir() {
        Some(project_agents)
    } else {
        None
    };

    let global_opt = slave_persist::GlobalPaths::discover()
        .ok()
        .map(|g| g.agents_dir())
        .filter(|p| p.is_dir());

    let first = AgentRegistry::load(project_opt.as_deref(), global_opt.as_deref());
    match first {
        Ok(reg) => Ok(reg),
        Err(_) => {
            // Dev fallback for in-tree integration tests: load shipped assets.
            let dev_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/agents");
            AgentRegistry::load(None, Some(&dev_path)).map_err(OrchError::Agents)
        }
    }
}

fn extract_rfc_path(context: &serde_json::Value) -> Option<PathBuf> {
    context
        .get("rfc_path")
        .and_then(|v| v.as_str())
        .map(PathBuf::from)
}

/// Mirror of `slave_runner::host_rpc::infer_agent_name` — kept local so we don't
/// expose it publicly from `slave-runner`.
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

// ============================================================================
// tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use slave_core::{Epic, Spec};
    use std::process::Command;
    use tempfile::TempDir;
    use tokio::io::{duplex, AsyncReadExt};

    fn init_test_repo() -> TempDir {
        let td = TempDir::new().unwrap();
        let root = td.path();
        Command::new("git").args(["init"]).current_dir(root).output().unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(root)
            .output()
            .unwrap();
        std::fs::write(root.join("README.md"), "test").unwrap();
        Command::new("git").args(["add", "."]).current_dir(root).output().unwrap();
        Command::new("git")
            .args(["commit", "-m", "init"])
            .current_dir(root)
            .output()
            .unwrap();
        td
    }

    fn write_empty_spec(root: &Path, name: &str) {
        let spec = Spec {
            project_name: name.into(),
            epics: vec![Epic {
                id: "E-1".into(),
                title: "stub".into(),
                description: String::new(),
            }],
            stories: vec![],
            sprints: vec![],
        };
        let slave_dir = root.join(".slave");
        std::fs::create_dir_all(&slave_dir).unwrap();
        let json = serde_json::to_string_pretty(&spec).unwrap();
        std::fs::write(slave_dir.join("spec.lock.json"), json).unwrap();
    }

    /// Parse every NDJSON frame the server emitted on its writer.
    async fn drain_frames<R: AsyncRead + Unpin>(mut reader: R) -> Vec<serde_json::Value> {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8(buf).unwrap();
        text.lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn empty_spec_completes_with_done_directive() {
        let td = init_test_repo();
        write_empty_spec(td.path(), "smoke-serve");

        // server writes → host reads on `host_read`
        let (server_writer, host_read) = duplex(64 * 1024);
        // host writes → server reads on `server_read`
        let (mut host_write, server_read) = duplex(64 * 1024);

        let project = td.path().to_path_buf();
        let handle = tokio::spawn(async move {
            serve(
                &project,
                Some(Decimal::from(1)),
                Box::new(server_writer),
                Box::new(server_read),
            )
            .await
        });

        // Read the slave Hello so we don't block the server's bootstrap write.
        let mut host_buf_reader = BufReader::new(host_read);
        let mut first_line = String::new();
        host_buf_reader.read_line(&mut first_line).await.unwrap();
        let first: serde_json::Value = serde_json::from_str(first_line.trim()).unwrap();
        assert_eq!(first["directive"], "hello");
        assert_eq!(first["protocol_version"], PROTOCOL_VERSION);

        // Reply with a matching host Hello.
        let host_hello = Event::Hello {
            protocol_version: PROTOCOL_VERSION,
            host_name: "test-host".into(),
            host_version: "0.0.0".into(),
            max_concurrent_agents: 3,
        };
        let line = encode_line(&host_hello).unwrap();
        host_write.write_all(line.as_bytes()).await.unwrap();
        host_write.flush().await.unwrap();
        // Close our writer side so the server's reader sees EOF if it ever
        // tries to read again (it shouldn't for an empty spec).
        drop(host_write);

        let outcome = handle.await.unwrap().expect("serve must not error");
        match &outcome {
            ServeOutcome::Done { branch, spent_usd, .. } => {
                assert_eq!(branch, "slave/sprint");
                assert_eq!(*spent_usd, Decimal::ZERO);
            }
            other => panic!("expected Done, got {other:?}"),
        }

        // Drain remaining frames; expect terminal Done.
        let frames = drain_frames(host_buf_reader).await;
        let last = frames.last().expect("at least one terminal frame");
        assert_eq!(last["directive"], "done");
        assert_eq!(last["branch"], "slave/sprint");
    }

    #[tokio::test]
    async fn protocol_version_mismatch_emits_error_and_does_not_run() {
        let td = init_test_repo();
        write_empty_spec(td.path(), "version-mismatch");

        let (server_writer, host_read) = duplex(8 * 1024);
        let (mut host_write, server_read) = duplex(8 * 1024);

        let project = td.path().to_path_buf();
        let handle = tokio::spawn(async move {
            serve(
                &project,
                Some(Decimal::from(1)),
                Box::new(server_writer),
                Box::new(server_read),
            )
            .await
        });

        // Read slave Hello so we don't deadlock on writer back-pressure.
        let mut host_buf_reader = BufReader::new(host_read);
        let mut first_line = String::new();
        host_buf_reader.read_line(&mut first_line).await.unwrap();
        assert!(first_line.contains("\"directive\":\"hello\""));

        // Send a Hello with a deliberately bogus protocol version.
        let bad = Event::Hello {
            protocol_version: 999,
            host_name: "test-host".into(),
            host_version: "0.0.0".into(),
            max_concurrent_agents: 3,
        };
        let line = encode_line(&bad).unwrap();
        host_write.write_all(line.as_bytes()).await.unwrap();
        host_write.flush().await.unwrap();
        drop(host_write);

        let outcome = handle.await.unwrap().expect("serve always returns Ok(outcome)");
        match &outcome {
            ServeOutcome::Error { message, retriable } => {
                assert!(
                    message.contains("protocol version mismatch"),
                    "expected version-mismatch error, got: {message}"
                );
                assert!(!*retriable);
            }
            other => panic!("expected Error, got {other:?}"),
        }

        // The frame stream must end with an Error directive.
        let frames = drain_frames(host_buf_reader).await;
        let last = frames.last().expect("at least one terminal frame");
        assert_eq!(last["directive"], "error");
        assert_eq!(last["retriable"], false);
        let msg = last["message"].as_str().unwrap_or_default();
        assert!(msg.contains("protocol version mismatch"), "got message: {msg}");
    }

    #[tokio::test]
    async fn host_closes_before_hello_returns_error() {
        let td = init_test_repo();
        write_empty_spec(td.path(), "early-eof");

        let (server_writer, host_read) = duplex(8 * 1024);
        let (host_write, server_read) = duplex(8 * 1024);
        // Slam the host write end shut immediately so the server's first read
        // sees EOF.
        drop(host_write);

        let project = td.path().to_path_buf();
        let handle = tokio::spawn(async move {
            serve(
                &project,
                Some(Decimal::from(1)),
                Box::new(server_writer),
                Box::new(server_read),
            )
            .await
        });

        let mut host_buf_reader = BufReader::new(host_read);
        let mut first_line = String::new();
        host_buf_reader.read_line(&mut first_line).await.unwrap();
        assert!(first_line.contains("\"directive\":\"hello\""));

        let outcome = handle.await.unwrap().expect("serve always returns Ok(outcome)");
        match &outcome {
            ServeOutcome::Error { message, .. } => {
                assert!(
                    message.contains("host closed stdin"),
                    "expected eof error, got: {message}"
                );
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn infer_agent_name_basic() {
        assert_eq!(infer_agent_name("@test run things"), "test");
        assert_eq!(infer_agent_name("hi @make-it go"), "make-it");
        assert_eq!(infer_agent_name("no marker here"), "unknown");
    }
}
