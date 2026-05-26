//! End-to-end Runner trait roundtrip via `MockRunner`. Simulates a tiny scripted sprint
//! and asserts the orchestrator-facing API behaves correctly: ordered event delivery,
//! per-agent script queues, dynamic dispatch via `Box<dyn Runner>`, kind reporting.

use rust_decimal::Decimal;
use slave_runner::{
    build_runner, MockRunner, OutputFormat, RunRequest, RunOutcome, Runner, RunnerEvent,
    RuntimeConfig, RuntimeKind, ScriptBuilder,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use tokio::sync::mpsc;

fn req(prompt: &str, tx: mpsc::Sender<RunnerEvent>) -> RunRequest {
    RunRequest {
        prompt: prompt.into(),
        cwd: PathBuf::from("/tmp"),
        allowed_tools: vec![],
        output_format: OutputFormat::StreamJson,
        max_turns: 10,
        timeout: Duration::from_secs(60),
        session_id: None,
        remaining_budget_usd: Decimal::from(10),
        event_tx: tx,
        extra_env: HashMap::new(),
    }
}

fn outcome(text: &str, cost: &str) -> RunOutcome {
    RunOutcome {
        final_text: text.into(),
        final_json: None,
        turns: 1,
        cost_usd: Decimal::from_str(cost).unwrap(),
        duration: Duration::from_millis(50),
        session_id: None,
        exit_code: 0,
    }
}

#[tokio::test]
async fn scripted_sprint_lifecycle() {
    let runner = MockRunner::new();

    runner.script(
        "sprint-planner",
        ScriptBuilder::new()
            .started(1)
            .tool_use("Read", serde_json::json!({"file_path": "/proj/.slave/spec.md"}))
            .assistant_text(r#"{"sprint":0,"stories":["S-1","S-2"]}"#)
            .partial_cost(Decimal::from_str("0.04").unwrap())
            .finished(outcome(r#"{"sprint":0,"stories":["S-1","S-2"]}"#, "0.04"))
            .build(),
    );

    runner.script(
        "make",
        ScriptBuilder::new()
            .started(2)
            .tool_use("Write", serde_json::json!({"file_path":"src/lib.rs","content":"pub fn add(a:i32,b:i32)->i32{a+b}"}))
            .tool_use("Bash", serde_json::json!({"command":"cargo test"}))
            .assistant_text("implemented and tested")
            .partial_cost(Decimal::from_str("0.12").unwrap())
            .finished(outcome("implemented and tested", "0.12"))
            .build(),
    );

    runner.script(
        "commit",
        ScriptBuilder::new()
            .assistant_text("feat: add basic arithmetic")
            .finished(outcome("feat: add basic arithmetic", "0.01"))
            .build(),
    );

    let runner_box: Box<dyn Runner> = Box::new(runner.clone());
    assert_eq!(runner_box.kind(), RuntimeKind::Mock);

    let (tx, mut rx) = mpsc::channel(64);

    let r1 = runner_box.run(req("@sprint-planner plan sprint 0", tx.clone())).await.unwrap();
    assert!(r1.final_text.starts_with("{\"sprint\":0"));
    assert_eq!(r1.cost_usd, Decimal::from_str("0.04").unwrap());

    let r2 = runner_box.run(req("@make implement story S-1", tx.clone())).await.unwrap();
    assert_eq!(r2.final_text, "implemented and tested");
    assert_eq!(r2.cost_usd, Decimal::from_str("0.12").unwrap());

    let r3 = runner_box.run(req("@commit write commit msg", tx)).await.unwrap();
    assert_eq!(r3.final_text, "feat: add basic arithmetic");

    assert_eq!(runner.remaining("sprint-planner"), 0);
    assert_eq!(runner.remaining("make"), 0);
    assert_eq!(runner.remaining("commit"), 0);

    let mut events = Vec::new();
    while let Ok(e) = rx.try_recv() {
        events.push(e);
    }
    let finished_count = events.iter().filter(|e| matches!(e, RunnerEvent::Finished(_))).count();
    assert_eq!(finished_count, 3, "exactly one Finished per scripted run");
}

#[tokio::test]
async fn build_runner_returns_mock_via_factory() {
    let cfg = RuntimeConfig { kind: RuntimeKind::Mock, ..Default::default() };
    let runner = build_runner(&cfg).expect("mock always builds");
    assert_eq!(runner.kind(), RuntimeKind::Mock);
}

#[tokio::test]
async fn cumulative_cost_summable_across_runs() {
    let runner = MockRunner::new();
    runner.script("a", ScriptBuilder::simple("one").build());
    runner.script("a", ScriptBuilder::new().assistant_text("two").finished(outcome("two", "0.07")).build());

    let (tx, _rx) = mpsc::channel(8);
    let r1 = runner.run(req("@a first", tx.clone())).await.unwrap();
    let r2 = runner.run(req("@a second", tx)).await.unwrap();

    let total = r1.cost_usd + r2.cost_usd;
    assert_eq!(total, Decimal::from_str("0.07").unwrap()); // simple() emits zero cost
}

/// Without the `runner-sdk` feature, `AnthropicSdk` must surface as `AdapterDisabled`.
/// With the feature compiled in (M14), the dispatcher tries to construct a real runner
/// instead — see `sdk::tests` for unit coverage of that path.
#[cfg(not(feature = "runner-sdk"))]
#[tokio::test]
async fn unimplemented_adapter_surfaces_as_error_from_factory() {
    let cfg = RuntimeConfig { kind: RuntimeKind::AnthropicSdk, ..Default::default() };
    match build_runner(&cfg) {
        Err(slave_runner::RunnerError::AdapterDisabled(RuntimeKind::AnthropicSdk)) => {}
        Err(other) => panic!("expected AdapterDisabled(AnthropicSdk), got {other:?}"),
        Ok(_) => panic!("expected error, got Ok"),
    }
}
