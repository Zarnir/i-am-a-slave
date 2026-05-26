//! `MockRunner` — replays canned `RunnerEvent` sequences for tests.
//!
//! No subprocess, no API spend. Use this for every CI integration test that exercises
//! `slave-orchestrator`, `slave-cli`, or any other crate that depends on a `Runner`.

use async_trait::async_trait;
use rust_decimal::Decimal;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::error::{Result, RunnerError};
use crate::{RunOutcome, RunRequest, Runner, RunnerEvent, RuntimeKind};

// ============================================================================
// MockScript — one scripted run's worth of events
// ============================================================================

#[derive(Clone, Debug)]
pub struct MockScript {
    /// Events emitted on `event_tx` before the runner returns.
    pub events: Vec<RunnerEvent>,
    /// Final outcome returned from `run()`.
    pub outcome: RunOutcome,
}

// ============================================================================
// ScriptBuilder — fluent API for assembling a MockScript
// ============================================================================

#[derive(Clone, Debug, Default)]
pub struct ScriptBuilder {
    events: Vec<RunnerEvent>,
}

impl ScriptBuilder {
    pub fn new() -> Self { Self::default() }

    pub fn started(mut self, pid: u32) -> Self {
        self.events.push(RunnerEvent::Started { pid });
        self
    }

    pub fn tool_use(mut self, name: impl Into<String>, input: serde_json::Value) -> Self {
        self.events.push(RunnerEvent::ToolUse { name: name.into(), input });
        self
    }

    pub fn assistant_text(mut self, s: impl Into<String>) -> Self {
        self.events.push(RunnerEvent::AssistantText(s.into()));
        self
    }

    pub fn partial_cost(mut self, c: Decimal) -> Self {
        self.events.push(RunnerEvent::PartialCost(c));
        self
    }

    pub fn heartbeat(mut self) -> Self {
        self.events.push(RunnerEvent::Heartbeat);
        self
    }

    /// Set the terminal `Finished` event and seal the script. Also computes a sane default
    /// final text from the last `AssistantText` if `outcome.final_text` is empty.
    pub fn finished(mut self, mut outcome: RunOutcome) -> Self {
        if outcome.final_text.is_empty() {
            if let Some(RunnerEvent::AssistantText(t)) = self
                .events
                .iter()
                .rev()
                .find(|e| matches!(e, RunnerEvent::AssistantText(_)))
            {
                outcome.final_text = t.clone();
            }
        }
        self.events.push(RunnerEvent::Finished(outcome));
        self
    }

    /// A convenient shortcut: assistant text + zero-cost finished event.
    pub fn simple(text: impl Into<String>) -> Self {
        let text = text.into();
        Self::new().assistant_text(text.clone()).finished(RunOutcome {
            final_text: text,
            final_json: None,
            turns: 1,
            cost_usd: Decimal::ZERO,
            duration: Duration::from_millis(10),
            session_id: None,
            exit_code: 0,
        })
    }

    pub fn build(self) -> MockScript {
        let outcome = match self.events.last() {
            Some(RunnerEvent::Finished(o)) => o.clone(),
            _ => panic!("ScriptBuilder: must end with .finished(...)"),
        };
        MockScript { events: self.events, outcome }
    }
}

// ============================================================================
// MockRunner
// ============================================================================

/// Scriptable, thread-safe mock runner. Scripts are keyed by **agent name**, inferred
/// from the request prompt (looks for `"@<name>"` or `"the <name> agent"`).
///
/// Multiple scripts per agent are queued FIFO so a single MockRunner can drive a whole
/// sprint of repeated agent invocations.
#[derive(Clone, Debug, Default)]
pub struct MockRunner {
    scripts: Arc<Mutex<HashMap<String, VecDeque<MockScript>>>>,
    /// Fallback returned when no script matches.
    fallback: Arc<Mutex<Option<MockScript>>>,
}

impl MockRunner {
    pub fn new() -> Self { Self::default() }

    /// Queue a script for invocations whose prompt mentions `agent_name`.
    pub fn script(&self, agent_name: impl Into<String>, script: MockScript) {
        let name = agent_name.into();
        self.scripts
            .lock()
            .expect("mock scripts mutex poisoned")
            .entry(name)
            .or_default()
            .push_back(script);
    }

    /// Set a fallback script used when no agent-specific script matches.
    pub fn fallback(&self, script: MockScript) {
        *self.fallback.lock().expect("mock fallback mutex poisoned") = Some(script);
    }

    /// How many scripts are still queued for the given agent.
    pub fn remaining(&self, agent_name: &str) -> usize {
        self.scripts
            .lock()
            .expect("mock scripts mutex poisoned")
            .get(agent_name)
            .map(|q| q.len())
            .unwrap_or(0)
    }

    fn pop_script(&self, prompt: &str) -> Option<MockScript> {
        let mut map = self.scripts.lock().expect("mock scripts mutex poisoned");
        let matched_key = map
            .iter()
            .filter(|(_, q)| !q.is_empty())
            .find_map(|(k, _)| if prompt_mentions_agent(prompt, k) { Some(k.clone()) } else { None });
        if let Some(k) = matched_key {
            return map.get_mut(&k).and_then(|q| q.pop_front());
        }
        drop(map);
        self.fallback.lock().expect("mock fallback mutex poisoned").clone()
    }
}

/// Heuristic agent-name detector: matches `@<name>` or `"the <name> agent"`.
fn prompt_mentions_agent(prompt: &str, agent: &str) -> bool {
    let at_form = format!("@{}", agent);
    if prompt.contains(&at_form) {
        return true;
    }
    let phrase_form = format!("the {} agent", agent);
    prompt.contains(&phrase_form)
}

