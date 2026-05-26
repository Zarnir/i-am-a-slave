//! Node.js preset — auto-detects npm / pnpm / yarn and runs
//! `install` → `test` → `build` (if present) → `lint` (if present).
//!
//! Package manager detection is lockfile-driven (mirrors `detect.rs`):
//! - `pnpm-lock.yaml` → pnpm
//! - `yarn.lock`      → yarn
//! - otherwise        → npm (works whether or not `package-lock.json` exists)
//!
//! `build` and `lint` phases are skipped when the corresponding npm script is
//! absent from `package.json`. The check is a best-effort textual scan of the
//! `"scripts"` object — we deliberately avoid a JSON dependency here because
//! the rest of the crate is JSON-free.

use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::VerifyError;
use crate::run::{run_command, VerifyVerdict};

use super::Preset;

/// Detected JavaScript package manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
    Npm,
    Pnpm,
    Yarn,
}

impl PackageManager {
    /// Binary name passed to `run_command`.
    pub fn binary(self) -> &'static str {
        match self {
            PackageManager::Npm => "npm",
            PackageManager::Pnpm => "pnpm",
            PackageManager::Yarn => "yarn",
        }
    }

    /// Args for "install all deps from manifest". npm/pnpm/yarn all honour `install`.
    fn install_args(self) -> Vec<String> {
        vec!["install".into()]
    }

    /// Args for "run the `test` script". All three accept the bare `test` shorthand.
    fn test_args(self) -> Vec<String> {
        vec!["test".into()]
    }

    /// Args for "run a named script". All three managers accept `run <name>`.
    fn run_script_args(self, name: &str) -> Vec<String> {
        vec!["run".into(), name.into()]
    }
}

impl fmt::Display for PackageManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.binary())
    }
}

/// Detect the JavaScript package manager to use under `cwd`.
///
/// Priority: pnpm-lock.yaml → pnpm; yarn.lock → yarn; otherwise → npm. The
/// default to npm matches what most CI templates assume.
pub fn detect_pm(cwd: &Path) -> PackageManager {
    if cwd.join("pnpm-lock.yaml").exists() {
        PackageManager::Pnpm
    } else if cwd.join("yarn.lock").exists() {
        PackageManager::Yarn
    } else {
        PackageManager::Npm
    }
}

/// Best-effort check: does `package.json` declare a script named `name`?
///
/// We avoid pulling in a JSON parser; we look for `"name"` followed by `:` inside
/// the `scripts` block. False positives are possible but harmless — at worst we
/// attempt to run a script that does not exist, which the package manager will
/// report cleanly. False negatives just mean we skip an optional phase.
fn has_script(cwd: &Path, name: &str) -> bool {
    let Ok(pkg) = std::fs::read_to_string(cwd.join("package.json")) else {
        return false;
    };
    let Some(scripts_start) = pkg.find("\"scripts\"") else {
        return false;
    };
    let tail = &pkg[scripts_start..];
    let end = tail.find('}').unwrap_or(tail.len());
    let scripts_block = &tail[..end];
    let needle = format!("\"{name}\"");
    if let Some(idx) = scripts_block.find(&needle) {
        scripts_block[idx + needle.len()..]
            .trim_start()
            .starts_with(':')
    } else {
        false
    }
}

/// Per-phase budget. The outer `timeout` is divided across up to 4 phases.
fn per_phase_timeout(total: Duration) -> Duration {
    let secs = (total.as_secs() / 4).max(1);
    Duration::from_secs(secs)
}

fn env_for_node() -> HashMap<String, String> {
    let mut e = HashMap::new();
    // Force non-interactive CI mode and silence the update-notifier nag.
    e.insert("CI".to_string(), "1".to_string());
    e.insert("NO_UPDATE_NOTIFIER".to_string(), "1".to_string());
    e
}

/// The Node.js preset. Auto-detects the package manager from lockfiles.
pub struct NpmPreset;

#[async_trait]
impl Preset for NpmPreset {
    fn name(&self) -> &'static str {
        "npm"
    }

    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError> {
        let pm = detect_pm(cwd);
        if which::which(pm.binary()).is_err() {
            return Err(VerifyError::ToolMissing(pm.binary().to_string()));
        }

        let phase_timeout = per_phase_timeout(timeout);

        let mut phases: Vec<(String, Vec<String>)> = Vec::with_capacity(4);
        phases.push((format!("{pm} install"), pm.install_args()));
        phases.push((format!("{pm} test"), pm.test_args()));
        if has_script(cwd, "build") {
            phases.push((format!("{pm} run build"), pm.run_script_args("build")));
        }
        if has_script(cwd, "lint") {
            phases.push((format!("{pm} run lint"), pm.run_script_args("lint")));
        }

        run_phases(pm.binary(), &phases, cwd, phase_timeout, env_for_node()).await
    }
}

