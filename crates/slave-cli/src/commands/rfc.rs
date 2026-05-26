//! `slave rfc` — manage human-review blockers stored in `.slave/rfcs/`.
//!
//! Each RFC is a markdown file the orchestrator writes when it transitions to
//! `State::BlockedRfc`. The user reviews the file, takes action out-of-band,
//! then runs `slave rfc resolve <id>` to clear the blocker so the next
//! `slave run` can proceed.
//!
//! M16 minimal: on `resolve`, we rewrite `.slave/progress.json` to
//! `State::Planned { sprint_count: spec.sprints.len() }`. A future revision
//! will restore the captured `state_before` so resume is surgical rather than
//! restarting at the top of sprint planning.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use slave_core::{ProgressFile, Spec, State};
use slave_persist::{write_atomic, ProjectPaths};

use crate::error::CliError;

#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// List all open RFCs.
    List,
    /// Print one RFC's contents to stdout.
    Show { id: String },
    /// Delete an RFC and reset orchestrator state to `Planned`.
    Resolve { id: String },
}

pub async fn execute(action: Action) -> Result<ExitCode, CliError> {
    let cwd = std::env::current_dir()?;
    let paths = ProjectPaths::discover(&cwd).map_err(|_| {
        CliError::from(anyhow::anyhow!(
            "no `.slave/` directory found at or above {} (run `slave init` first)",
            cwd.display()
        ))
    })?;

    match action {
        Action::List => list(&paths),
        Action::Show { id } => show(&paths, &id),
        Action::Resolve { id } => resolve(&paths, &id),
    }
}

fn list(paths: &ProjectPaths) -> Result<ExitCode, CliError> {
    let dir = paths.rfcs_dir();
    if !dir.is_dir() {
        println!("no RFCs (directory {} does not exist)", dir.display());
        return Ok(ExitCode::SUCCESS);
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", dir.display())))?
        .filter_map(|r| r.ok())
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("md"))
        .collect();
    entries.sort();

    if entries.is_empty() {
        println!("no open RFCs in {}", dir.display());
        return Ok(ExitCode::SUCCESS);
    }

    let use_color = std::env::var_os("NO_COLOR").is_none();
    let dim = if use_color { "\x1b[2m" } else { "" };
    let reset = if use_color { "\x1b[0m" } else { "" };

    println!("open RFCs ({}):", entries.len());
    for p in entries {
        let id = p.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
        let first = first_nonblank_line(&p).unwrap_or_else(|| "(empty)".into());
        println!("  {id:24}  {dim}{first}{reset}");
    }
    Ok(ExitCode::SUCCESS)
}

fn show(paths: &ProjectPaths, id: &str) -> Result<ExitCode, CliError> {
    let p = locate_rfc(paths, id)?;
    let body = std::fs::read_to_string(&p)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", p.display())))?;
    print!("{body}");
    if !body.ends_with('\n') {
        println!();
    }
    Ok(ExitCode::SUCCESS)
}

fn resolve(paths: &ProjectPaths, id: &str) -> Result<ExitCode, CliError> {
    let p = locate_rfc(paths, id)?;

    // Delete the RFC file first so a subsequent crash doesn't leave us in a
    // half-resolved state where the file is gone but progress hasn't moved.
    // The orchestrator will refuse to leave `BlockedRfc` so re-running
    // `slave rfc resolve <id>` is safe (idempotent on the file side, no-op on
    // progress side).
    std::fs::remove_file(&p)
        .map_err(|e| CliError::from(anyhow::anyhow!("remove {}: {e}", p.display())))?;

    // Best-effort progress reset. If `progress.json` is missing (user resolved
    // an RFC for a project that never ran), just report success — the next
    // `slave run` will create one from scratch.
    let progress_path = paths.progress();
    if !progress_path.exists() {
        println!("removed {} (no progress.json to reset)", p.display());
        return Ok(ExitCode::SUCCESS);
    }

    let lock_path = paths.spec_lock();
    if !lock_path.exists() {
        return Err(CliError::from(anyhow::anyhow!(
            "missing {} — cannot determine sprint_count for reset",
            lock_path.display()
        )));
    }
    let raw_lock = std::fs::read_to_string(&lock_path)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", lock_path.display())))?;
    let spec: Spec = serde_json::from_str(&raw_lock)
        .map_err(|e| CliError::from(anyhow::anyhow!("parse {}: {e}", lock_path.display())))?;

    let raw_pf = std::fs::read_to_string(&progress_path)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", progress_path.display())))?;
    let mut pf = ProgressFile::from_json(&raw_pf)
        .map_err(|e| CliError::from(anyhow::anyhow!("parse {}: {e}", progress_path.display())))?;

    let was_blocked = matches!(pf.state, State::BlockedRfc { .. });
    pf.state = State::Planned { sprint_count: spec.sprints.len() as u32 };
    pf.touch();

    let bytes = pf
        .to_json_pretty()
        .map_err(|e| CliError::from(anyhow::anyhow!("serialise progress: {e}")))?
        .into_bytes();
    write_atomic(&progress_path, &bytes)
        .map_err(|e| CliError::from(anyhow::anyhow!("write {}: {e}", progress_path.display())))?;

    let use_color = std::env::var_os("NO_COLOR").is_none();
    let ok = if use_color { "\x1b[1;32mok\x1b[0m" } else { "ok" };
    if was_blocked {
        println!(
            "{ok} cleared `{id}` and reset state to Planned ({} sprints)",
            spec.sprints.len()
        );
    } else {
        println!(
            "{ok} removed `{id}` (state was {} — no reset needed)",
            pf.state.kind()
        );
    }
    println!("  re-run `slave run` to continue.");
    Ok(ExitCode::SUCCESS)
}

