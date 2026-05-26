//! Errors raised by `slave-vcs`.

use std::path::PathBuf;

use thiserror::Error;

/// Failure modes for git repo discovery, worktree management, diff, and merge.
#[derive(Debug, Error)]
pub enum VcsError {
    /// Underlying I/O failure (spawning git, reading paths, etc.).
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// The supplied path does not contain a `.git` entry (dir or file).
    #[error("not a git repository: {0}")]
    NotARepo(PathBuf),

    /// A `git` subprocess returned a non-zero exit code.
    #[error("git command failed (exit {exit_code}): {cmd}\nstderr: {stderr}")]
    GitCommandFailed {
        /// The reconstructed command line (e.g. `git worktree add /tmp/x`).
        cmd: String,
        /// Captured stderr from the failed command.
        stderr: String,
        /// Process exit code (`-1` if killed by signal).
        exit_code: i32,
    },

    /// `git worktree add` failed for a reason we want to surface distinctly.
    #[error("worktree create failed: {0}")]
    WorktreeCreateFailed(String),

    /// A merge produced conflicts; `files` lists the unmerged paths.
    /// The caller is expected to surface this to the operator — never auto-resolve.
    #[error("merge conflict in {} file(s): {:?}", files.len(), files)]
    MergeConflict {
        /// Paths (relative to the worktree root) that have unmerged entries.
        files: Vec<PathBuf>,
    },

    /// A `gix` operation failed. We wrap as `String` because `gix` errors are not
    /// always thiserror-compatible and we don't want to drag the whole error tree
    /// into our public surface.
    #[error("gix error: {0}")]
    Gix(String),
}
