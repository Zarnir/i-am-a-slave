//! `slave spec` — inspect / edit `.slave/spec.md` and validate `.slave/spec.lock.json`.
//!
//! Subcommands:
//!   edit        : open `$EDITOR` on `.slave/spec.md`
//!   validate    : parse `.slave/spec.lock.json` as a `Spec`; report line on error
//!   regenerate  : placeholder — auto-spec generation lands in a later milestone

use std::process::{Command, ExitCode};

use clap::Subcommand;
use slave_core::Spec;
use slave_persist::ProjectPaths;

use crate::error::CliError;

#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// Open the human-editable spec in `$EDITOR`.
    Edit,
    /// Parse `.slave/spec.lock.json`; succeed silently or print parse error.
    Validate,
    /// Regenerate spec from `--idea` (not yet implemented).
    Regenerate,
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
        Action::Edit => edit(&paths),
        Action::Validate => validate(&paths),
        Action::Regenerate => regenerate(),
    }
}

fn edit(paths: &ProjectPaths) -> Result<ExitCode, CliError> {
    let target = paths.spec_md();
    if !target.exists() {
        return Err(CliError::from(anyhow::anyhow!(
            "missing {} — run `slave init` first",
            target.display()
        )));
    }
    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| "vi".into());

    let status = Command::new(&editor)
        .arg(&target)
        .status()
        .map_err(|e| CliError::from(anyhow::anyhow!("spawn editor `{editor}`: {e}")))?;

    if !status.success() {
        return Err(CliError::from(anyhow::anyhow!(
            "editor `{editor}` exited with non-zero status: {status}"
        )));
    }
    Ok(ExitCode::SUCCESS)
}

fn validate(paths: &ProjectPaths) -> Result<ExitCode, CliError> {
    let lock = paths.spec_lock();
    if !lock.exists() {
        return Err(CliError::from(anyhow::anyhow!(
            "missing {} — run `slave init` first",
            lock.display()
        )));
    }
    let raw = std::fs::read_to_string(&lock)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", lock.display())))?;
    match serde_json::from_str::<Spec>(&raw) {
        Ok(spec) => {
            let use_color = std::env::var_os("NO_COLOR").is_none();
            let ok = if use_color { "\x1b[1;32mok\x1b[0m" } else { "ok" };
            println!(
                "{ok} {} parses · {} epics · {} stories · {} sprints",
                lock.display(),
                spec.epics.len(),
                spec.stories.len(),
                spec.sprints.len(),
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => Err(CliError::from(anyhow::anyhow!(
            "parse {} (line {}, col {}): {e}",
            lock.display(),
            e.line(),
            e.column()
        ))),
    }
}

fn regenerate() -> Result<ExitCode, CliError> {
    let use_color = std::env::var_os("NO_COLOR").is_none();
    let note = if use_color {
        "\x1b[1;33mnote\x1b[0m"
    } else {
        "note"
    };
    println!(
        "{note}: spec regeneration via @architect / @sprint-planner is not yet implemented."
    );
    println!("  for now, edit `.slave/spec.md` by hand (try `slave spec edit`).");
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_project() -> tempfile::TempDir {
        let td = tempfile::tempdir().unwrap();
        let slave = td.path().join(".slave");
        std::fs::create_dir_all(&slave).unwrap();
        std::fs::write(slave.join("spec.md"), "# placeholder\n").unwrap();
        std::fs::write(
            slave.join("spec.lock.json"),
            r#"{"project_name":"t","epics":[],"stories":[],"sprints":[]}"#,
        )
        .unwrap();
        td
    }

    #[tokio::test]
    async fn validate_succeeds_for_well_formed_lock() {
        let td = setup_project();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::Validate).await;
        std::env::set_current_dir(prev).unwrap();
        let code = res.unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
    }

    #[tokio::test]
    async fn validate_fails_with_line_on_garbage() {
        let td = tempfile::tempdir().unwrap();
        let slave = td.path().join(".slave");
        std::fs::create_dir_all(&slave).unwrap();
        std::fs::write(slave.join("spec.lock.json"), "{not json").unwrap();

        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::Validate).await;
        std::env::set_current_dir(prev).unwrap();
        let err = res.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("parse"), "got: {msg}");
        assert!(msg.contains("line"), "got: {msg}");
    }

    #[tokio::test]
    async fn regenerate_prints_note_and_succeeds() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join(".slave")).unwrap();
        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute(Action::Regenerate).await;
        std::env::set_current_dir(prev).unwrap();
        assert_eq!(res.unwrap(), ExitCode::SUCCESS);
    }
}
