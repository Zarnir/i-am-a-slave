//! `git worktree` lifecycle: add, remove, prune, list.
//!
//! All operations shell out to `git -C <repo.path> worktree …`.

use std::path::{Path, PathBuf};

use crate::error::VcsError;
use crate::git_cmd::{run_git, run_git_raw};
use crate::repo::Repo;

/// One entry from `git worktree list --porcelain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeEntry {
    /// Absolute path to the worktree root.
    pub path: PathBuf,
    /// Short branch name (e.g. `main`); empty string for detached HEAD.
    pub branch: String,
    /// HEAD SHA (40-char hex); empty for bare worktrees.
    pub head: String,
}

/// Add a new worktree at `dest`, checking out (or creating) `branch`.
///
/// * If `branch` already exists, checks it out into the new worktree.
/// * Otherwise creates the branch off `HEAD` (`git worktree add -b <branch> <dest>`).
///
/// Creates the parent directory of `dest` if it doesn't exist.
pub async fn add(repo: &Repo, branch: &str, dest: &Path) -> Result<(), VcsError> {
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent).map_err(VcsError::Io)?;
        }
    }

    let dest_s = dest
        .to_str()
        .ok_or_else(|| VcsError::WorktreeCreateFailed(format!("non-utf8 path: {dest:?}")))?;

    let branch_exists = std::process::Command::new("git")
        .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{branch}")])
        .current_dir(&repo.path)
        .output()
        .map_err(VcsError::Io)?
        .status
        .success();

    let args: Vec<&str> = if branch_exists {
        vec!["worktree", "add", dest_s, branch]
    } else {
        vec!["worktree", "add", "-b", branch, dest_s]
    };

    run_git(&repo.path, &args).await.map_err(|e| match e {
        VcsError::GitCommandFailed { stderr, .. } => VcsError::WorktreeCreateFailed(stderr),
        other => other,
    })?;
    Ok(())
}

/// `git worktree remove --force <dest>`.
pub async fn remove(repo: &Repo, dest: &Path) -> Result<(), VcsError> {
    let dest_s = dest
        .to_str()
        .ok_or_else(|| VcsError::WorktreeCreateFailed(format!("non-utf8 path: {dest:?}")))?;
    run_git(&repo.path, &["worktree", "remove", "--force", dest_s]).await?;
    Ok(())
}

/// `git worktree prune` — drops stale linked worktree metadata.
pub async fn prune(repo: &Repo) -> Result<(), VcsError> {
    run_git(&repo.path, &["worktree", "prune"]).await?;
    Ok(())
}

/// `git worktree list --porcelain` parsed into [`WorktreeEntry`] records.
///
/// Porcelain format is a series of stanzas separated by blank lines, each starting
/// with `worktree <abs path>` and containing zero or more `HEAD <sha>` /
/// `branch refs/heads/<name>` lines.
pub async fn list(repo: &Repo) -> Result<Vec<WorktreeEntry>, VcsError> {
    let out = run_git_raw(&repo.path, &["worktree", "list", "--porcelain"]).await?;
    if !out.status.success() {
        return Err(VcsError::GitCommandFailed {
            cmd: "git worktree list --porcelain".to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            exit_code: out.status.code().unwrap_or(-1),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(parse_porcelain(&stdout))
}

fn parse_porcelain(s: &str) -> Vec<WorktreeEntry> {
    let mut entries = Vec::new();
    let mut cur_path: Option<PathBuf> = None;
    let mut cur_head = String::new();
    let mut cur_branch = String::new();

    for raw_line in s.lines() {
        let line = raw_line.trim_end();
        if line.is_empty() {
            if let Some(path) = cur_path.take() {
                entries.push(WorktreeEntry {
                    path,
                    branch: std::mem::take(&mut cur_branch),
                    head: std::mem::take(&mut cur_head),
                });
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("worktree ") {
            // New stanza — flush any partial prior stanza.
            if let Some(path) = cur_path.take() {
                entries.push(WorktreeEntry {
                    path,
                    branch: std::mem::take(&mut cur_branch),
                    head: std::mem::take(&mut cur_head),
                });
            }
            cur_path = Some(PathBuf::from(rest));
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            cur_head = rest.to_string();
        } else if let Some(rest) = line.strip_prefix("branch ") {
            cur_branch = rest.strip_prefix("refs/heads/").unwrap_or(rest).to_string();
        }
        // ignore "bare", "detached", "locked", etc.
    }
    if let Some(path) = cur_path.take() {
        entries.push(WorktreeEntry {
            path,
            branch: cur_branch,
            head: cur_head,
        });
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_porcelain_basic() {
        let s = "worktree /tmp/repo\nHEAD abc123\nbranch refs/heads/main\n\nworktree /tmp/feat\nHEAD def456\nbranch refs/heads/feat\n\n";
        let v = parse_porcelain(s);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].path, PathBuf::from("/tmp/repo"));
        assert_eq!(v[0].branch, "main");
        assert_eq!(v[0].head, "abc123");
        assert_eq!(v[1].path, PathBuf::from("/tmp/feat"));
        assert_eq!(v[1].branch, "feat");
    }

    #[test]
    fn parse_porcelain_detached() {
        let s = "worktree /tmp/repo\nHEAD abc123\ndetached\n";
        let v = parse_porcelain(s);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].branch, "");
        assert_eq!(v[0].head, "abc123");
    }
}
