//! Parallel admission control for sprint story execution.
//!
//! Wraps the per-story future spawning logic so `loop_::drive` can lift its
//! `SprintRunning` arm into an N-concurrent `FuturesUnordered` when
//! `cfg.parallel > 1`.
//!
//! Admission control gates story start on three independent conditions:
//!   1. DAG dependencies — `StoryDag::ready` only surfaces stories whose
//!      `depends_on` are all complete.
//!   2. File-conflict admission — `StoryDag::ready` filters candidates whose
//!      `files_to_touch` glob overlaps with any currently-active peer's.
//!   3. Budget reservation — we refuse to admit a new story when the remaining
//!      budget drops below `STORY_BUDGET_RESERVATION_USD`. In-flight stories
//!      finish; their actual cost may be higher or lower than the reservation.
//!
//! When an in-flight story raises an RFC, we stop admitting new stories but
//! await everything currently active. This avoids leaving worktrees in a
//! half-merged state. The first RFC observed is reported as the sprint's RFC;
//! any additional RFCs from drained workers are surfaced via `also_rfc_ed`.

use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt};
use rust_decimal::Decimal;
use slave_core::{Sprint, StoryDag, StoryId};
use tracing::{debug, info};

use crate::error::OrchError;
use crate::orchestrator::Orchestrator;
use crate::story_worker::{run_story, StoryResult, StoryRunCtx};

/// Per-story budget reservation. Conservative default — when the remaining
/// budget drops below this for any single story, the scheduler stops admitting
/// new stories. In-flight stories complete; their actual cost may differ.
pub const STORY_BUDGET_RESERVATION_USD: &str = "0.50";

/// Outcome of a parallel sprint run.
#[derive(Debug, Clone)]
pub struct SprintOutcome {
    /// Stories that completed successfully (`StoryResult::Done`) before any
    /// RFC was raised — these can be added to the sprint's `completed` list
    /// and a fresh `SprintRunning` state persisted.
    pub completed: Vec<StoryId>,
    /// `Some((reason, story_id))` if any story raised an RFC. The reported
    /// `story_id` is the first RFC observed; subsequent ones drained from
    /// in-flight workers land in `also_rfc_ed`.
    pub rfc: Option<(String, StoryId)>,
    /// Stories that finished successfully *after* an RFC was raised but while
    /// the scheduler drained in-flight workers. Their merges are durable; the
    /// caller may choose to record them in progress before transitioning to
    /// `BlockedRfc`.
    pub also_completed: Vec<StoryId>,
    /// Additional RFCs raised by other in-flight workers while draining.
    pub also_rfc_ed: Vec<(String, StoryId)>,
}

