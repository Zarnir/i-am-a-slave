//! Real-`claude` end-to-end smoke test.
//!
//! Gated behind `#[ignore]` so it never runs in standard CI — opt in via:
//!
//! ```bash
//! cargo test -p slave-runner --test claude_cli_smoke -- --ignored
//! ```
//!
//! Costs roughly $0.01–$0.20 per invocation depending on the model and cache state.

#![cfg(feature = "runner-claude")]

use rust_decimal::Decimal;
use slave_runner::{
    claude_cli::ClaudeCliRunner, OutputFormat, RunRequest, Runner, RunnerEvent,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

#[tokio::test]
#[ignore = "spawns real `claude -p` and costs API credits — run with --ignored"]
async fn claude_cli_round_trips_a_trivial_prompt() {
    // The user's claude install path matches whatever `which claude` reports on the
    // host running this test; `discover` handles that via `which::which`.
    let cfg = slave_runner::RuntimeConfig {
        kind: slave_runner::RuntimeKind::ClaudeCli,
        bin: None,
        api_key: None,
        model: String::new(),
        max_turns: 1,
        timeout_seconds: 120,
    };
    let runner = ClaudeCliRunner::discover(&cfg).expect("claude must be on PATH for the smoke test");

    let cwd = std::env::temp_dir();
    let (tx, mut rx) = mpsc::channel::<RunnerEvent>(64);

    let req = RunRequest {
        prompt: "Reply with exactly the word OK".into(),
        cwd: PathBuf::from(&cwd),
        allowed_tools: vec![],
        output_format: OutputFormat::StreamJson,
        max_turns: 1,
        timeout: Duration::from_secs(120),
        session_id: None,
        remaining_budget_usd: Decimal::from(1),
        event_tx: tx,
        extra_env: HashMap::new(),
    };

    // Drain events concurrently so the channel doesn't back-pressure the runner.
    let drain = tokio::spawn(async move {
        let mut count = 0u32;
        while let Some(_ev) = rx.recv().await {
            count += 1;
        }
        count
    });

    let outcome = runner.run(req).await.expect("claude run should succeed");
    let event_count = drain.await.unwrap_or(0);

    assert!(
        outcome.final_text.contains("OK"),
        "expected 'OK' in final_text, got: {:?}",
        outcome.final_text
    );
    assert_eq!(outcome.exit_code, 0, "claude should exit 0");
    assert!(event_count > 0, "should have observed at least one stream event");
}
