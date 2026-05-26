//! Sprint loop, parallel story scheduler, RFC escalation, and `slave serve` handler.
//!
//! M6 ships the per-story execution future (`story_worker::run_story`), error wiring,
//! and RFC escalation. The top-level `Orchestrator` builder + sprint loop driver land
//! in a follow-on; for now, downstream callers can drive stories themselves via
//! `story_worker::run_story`.
//!
//! Parallel scheduling (M9) and `slave serve` (M11) are placeholder modules awaiting
//! their respective milestones.

pub mod error;
pub mod loop_;
pub mod orchestrator;
pub mod rfc;
pub mod scheduler;
pub mod server;
pub mod story_worker;

pub use error::OrchError;
pub use orchestrator::{Orchestrator, OrchestratorConfig};
pub use server::{serve, ServeOutcome};
pub use story_worker::{run_story, StoryResult, StoryRunCtx};
