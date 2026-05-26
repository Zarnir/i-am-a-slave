//! Open / discover a git repository and a handful of read helpers.
//!
//! Writes (branch creation) shell out to `git`; reads use `gix` where convenient
//! but fall back to `git rev-parse` / `git symbolic-ref` so we don't have to keep
//! up with `gix`'s evolving API surface.

use std::path::{Path, PathBuf};

use crate::error::VcsError;
use crate::git_cmd::run_git;

/// A handle to a git repository rooted at [`Repo::path`].
///
/// The struct is intentionally tiny — most operations re-enter via `git -C <path>`
/// so multiple worktrees of the same repo can coexist without state.
#[derive(Debug, Clone)]
pub struct Repo {
    /// The working-tree root (the directory containing `.git`).
    pub path: PathBuf,
}

impl Repo {
    /// Open a repo, validating that `path/.git` exists (file *or* directory —
    /// linked worktrees use a file, the main worktree uses a directory).
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, VcsError> {
        let path = path.into();
        let dot_git = path.join(".git");
        if !dot_git.exists() {
            return Err(VcsError::NotARepo(path));
        }
        Ok(Self { path })
    }

    /// Walk up from `start` looking for a `.git` entry. Returns the first ancestor
    /// (inclusive of `start`) that contains one.
    pub fn discover(start: &Path) -> Result<Self, VcsError> {
        let start = if start.is_relative() {
            std::env::current_dir().map_err(VcsError::Io)?.join(start)
        } else {
            start.to_path_buf()
        };
        let mut cur: Option<&Path> = Some(start.as_path());
        while let Some(p) = cur {
            if p.join(".git").exists() {
                return Ok(Self { path: p.to_path_buf() });
            }
            cur = p.parent();
        }
        Err(VcsError::NotARepo(start))
    }

    /// Returns the *default* branch — preferring `origin/HEAD`'s symbolic ref, then
    /// `main`, then `master`. Errors only if none of those resolve.
    pub fn default_branch(&self) -> Result<String, VcsError> {
        // Try the remote's HEAD pointer first.
        let out = std::process::Command::new("git")
            .args(["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
            .current_dir(&self.path)
            .output()
            .map_err(VcsError::Io)?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            // "origin/main" → "main"
            if let Some((_, name)) = s.split_once('/') {
                return Ok(name.to_string());
            }
            if !s.is_empty() {
                return Ok(s);
            }
        }
        // Fall back to first local branch that exists among (main, master).
        for cand in ["main", "master"] {
            let out = std::process::Command::new("git")
                .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{cand}")])
                .current_dir(&self.path)
                .output()
                .map_err(VcsError::Io)?;
            if out.status.success() {
                return Ok(cand.to_string());
            }
        }
        Err(VcsError::GitCommandFailed {
            cmd: "default-branch detection".to_string(),
            stderr: "no origin/HEAD, no local main, no local master".to_string(),
            exit_code: -1,
        })
    }

    /// Returns the current `HEAD` SHA (40-char hex).
    pub fn current_head(&self) -> Result<String, VcsError> {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&self.path)
            .output()
            .map_err(VcsError::Io)?;
        if !out.status.success() {
            return Err(VcsError::GitCommandFailed {
                cmd: "git rev-parse HEAD".to_string(),
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
                exit_code: out.status.code().unwrap_or(-1),
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// Idempotent `git checkout -b <name>`. If the branch already exists, just
    /// checks it out.
    pub async fn create_feature_branch(&self, name: &str) -> Result<(), VcsError> {
        // Does the branch already exist?
        let exists = std::process::Command::new("git")
            .args(["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")])
            .current_dir(&self.path)
            .output()
            .map_err(VcsError::Io)?
            .status
            .success();
        if exists {
            run_git(&self.path, &["checkout", name]).await?;
        } else {
            run_git(&self.path, &["checkout", "-b", name]).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn init_repo() -> TempDir {
        let td = TempDir::new().unwrap();
        let p = td.path();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["commit", "--allow-empty", "-q", "-m", "init"],
        ] {
            let st = Command::new("git").args(&args).current_dir(p).status().unwrap();
            assert!(st.success(), "git {:?} failed", args);
        }
        td
    }

    #[test]
    fn open_rejects_non_repo() {
        let td = TempDir::new().unwrap();
        assert!(matches!(Repo::open(td.path()), Err(VcsError::NotARepo(_))));
    }

    #[test]
    fn open_accepts_repo() {
        let td = init_repo();
        let r = Repo::open(td.path()).unwrap();
        assert_eq!(r.path, td.path());
    }

    #[test]
    fn discover_walks_up() {
        let td = init_repo();
        let nested = td.path().join("a/b/c");
        std::fs::create_dir_all(&nested).unwrap();
        let r = Repo::discover(&nested).unwrap();
        assert_eq!(r.path, td.path());
    }

    #[test]
    fn current_head_returns_sha() {
        let td = init_repo();
        let r = Repo::open(td.path()).unwrap();
        let head = r.current_head().unwrap();
        assert_eq!(head.len(), 40, "head must be 40-char sha, got {head:?}");
        assert!(head.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn default_branch_falls_back_to_main() {
        let td = init_repo();
        let r = Repo::open(td.path()).unwrap();
        let b = r.default_branch().unwrap();
        assert_eq!(b, "main");
    }
}
