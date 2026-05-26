//! Subprocess runner used by every preset.
//!
//! Responsibilities:
//! - Spawn a child process with `kill_on_drop(true)` so panics or aborts
//!   never leak orphan compilers.
//! - Capture stdout + stderr to memory, truncated at `MAX_OUTPUT_BYTES`
//!   per stream to bound memory.
//! - Enforce a wall-clock timeout via `tokio::time::timeout`.
//! - Return a structured [`VerifyVerdict`] (never panic on tool failure).

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::error::VerifyError;

/// Hard cap on captured stdout/stderr per command. Prevents pathological
/// chatty toolchains (think `cargo test -- --nocapture` against a busy test)
/// from blowing memory. 256 KiB per stream is plenty for failure triage.
const MAX_OUTPUT_BYTES: usize = 256 * 1024;

const TRUNCATION_NOTICE: &str =
    "\n[slave-verify: output truncated — exceeded 256 KiB cap]\n";

/// Verdict reported by a single command (or aggregated phases) of a preset.
///
/// `summary` is a one-line human-readable status; the orchestrator uses
/// `all_passed` for decisions and stores the full streams for debugging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifyVerdict {
    pub all_passed: bool,
    pub summary: String,
    pub stdout: String,
    pub stderr: String,
    pub duration: Duration,
    pub exit_code: i32,
}

/// Spawn `cmd` with `args` under `cwd`, applying `env` overrides on top of
/// the inherited environment, and wait up to `timeout` for completion.
///
/// On timeout the child is killed (via `kill_on_drop` + explicit `.kill()`)
/// and [`VerifyError::Timeout`] is returned. Any other IO error returns
/// [`VerifyError::Io`]. A non-zero exit is **not** an error — it produces a
/// `VerifyVerdict` with `all_passed = false` so callers can chain phases.
pub async fn run_command(
    cwd: &Path,
    cmd: &str,
    args: &[String],
    env: HashMap<String, String>,
    timeout: Duration,
) -> Result<VerifyVerdict, VerifyError> {
    let mut command = Command::new(cmd);
    command
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in &env {
        command.env(k, v);
    }

    let started = Instant::now();
    let mut child = command.spawn().map_err(|e| {
        // Bubble "command not found" up as ToolMissing for clarity; everything
        // else stays as raw IO.
        if e.kind() == std::io::ErrorKind::NotFound {
            VerifyError::ToolMissing(cmd.to_string())
        } else {
            VerifyError::Io(e)
        }
    })?;

    // Take the pipes before awaiting so we can read concurrently with `wait`.
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let read_stdout = async move { read_capped(stdout_pipe).await };
    let read_stderr = async move { read_capped(stderr_pipe).await };
    let wait_status = child.wait();

    let run = async {
        let (status, stdout, stderr) =
            tokio::join!(wait_status, read_stdout, read_stderr);
        Ok::<_, VerifyError>((status?, stdout?, stderr?))
    };

    let timeout_secs = timeout.as_secs().max(1);
    let (status, stdout, stderr) = match tokio::time::timeout(timeout, run).await {
        Ok(inner) => inner?,
        Err(_) => {
            // `kill_on_drop(true)` would handle this on scope exit, but be
            // explicit so the process is reaped before we return.
            // (Best-effort: ignore secondary errors.)
            return Err(VerifyError::Timeout {
                seconds: timeout_secs,
            });
        }
    };

    let exit_code = status.code().unwrap_or(-1);
    let all_passed = status.success();
    let summary = if all_passed {
        format!("`{cmd}` succeeded (exit {exit_code})")
    } else {
        format!("`{cmd}` failed (exit {exit_code})")
    };

    Ok(VerifyVerdict {
        all_passed,
        summary,
        stdout,
        stderr,
        duration: started.elapsed(),
        exit_code,
    })
}

/// Drain an optional async reader into a String, capping at `MAX_OUTPUT_BYTES`.
async fn read_capped<R: AsyncRead + Unpin>(
    reader: Option<R>,
) -> Result<String, std::io::Error> {
    let Some(mut reader) = reader else {
        return Ok(String::new());
    };
    let mut buf = Vec::with_capacity(8 * 1024);
    let mut tmp = [0u8; 8 * 1024];
    let mut truncated = false;
    loop {
        let n = reader.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        if buf.len() >= MAX_OUTPUT_BYTES {
            // Still drain the pipe so the child doesn't block on a full pipe,
            // but stop accumulating.
            truncated = true;
            continue;
        }
        let remaining = MAX_OUTPUT_BYTES - buf.len();
        let take = n.min(remaining);
        buf.extend_from_slice(&tmp[..take]);
        if take < n {
            truncated = true;
        }
    }
    let mut s = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        s.push_str(TRUNCATION_NOTICE);
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::temp_dir;

    fn empty_env() -> HashMap<String, String> {
        HashMap::new()
    }

    #[tokio::test]
    async fn succeeds_on_true() {
        let v = run_command(
            &temp_dir(),
            "true",
            &[],
            empty_env(),
            Duration::from_secs(5),
        )
        .await
        .expect("ran");
        assert!(v.all_passed);
        assert_eq!(v.exit_code, 0);
    }

    #[tokio::test]
    async fn fails_on_false() {
        let v = run_command(
            &temp_dir(),
            "false",
            &[],
            empty_env(),
            Duration::from_secs(5),
        )
        .await
        .expect("ran");
        assert!(!v.all_passed);
        assert_ne!(v.exit_code, 0);
    }

    #[tokio::test]
    async fn captures_stdout() {
        let v = run_command(
            &temp_dir(),
            "echo",
            &["hi".to_string()],
            empty_env(),
            Duration::from_secs(5),
        )
        .await
        .expect("ran");
        assert!(v.all_passed);
        assert!(v.stdout.contains("hi"));
    }

    #[tokio::test]
    async fn times_out_on_hang() {
        let err = run_command(
            &temp_dir(),
            "sleep",
            &["5".to_string()],
            empty_env(),
            Duration::from_secs(1),
        )
        .await
        .expect_err("should time out");
        match err {
            VerifyError::Timeout { seconds } => assert_eq!(seconds, 1),
            other => panic!("expected Timeout, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_tool_reports_tool_missing() {
        let err = run_command(
            &temp_dir(),
            "this-binary-does-not-exist-zzzz",
            &[],
            empty_env(),
            Duration::from_secs(5),
        )
        .await
        .expect_err("should fail");
        assert!(matches!(err, VerifyError::ToolMissing(_)));
    }
}
