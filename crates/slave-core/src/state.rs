use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::budget::Budget;
use crate::model::{StoryId, Timestamp};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum State {
    Uninitialized,
    Discovering { started_at: Timestamp },
    /// THE human-review gate. Reachable only via `init`. Approval transitions to `Planned`.
    PlanReview { spec_path: PathBuf, generated_at: Timestamp },
    Planned { sprint_count: u32 },
    SprintPlanning { sprint_idx: u32 },
    /// Active sprint with N in-flight stories (parallel execution).
    SprintRunning {
        sprint_idx: u32,
        active: Vec<ActiveStory>,
        completed: Vec<StoryId>,
    },
    SprintRetro { sprint_idx: u32 },
    ReleaseNotes { sprint_idx: u32 },
    NextSprint { from: u32, to: u32 },
    BacklogEmpty,
    Done {
        pr_url: Option<String>,
        branch: String,
    },
    BlockedRfc {
        reason: String,
        context: serde_json::Value,
    },
    Errored {
        state_before: Box<State>,
        error: String,
        retriable: bool,
    },
    Paused {
        state_before: Box<State>,
        reason: PauseReason,
    },
}

impl State {
    pub fn kind(&self) -> &'static str {
        match self {
            State::Uninitialized => "uninitialized",
            State::Discovering { .. } => "discovering",
            State::PlanReview { .. } => "plan_review",
            State::Planned { .. } => "planned",
            State::SprintPlanning { .. } => "sprint_planning",
            State::SprintRunning { .. } => "sprint_running",
            State::SprintRetro { .. } => "sprint_retro",
            State::ReleaseNotes { .. } => "release_notes",
            State::NextSprint { .. } => "next_sprint",
            State::BacklogEmpty => "backlog_empty",
            State::Done { .. } => "done",
            State::BlockedRfc { .. } => "blocked_rfc",
            State::Errored { .. } => "errored",
            State::Paused { .. } => "paused",
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, State::Done { .. })
    }

    /// True when the orchestrator should stop driving forward (terminal OR awaiting external input).
    pub fn is_halted(&self) -> bool {
        matches!(
            self,
            State::Done { .. }
                | State::Errored { .. }
                | State::Paused { .. }
                | State::BlockedRfc { .. }
                | State::PlanReview { .. }
        )
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActiveStory {
    pub story_id: StoryId,
    pub stage: StoryStage,
    pub attempt: u8,
    pub worktree: PathBuf,
    pub started_at: Timestamp,
    pub last_event_at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum StoryStage {
    Queued,
    WritingTests,
    TestsWritten { test_files: Vec<PathBuf> },
    Implementing,
    Verifying,
    ScopeAuditing { changed_files: Vec<PathBuf> },
    Committing,
    Done { commit_sha: String },
    FailedAwaitingRfc { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseReason {
    UserPause,
    BudgetExceeded,
    SpecChanged,
    RfcRequested,
}

pub const PROGRESS_SCHEMA_VERSION: u32 = 1;

/// Snapshot persisted to `<project>/.slave/progress.json` via `slave-persist::write_atomic`.
/// Every state transition produces a new `ProgressFile` written atomically.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProgressFile {
    pub schema_version: u32,
    pub run_id: String,
    pub state: State,
    /// blake3 hex digest of the canonical JSON spec at run start. Mismatched on reload =
    /// spec drift; orchestrator transitions to `Paused{SpecChanged}`.
    pub spec_hash: String,
    pub budget: Budget,
    pub updated_at: Timestamp,
}

impl ProgressFile {
    pub fn new(run_id: String, state: State, spec_hash: String, budget: Budget) -> Self {
        Self {
            schema_version: PROGRESS_SCHEMA_VERSION,
            run_id,
            state,
            spec_hash,
            budget,
            updated_at: jiff::Timestamp::now(),
        }
    }

    pub fn to_json_pretty(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    pub fn from_json(s: &str) -> serde_json::Result<Self> {
        serde_json::from_str(s)
    }

    pub fn touch(&mut self) {
        self.updated_at = jiff::Timestamp::now();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn state_kinds() {
        assert_eq!(State::Uninitialized.kind(), "uninitialized");
        assert_eq!(State::BacklogEmpty.kind(), "backlog_empty");
        let d = State::Done { pr_url: None, branch: "feat/x".into() };
        assert_eq!(d.kind(), "done");
        assert!(d.is_terminal());
        assert!(d.is_halted());
    }

    #[test]
    fn halted_states() {
        assert!(!State::Uninitialized.is_halted());
        assert!(!State::Planned { sprint_count: 1 }.is_halted());
        assert!(State::Paused {
            state_before: Box::new(State::Uninitialized),
            reason: PauseReason::UserPause
        }.is_halted());
        assert!(State::BlockedRfc { reason: "x".into(), context: serde_json::Value::Null }.is_halted());
        // PlanReview is "halted" in the sense that the orchestrator waits for human approval
        assert!(State::PlanReview {
            spec_path: PathBuf::from("/x/.slave/spec.md"),
            generated_at: jiff::Timestamp::now(),
        }.is_halted());
    }

    #[test]
    fn progress_round_trip_json() {
        let pf = ProgressFile::new(
            "run-1".into(),
            State::SprintPlanning { sprint_idx: 0 },
            "blake3:abc".into(),
            Budget::new(Decimal::from_str("25.00").unwrap()),
        );
        let json = pf.to_json_pretty().unwrap();
        let back = ProgressFile::from_json(&json).unwrap();
        assert_eq!(back.schema_version, PROGRESS_SCHEMA_VERSION);
        assert_eq!(back.run_id, "run-1");
        assert_eq!(back.state.kind(), "sprint_planning");
        assert_eq!(back.spec_hash, "blake3:abc");
    }

    #[test]
    fn nested_paused_serialises() {
        let p = State::Paused {
            state_before: Box::new(State::SprintPlanning { sprint_idx: 2 }),
            reason: PauseReason::BudgetExceeded,
        };
        let json = serde_json::to_string(&p).unwrap();
        let back: State = serde_json::from_str(&json).unwrap();
        assert_eq!(back.kind(), "paused");
        if let State::Paused { state_before, reason } = back {
            assert_eq!(state_before.kind(), "sprint_planning");
            assert!(matches!(reason, PauseReason::BudgetExceeded));
        } else {
            panic!("expected Paused");
        }
    }

    #[test]
    fn sprint_running_with_active_stories() {
        let s = State::SprintRunning {
            sprint_idx: 1,
            active: vec![ActiveStory {
                story_id: "S-3".into(),
                stage: StoryStage::Implementing,
                attempt: 2,
                worktree: PathBuf::from("/tmp/wt/01-S-3"),
                started_at: jiff::Timestamp::now(),
                last_event_at: jiff::Timestamp::now(),
            }],
            completed: vec!["S-1".into(), "S-2".into()],
        };
        let json = serde_json::to_string(&s).unwrap();
        let back: State = serde_json::from_str(&json).unwrap();
        assert_eq!(back.kind(), "sprint_running");
        if let State::SprintRunning { active, completed, .. } = back {
            assert_eq!(active.len(), 1);
            assert_eq!(active[0].story_id.as_str(), "S-3");
            assert_eq!(completed.len(), 2);
        }
    }
}
