//! Ruby preset — `bundle install` → `bundle exec rspec` (or `rake test` fallback).
//!
//! Test phase selection:
//! - If a `spec/` directory exists → `bundle exec rspec`
//! - Else if a `Rakefile` exists   → `bundle exec rake test`
//! - Else                          → install-only verdict (no tests detected)
//!
//! `bundle` is mandatory. If it's not on PATH we return [`VerifyError::ToolMissing`]
//! so the orchestrator can surface a clean "install bundler" hint instead of an
//! opaque IO error. Mirrors the gradle/maven "tool missing" pattern.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::error::VerifyError;
use crate::run::VerifyVerdict;

use super::npm::run_phases;
use super::Preset;

/// Per-phase budget. The outer `timeout` argument is divided across up to 2 phases.
fn per_phase_timeout(total: Duration) -> Duration {
    let secs = (total.as_secs() / 2).max(1);
    Duration::from_secs(secs)
}

/// Env overrides applied to every Bundler invocation:
/// - `BUNDLE_SILENCE_ROOT_WARNING=1` quiets the "don't run as root" warning so
///   captured output focuses on real errors.
/// - `CI=1` puts most Ruby test runners (rspec, minitest) into non-interactive
///   mode and disables their TTY-only progress animations.
fn env_for_ruby() -> HashMap<String, String> {
    let mut e = HashMap::new();
    e.insert("BUNDLE_SILENCE_ROOT_WARNING".to_string(), "1".to_string());
    e.insert("CI".to_string(), "1".to_string());
    e
}

/// Pick the test-runner phase for a Ruby project under `cwd`.
///
/// Returned tuple is `(label, args_after_bundle)`. Returns `None` when no test
/// surface is detectable — the install phase still runs and yields a verdict.
fn pick_test_phase(cwd: &Path) -> Option<(String, Vec<String>)> {
    if cwd.join("spec").is_dir() {
        return Some((
            "bundle exec rspec".to_string(),
            vec!["exec".into(), "rspec".into()],
        ));
    }
    if cwd.join("Rakefile").exists() {
        return Some((
            "bundle exec rake test".to_string(),
            vec!["exec".into(), "rake".into(), "test".into()],
        ));
    }
    None
}

/// The Ruby preset. Drives Bundler + rspec/rake.
pub struct RubyPreset;

#[async_trait]
impl Preset for RubyPreset {
    fn name(&self) -> &'static str {
        "ruby"
    }

    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError> {
        if which::which("bundle").is_err() {
            return Err(VerifyError::ToolMissing("bundle".to_string()));
        }

        let phase_timeout = per_phase_timeout(timeout);

        let mut phases: Vec<(String, Vec<String>)> = Vec::with_capacity(2);
        phases.push(("bundle install".to_string(), vec!["install".into()]));
        if let Some(test_phase) = pick_test_phase(cwd) {
            phases.push(test_phase);
        }

        run_phases("bundle", &phases, cwd, phase_timeout, env_for_ruby()).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn preset_name_is_ruby() {
        assert_eq!(RubyPreset.name(), "ruby");
    }

    #[test]
    fn env_for_ruby_silences_root_warning_and_sets_ci() {
        let env = env_for_ruby();
        assert_eq!(
            env.get("BUNDLE_SILENCE_ROOT_WARNING").map(String::as_str),
            Some("1")
        );
        assert_eq!(env.get("CI").map(String::as_str), Some("1"));
    }

    #[test]
    fn per_phase_timeout_divides_total_by_two() {
        assert_eq!(per_phase_timeout(Duration::from_secs(120)).as_secs(), 60);
    }

    #[test]
    fn per_phase_timeout_floors_at_one_second() {
        assert_eq!(per_phase_timeout(Duration::from_secs(0)).as_secs(), 1);
        assert_eq!(per_phase_timeout(Duration::from_secs(1)).as_secs(), 1);
    }

    #[test]
    fn pick_test_phase_prefers_rspec_when_spec_dir_present() {
        let td = tempdir().unwrap();
        fs::create_dir(td.path().join("spec")).unwrap();
        let (label, args) = pick_test_phase(td.path()).expect("rspec picked");
        assert_eq!(label, "bundle exec rspec");
        assert_eq!(args, vec!["exec".to_string(), "rspec".to_string()]);
    }

    #[test]
    fn pick_test_phase_falls_back_to_rake_when_only_rakefile() {
        let td = tempdir().unwrap();
        fs::write(td.path().join("Rakefile"), b"task :test\n").unwrap();
        let (label, args) = pick_test_phase(td.path()).expect("rake picked");
        assert_eq!(label, "bundle exec rake test");
        assert_eq!(
            args,
            vec!["exec".to_string(), "rake".to_string(), "test".to_string()]
        );
    }

    #[test]
    fn pick_test_phase_prefers_spec_dir_over_rakefile() {
        let td = tempdir().unwrap();
        fs::create_dir(td.path().join("spec")).unwrap();
        fs::write(td.path().join("Rakefile"), b"task :test\n").unwrap();
        let (label, _) = pick_test_phase(td.path()).expect("rspec picked");
        assert_eq!(label, "bundle exec rspec");
    }

    #[test]
    fn pick_test_phase_returns_none_when_no_test_surface() {
        let td = tempdir().unwrap();
        assert!(pick_test_phase(td.path()).is_none());
    }

    #[tokio::test]
    async fn ruby_preset_returns_tool_missing_without_bundle() {
        if which::which("bundle").is_ok() {
            // We can't assert ToolMissing when bundle is installed; this is the
            // host-environment side of the contract. Just exit silently.
            return;
        }
        let td = tempdir().unwrap();
        let err = RubyPreset
            .run(td.path(), Duration::from_secs(5))
            .await
            .expect_err("missing bundle should fail");
        assert!(matches!(err, VerifyError::ToolMissing(_)));
    }

    #[tokio::test]
    #[ignore = "requires bundle/ruby on PATH and network — opt in with --ignored"]
    async fn ruby_preset_runs_against_minimal_project() {
        if which::which("bundle").is_err() {
            return;
        }
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("Gemfile"),
            "source \"https://rubygems.org\"\n",
        )
        .unwrap();
        let verdict = RubyPreset
            .run(td.path(), Duration::from_secs(120))
            .await
            .expect("ruby preset ran");
        // We don't assert all_passed because `bundle install` may fail in
        // sandboxed CI; we just assert the preset executed and produced a
        // structured verdict.
        assert!(!verdict.summary.is_empty());
    }
}
