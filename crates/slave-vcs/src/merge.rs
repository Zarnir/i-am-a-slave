//! Orchestrator-wide serialized merge.
//!
//! Only one merge runs at a time across the whole orchestrator — every call to
//! [`SerializedMerger::merge`] acquires the shared [`tokio::sync::Mutex`]. On
//! conflict we `git merge --abort` and surface [`VcsError::MergeConflict`] with
//! the list of unmerged paths; we *never* auto-resolve.

use std::path::PathBuf;

use tokio::sync::Mutex;

use crate::error::VcsError;
use crate::git_cmd::{run_git, run_git_raw};
use crate::repo::Repo;

/// Outcome of a successful [`SerializedMerger::merge`].
#[derive(Debug, Clone)]
pub struct MergeOutcome {
    /// HEAD SHA after the merge (the new merge commit, or the unchanged head if
    /// `--no-ff` was a fast-forward edge case).
    pub commit_sha: String,
    /// `true` when a merge actually happened (always true today — kept for forward-
    /// compatibility with a future "nothing to merge" short-circuit).
    pub merged: bool,
}

/// Single-flight gate around `git merge`.
#[derive(Debug, Default)]
pub struct SerializedMerger {
    lock: Mutex<()>,
}

impl SerializedMerger {
    /// New merger with an unlocked mutex.
    pub fn new() -> Self {
        Self { lock: Mutex::new(()) }
    }

    /// Merge `source_branch` into `into` inside `repo.path`.
    ///
    /// Steps (under the global lock):
    /// 1. `git checkout <into>`
    /// 2. `git pull --rebase` (best-effort — ignored if there's no remote)
    /// 3. `git merge --no-ff <source_branch>`
    /// 4. On conflict: `git merge --abort` and return [`VcsError::MergeConflict`]
    ///    populated from `git diff --name-only --diff-filter=U`.
    /// 5. On success: capture the new `HEAD` SHA into [`MergeOutcome`].
    pub async fn merge(
        &self,
        repo: &Repo,
        source_branch: &str,
        into: &str,
    ) -> Result<MergeOutcome, VcsError> {
        let _guard = self.lock.lock().await;

        // 1. Check out the integration branch.
        run_git(&repo.path, &["checkout", into]).await?;

        // 2. Best-effort pull --rebase. Swallow failures (no remote, offline, etc).
        let _ = run_git_raw(&repo.path, &["pull", "--rebase"]).await;

        // 3. Attempt the merge.
        let merge_out =
            run_git_raw(&repo.path, &["merge", "--no-ff", "--no-edit", source_branch]).await?;

        if !merge_out.status.success() {
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&merge_out.stdout),
                String::from_utf8_lossy(&merge_out.stderr),
            );
            if combined.contains("CONFLICT") {
                // Collect unmerged paths *before* aborting (afterwards the index is clean).
                let files = match run_git(
                    &repo.path,
                    &["diff", "--name-only", "--diff-filter=U"],
                )
                .await
                {
                    Ok((out, _)) => out
                        .lines()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                        .collect::<Vec<_>>(),
                    Err(_) => Vec::new(),
                };
                // 4. Abort to leave the worktree clean. Don't shadow the conflict error
                //    if abort itself fails (unlikely but possible — surface MergeConflict).
                let _ = run_git_raw(&repo.path, &["merge", "--abort"]).await;
                return Err(VcsError::MergeConflict { files });
            }
            // Non-conflict failure — surface as GitCommandFailed.
            return Err(VcsError::GitCommandFailed {
                cmd: format!("git merge --no-ff --no-edit {source_branch}"),
                stderr: String::from_utf8_lossy(&merge_out.stderr).into_owned(),
                exit_code: merge_out.status.code().unwrap_or(-1),
            });
        }

        // 5. Capture the new HEAD.
        let (sha_out, _) = run_git(&repo.path, &["rev-parse", "HEAD"]).await?;
        Ok(MergeOutcome {
            commit_sha: sha_out.trim().to_string(),
            merged: true,
        })
    }
}
