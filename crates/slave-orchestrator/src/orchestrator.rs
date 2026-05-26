//! Top-level Orchestrator builder and driver.
//!
//! M6 ships the sequential entry point. `OrchestratorConfig::parallel` is currently
//! ignored (always 1); M9 will hook up `scheduler::spawn_parallel_story_workers` here.

use std::path::PathBuf;

use rust_decimal::Decimal;
use uuid::Uuid;

use slave_agents::AgentRegistry;
use slave_core::{BudgetTracker, PauseReason, ProgressFile, Spec, State};
use slave_persist::{write_atomic, PersistError, ProjectLock, ProjectPaths};
use slave_runner::Runner;
use slave_vcs::{Repo, SerializedMerger};

use crate::error::OrchError;
use crate::loop_;

/// Knobs the operator can tweak; everything else (paths, locks, repo handles) is
/// derived from `project_root`.
#[derive(Clone, Debug)]
pub struct OrchestratorConfig {
    pub project_root: PathBuf,
    pub max_attempts: u8,
    /// M6: ignored (always sequential). M9 wires this into the scheduler.
    pub parallel: u32,
    pub max_cost_usd: Decimal,
    pub default_branch: String,
    pub feature_branch: String,
}

impl OrchestratorConfig {
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            max_attempts: 3,
            parallel: 1,
            max_cost_usd: Decimal::from(25),
            default_branch: "main".into(),
            feature_branch: "slave/sprint".into(),
        }
    }
}

/// Live, owned state of one orchestrator session. Lifecycle: construct via
/// `load_or_init`, drive via `run_to_done`, drop to release the project lock.
pub struct Orchestrator {
    pub cfg: OrchestratorConfig,
    pub paths: ProjectPaths,
    pub spec: Spec,
    pub progress: ProgressFile,
    pub budget: BudgetTracker,
    pub runner: Box<dyn Runner>,
    pub registry: AgentRegistry,
    pub repo: Repo,
    pub merger: SerializedMerger,
    _lock: ProjectLock,
}

impl Orchestrator {
    /// Construct (or resume) an orchestrator against a project directory.
    pub fn load_or_init(
        cfg: OrchestratorConfig,
        runner: Box<dyn Runner>,
        registry: AgentRegistry,
        spec: Spec,
    ) -> Result<Self, OrchError> {
        let paths = ProjectPaths::new(cfg.project_root.clone());
        std::fs::create_dir_all(paths.slave_dir())?;
        let lock = ProjectLock::acquire(&paths.lock_file()).map_err(PersistError::from)?;
        let repo = Repo::discover(&cfg.project_root)?;
        let merger = SerializedMerger::new();
        let budget = BudgetTracker::new(cfg.max_cost_usd);
        let spec_hash = spec.hash()?;

        let progress = if paths.progress().exists() {
            let json = std::fs::read_to_string(paths.progress())?;
            let mut pf = ProgressFile::from_json(&json)?;
            if pf.spec_hash != spec_hash {
                let prior = std::mem::replace(&mut pf.state, State::BacklogEmpty);
                pf.state = State::Paused {
                    state_before: Box::new(prior),
                    reason: PauseReason::SpecChanged,
                };
                pf.spec_hash = spec_hash;
            }
            pf
        } else {
            let run_id = Uuid::now_v7().to_string();
            ProgressFile::new(
                run_id,
                State::Planned { sprint_count: spec.sprints.len() as u32 },
                spec_hash,
                budget.snapshot(),
            )
        };

        let mut orch = Self {
            cfg, paths, spec, progress, budget, runner, registry, repo, merger,
            _lock: lock,
        };
        // Ensure a fresh ProgressFile is durable immediately so subsequent
        // sessions see the spec_hash (required for drift detection on resume).
        orch.persist()?;
        Ok(orch)
    }

    pub fn current_state(&self) -> &State { &self.progress.state }
    pub fn progress(&self) -> &ProgressFile { &self.progress }

    /// Drive the state machine forward until terminal/paused/blocked.
    pub async fn run_to_done(&mut self) -> Result<(), OrchError> {
        loop_::drive(self).await
    }

    /// Atomic persist of the current ProgressFile (refreshes budget snapshot + updated_at).
    pub(crate) fn persist(&mut self) -> Result<(), OrchError> {
        self.progress.budget = self.budget.snapshot();
        self.progress.touch();
        let bytes = self.progress.to_json_pretty()?.into_bytes();
        write_atomic(&self.paths.progress(), &bytes).map_err(PersistError::from)?;
        Ok(())
    }
}
