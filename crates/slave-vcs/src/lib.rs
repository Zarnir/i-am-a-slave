//! Git repository operations for the `slave` autonomous SCRUM orchestrator.
//!
//! Read paths use `gix` (`Repo::current_head`); write paths shell out to `git` via
//! `tokio::process::Command` because `gix` write support is still maturing.
//!
//! Public surface:
//! - [`Repo`] — open / discover a git repo, branch helpers
//! - [`worktree`] — `git worktree add/remove/prune/list`
//! - [`changed_files`] / [`staged_files`] — used by scope audit
//! - [`SerializedMerger`] — orchestrator-wide serialized merge with conflict surfacing

pub mod error;
pub mod repo;
pub mod worktree;
pub mod diff;
pub mod merge;

pub(crate) mod git_cmd;

pub use error::VcsError;
pub use repo::Repo;
pub use diff::{changed_files, staged_files};
pub use merge::{SerializedMerger, MergeOutcome};
pub use worktree::WorktreeEntry;
