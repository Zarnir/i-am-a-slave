//! `slave` — autonomous AGILE/SCRUM orchestrator.
//!
//! Commands wired:
//! - `init`    — write a starter spec + scaffold `.slave/`
//! - `run`     — drive the orchestrator to completion
//! - `resume`  — alias for `run`
//! - `status`  — print a snapshot of `.slave/progress.json`
//! - `doctor`  — health check for runtimes, agents, and git
//! - `serve`   — run as a JSON-RPC server over stdio (host slash-commands)
//! - `rfc`     — manage human-review blockers
//! - `history` — list past runs across all projects
//! - `projects`— cross-project registry CRUD
//! - `agents`  — inspect / customise agent prompts
//! - `spec`    — edit / validate `.slave/spec.{md,lock.json}`
//! - `pause`   — signal a running orchestrator to halt cleanly
//! - `clean`   — remove per-project transient state
//!
//! TUI lands in M10.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

mod commands;
mod config;
mod error;
mod log_mode;
mod signal;

use commands::{doctor, init as init_cmd, resume, run, status};
use commands::{
    agents as agents_cmd, clean, history, pause, projects, rfc as rfc_cmd, serve,
    spec as spec_cmd,
};
use error::CliError;

/// Top-level CLI surface.
#[derive(Debug, Parser)]
#[command(name = "slave", version, about = "Autonomous AGILE/SCRUM orchestrator", long_about = None)]
struct Cli {
    /// Log level (env override: `RUST_LOG`).
    #[arg(long, global = true, default_value = "info")]
    log_level: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Initialise a `.slave/` scaffold (stub spec + dirs) in the current or chosen directory.
    Init {
        /// Initialise in the current directory (default).
        #[arg(long, conflicts_with = "new")]
        here: bool,

        /// Create a new project directory and initialise inside it.
        #[arg(long = "new", value_name = "DIR")]
        new: Option<PathBuf>,

        /// One-line description of the project (recorded in the stub spec).
        #[arg(long)]
        idea: Option<String>,
    },

    /// Drive the orchestrator from its current state to a halted state.
    Run {
        /// Hard USD cap for the run.
        #[arg(long, value_name = "USD")]
        max_cost: Option<String>,

        /// Maximum parallel stories (currently honoured up to scheduler limit; M9).
        #[arg(long, default_value_t = 1)]
        parallel: u32,

        /// Runtime adapter. Overrides config / env / autodetect.
        #[arg(long, value_parser = ["claude", "opencode", "sdk", "mock"])]
        runtime: Option<String>,
    },

    /// Resume an in-flight run. Alias for `run`.
    Resume {
        #[arg(long, value_name = "USD")]
        max_cost: Option<String>,

        #[arg(long, default_value_t = 1)]
        parallel: u32,

        #[arg(long, value_parser = ["claude", "opencode", "sdk", "mock"])]
        runtime: Option<String>,
    },

    /// Print a snapshot of `.slave/progress.json`.
    Status,

    /// Health-check the local environment.
    Doctor,

    /// Run slave in JSON-RPC server mode (used by `/slave` slash commands).
    Serve {
        #[arg(long, default_value = "stdio-jsonrpc")]
        protocol: String,
        #[arg(long, value_name = "USD")]
        max_cost: Option<String>,
        #[arg(long, value_parser = ["claude", "opencode", "sdk", "mock", "host-rpc"])]
        runtime: Option<String>,
    },

    /// Manage human-review blockers.
    Rfc {
        #[command(subcommand)]
        action: commands::rfc::Action,
    },

    /// Show past runs across all projects.
    History {
        #[arg(long)]
        project: Option<PathBuf>,
    },

    /// Manage the cross-project registry.
    Projects {
        #[command(subcommand)]
        action: commands::projects::Action,
    },

    /// Inspect / customise agent prompts.
    Agents {
        #[command(subcommand)]
        action: commands::agents::Action,
    },

    /// Manage `.slave/spec.md` and `.slave/spec.lock.json`.
    Spec {
        #[command(subcommand)]
        action: commands::spec::Action,
    },

    /// Signal a running orchestrator to halt cleanly.
    Pause,

    /// Clean per-project transient state.
    Clean {
        #[arg(long)]
        worktrees: bool,
        #[arg(long)]
        logs: bool,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        yes: bool,
    },
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            // clap already prints help / usage; mirror its exit code conventions.
            e.exit();
        }
    };

    // Telemetry: an `AlreadyInstalled` outcome is fine (e.g. tests / reloads).
    if let Err(e) = slave_telemetry::init(&cli.log_level) {
        eprintln!("warning: telemetry init: {e}");
    }

    signal::install();

    match run_command(cli.command) {
        Ok(code) => code,
        Err(e) => {
            print_error(&e);
            ExitCode::from(1)
        }
    }
}

fn run_command(cmd: Commands) -> Result<ExitCode, CliError> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| CliError::from(anyhow::anyhow!("tokio runtime: {e}")))?;

    rt.block_on(async move {
        signal::arm_within_runtime();
        match cmd {
            Commands::Init { here, new, idea } => {
                init_cmd::execute(init_cmd::Args { here, new, idea }).await
            }
            Commands::Run { max_cost, parallel, runtime } => {
                run::execute(run::Args { max_cost, parallel, runtime }).await
            }
            Commands::Resume { max_cost, parallel, runtime } => {
                resume::execute(run::Args { max_cost, parallel, runtime }).await
            }
            Commands::Status => status::execute().await,
            Commands::Doctor => doctor::execute().await,
            Commands::Serve { protocol, max_cost, runtime } => {
                serve::execute(serve::Args { protocol, max_cost, runtime }).await
            }
            Commands::Rfc { action } => rfc_cmd::execute(action).await,
            Commands::History { project } => history::execute(project).await,
            Commands::Projects { action } => projects::execute(action).await,
            Commands::Agents { action } => agents_cmd::execute(action).await,
            Commands::Spec { action } => spec_cmd::execute(action).await,
            Commands::Pause => pause::execute().await,
            Commands::Clean { worktrees, logs, all, yes } => {
                clean::execute(clean::Args { worktrees, logs, all, yes }).await
            }
        }
    })
}

fn print_error(err: &CliError) {
    let use_color = std::env::var_os("NO_COLOR").is_none();
    let top = err.to_string();
    if use_color {
        eprintln!("\x1b[1;31merror:\x1b[0m {top}");
    } else {
        eprintln!("error: {top}");
    }
    // Walk anyhow's cause chain (skip the head since we already printed it).
    // We deduplicate consecutive identical strings; nested anyhow contexts
    // sometimes repeat the same Display rendering through wrapped layers.
    let mut prev = top;
    for cause in err.0.chain().skip(1) {
        let msg = cause.to_string();
        if msg == prev || prev.ends_with(&msg) {
            prev = msg;
            continue;
        }
        eprintln!("  caused by: {msg}");
        prev = msg;
    }
}
