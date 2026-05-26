//! `slave clean` — remove per-project transient state.
//!
//! Modes (combinable):
//!   --worktrees  : delete `.slave/worktrees/` and `git worktree prune`
//!   --logs       : delete `.slave/logs/`
//!   --all        : delete `.slave/` outright (requires `--yes` to skip prompt)
//!
//! At least one flag must be supplied; bare `slave clean` returns a usage error.

use std::process::{Command, ExitCode};

use slave_persist::ProjectPaths;

use crate::error::CliError;

#[derive(Debug, Clone)]
pub struct Args {
    pub worktrees: bool,
    pub logs: bool,
    pub all: bool,
    pub yes: bool,
}

pub async fn execute(args: Args) -> Result<ExitCode, CliError> {
    if !args.worktrees && !args.logs && !args.all {
        return Err(CliError::from(anyhow::anyhow!(
            "no clean target selected — pass one of --worktrees, --logs, or --all"
        )));
    }

    let cwd = std::env::current_dir()?;
    let paths = ProjectPaths::discover(&cwd).map_err(|_| {
        CliError::from(anyhow::anyhow!(
            "no `.slave/` directory found at or above {} (run `slave init` first)",
            cwd.display()
        ))
    })?;

    if args.all {
        if !args.yes && !confirm_destructive(&paths)? {
            println!("aborted.");
            return Ok(ExitCode::SUCCESS);
        }
        let slave_dir = paths.slave_dir();
        if slave_dir.exists() {
            std::fs::remove_dir_all(&slave_dir).map_err(|e| {
                CliError::from(anyhow::anyhow!("remove {}: {e}", slave_dir.display()))
            })?;
            println!("removed {}", slave_dir.display());
        } else {
            println!("nothing to remove at {}", slave_dir.display());
        }
        // --all subsumes --worktrees and --logs; no further work.
        return Ok(ExitCode::SUCCESS);
    }

    if args.worktrees {
        let wt = paths.worktrees_dir();
        if wt.exists() {
            std::fs::remove_dir_all(&wt)
                .map_err(|e| CliError::from(anyhow::anyhow!("remove {}: {e}", wt.display())))?;
            println!("removed {}", wt.display());
        } else {
            println!("nothing to remove at {}", wt.display());
        }
        // Best-effort `git worktree prune` — we never fail the command if git
        // isn't on PATH or the project isn't a git repo (e.g. early scaffold).
        match Command::new("git")
            .arg("-C")
            .arg(&paths.root)
            .args(["worktree", "prune"])
            .output()
        {
            Ok(out) if out.status.success() => {
                println!("ran `git worktree prune` in {}", paths.root.display());
            }
            Ok(out) => {
                eprintln!(
                    "warn: `git worktree prune` exited with status {}: {}",
                    out.status,
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(e) => {
                eprintln!("warn: could not run `git worktree prune`: {e}");
            }
        }
    }

    if args.logs {
        let lg = paths.logs_dir();
        if lg.exists() {
            std::fs::remove_dir_all(&lg)
                .map_err(|e| CliError::from(anyhow::anyhow!("remove {}: {e}", lg.display())))?;
            println!("removed {}", lg.display());
        } else {
            println!("nothing to remove at {}", lg.display());
        }
    }

    Ok(ExitCode::SUCCESS)
}

/// Interactive yes/no on stdin. Returns `Ok(false)` on any non-"yes" response
/// (including EOF / non-tty). Pass `--yes` to bypass entirely.
fn confirm_destructive(paths: &ProjectPaths) -> Result<bool, CliError> {
    use std::io::{self, BufRead, Write};
    let use_color = std::env::var_os("NO_COLOR").is_none();
    let warn = if use_color { "\x1b[1;31mWARNING\x1b[0m" } else { "WARNING" };
    println!(
        "{warn}: this will remove the entire {} directory.",
        paths.slave_dir().display()
    );
    print!("type 'yes' to continue: ");
    io::stdout().flush().ok();

    let stdin = io::stdin();
    let mut line = String::new();
    if stdin.lock().read_line(&mut line).is_err() {
        return Ok(false);
    }
    Ok(line.trim().eq_ignore_ascii_case("yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn errors_when_no_flags() {
        let args = Args { worktrees: false, logs: false, all: false, yes: false };
        let err = execute(args).await.unwrap_err();
        assert!(err.to_string().contains("no clean target"));
    }

    #[tokio::test]
    async fn clean_logs_removes_logs_dir() {
        let td = tempfile::tempdir().unwrap();
        let slave = td.path().join(".slave");
        let logs = slave.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("run.log"), b"x").unwrap();

        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let args = Args { worktrees: false, logs: true, all: false, yes: false };
        let res = execute(args).await;
        std::env::set_current_dir(prev).unwrap();

        res.unwrap();
        assert!(!logs.exists());
        assert!(slave.exists(), ".slave/ itself must survive --logs");
    }

    #[tokio::test]
    async fn clean_all_with_yes_removes_slave_dir() {
        let td = tempfile::tempdir().unwrap();
        let slave = td.path().join(".slave");
        std::fs::create_dir_all(slave.join("logs")).unwrap();
        std::fs::write(slave.join("progress.json"), b"{}").unwrap();

        let prev = std::env::current_dir().unwrap();
        std::env::set_current_dir(td.path()).unwrap();
        let args = Args { worktrees: false, logs: false, all: true, yes: true };
        let res = execute(args).await;
        std::env::set_current_dir(prev).unwrap();

        res.unwrap();
        assert!(!slave.exists(), ".slave/ should be gone after --all --yes");
    }
}
