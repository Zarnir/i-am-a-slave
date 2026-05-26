//! Tiny wrapper around `tokio::process::Command` for shelling out to `git`.
//!
//! Returns `(stdout, stderr)` on success; otherwise [`VcsError::GitCommandFailed`]
//! with stderr + exit code captured.

use std::path::Path;

use crate::error::VcsError;

/// Run `git <args>` in `cwd`, returning `(stdout, stderr)` on success.
///
/// On non-zero exit, returns [`VcsError::GitCommandFailed`] with the joined command,
/// captured stderr, and exit code (or `-1` if killed by signal).
pub(crate) async fn run_git(cwd: &Path, args: &[&str]) -> Result<(String, String), VcsError> {
    let out = tokio::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .map_err(VcsError::Io)?;
    if !out.status.success() {
        return Err(VcsError::GitCommandFailed {
            cmd: format!("git {}", args.join(" ")),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            exit_code: out.status.code().unwrap_or(-1),
        });
    }
    Ok((
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

/// Run `git <args>` in `cwd`, returning the full [`std::process::Output`] regardless
/// of success/failure — used by merge/rebase where non-zero exit is *expected*
/// (conflict) and the caller wants to inspect output before deciding.
pub(crate) async fn run_git_raw(
    cwd: &Path,
    args: &[&str],
) -> Result<std::process::Output, VcsError> {
    tokio::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .await
        .map_err(VcsError::Io)
}
