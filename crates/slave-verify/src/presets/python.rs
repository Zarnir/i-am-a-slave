//! Python preset — auto-detects Poetry vs raw pip and runs install/test/lint.
//!
//! Detection:
//! - `pyproject.toml` containing `[tool.poetry]` → Poetry
//! - otherwise                                   → pip
//!
//! Optional phases (`ruff`, `mypy`) are gated on the tool being listed in the
//! manifest. This avoids spurious failures when a linter isn't part of the
//! project's chosen toolchain.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::VerifyError;
use crate::run::{run_command, VerifyVerdict};

use super::npm::run_phases;
use super::Preset;

/// Detected Python dependency manager.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PyManager {
    Poetry,
    Pip,
}

fn detect_manager(cwd: &Path) -> PyManager {
    if let Ok(pyproject) = std::fs::read_to_string(cwd.join("pyproject.toml")) {
        if pyproject.contains("[tool.poetry]") {
            return PyManager::Poetry;
        }
    }
    PyManager::Pip
}

/// Best-effort textual scan for a dependency name in pyproject.toml or
/// requirements.txt. Like `npm::has_script`, this is intentionally not a real
/// parser — false positives produce a redundant tool invocation (harmless) and
/// false negatives skip an optional lint phase (also harmless).
fn has_dep(cwd: &Path, name: &str) -> bool {
    let candidates = ["pyproject.toml", "requirements.txt"];
    for file in &candidates {
        if let Ok(text) = std::fs::read_to_string(cwd.join(file)) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.starts_with('#') {
                    continue;
                }
                if trimmed == name
                    || trimmed.starts_with(&format!("{name} "))
                    || trimmed.starts_with(&format!("{name}="))
                    || trimmed.starts_with(&format!("{name}>"))
                    || trimmed.starts_with(&format!("{name}<"))
                    || trimmed.starts_with(&format!("{name}~"))
                    || trimmed.contains(&format!("\"{name}\""))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn per_phase_timeout(total: Duration) -> Duration {
    let secs = (total.as_secs() / 4).max(1);
    Duration::from_secs(secs)
}

fn env_for_python() -> HashMap<String, String> {
    let mut e = HashMap::new();
    e.insert("PIP_DISABLE_PIP_VERSION_CHECK".to_string(), "1".to_string());
    e.insert("PYTHONUNBUFFERED".to_string(), "1".to_string());
    e
}

/// The Python preset. Auto-detects Poetry vs pip from `pyproject.toml`.
pub struct PythonPreset;

#[async_trait]
impl Preset for PythonPreset {
    fn name(&self) -> &'static str {
        "python"
    }

    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError> {
        let manager = detect_manager(cwd);
        let phase_timeout = per_phase_timeout(timeout);

        match manager {
            PyManager::Poetry => run_poetry(cwd, phase_timeout).await,
            PyManager::Pip => run_pip(cwd, phase_timeout).await,
        }
    }
}

async fn run_poetry(cwd: &Path, phase_timeout: Duration) -> Result<VerifyVerdict, VerifyError> {
    if which::which("poetry").is_err() {
        return Err(VerifyError::ToolMissing("poetry".to_string()));
    }

    let mut phases: Vec<(String, Vec<String>)> = vec![
        ("poetry install".into(), vec!["install".into()]),
        (
            "poetry run pytest".into(),
            vec!["run".into(), "pytest".into()],
        ),
    ];
    if has_dep(cwd, "ruff") {
        phases.push((
            "poetry run ruff".into(),
            vec!["run".into(), "ruff".into(), "check".into(), ".".into()],
        ));
    }
    if has_dep(cwd, "mypy") {
        phases.push((
            "poetry run mypy".into(),
            vec!["run".into(), "mypy".into(), ".".into()],
        ));
    }

    run_phases("poetry", &phases, cwd, phase_timeout, env_for_python()).await
}

#[allow(unused_assignments)]
async fn run_pip(cwd: &Path, phase_timeout: Duration) -> Result<VerifyVerdict, VerifyError> {
    if which::which("pip").is_err() {
        return Err(VerifyError::ToolMissing("pip".to_string()));
    }

    let mut combined_stdout = String::new();
    let mut combined_stderr = String::new();
    let mut total_duration = Duration::ZERO;
    let mut last_exit = 0;
    let mut last_summary = String::from("no phases executed");

    if cwd.join("requirements.txt").exists() {
        let verdict = run_command(
            cwd,
            "pip",
            &["install".into(), "-r".into(), "requirements.txt".into()],
            env_for_python(),
            phase_timeout,
        )
        .await?;
        append_phase("pip install", &verdict, &mut combined_stdout, &mut combined_stderr);
        total_duration += verdict.duration;
        last_exit = verdict.exit_code;
        last_summary = format!("pip install: {}", verdict.summary);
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

    if which::which("pytest").is_err() {
        return Err(VerifyError::ToolMissing("pytest".to_string()));
    }
    let verdict = run_command(cwd, "pytest", &[], env_for_python(), phase_timeout).await?;
    append_phase("pytest", &verdict, &mut combined_stdout, &mut combined_stderr);
    total_duration += verdict.duration;
    last_exit = verdict.exit_code;
    last_summary = format!("pytest: {}", verdict.summary);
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

    if has_dep(cwd, "ruff") && which::which("ruff").is_ok() {
        let verdict = run_command(
            cwd,
            "ruff",
            &["check".into(), ".".into()],
            env_for_python(),
            phase_timeout,
        )
        .await?;
        append_phase("ruff", &verdict, &mut combined_stdout, &mut combined_stderr);
        total_duration += verdict.duration;
        last_exit = verdict.exit_code;
        last_summary = format!("ruff: {}", verdict.summary);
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
        summary: format!("pip-based python verify passed ({last_summary})"),
        stdout: combined_stdout,
        stderr: combined_stderr,
        duration: total_duration,
        exit_code: last_exit,
    })
}

fn append_phase(label: &str, verdict: &VerifyVerdict, stdout: &mut String, stderr: &mut String) {
    stdout.push_str(&format!("\n===== {label} [stdout] =====\n"));
    stdout.push_str(&verdict.stdout);
    stderr.push_str(&format!("\n===== {label} [stderr] =====\n"));
    stderr.push_str(&verdict.stderr);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn preset_name_is_python() {
        assert_eq!(PythonPreset.name(), "python");
    }

    #[test]
    fn detect_manager_defaults_to_pip() {
        let td = tempdir().unwrap();
        assert_eq!(detect_manager(td.path()), PyManager::Pip);
    }

    #[test]
    fn detect_manager_recognizes_poetry_section() {
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("pyproject.toml"),
            "[tool.poetry]\nname = \"demo\"\n",
        )
        .unwrap();
        assert_eq!(detect_manager(td.path()), PyManager::Poetry);
    }

    #[test]
    fn detect_manager_falls_back_to_pip_when_pyproject_has_no_poetry() {
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("pyproject.toml"),
            "[project]\nname = \"demo\"\n",
        )
        .unwrap();
        assert_eq!(detect_manager(td.path()), PyManager::Pip);
    }

    #[test]
    fn has_dep_finds_pyproject_entry() {
        let td = tempdir().unwrap();
        let pyproject = r#"[tool.poetry.dependencies]
python = "^3.11"
ruff = "^0.5"
mypy = "^1.10"
"#;
        fs::write(td.path().join("pyproject.toml"), pyproject).unwrap();
        assert!(has_dep(td.path(), "ruff"));
        assert!(has_dep(td.path(), "mypy"));
        assert!(!has_dep(td.path(), "black"));
    }

    #[test]
    fn has_dep_finds_requirements_entry() {
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("requirements.txt"),
            "ruff>=0.5\npytest\n# black is intentionally commented\n",
        )
        .unwrap();
        assert!(has_dep(td.path(), "ruff"));
        assert!(has_dep(td.path(), "pytest"));
        assert!(!has_dep(td.path(), "black"));
    }

    #[test]
    fn per_phase_timeout_divides_total() {
        assert_eq!(per_phase_timeout(Duration::from_secs(120)).as_secs(), 30);
    }

    #[tokio::test]
    #[ignore = "requires poetry on PATH — opt in with --ignored"]
    async fn poetry_preset_returns_tool_missing_without_poetry() {
        if which::which("poetry").is_ok() {
            return;
        }
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("pyproject.toml"),
            "[tool.poetry]\nname=\"x\"\n",
        )
        .unwrap();
        let err = PythonPreset
            .run(td.path(), Duration::from_secs(10))
            .await
            .expect_err("missing poetry should fail");
        assert!(matches!(err, VerifyError::ToolMissing(_)));
    }
}
