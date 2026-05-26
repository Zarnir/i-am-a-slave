//! Top-level error type for `slave-orchestrator`. Aggregates errors from every
//! downstream crate plus orchestrator-specific failure modes.

use std::path::PathBuf;

use thiserror::Error;

use slave_agents::AgentsError;
use slave_core::CoreError;
use slave_persist::PersistError;
use slave_runner::RunnerError;
use slave_vcs::VcsError;
use slave_verify::VerifyError;

/// All errors surfaced by the orchestrator. Variants wrap the downstream crates'
/// errors (so callers can pattern-match deeply) and add a small set of orchestrator-
/// only failure modes.
#[derive(Debug, Error)]
pub enum OrchError {
    #[error("core: {0}")]
    Core(#[from] CoreError),

    #[error("persist: {0}")]
    Persist(#[from] PersistError),

    #[error("runner: {0}")]
    Runner(#[from] RunnerError),

    #[error("vcs: {0}")]
    Vcs(#[from] VcsError),

    #[error("verify: {0}")]
    Verify(#[from] VerifyError),

    #[error("agents: {0}")]
    Agents(#[from] AgentsError),

    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("json: {0}")]
    Json(#[from] serde_json::Error),

    /// Sprint loop ran out of budget while preparing to launch the next agent.
    /// Distinct from `Core(CoreError::BudgetExceeded)` so the orchestrator can
    /// pause cleanly without surfacing a charge attempt.
    #[error("budget exceeded: spent {spent}, cap {cap}")]
    BudgetExceeded {
        spent: rust_decimal::Decimal,
        cap: rust_decimal::Decimal,
    },

    /// A story raised an RFC and could not continue without human input.
    #[error("RFC raised: {0}")]
    RfcRaised(String),

    /// Another `slave` process already owns the project lock.
    #[error("project lock held by: {0}")]
    LockHeld(String),

    /// Required spec file is missing or could not be parsed.
    #[error("spec missing or unreadable at {0}")]
    MissingSpec(PathBuf),

    /// Story id referenced from a sprint is absent from `spec.stories`.
    #[error("story not in spec: {0}")]
    StoryMissing(String),

    /// A glob pattern in `story.files_to_touch` failed to compile.
    #[error("invalid glob in story scope: {0}")]
    InvalidGlob(#[from] globset::Error),
}
