//! Gradle preset — `./gradlew build test` (or `gradle build test` fallback).
//!
//! Gradle's task graph collapses compile + test + package into a single
//! invocation, so we don't try to split phases ourselves. The wrapper is
//! preferred when present because it pins the Gradle version per-project.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::VerifyError;
use crate::run::{run_command, VerifyVerdict};

use super::Preset;

fn env_for_gradle() -> HashMap<String, String> {
    let mut e = HashMap::new();
    e.insert(
        "GRADLE_OPTS".to_string(),
        "-Dorg.gradle.daemon=false -Dorg.gradle.console=plain".to_string(),
    );
    e
}

/// Pick the Gradle binary to use under `cwd`. Prefers the bundled wrapper.
fn gradle_binary(cwd: &Path) -> Result<String, VerifyError> {
    let wrapper = cwd.join("gradlew");
    if wrapper.exists() {
        return Ok(wrapper.to_string_lossy().into_owned());
    }
    if which::which("gradle").is_ok() {
        return Ok("gradle".to_string());
    }
    Err(VerifyError::ToolMissing("gradle".to_string()))
}

/// The Gradle preset.
pub struct GradlePreset;

#[async_trait]
impl Preset for GradlePreset {
    fn name(&self) -> &'static str {
        "gradle"
    }

    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError> {
        let bin = gradle_binary(cwd)?;

        let verdict = run_command(
            cwd,
            &bin,
            &[
                "build".into(),
                "test".into(),
                "--no-daemon".into(),
                "--console=plain".into(),
            ],
            env_for_gradle(),
            timeout,
        )
        .await?;

        Ok(VerifyVerdict {
            all_passed: verdict.all_passed,
            summary: format!("gradle build+test: {}", verdict.summary),
            stdout: verdict.stdout,
            stderr: verdict.stderr,
            duration: verdict.duration,
            exit_code: verdict.exit_code,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn preset_name_is_gradle() {
        assert_eq!(GradlePreset.name(), "gradle");
    }

    #[test]
    fn gradle_binary_prefers_wrapper() {
        let td = tempdir().unwrap();
        let wrapper = td.path().join("gradlew");
        fs::write(&wrapper, b"#!/bin/sh\n").unwrap();
        let bin = gradle_binary(td.path()).expect("wrapper picked");
        assert!(bin.ends_with("gradlew"), "got {bin}");
    }

    #[test]
    fn gradle_binary_falls_back_to_system_gradle_if_present() {
        let td = tempdir().unwrap();
        let result = gradle_binary(td.path());
        if which::which("gradle").is_ok() {
            assert_eq!(result.unwrap(), "gradle");
        } else {
            assert!(matches!(result, Err(VerifyError::ToolMissing(_))));
        }
    }

    #[tokio::test]
    #[ignore = "requires gradle/wrapper on PATH — opt in with --ignored"]
    async fn gradle_preset_returns_tool_missing_when_neither_wrapper_nor_gradle() {
        if which::which("gradle").is_ok() {
            return;
        }
        let td = tempdir().unwrap();
        let err = GradlePreset
            .run(td.path(), Duration::from_secs(10))
            .await
            .expect_err("missing gradle should fail");
        assert!(matches!(err, VerifyError::ToolMissing(_)));
    }
}