#[async_trait]
impl Runner for MockRunner {
    async fn run(&self, req: RunRequest) -> Result<RunOutcome> {
        let script = self.pop_script(&req.prompt).ok_or_else(|| {
            RunnerError::Protocol(format!(
                "MockRunner: no script queued for prompt and no fallback set; prompt prefix: {:?}",
                req.prompt.chars().take(80).collect::<String>()
            ))
        })?;

        for ev in &script.events {
            // Best-effort send; receiver may be closed if caller dropped the rx side.
            let _ = req.event_tx.send(ev.clone()).await;
        }

        Ok(script.outcome)
    }

    fn kind(&self) -> RuntimeKind { RuntimeKind::Mock }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OutputFormat;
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
            max_turns: 5,
            timeout: Duration::from_secs(30),
            session_id: None,
            remaining_budget_usd: Decimal::from(10),
            event_tx: tx,
            extra_env: HashMap::new(),
        }
    }

    fn outcome(cost: &str) -> RunOutcome {
        RunOutcome {
            final_text: "ok".into(),
            final_json: None,
            turns: 1,
            cost_usd: Decimal::from_str(cost).unwrap(),
            duration: Duration::from_millis(5),
            session_id: None,
            exit_code: 0,
        }
    }

    #[tokio::test]
    async fn simple_helper_round_trips() {
        let runner = MockRunner::new();
        runner.script("test", ScriptBuilder::simple("wrote 3 failing tests").build());

        let (tx, mut rx) = mpsc::channel(8);
        let out = runner.run(req("you are the @test agent", tx)).await.unwrap();
        assert_eq!(out.final_text, "wrote 3 failing tests");
        assert_eq!(out.exit_code, 0);
        let e1 = rx.recv().await.unwrap();
        assert!(matches!(e1, RunnerEvent::AssistantText(ref s) if s == "wrote 3 failing tests"));
        let e2 = rx.recv().await.unwrap();
        assert!(matches!(e2, RunnerEvent::Finished(_)));
    }

    #[tokio::test]
    async fn fifo_script_consumption() {
        let runner = MockRunner::new();
        runner.script("make", ScriptBuilder::simple("first").build());
        runner.script("make", ScriptBuilder::simple("second").build());
        assert_eq!(runner.remaining("make"), 2);

        let (tx, _rx) = mpsc::channel(8);
        let out1 = runner.run(req("@make do something", tx.clone())).await.unwrap();
        assert_eq!(out1.final_text, "first");
        assert_eq!(runner.remaining("make"), 1);

        let out2 = runner.run(req("@make again", tx)).await.unwrap();
        assert_eq!(out2.final_text, "second");
        assert_eq!(runner.remaining("make"), 0);
    }

    #[tokio::test]
    async fn fallback_used_when_no_match() {
        let runner = MockRunner::new();
        runner.fallback(ScriptBuilder::simple("fallback response").build());
        let (tx, _rx) = mpsc::channel(8);
        let out = runner.run(req("unrelated prompt", tx)).await.unwrap();
        assert_eq!(out.final_text, "fallback response");
    }

    #[tokio::test]
    async fn no_script_no_fallback_errors() {
        let runner = MockRunner::new();
        let (tx, _rx) = mpsc::channel(8);
        let err = runner.run(req("anything", tx)).await.unwrap_err();
        assert!(matches!(err, RunnerError::Protocol(_)));
    }

    #[tokio::test]
    async fn full_event_sequence_replays_in_order() {
        let runner = MockRunner::new();
        runner.script(
            "guard",
            ScriptBuilder::new()
                .started(12345)
                .tool_use("Read", serde_json::json!({"file_path":"src/main.rs"}))
                .assistant_text("scope OK")
                .partial_cost(Decimal::from_str("0.03").unwrap())
                .heartbeat()
                .finished(outcome("0.03"))
                .build(),
        );

        let (tx, mut rx) = mpsc::channel(16);
        let out = runner.run(req("you are the @guard agent", tx)).await.unwrap();
        assert_eq!(out.cost_usd, Decimal::from_str("0.03").unwrap());

        let kinds: Vec<&'static str> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|e| match e {
                RunnerEvent::Started { .. } => "started",
                RunnerEvent::ToolUse { .. } => "tool",
                RunnerEvent::AssistantText(_) => "text",
                RunnerEvent::PartialCost(_) => "cost",
                RunnerEvent::Heartbeat => "hb",
                RunnerEvent::Finished(_) => "fin",
            })
            .collect();
        assert_eq!(kinds, vec!["started", "tool", "text", "cost", "hb", "fin"]);
    }

    #[tokio::test]
    async fn agent_disambiguation_by_substring() {
        let runner = MockRunner::new();
        runner.script("test", ScriptBuilder::simple("from test agent").build());
        runner.script("make", ScriptBuilder::simple("from make agent").build());

        let (tx, _rx) = mpsc::channel(8);
        let out = runner.run(req("the test agent should run now", tx.clone())).await.unwrap();
        assert_eq!(out.final_text, "from test agent");

        let out2 = runner.run(req("@make implement it", tx)).await.unwrap();
        assert_eq!(out2.final_text, "from make agent");
    }

    #[test]
    #[should_panic(expected = "must end with .finished")]
    fn script_builder_panics_without_finished() {
        let _ = ScriptBuilder::new().assistant_text("hi").build();
    }
}
