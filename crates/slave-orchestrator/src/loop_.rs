//! Sprint loop driver. Sequential in M6.
//!
//! M6 stubs three transitions that gain real behaviour later:
//! - `SprintPlanning` does NOT run `@sprint-planner`; assumes spec is pre-built.
//! - `SprintRetro` does NOT run `@retro`.
//! - `ReleaseNotes` does NOT run `@release`.
//! - `BacklogEmpty` does NOT open a PR via `gh`.

use std::collections::HashSet;
use std::time::Duration;

use slave_core::{CoreError, State, StoryId};

use crate::error::OrchError;
use crate::orchestrator::Orchestrator;
use crate::rfc;
use crate::scheduler;
use crate::story_worker::{run_story, StoryResult, StoryRunCtx};

/// Drive the orchestrator from its current state to a halted state.
pub async fn drive(orch: &mut Orchestrator) -> Result<(), OrchError> {
    loop {
        let state = orch.progress.state.clone();

        match state {
            State::Uninitialized
            | State::Discovering { .. }
            | State::PlanReview { .. } => {
                return Err(OrchError::MissingSpec(orch.paths.spec_md()));
            }

            State::Done { .. }
            | State::Errored { .. }
            | State::Paused { .. }
            | State::BlockedRfc { .. } => {
                return Ok(());
            }

            State::Planned { sprint_count } => {
                let next = if sprint_count == 0 {
                    State::BacklogEmpty
                } else {
                    State::SprintPlanning { sprint_idx: 0 }
                };
                transition(orch, next)?;
            }

            State::SprintPlanning { sprint_idx } => {
                transition(
                    orch,
                    State::SprintRunning {
                        sprint_idx,
                        active: Vec::new(),
                        completed: Vec::new(),
                    },
                )?;
            }

            State::SprintRunning { sprint_idx, active: _, completed } => {
                let sprint = orch
                    .spec
                    .sprint(sprint_idx)
                    .ok_or(OrchError::Core(CoreError::SprintNotFound(sprint_idx)))?
                    .clone();

                if orch.cfg.parallel > 1 {
                    // M9 parallel path: drive the whole sprint through the
                    // scheduler in one call. The scheduler respects DAG
                    // dependencies, file-conflict admission, and budget
                    // reservation; it returns when the sprint is empty or the
                    // first RFC has been raised (with any in-flight workers
                    // drained).
                    let outcome = scheduler::run_sprint(
                        orch,
                        &sprint,
                        &completed,
                        orch.cfg.parallel as usize,
                    )
                    .await?;

                    // Merge anything the scheduler completed (before or after
                    // the RFC was raised) into the persistent `completed` list
                    // so a follow-on resume sees consistent state.
                    let mut new_completed = completed.clone();
                    new_completed.extend(outcome.completed);
                    new_completed.extend(outcome.also_completed);

                    if let Some((reason, story_id)) = outcome.rfc {
                        // Persist the durable completions first so the RFC
                        // context reflects what really merged.
                        transition(
                            orch,
                            State::SprintRunning {
                                sprint_idx,
                                active: Vec::new(),
                                completed: new_completed.clone(),
                            },
                        )?;
                        let path = rfc::write_rfc(
                            &orch.paths,
                            &reason,
                            serde_json::json!({
                                "story_id": story_id.to_string(),
                                "sprint": sprint_idx,
                                "completed_before_rfc": new_completed
                                    .iter()
                                    .map(|s| s.to_string())
                                    .collect::<Vec<_>>(),
                            }),
                        )
                        .await?;
                        transition(
                            orch,
                            State::BlockedRfc {
                                reason,
                                context: serde_json::json!({
                                    "rfc_path": path.to_string_lossy(),
                                    "story_id": story_id.to_string(),
                                    "sprint": sprint_idx,
                                }),
                            },
                        )?;
                        return Ok(());
                    } else {
                        // Sprint exhausted cleanly: jump straight to retro.
                        transition(
                            orch,
                            State::SprintRunning {
                                sprint_idx,
                                active: Vec::new(),
                                completed: new_completed,
                            },
                        )?;
                        transition(orch, State::SprintRetro { sprint_idx })?;
                    }
                } else {
                    // M6 sequential path — preserved verbatim so existing
                    // tests don't regress when `parallel == 1`.
                    let done_set: HashSet<StoryId> = completed.iter().cloned().collect();
                    let next_id = sprint
                        .story_ids
                        .iter()
                        .find(|id| !done_set.contains(id))
                        .cloned();

                    if let Some(story_id) = next_id {
                        let story = orch
                            .spec
                            .story(&story_id)
                            .ok_or_else(|| OrchError::StoryMissing(story_id.to_string()))?
                            .clone();

                        let result = {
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
                            run_story(&ctx, &story, sprint_idx).await?
                        };

                        match result {
                            StoryResult::Done { commit_sha: _ } => {
                                let mut new_completed = completed.clone();
                                new_completed.push(story_id);
                                transition(
                                    orch,
                                    State::SprintRunning {
                                        sprint_idx,
                                        active: Vec::new(),
                                        completed: new_completed,
                                    },
                                )?;
                            }
                            StoryResult::Rfc { reason } => {
                                let path = rfc::write_rfc(
                                    &orch.paths,
                                    &reason,
                                    serde_json::json!({
                                        "story_id": story_id.to_string(),
                                        "sprint": sprint_idx,
                                    }),
                                )
                                .await?;
                                transition(
                                    orch,
                                    State::BlockedRfc {
                                        reason,
                                        context: serde_json::json!({
                                            "rfc_path": path.to_string_lossy(),
                                            "story_id": story_id.to_string(),
                                            "sprint": sprint_idx,
                                        }),
                                    },
                                )?;
                                return Ok(());
                            }
                        }
                    } else {
                        transition(orch, State::SprintRetro { sprint_idx })?;
                    }
                }
            }

            State::SprintRetro { sprint_idx } => {
                transition(orch, State::ReleaseNotes { sprint_idx })?;
            }

            State::ReleaseNotes { sprint_idx } => {
                let to = sprint_idx + 1;
                transition(orch, State::NextSprint { from: sprint_idx, to })?;
            }

            State::NextSprint { from: _, to } => {
                let total = orch.spec.sprints.len() as u32;
                let next = if to >= total {
                    State::BacklogEmpty
                } else {
                    State::SprintPlanning { sprint_idx: to }
                };
                transition(orch, next)?;
            }

            State::BacklogEmpty => {
                let branch = orch.cfg.feature_branch.clone();
                transition(orch, State::Done { pr_url: None, branch })?;
                return Ok(());
            }
        }
    }
}

