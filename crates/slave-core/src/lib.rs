//! Pure domain types, state machine, and DAG for the `slave` autonomous SCRUM orchestrator.
//!
//! This crate contains zero IO and zero async — it is the load-bearing logical core that
//! every other crate builds on. All persistence happens in `slave-persist`; all subprocess
//! work happens in `slave-runner`; all git work happens in `slave-vcs`.

pub mod error;
pub mod model;
pub mod state;
pub mod dag;
pub mod budget;

pub use error::{CoreError, Result};
pub use model::{Epic, Sprint, Story, StoryId, EpicId, Spec, Timestamp};
pub use state::{State, StoryStage, ActiveStory, PauseReason, ProgressFile};
pub use dag::StoryDag;
pub use budget::{Budget, BudgetTracker};
