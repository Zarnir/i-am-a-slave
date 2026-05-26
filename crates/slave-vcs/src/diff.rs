//! Change-set detection for the orchestrator's scope-audit step.
//!
//! `changed_files` reports both *modified* and *untracked* paths so the auditor can
//! catch agents writing outside the story's declared file scope even when the file
//! was never `git add`ed.

use std::path::{Path, PathBuf};

use crate::error::VcsError;
use crate::git_cmd::run_git;

/// All paths that differ from `HEAD` in the working tree, including untracked files.
///
/// Combines `git diff --name-only HEAD` (modified/deleted tracked files) and
/// `git ls-files --others --exclude-standard` (untracked but not gitignored).
/// Result is deduped and sorted (lexicographic).
pub async fn changed_files(worktree: &Path) -> Result<Vec<PathBuf>, VcsError> {
    let (modified_out, _) = run_git(worktree, &["diff", "--name-only", "HEAD"]).await?;
    let (untracked_out, _) =
        run_git(worktree, &["ls-files", "--others", "--exclude-standard"]).await?;

    let mut all: Vec<PathBuf> = modified_out
        .lines()
        .chain(untracked_out.lines())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    all.sort();
    all.dedup();
    Ok(all)
}

/// `git diff --staged --name-only`.
pub async fn staged_files(worktree: &Path) -> Result<Vec<PathBuf>, VcsError> {
    let (out, _) = run_git(worktree, &["diff", "--staged", "--name-only"]).await?;
    let mut all: Vec<PathBuf> = out
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .collect();
    all.sort();
    all.dedup();
    Ok(all)
}