fn transition(orch: &mut Orchestrator, new_state: State) -> Result<(), OrchError> {
    orch.progress.state = new_state;
    orch.persist()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use slave_agents::AgentRegistry;
    use slave_core::{Epic, PauseReason, Spec};
    use slave_runner::MockRunner;
    use std::process::Command;
    use tempfile::TempDir;

    use crate::orchestrator::{Orchestrator, OrchestratorConfig};

    fn empty_spec(name: &str) -> Spec {
        Spec {
            project_name: name.into(),
            epics: vec![Epic {
                id: "E-1".into(),
                title: "stub".into(),
                description: "".into(),
            }],
            stories: vec![],
            sprints: vec![],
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
        td
    }

    fn registry_from_existing_assets() -> AgentRegistry {
        let workspace_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..");
        let agents_dir = workspace_root.join("assets/agents");
        AgentRegistry::load(None, Some(&agents_dir)).expect("default agents must load")
    }

    fn base_cfg(td: &TempDir) -> OrchestratorConfig {
        OrchestratorConfig {
            project_root: td.path().to_path_buf(),
            max_attempts: 1,
            parallel: 1,
            max_cost_usd: Decimal::from(1),
            default_branch: "main".into(),
            feature_branch: "slave/sprint".into(),
        }
    }

    #[tokio::test]
    async fn empty_spec_runs_straight_to_done() {
        let td = init_test_repo();
        let mut orch = Orchestrator::load_or_init(
            base_cfg(&td),
            Box::new(MockRunner::new()),
            registry_from_existing_assets(),
            empty_spec("smoke"),
        )
        .unwrap();
        orch.run_to_done().await.unwrap();

        match orch.current_state() {
            State::Done { branch, .. } => assert_eq!(branch, "slave/sprint"),
            other => panic!("expected Done, got {:?}", other.kind()),
        }
    }

    #[tokio::test]
    async fn unreviewed_plan_returns_missing_spec_error() {
        let td = init_test_repo();
        let mut orch = Orchestrator::load_or_init(
            base_cfg(&td),
            Box::new(MockRunner::new()),
            registry_from_existing_assets(),
            empty_spec("review-gate"),
        )
        .unwrap();
        orch.progress.state = State::PlanReview {
            spec_path: orch.paths.spec_md(),
            generated_at: jiff::Timestamp::now(),
        };
        let err = orch.run_to_done().await.unwrap_err();
        assert!(matches!(err, OrchError::MissingSpec(_)));
    }

    #[tokio::test]
    async fn progress_persisted_across_construction() {
        let td = init_test_repo();
        let cfg = base_cfg(&td);
        let spec = empty_spec("resume");

        {
            let mut orch = Orchestrator::load_or_init(
                cfg.clone(),
                Box::new(MockRunner::new()),
                registry_from_existing_assets(),
                spec.clone(),
            )
            .unwrap();
            orch.run_to_done().await.unwrap();
            assert!(matches!(orch.current_state(), State::Done { .. }));
        }

        let orch = Orchestrator::load_or_init(
            cfg,
            Box::new(MockRunner::new()),
            registry_from_existing_assets(),
            spec,
        )
        .unwrap();
        assert!(matches!(orch.current_state(), State::Done { .. }));
    }

    #[tokio::test]
    async fn spec_drift_during_resume_triggers_paused_spec_changed() {
        let td = init_test_repo();
        let cfg = base_cfg(&td);
        {
            let _ = Orchestrator::load_or_init(
                cfg.clone(),
                Box::new(MockRunner::new()),
                registry_from_existing_assets(),
                empty_spec("drift-A"),
            )
            .unwrap();
        }
        let orch = Orchestrator::load_or_init(
            cfg,
            Box::new(MockRunner::new()),
            registry_from_existing_assets(),
            empty_spec("drift-B"),
        )
        .unwrap();
        assert!(matches!(
            orch.current_state(),
            State::Paused { reason: PauseReason::SpecChanged, .. }
        ));
    }
}
