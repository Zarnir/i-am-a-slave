//! `slave pause` — request a clean halt of a running orchestrator.
//!
//! M16 minimal: writes a sentinel file (`.slave/pause-requested`) that an
//! orchestrator loop is expected to poll between transitions. The orchestrator
//! halt implementation itself lands in a follow-on; for now this is a no-op
//! signaller — the next `slave run` invocation will observe the file and act.

use std::process::ExitCode;

use slave_persist::{write_atomic, ProjectPaths};

use crate::error::CliError;

const PAUSE_SENTINEL: &str = "pause-requested";

pub async fn execute() -> Result<ExitCode, CliError> {
    let cwd = std::env::current_dir()?;
    let paths = ProjectPaths::discover(&cwd).map_err(|_| {
        CliError::from(anyhow::anyhow!(
            "no `.slave/` directory found at or above {} (run `slave init` first)",
            cwd.display()
        ))
    })?;

    let sentinel = paths.slave_dir().join(PAUSE_SENTINEL);
    let now = jiff::Timestamp::now().to_string();
    let body = format!("pause requested at {now}\n");

    std::fs::create_dir_all(paths.slave_dir())
        .map_err(|e| CliError::from(anyhow::anyhow!("create .slave/: {e}")))?;
    write_atomic(&sentinel, body.as_bytes())
        .map_err(|e| CliError::from(anyhow::anyhow!("write {}: {e}", sentinel.display())))?;

    let use_color = std::env::var_os("NO_COLOR").is_none();
    if use_color {
        println!(
            "\x1b[1;33mpause requested\x1b[0m \x1b[2m·\x1b[0m sentinel at \x1b[36m{}\x1b[0m",
            sentinel.display()
        );
        println!(
            "  any running \x1b[1mslave\x1b[0m orchestrator will halt after the current agent."
        );
    } else {
        println!("pause requested - sentinel at {}", sentinel.display());
        println!("  any running slave orchestrator will halt after the current agent.");
    }

    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn execute_writes_sentinel_when_initialised() {
        let td = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(td.path().join(".slave")).unwrap();

        // Hold an exclusive lock on cwd for the duration of this test to avoid
        // racing other tests in the same binary that also flip current_dir.
        let _guard = crate::commands::test_support::cwd_lock().lock().unwrap();
        let prev = std::env::current_dir().ok();
        std::env::set_current_dir(td.path()).unwrap();
        let res = execute().await;
        if let Some(p) = prev {
            let _ = std::env::set_current_dir(p);
        }

        let code = res.unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(td.path().join(".slave").join(PAUSE_SENTINEL).exists());
    }
}
