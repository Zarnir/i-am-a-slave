//! Real Anthropic Messages API end-to-end smoke test.
//!
//! Mirrors `claude_cli_smoke.rs` / `opencode_cli_smoke.rs`. Gated behind `#[ignore]` so
//! it never runs in standard CI — opt in via:
//!
//! ```bash
//! cargo test -p slave-runner --features runner-sdk --test sdk_smoke -- --ignored
//! ```
//!
//! Costs roughly $0.01 per invocation (trivial prompt, no tool use). Skips itself with
//! a printed notice when `ANTHROPIC_API_KEY` is not set in the environment.

#![cfg(feature = "runner-sdk")]

use rust_decimal::Decimal;
use slave_runner::{
    sdk::AnthropicSdkRunner, OutputFormat, RunRequest, Runner, RunnerEvent, RuntimeConfig,
    RuntimeKind,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::mpsc;

#[tokio::test]
#[ignore = "hits the real Anthropic API and costs credits — run with --ignored"]
async fn sdk_round_trips_a_trivial_prompt() {
    if std::env::var("ANTHROPIC_API_KEY")
        .ok()
        .filter(|s| !s.is_empty())
        .is_none()
    {
        eprintln!("ANTHROPIC_API_KEY not set; skipping sdk smoke test");
        return;
    }

    let cfg = RuntimeConfig {
        kind: RuntimeKind::AnthropicSdk,
        bin: None,
        api_key: None, // falls back to env
        model: String::new(),
        max_turns: 2,
        timeout_seconds: 120,
    };
    let runner = AnthropicSdkRunner::new(&cfg).expect("ANTHROPIC_API_KEY must yield a usable runner");

    let cwd = std::env::temp_dir();
    let (tx, mut rx) = mpsc::channel::<RunnerEvent>(64);

    let req = RunRequest {
        prompt: "Reply with exactly the word OK and no other text. Do not call any tools.".into(),
        cwd: PathBuf::from(&cwd),
        allowed_tools: vec![],
        output_format: OutputFormat::StreamJson,
        max_turns: 2,
        timeout: Duration::from_secs(120),
        session_id: None,
        remaining_budget_usd: Decimal::from(1),
        event_tx: tx,
        extra_env: HashMap::new(),
    };

    let drain = tokio::spawn(async move {
        let mut count = 0u32;
        while let Some(_ev) = rx.recv().await {
            count += 1;
        }
        count
    });

    let outcome = runner.run(req).await.expect("sdk run should succeed");
    let event_count = drain.await.unwrap_or(0);

    assert!(
        outcome.final_text.to_uppercase().contains("OK"),
        "expected 'OK' in final_text, got: {:?}",
        outcome.final_text
    );
    assert!(event_count > 0, "should have observed at least one stream event");
    // The cost estimator is best-effort; with input+output tokens > 0 we expect a non-zero
    // figure, but we don't assert a strict floor since pricing tables may drift.
    assert!(outcome.cost_usd >= Decimal::ZERO);
}
