//! Cargo preset — `cargo build` → `cargo test` → `cargo clippy -- -D warnings`.
//!
//! Phases run sequentially and short-circuit: the first failing phase becomes
//! the verdict, no later phases run. This keeps wall time bounded when a
//! build break makes test/clippy irrelevant.
//!
//! Output capture is concatenated under section headers so debugging stays
//! readable. The overall `duration` is the *sum* of executed phases (not
//! wall-clock from start to first failure — that's the same number, since
//! phases run sequentially).

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::VerifyError;
use crate::run::{run_command, VerifyVerdict};

use super::Preset;

/// The cargo preset. Stateless — construct as `CargoPreset` and call [`Preset::run`].
pub struct CargoPreset;

/// Per-phase budget. The outer `timeout` argument is divided across the three
/// phases evenly; if the orchestrator wants finer control it should call
/// [`run_command`] directly or set the override.
fn per_phase_timeout(total: Duration) -> Duration {
    // 3 phases; round up so each gets at least a few seconds even on tight budgets.
    let secs = (total.as_secs() / 3).max(1);
    Duration::from_secs(secs)
}

/// Env overrides shared by every cargo invocation:
/// - `CARGO_TERM_COLOR=never` so captured logs don't contain ANSI escape codes.
fn env_for_cargo() -> HashMap<String, String> {
    let mut e = HashMap::new();
    e.insert("CARGO_TERM_COLOR".to_string(), "never".to_string());
    e
}

#[async_trait]
impl Preset for CargoPreset {
    fn name(&self) -> &'static str {
        "cargo"
    }

    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError> {
        let phase_timeout = per_phase_timeout(timeout);

        // Each entry: (label shown in section headers, args after `cargo`).
        let phases: [(&str, Vec<String>); 3] = [
            (
                "cargo build",
                vec!["build".into(), "--quiet".into()],
            ),
            (
                "cargo test",
                vec!["test".into(), "--quiet".into()],
            ),
            (
                "cargo clippy",
                vec![
                    "clippy".into(),
                    "--quiet".into(),
                    "--all-targets".into(),
                    "--".into(),
                    "-D".into(),
                    "warnings".into(),
                ],
            ),
        ];

        let mut combined_stdout = String::new();
        let mut combined_stderr = String::new();
        let mut total_duration = Duration::ZERO;
        let mut last_exit = 0;
        let mut last_summary = String::from("no phases executed");

        for (label, args) in phases {
            let verdict = run_command(
                cwd,
                "cargo",
                &args,
                env_for_cargo(),
                phase_timeout,
            )
            .await?;

            combined_stdout.push_str(&section_header(label, "stdout"));
            combined_stdout.push_str(&verdict.stdout);
            combined_stderr.push_str(&section_header(label, "stderr"));
            combined_stderr.push_str(&verdict.stderr);

            total_duration += verdict.duration;
            last_exit = verdict.exit_code;
            last_summary = format!("{label}: {}", verdict.summary);

            if !verdict.all_passed {
                return Ok(VerifyVerdict {
                    all_passed: false,
                    summary: last_summary,
                    stdout: combined_stdout,
                    stderr: combined_stderr,
                    duration: total_duration,
                    exit_code: last_exit,
                });
            }
        }

        Ok(VerifyVerdict {
            all_passed: true,
            summary: format!(
                "cargo build + test + clippy all passed ({last_summary})"
            ),
            stdout: combined_stdout,
            stderr: combined_stderr,
            duration: total_duration,
            exit_code: last_exit,
        })
    }
}

fn section_header(phase: &str, stream: &str) -> String {
    format!("\n===== {phase} [{stream}] =====\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_phase_timeout_divides_total() {
        assert_eq!(per_phase_timeout(Duration::from_secs(120)).as_secs(), 40);
    }

    #[test]
    fn per_phase_timeout_floors_at_one_second() {
        assert_eq!(per_phase_timeout(Duration::from_secs(1)).as_secs(), 1);
        assert_eq!(per_phase_timeout(Duration::from_secs(0)).as_secs(), 1);
    }

    #[test]
    fn env_for_cargo_disables_color() {
        let env = env_for_cargo();
        assert_eq!(env.get("CARGO_TERM_COLOR").map(String::as_str), Some("never"));
    }

    #[test]
    fn preset_name_is_cargo() {
        assert_eq!(CargoPreset.name(), "cargo");
    }
}
