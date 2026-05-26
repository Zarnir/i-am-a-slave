//! Maven preset — `./mvnw verify` (or `mvn verify` fallback).
//!
//! Maven's lifecycle collapses compile + test + package into a single
//! `verify` phase, so we don't try to split phases ourselves. The wrapper
//! (`mvnw`) is preferred when present because it pins the Maven version
//! per-project — same rationale as `gradle.rs`.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::VerifyError;
use crate::run::{run_command, VerifyVerdict};

use super::Preset;

/// Env overrides applied to every Maven invocation:
/// - `MAVEN_OPTS` quiets SLF4J's simple-logger so captured output focuses on
///   compile/test diagnostics instead of plugin chatter.
fn env_for_maven() -> HashMap<String, String> {
    let mut e = HashMap::new();
    e.insert(
        "MAVEN_OPTS".to_string(),
        "-Dorg.slf4j.simpleLogger.defaultLogLevel=warn".to_string(),
    );
    e
}

/// Pick the Maven binary to use under `cwd`. Prefers the bundled wrapper.
fn maven_binary(cwd: &Path) -> Result<String, VerifyError> {
    let wrapper = cwd.join("mvnw");
    if wrapper.exists() {
        return Ok(wrapper.to_string_lossy().into_owned());
    }
    if which::which("mvn").is_ok() {
        return Ok("mvn".to_string());
    }
    Err(VerifyError::ToolMissing("mvn".to_string()))
}

/// The Maven preset.
pub struct MavenPreset;

#[async_trait]
impl Preset for MavenPreset {
    fn name(&self) -> &'static str {
        "maven"
    }

    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError> {
        let bin = maven_binary(cwd)?;

        let verdict = run_command(
            cwd,
            &bin,
            &[
                "verify".into(),
                "--batch-mode".into(),
                "--no-transfer-progress".into(),
            ],
            env_for_maven(),
            timeout,
        )
        .await?;

        Ok(VerifyVerdict {
            all_passed: verdict.all_passed,
            summary: format!("mvn verify: {}", verdict.summary),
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
    fn preset_name_is_maven() {
        assert_eq!(MavenPreset.name(), "maven");
    }

    #[test]
    fn env_for_maven_quiets_slf4j() {
        let env = env_for_maven();
        let opts = env.get("MAVEN_OPTS").map(String::as_str).unwrap_or("");
        assert!(
            opts.contains("org.slf4j.simpleLogger.defaultLogLevel=warn"),
            "MAVEN_OPTS missing slf4j override: {opts}"
        );
    }

    #[test]
    fn maven_binary_prefers_wrapper() {
        let td = tempdir().unwrap();
        let wrapper = td.path().join("mvnw");
        fs::write(&wrapper, b"#!/bin/sh\n").unwrap();
        let bin = maven_binary(td.path()).expect("wrapper picked");
        assert!(bin.ends_with("mvnw"), "got {bin}");
    }

    #[test]
    fn maven_binary_falls_back_to_system_mvn_if_present() {
        let td = tempdir().unwrap();
        let result = maven_binary(td.path());
        if which::which("mvn").is_ok() {
            assert_eq!(result.unwrap(), "mvn");
        } else {
            assert!(matches!(result, Err(VerifyError::ToolMissing(_))));
        }
    }

    #[tokio::test]
    #[ignore = "requires mvn/mvnw on PATH — opt in with --ignored"]
    async fn maven_preset_returns_tool_missing_when_neither_wrapper_nor_mvn() {
        if which::which("mvn").is_ok() {
            return;
        }
        let td = tempdir().unwrap();
        let err = MavenPreset
            .run(td.path(), Duration::from_secs(10))
            .await
            .expect_err("missing mvn should fail");
        assert!(matches!(err, VerifyError::ToolMissing(_)));
    }
}