/// Run the given sprint to completion (or first RFC) with up to `max_parallel`
/// concurrent stories. `already_completed` is the set of stories that finished
/// in a prior orchestrator run (for resume semantics).
///
/// The returned `SprintOutcome` partitions results by whether they happened
/// before or after an RFC was raised, so the caller can persist a coherent
/// `completed` list before transitioning to `BlockedRfc`.
pub async fn run_sprint(
    orch: &Orchestrator,
    sprint: &Sprint,
    already_completed: &[StoryId],
    max_parallel: usize,
) -> Result<SprintOutcome, OrchError> {
    // Build DAG from current sprint state, then mark anything the caller has
    // already finished so the ready set respects resume state.
    let mut dag = StoryDag::from_sprint(&orch.spec, sprint)?;
    for id in already_completed {
        dag.mark_done(id);
    }

    let reservation: Decimal = STORY_BUDGET_RESERVATION_USD
        .parse()
        .expect("STORY_BUDGET_RESERVATION_USD is a valid decimal literal");
    let cap = max_parallel.max(1);

    let mut in_flight = FuturesUnordered::new();
    let mut active_ids: Vec<StoryId> = Vec::new();
    let mut completed: Vec<StoryId> = Vec::new();
    let mut also_completed: Vec<StoryId> = Vec::new();
    let mut also_rfc_ed: Vec<(String, StoryId)> = Vec::new();
    let mut first_rfc: Option<(String, StoryId)> = None;
    let mut admit_new = true;

    loop {
        // ---- Admission control --------------------------------------------
        while admit_new && in_flight.len() < cap {
            if !orch.budget.can_reserve(reservation) {
                debug!("budget reservation refused; stopping admission");
                admit_new = false;
                break;
            }
            let ready = dag.ready(&active_ids);
            let Some(id) = ready.first().cloned() else {
                break;
            };
            let story = orch
                .spec
                .story(&id)
                .ok_or_else(|| OrchError::StoryMissing(id.to_string()))?
                .clone();
            active_ids.push(id.clone());
            info!(
                story = %id,
                slot = in_flight.len() + 1,
                cap = cap,
                "admitted story (parallel)"
            );

            // Keep the future un-spawned so it can borrow from `orch` for the
            // lifetime of `run_sprint`. `FuturesUnordered::next().await` drives
            // it cooperatively alongside its peers.
            let sprint_idx = sprint.idx;
            let id_for_task = id.clone();
            let fut = async move {
                let ctx = StoryRunCtx {
                    paths: &orch.paths,
                    repo: &orch.repo,
                    registry: &orch.registry,
                    runner: orch.runner.as_ref(),
                    merger: &orch.merger,
                    budget: &orch.budget,
                    max_attempts: orch.cfg.max_attempts,
                    feature_branch: &orch.cfg.feature_branch,
                    stack_summary: "rust",
                    agent_timeout: Duration::from_secs(600),
                    verify_timeout: Duration::from_secs(300),
                };
                let result = run_story(&ctx, &story, sprint_idx).await;
                (id_for_task, result)
            };
            in_flight.push(fut);
        }

        if in_flight.is_empty() {
            break;
        }

        // ---- Wait for next completion -------------------------------------
        let Some((id, result)) = in_flight.next().await else {
            break;
        };
        active_ids.retain(|x| x != &id);

        match result? {
            StoryResult::Done { .. } => {
                dag.mark_done(&id);
                if first_rfc.is_none() {
                    completed.push(id);
                } else {
                    also_completed.push(id);
                }
            }
            StoryResult::Rfc { reason } => {
                if first_rfc.is_none() {
                    first_rfc = Some((reason, id));
                    admit_new = false;
                } else {
                    also_rfc_ed.push((reason, id));
                }
            }
        }
    }

    Ok(SprintOutcome {
        completed,
        rfc: first_rfc,
        also_completed,
        also_rfc_ed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use slave_agents::AgentRegistry;
    use slave_core::{Epic, Spec, Story};
    use slave_runner::{MockRunner, RunOutcome, ScriptBuilder};
    use std::process::Command;
    use std::str::FromStr;
    use std::time::Instant;
    use tempfile::TempDir;

    use crate::orchestrator::{Orchestrator, OrchestratorConfig};

    fn story(id: &str, deps: &[&str], files: &[&str]) -> Story {
        Story {
            id: id.into(),
            epic: "E-1".into(),
            title: id.into(),
            acceptance: vec![],
            files_to_touch: files.iter().map(|s| s.to_string()).collect(),
            depends_on: deps.iter().map(|d| (*d).into()).collect(),
        }
    }

    fn spec_with(name: &str, stories: Vec<Story>) -> Spec {
        let story_ids: Vec<StoryId> = stories.iter().map(|s| s.id.clone()).collect();
        Spec {
            project_name: name.into(),
            epics: vec![Epic { id: "E-1".into(), title: "x".into(), description: "".into() }],
            stories,
            sprints: vec![Sprint { idx: 0, goal: "g".into(), story_ids }],
        }
    }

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
        // The merger will `git checkout slave/sprint` to integrate per-story
        // branches. Pre-create that branch so the merger has somewhere to land.
        Command::new("git")
            .args(["checkout", "-b", "slave/sprint"])
            .current_dir(root)
            .output()
            .unwrap();
        Command::new("git")
            .args(["checkout", "master"])
            .current_dir(root)
            .output()
            .unwrap();
        // Some git defaults use `main` instead of `master` — be permissive.
        Command::new("git")
            .args(["checkout", "main"])
            .current_dir(root)
            .output()
            .ok();
        td
    }

    fn registry_from_existing_assets() -> AgentRegistry {
        let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let agents_dir = workspace_root.join("assets/agents");
        AgentRegistry::load(None, Some(&agents_dir)).expect("default agents must load")
    }

    fn base_cfg(td: &TempDir, parallel: u32) -> OrchestratorConfig {
        OrchestratorConfig {
            project_root: td.path().to_path_buf(),
            max_attempts: 1,
            parallel,
            max_cost_usd: Decimal::from(10),
            default_branch: "main".into(),
            feature_branch: "slave/sprint".into(),
        }
    }

    fn ok_script(text: &str, cost: &str) -> slave_runner::mock::MockScript {
        ScriptBuilder::new()
            .assistant_text(text)
            .finished(RunOutcome {
                final_text: text.into(),
                final_json: None,
                turns: 1,
                cost_usd: Decimal::from_str(cost).unwrap(),
                duration: Duration::from_millis(10),
                session_id: None,
                exit_code: 0,
            })
            .build()
    }

    /// Prime a MockRunner with success scripts for every agent stage one story
    /// invokes (test, make, commit). Each call queues one set per story.
    fn prime_success(runner: &MockRunner, story_count: usize) {
        for _ in 0..story_count {
            runner.script("test", ok_script("wrote failing tests", "0.01"));
            runner.script("make", ok_script("implementation done", "0.01"));
            runner.script("commit", ok_script("feat: stub commit", "0.01"));
        }
    }

    // -------- Test 1: sequential (parallel=1) path on a 1-story sprint --

    #[tokio::test]
    async fn parallel_one_runs_single_story_to_done() {
        let td = init_test_repo();
        let cfg = base_cfg(&td, 1);

        let runner = MockRunner::new();
        prime_success(&runner, 1);

        let spec = spec_with("single", vec![story("S-1", &[], &["src/**"])]);

        let orch = Orchestrator::load_or_init(
            cfg,
            Box::new(runner),
            registry_from_existing_assets(),
            spec.clone(),
        )
        .unwrap();

        let outcome = run_sprint(&orch, &spec.sprints[0], &[], 1).await.unwrap();
        assert!(outcome.rfc.is_none(), "no rfc expected, got {:?}", outcome.rfc);
        assert_eq!(outcome.completed, vec![StoryId::from("S-1")]);
        assert!(outcome.also_completed.is_empty());
        assert!(outcome.also_rfc_ed.is_empty());
    }

    // -------- Test 2: parallel=3 on 3 non-conflicting stories ------------

    #[tokio::test]
    async fn parallel_three_non_conflicting_stories_all_complete() {
        let td = init_test_repo();
        let cfg = base_cfg(&td, 3);

        let runner = MockRunner::new();
        prime_success(&runner, 3);

        let spec = spec_with(
            "trio",
            vec![
                story("S-1", &[], &["crate-a/**"]),
                story("S-2", &[], &["crate-b/**"]),
                story("S-3", &[], &["crate-c/**"]),
            ],
        );

        let orch = Orchestrator::load_or_init(
            cfg,
            Box::new(runner),
            registry_from_existing_assets(),
            spec.clone(),
        )
        .unwrap();

        let start = Instant::now();
        let outcome = run_sprint(&orch, &spec.sprints[0], &[], 3).await.unwrap();
        let elapsed = start.elapsed();

        assert!(outcome.rfc.is_none(), "rfc unexpected: {:?}", outcome.rfc);
        let mut completed_ids: Vec<String> =
            outcome.completed.iter().map(|s| s.to_string()).collect();
        completed_ids.sort();
        assert_eq!(completed_ids, vec!["S-1", "S-2", "S-3"]);

        // Sanity: parallel run should easily finish under a few seconds when
        // each agent stage is a no-op. We don't assert tight wall-clock bounds
        // (CI is noisy) — the real parallelism check is admission concurrency,
        // not raw timing.
        assert!(
            elapsed < Duration::from_secs(30),
            "parallel sprint took too long: {:?}",
            elapsed
        );
    }

    // -------- Test 3: file-conflict story is held while peer runs ---------

    #[tokio::test]
    async fn parallel_respects_file_conflicts() {
        let td = init_test_repo();
        let cfg = base_cfg(&td, 3);

        let runner = MockRunner::new();
        prime_success(&runner, 3);

        // S-2 conflicts with S-1 (both touch src/auth/**); S-3 is independent.
        let spec = spec_with(
            "conflict",
            vec![
                story("S-1", &[], &["src/auth/**"]),
                story("S-2", &[], &["src/auth/jwt.rs"]),
                story("S-3", &[], &["src/billing/**"]),
            ],
        );

        let orch = Orchestrator::load_or_init(
            cfg,
            Box::new(runner),
            registry_from_existing_assets(),
            spec.clone(),
        )
        .unwrap();

        let outcome = run_sprint(&orch, &spec.sprints[0], &[], 3).await.unwrap();
        assert!(outcome.rfc.is_none(), "rfc unexpected: {:?}", outcome.rfc);
        // All three should still complete — the conflict only delays S-2
        // until S-1 finishes; it doesn't prevent admission entirely.
        let mut completed_ids: Vec<String> =
            outcome.completed.iter().map(|s| s.to_string()).collect();
        completed_ids.sort();
        assert_eq!(completed_ids, vec!["S-1", "S-2", "S-3"]);
    }

    // -------- Test 4: dependency ordering respected -----------------------

    #[tokio::test]
    async fn parallel_respects_dependency_order() {
        let td = init_test_repo();
        let cfg = base_cfg(&td, 3);

        let runner = MockRunner::new();
        prime_success(&runner, 2);

        // S-2 depends on S-1; with parallel=3 we still expect S-1 first.
        let spec = spec_with(
            "deps",
            vec![
                story("S-1", &[], &["crate-a/**"]),
                story("S-2", &["S-1"], &["crate-b/**"]),
            ],
        );

        let orch = Orchestrator::load_or_init(
            cfg,
            Box::new(runner),
            registry_from_existing_assets(),
            spec.clone(),
        )
        .unwrap();

        let outcome = run_sprint(&orch, &spec.sprints[0], &[], 3).await.unwrap();
        assert!(outcome.rfc.is_none());
        assert_eq!(
            outcome.completed,
            vec![StoryId::from("S-1"), StoryId::from("S-2")],
            "S-1 must finish before S-2"
        );
    }

    // -------- Test 5: RFC mid-sprint drains in-flight + surfaces reason --

    #[tokio::test]
    async fn parallel_rfc_drains_in_flight() {
        let td = init_test_repo();
        let mut cfg = base_cfg(&td, 2);
        // Tight cap so the first @test charge ($1.00 each) overshoots and
        // every admitted story RFCs out with BudgetExceeded.
        cfg.max_cost_usd = Decimal::from_str("0.50").unwrap();
        cfg.max_attempts = 1;

        let runner = MockRunner::new();
        for _ in 0..2 {
            runner.script("test", ok_script("expensive test stage", "1.00"));
            runner.script("make", ok_script("make", "0.01"));
            runner.script("commit", ok_script("commit", "0.01"));
        }

        let spec = spec_with(
            "rfc",
            vec![
                story("S-1", &[], &["crate-a/**"]),
                story("S-2", &[], &["crate-b/**"]),
            ],
        );

        let orch = Orchestrator::load_or_init(
            cfg,
            Box::new(runner),
            registry_from_existing_assets(),
            spec.clone(),
        )
        .unwrap();

        let outcome = run_sprint(&orch, &spec.sprints[0], &[], 2).await.unwrap();
        assert!(
            outcome.rfc.is_some(),
            "expected at least one RFC, completed={:?}",
            outcome.completed
        );
        // Every admitted story should resolve exactly once: either Done or RFC.
        let total_rfc = 1 + outcome.also_rfc_ed.len();
        let total_done = outcome.completed.len() + outcome.also_completed.len();
        assert_eq!(
            total_rfc + total_done,
            2,
            "every admitted story should resolve once: done={} rfc={}",
            total_done,
            total_rfc
        );
    }
}
