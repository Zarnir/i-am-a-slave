//! `slave status` — print a snapshot of `.slave/progress.json`.

use std::process::ExitCode;

use slave_core::{ProgressFile, State};
use slave_persist::ProjectPaths;

use crate::error::CliError;

pub async fn execute() -> Result<ExitCode, CliError> {
    let cwd = std::env::current_dir()?;
    let paths = match ProjectPaths::discover(&cwd) {
        Ok(p) => p,
        Err(_) => {
            eprintln!(
                "no `.slave/` directory found at or above {} (run `slave init` first)",
                cwd.display()
            );
            return Ok(ExitCode::from(1));
        }
    };

    let progress = paths.progress();
    if !progress.exists() {
        eprintln!(
            "no progress yet: {} not found (run `slave run`)",
            progress.display()
        );
        return Ok(ExitCode::from(1));
    }

    let raw = std::fs::read_to_string(&progress)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", progress.display())))?;
    let pf = ProgressFile::from_json(&raw)
        .map_err(|e| CliError::from(anyhow::anyhow!("parse {}: {e}", progress.display())))?;

    print_snapshot(&pf);
    Ok(ExitCode::SUCCESS)
}

fn print_snapshot(pf: &ProgressFile) {
    let use_color = std::env::var_os("NO_COLOR").is_none();
    let bold = if use_color { "\x1b[1m" } else { "" };
    let dim = if use_color { "\x1b[2m" } else { "" };
    let cyan = if use_color { "\x1b[36m" } else { "" };
    let yellow = if use_color { "\x1b[33m" } else { "" };
    let reset = if use_color { "\x1b[0m" } else { "" };

    println!("{bold}slave status{reset}");
    println!("  run_id     : {cyan}{}{reset}", pf.run_id);
    println!("  state      : {cyan}{}{reset}", pf.state.kind());

    match &pf.state {
        State::SprintPlanning { sprint_idx }
        | State::SprintRetro { sprint_idx }
        | State::ReleaseNotes { sprint_idx } => {
            println!("  sprint     : {yellow}{}{reset}", sprint_idx + 1);
        }
        State::SprintRunning { sprint_idx, active, completed } => {
            println!("  sprint     : {yellow}{}{reset}", sprint_idx + 1);
            println!("  active     : {}", active.len());
            println!("  completed  : {}", completed.len());
        }
        State::NextSprint { from, to } => {
            println!("  sprint     : {dim}{}{reset} -> {yellow}{}{reset}", from + 1, to + 1);
        }
        State::Done { pr_url, branch } => {
            println!("  branch     : {cyan}{}{reset}", branch);
            if let Some(u) = pr_url {
                println!("  pr_url     : {cyan}{}{reset}", u);
            }
        }
        State::BlockedRfc { reason, .. } => {
            println!("  blocked    : {yellow}{reason}{reset}");
        }
        State::Paused { state_before, reason } => {
            println!("  paused     : {yellow}{:?}{reset}", reason);
            println!("  was        : {dim}{}{reset}", state_before.kind());
        }
        State::Errored { error, retriable, .. } => {
            println!("  errored    : {yellow}{}{reset} (retriable={})", error, retriable);
        }
        _ => {}
    }

    println!(
        "  budget     : {yellow}${}{reset} / {dim}${}{reset} ({:.0}% spent)",
        pf.budget.spent_usd,
        pf.budget.cap_usd,
        pf.budget.fraction_spent() * 100.0,
    );
    println!("  spec_hash  : {dim}{}{reset}", pf.spec_hash);
    println!("  updated_at : {dim}{}{reset}", pf.updated_at);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn print_snapshot_does_not_panic_for_each_state() {
        let states = vec![
            State::Uninitialized,
            State::Planned { sprint_count: 3 },
            State::SprintRunning {
                sprint_idx: 1,
                active: vec![],
                completed: vec!["S-001".into()],
            },
            State::Done { pr_url: Some("https://example.com/pr/1".into()), branch: "feat/x".into() },
            State::BlockedRfc { reason: "needs human".into(), context: serde_json::Value::Null },
        ];
        for s in states {
            let pf = ProgressFile::new(
                "run-x".into(),
                s,
                "blake3:abc".into(),
                slave_core::Budget::new(Decimal::from_str("10").unwrap()),
            );
            print_snapshot(&pf);
        }
    }
}
