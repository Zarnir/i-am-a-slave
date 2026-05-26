//! Go preset — `go build ./...` → `go test ./...` → `go vet ./...`.
//!
//! Go's module system fetches dependencies on demand, so there's no explicit
//! install phase. We run build, test, then vet in that order: a build failure
//! makes the later phases meaningless, and `go test` will usually surface the
//! issues vet catches anyway, but we run vet regardless for the lint signal.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::VerifyError;
use crate::run::VerifyVerdict;

use super::npm::run_phases;
use super::Preset;

fn per_phase_timeout(total: Duration) -> Duration {
    let secs = (total.as_secs() / 3).max(1);
    Duration::from_secs(secs)
}

fn env_for_go() -> HashMap<String, String> {
    let mut e = HashMap::new();
    e.insert("GOFLAGS".to_string(), "-mod=mod".to_string());
    e
}

/// The Go preset.
pub struct GoPreset;

#[async_trait]
impl Preset for GoPreset {
    fn name(&self) -> &'static str {
        "go"
    }

    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError> {
        if which::which("go").is_err() {
            return Err(VerifyError::ToolMissing("go".to_string()));
        }

        let phase_timeout = per_phase_timeout(timeout);

        let phases: Vec<(String, Vec<String>)> = vec![
            ("go build".into(), vec!["build".into(), "./...".into()]),
            ("go test".into(), vec!["test".into(), "./...".into()]),
            ("go vet".into(), vec!["vet".into(), "./...".into()]),
        ];

        run_phases("go", &phases, cwd, phase_timeout, env_for_go()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn preset_name_is_go() {
        assert_eq!(GoPreset.name(), "go");
    }

    #[test]
    fn per_phase_timeout_divides_total() {
        assert_eq!(per_phase_timeout(Duration::from_secs(120)).as_secs(), 40);
    }

    #[test]
    fn per_phase_timeout_floors_at_one_second() {
        assert_eq!(per_phase_timeout(Duration::from_secs(0)).as_secs(), 1);
    }

    #[tokio::test]
    #[ignore = "requires go on PATH — opt in with --ignored"]
    async fn go_preset_returns_tool_missing_without_go() {
        if which::which("go").is_ok() {
            return;
        }
        let td = tempdir().unwrap();
        let err = GoPreset
            .run(td.path(), Duration::from_secs(10))
            .await
            .expect_err("missing go should fail");
        assert!(matches!(err, VerifyError::ToolMissing(_)));
    }
}