/// Shared phase runner used by every preset in this module. Concatenates outputs
/// under section headers and short-circuits on the first failing phase.
pub(crate) async fn run_phases(
    bin: &str,
    phases: &[(String, Vec<String>)],
    cwd: &Path,
    phase_timeout: Duration,
    env: HashMap<String, String>,
) -> Result<VerifyVerdict, VerifyError> {
    let mut combined_stdout = String::new();
    let mut combined_stderr = String::new();
    let mut total_duration = Duration::ZERO;
    let mut last_exit = 0;
    let mut last_summary = String::from("no phases executed");

    for (label, args) in phases {
        let verdict = run_command(cwd, bin, args, env.clone(), phase_timeout).await?;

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
        summary: format!("{bin} all phases passed ({last_summary})"),
        stdout: combined_stdout,
        stderr: combined_stderr,
        duration: total_duration,
        exit_code: last_exit,
    })
}

fn section_header(phase: &str, stream: &str) -> String {
    format!("\n===== {phase} [{stream}] =====\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn preset_name_is_npm() {
        assert_eq!(NpmPreset.name(), "npm");
    }

    #[test]
    fn detect_pm_defaults_to_npm() {
        let td = tempdir().unwrap();
        assert_eq!(detect_pm(td.path()), PackageManager::Npm);
    }

    #[test]
    fn detect_pm_recognizes_pnpm_lock() {
        let td = tempdir().unwrap();
        fs::write(td.path().join("pnpm-lock.yaml"), b"").unwrap();
        assert_eq!(detect_pm(td.path()), PackageManager::Pnpm);
    }

    #[test]
    fn detect_pm_recognizes_yarn_lock() {
        let td = tempdir().unwrap();
        fs::write(td.path().join("yarn.lock"), b"").unwrap();
        assert_eq!(detect_pm(td.path()), PackageManager::Yarn);
    }

    #[test]
    fn detect_pm_prefers_pnpm_over_yarn_when_both_present() {
        let td = tempdir().unwrap();
        fs::write(td.path().join("pnpm-lock.yaml"), b"").unwrap();
        fs::write(td.path().join("yarn.lock"), b"").unwrap();
        assert_eq!(detect_pm(td.path()), PackageManager::Pnpm);
    }

    #[test]
    fn has_script_finds_present_script() {
        let td = tempdir().unwrap();
        let pkg = r#"{
            "name": "demo",
            "scripts": {
                "test": "jest",
                "build": "tsc",
                "lint": "eslint ."
            }
        }"#;
        fs::write(td.path().join("package.json"), pkg).unwrap();
        assert!(has_script(td.path(), "test"));
        assert!(has_script(td.path(), "build"));
        assert!(has_script(td.path(), "lint"));
    }

    #[test]
    fn has_script_returns_false_for_missing_script() {
        let td = tempdir().unwrap();
        let pkg = r#"{"name":"demo","scripts":{"test":"jest"}}"#;
        fs::write(td.path().join("package.json"), pkg).unwrap();
        assert!(has_script(td.path(), "test"));
        assert!(!has_script(td.path(), "build"));
        assert!(!has_script(td.path(), "lint"));
    }

    #[test]
    fn has_script_returns_false_without_package_json() {
        let td = tempdir().unwrap();
        assert!(!has_script(td.path(), "test"));
    }

    #[test]
    fn per_phase_timeout_divides_total_by_four() {
        assert_eq!(per_phase_timeout(Duration::from_secs(120)).as_secs(), 30);
    }

    #[test]
    fn per_phase_timeout_floors_at_one_second() {
        assert_eq!(per_phase_timeout(Duration::from_secs(0)).as_secs(), 1);
    }

    #[test]
    fn package_manager_binary_names() {
        assert_eq!(PackageManager::Npm.binary(), "npm");
        assert_eq!(PackageManager::Pnpm.binary(), "pnpm");
        assert_eq!(PackageManager::Yarn.binary(), "yarn");
    }

    #[tokio::test]
    #[ignore = "requires npm on PATH and network — opt in with --ignored"]
    async fn npm_preset_runs_against_minimal_project() {
        if which::which("npm").is_err() {
            return;
        }
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("package.json"),
            r#"{"name":"demo","version":"0.0.0","scripts":{"test":"true"}}"#,
        )
        .unwrap();
        let verdict = NpmPreset
            .run(td.path(), Duration::from_secs(120))
            .await
            .expect("npm preset ran");
        // We don't assert all_passed because `npm install` may fail in sandboxed CI;
        // we just assert the preset executed and produced a structured verdict.
        assert!(!verdict.summary.is_empty());
    }
}