/// Resolve `id` to a path in `.slave/rfcs/`. Accepts either an exact match
/// (`<id>.md`) or a unique prefix of a filename stem.
fn locate_rfc(paths: &ProjectPaths, id: &str) -> Result<PathBuf, CliError> {
    let dir = paths.rfcs_dir();
    let exact = dir.join(format!("{id}.md"));
    if exact.exists() {
        return Ok(exact);
    }
    if !dir.is_dir() {
        return Err(CliError::from(anyhow::anyhow!(
            "no RFC `{id}` (directory {} does not exist)",
            dir.display()
        )));
    }
    let mut matches: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", dir.display())))?
        .filter_map(|r| r.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|s| s.to_str()) == Some("md")
                && p.file_stem()
                    .and_then(|s| s.to_str())
                    .map(|stem| stem.starts_with(id))
                    .unwrap_or(false)
        })
        .collect();
    matches.sort();
    match matches.len() {
        0 => Err(CliError::from(anyhow::anyhow!(
            "no RFC matching `{id}` in {}",
            dir.display()
        ))),
        1 => Ok(matches.remove(0)),
        n => Err(CliError::from(anyhow::anyhow!(
            "ambiguous id `{id}`: {n} matches — use the full filename stem"
        ))),
    }
}

fn first_nonblank_line(p: &Path) -> Option<String> {
    let body = std::fs::read_to_string(p).ok()?;
    body.lines()
        .map(|l| l.trim())
        .find(|l| !l.is_empty())
        .map(|l| l.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_with_rfcs(rfcs: &[(&str, &str)]) -> tempfile::TempDir {
        let td = tempfile::tempdir().unwrap();
        let slave = td.path().join(".slave");
        let rfc_dir = slave.join("rfcs");
        std::fs::create_dir_all(&rfc_dir).unwrap();
        for (name, body) in rfcs {
            std::fs::write(rfc_dir.join(format!("{name}.md")), body).unwrap();
        }
        td
    }

    #[tokio::test]
    async fn list_handles_empty_dir() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join(".slave/rfcs")).unwrap();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::List).await;
        std::env::set_current_dir(prev).unwrap();
        assert_eq!(res.unwrap(), ExitCode::SUCCESS);
    }

    #[tokio::test]
    async fn list_prints_existing_rfcs() {
        let td = setup_with_rfcs(&[
            ("RFC-001", "Need approval to nuke prod\n"),
            ("RFC-002", "\n\nReviewer wanted for migration\n"),
        ]);
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::List).await;
        std::env::set_current_dir(prev).unwrap();
        assert_eq!(res.unwrap(), ExitCode::SUCCESS);
    }

    #[tokio::test]
    async fn show_prints_full_body() {
        let td = setup_with_rfcs(&[("RFC-001", "hello rfc body")]);
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::Show { id: "RFC-001".into() }).await;
        std::env::set_current_dir(prev).unwrap();
        assert_eq!(res.unwrap(), ExitCode::SUCCESS);
    }

    #[tokio::test]
    async fn resolve_deletes_file_and_resets_state() {
        let td = setup_with_rfcs(&[("RFC-001", "blocker body\n")]);
        let slave = td.path().join(".slave");
        std::fs::write(
            slave.join("spec.lock.json"),
            r#"{"project_name":"t","epics":[],"stories":[],"sprints":[{"idx":0,"goal":"g","story_ids":[]}]}"#,
        )
        .unwrap();
        // Hand-rolled BlockedRfc progress file.
        let blocked_pf = r#"{
            "schema_version":1,
            "run_id":"r1",
            "spec_hash":"blake3:fake",
            "state":{"kind":"blocked_rfc","reason":"needs human","context":null},
            "budget":{"spent_usd":"0","cap_usd":"10"},
            "updated_at":"2026-01-01T00:00:00Z"
        }"#;
        std::fs::write(slave.join("progress.json"), blocked_pf).unwrap();

        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::Resolve { id: "RFC-001".into() }).await;
        std::env::set_current_dir(prev).unwrap();

        res.unwrap();
        assert!(!slave.join("rfcs/RFC-001.md").exists());

        let new_pf: ProgressFile =
            ProgressFile::from_json(&std::fs::read_to_string(slave.join("progress.json")).unwrap())
                .unwrap();
        match new_pf.state {
            State::Planned { sprint_count } => assert_eq!(sprint_count, 1),
            other => panic!("expected Planned, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn show_errors_on_unknown_id() {
        let td = setup_with_rfcs(&[("RFC-001", "x")]);
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::Show { id: "RFC-999".into() }).await;
        std::env::set_current_dir(prev).unwrap();
        let err = res.unwrap_err();
        assert!(err.to_string().contains("no RFC matching"));
    }
}
