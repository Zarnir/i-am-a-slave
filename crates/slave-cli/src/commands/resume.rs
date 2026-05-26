//! `slave resume` — thin alias for `slave run`.
//!
//! Future revisions (M16) may add `--from <state>` to allow targeted recovery;
//! for M7 minimal we just dispatch to the same execution path so resume Just Works
//! when `progress.json` already exists.

use std::process::ExitCode;

use crate::commands::run;
use crate::error::CliError;

pub async fn execute(args: run::Args) -> Result<ExitCode, CliError> {
    tracing::info!("resume invoked — delegating to `slave run`");
    run::execute(args).await
}
