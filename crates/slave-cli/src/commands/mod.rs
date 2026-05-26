//! Subcommand implementations.
//!
//! M7 minimal: `init`, `run`, `resume`, `status`, `doctor`.
//! M11b + M16:  `serve`, `rfc`, `history`, `projects`, `agents`, `spec`,
//!              `pause`, `clean`.

pub mod doctor;
pub mod init;
pub mod resume;
pub mod run;
pub mod status;

pub mod agents;
pub mod clean;
pub mod history;
pub mod pause;
pub mod projects;
pub mod rfc;
pub mod serve;
pub mod spec;
