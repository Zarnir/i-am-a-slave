//! Per-story execution future: TEST → MAKE → VERIFY → SCOPE AUDIT → COMMIT + MERGE.
//!
//! M6 invokes this serially from `loop_.rs::drive`. In M9 it will be spawned as a
//! parallel future, gated by the scheduler — but the per-story algorithm itself
//! does not change.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use globset::{Glob, GlobSetBuilder};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use slave_agents::AgentRegistry;
use slave_core::{BudgetTracker, Story};
use slave_persist::ProjectPaths;
use slave_runner::{OutputFormat, RunRequest, Runner, RunnerEvent};
use slave_vcs::{self, changed_files, worktree, Repo, SerializedMerger};
use slave_verify::{detect, presets, VerifyVerdict};

use crate::error::OrchError;

/// Outcome of a single story future.
#[derive(Debug, Clone)]
pub enum StoryResult {
    /// All phases passed; the named commit has been merged into the feature branch.
    Done { commit_sha: String },
    /// The story stalled and the orchestrator must escalate to a human operator.
    Rfc { reason: String },
}

/// All the per-story machinery the worker needs, packaged so `Orchestrator` can
/// pass everything it owns through a single struct instead of a 9-arg call.
pub struct StoryRunCtx<'a> {
    pub paths: &'a ProjectPaths,
    pub repo: &'a Repo,
    pub registry: &'a AgentRegistry,
    pub runner: &'a dyn Runner,
    pub merger: &'a SerializedMerger,
    pub budget: &'a BudgetTracker,
    pub max_attempts: u8,
    pub feature_branch: &'a str,
    pub stack_summary: &'a str,
    /// Per-agent invocation wall clock. 600s matches the default runner timeout.
    pub agent_timeout: Duration,
    /// Wall clock for the verify preset call.
    pub verify_timeout: Duration,
}

/// Drive one story end-to-end. Returns `Done` on success, `Rfc` on any failure
/// that should be surfaced to the operator (budget, scope audit exceeded,
/// repeated verify failures, etc.).
pub async fn run_story(
    ctx: &StoryRunCtx<'_>,
    story: &Story,
    sprint_idx: u32,
) -> Result<StoryResult, OrchError> {
    info!(story = %story.id, sprint = sprint_idx, "starting story");

    let worktree_path = ctx.paths.worktree_for(sprint_idx, story.id.as_str());
    let branch = format!("slave/{:02}/{}", sprint_idx, story.id);

    ensure_worktree(ctx.repo, &branch, &worktree_path).await?;

    let mut last_feedback: Option<String> = None;

    for attempt in 0..ctx.max_attempts {
        debug!(attempt, story = %story.id, "attempt");

        // ---- 1. TEST phase --------------------------------------------------
        let test_ctx = build_story_context(story, ctx.stack_summary, last_feedback.as_deref());
        let test_prompt = render_with_at_marker(ctx.registry, "test", &test_ctx)?;
        if let Some(rfc) = charge_or_rfc(ctx.budget, run_one(ctx, &test_prompt, &worktree_path).await?)? {
            return Ok(rfc);
        }

        // ---- 2. MAKE phase --------------------------------------------------
        let make_ctx = build_story_context(story, ctx.stack_summary, last_feedback.as_deref());
        let make_prompt = render_with_at_marker(ctx.registry, "make", &make_ctx)?;
        if let Some(rfc) = charge_or_rfc(ctx.budget, run_one(ctx, &make_prompt, &worktree_path).await?)? {
            return Ok(rfc);
        }

        // ---- 3. VERIFY phase (real toolchain) -------------------------------
        let verdict = match run_verify(&worktree_path, ctx.verify_timeout).await {
            Ok(Some(v)) => v,
            Ok(None) => {
                // No preset for this stack — treat as pass so M6 doesn't block on
                // unsupported languages. M15 will fill in more presets.
                warn!(story = %story.id, "no verify preset for stack; treating as pass");
                VerifyVerdict {
                    all_passed: true,
                    summary: "no preset; skipped".into(),
                    stdout: String::new(),
                    stderr: String::new(),
                    duration: Duration::from_secs(0),
                    exit_code: 0,
                }
            }
            Err(e) => {
                last_feedback = Some(format!("verify error: {e}"));
                if attempt + 1 < ctx.max_attempts {
                    continue;
                }
                return Ok(StoryResult::Rfc {
                    reason: format!(
                        "verify errored after {} attempts: {}",
                        ctx.max_attempts, e
                    ),
                });
            }
        };

        if !verdict.all_passed {
            last_feedback = Some(format!(
                "verify failed (exit {}): {}",
                verdict.exit_code,
                truncate(&verdict.summary, 200)
            ));
            if attempt + 1 < ctx.max_attempts {
                continue;
            }
            return Ok(StoryResult::Rfc {
                reason: format!(
                    "verify failed after {} attempts: {}",
                    ctx.max_attempts,
                    truncate(&verdict.summary, 200)
                ),
            });
        }

        // ---- 4. SCOPE AUDIT -------------------------------------------------
        let changed = changed_files(&worktree_path).await?;
        let out_of_scope = scope_violations(&changed, &story.files_to_touch)?;
        if !out_of_scope.is_empty() {
            let oos: Vec<String> = out_of_scope.iter().map(|p| p.display().to_string()).collect();
            last_feedback = Some(format!(
                "scope audit: files outside files_to_touch: {}",
                oos.join(", ")
            ));
            if attempt + 1 < ctx.max_attempts {
                continue;
            }
            return Ok(StoryResult::Rfc {
                reason: format!("scope audit exceeded retries; out-of-scope: {}", oos.join(", ")),
            });
        }

        // ---- 5. COMMIT + MERGE ---------------------------------------------
        let commit_ctx = build_story_context(story, ctx.stack_summary, last_feedback.as_deref());
        let commit_prompt = render_with_at_marker(ctx.registry, "commit", &commit_ctx)
            .unwrap_or_else(|_| format!("@commit story {} on sprint {}", story.id, sprint_idx));
        let commit_outcome = run_one(ctx, &commit_prompt, &worktree_path).await?;
        let _ = ctx.budget.charge(commit_outcome.cost_usd);
        let commit_msg = extract_commit_message(&commit_outcome.final_text, story);

        commit_all(&worktree_path, &commit_msg).await?;

        let merge_outcome = ctx.merger.merge(ctx.repo, &branch, ctx.feature_branch).await?;
        info!(
            story = %story.id,
            sha = %merge_outcome.commit_sha,
            "story merged"
        );
        return Ok(StoryResult::Done { commit_sha: merge_outcome.commit_sha });
    }

    // Loop body always returns; the only way out is via the loop.
    unreachable!("run_story loop exhausted without explicit return")
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

async fn ensure_worktree(repo: &Repo, branch: &str, dest: &Path) -> Result<(), OrchError> {
    if dest.exists() {
        // Already there from a previous run — best-effort prune of stale metadata
        // and trust the existing checkout. We don't blow it away because the user
        // may want to inspect prior failures.
        let _ = worktree::prune(repo).await;
        return Ok(());
    }
    worktree::add(repo, branch, dest).await?;
    Ok(())
}

fn build_story_context(story: &Story, stack: &str, feedback: Option<&str>) -> Value {
    json!({
        "story": story_to_json(story),
        "stack": stack,
        "feedback": feedback,
    })
}

fn story_to_json(story: &Story) -> Value {
    json!({
        "id": story.id,
        "epic": story.epic,
        "title": story.title,
        "acceptance": story.acceptance,
        "files_to_touch": story.files_to_touch,
        "depends_on": story.depends_on,
    })
}

/// Render an agent prompt, falling back to a minimal `@<name>` stub when the
/// registry does not have the named agent (M6 only requires test/make on disk;
/// commit + guard are wired in M8). The stub still contains the `@name` marker
/// so the `MockRunner` can match it.
fn render_with_at_marker(
    registry: &AgentRegistry,
    name: &str,
    ctx: &Value,
) -> Result<String, OrchError> {
    match registry.render(name, ctx) {
        Ok(p) => Ok(format!("@{name}\n{}", p.prompt)),
        Err(slave_agents::AgentsError::PromptNotFound(_)) => Ok(format!(
            "@{name}\n(no prompt template registered — synthesized stub)\n{}",
            serde_json::to_string_pretty(ctx).unwrap_or_default()
        )),
        Err(e) => Err(e.into()),
    }
}

/// Run a single agent invocation, draining the event channel concurrently.
async fn run_one(
    ctx: &StoryRunCtx<'_>,
    prompt: &str,
    cwd: &Path,
) -> Result<slave_runner::RunOutcome, OrchError> {
    let (tx, mut rx) = mpsc::channel::<RunnerEvent>(64);
    let drainer = tokio::spawn(async move {
        while rx.recv().await.is_some() {
            // Future: forward to telemetry. For M6 we just keep the channel drained.
        }
    });

    let remaining = ctx.budget.snapshot().remaining();
    let req = RunRequest {
        prompt: prompt.to_string(),
        cwd: cwd.to_path_buf(),
        allowed_tools: vec![],
        output_format: OutputFormat::StreamJson,
        max_turns: 25,
        timeout: ctx.agent_timeout,
        session_id: None,
        remaining_budget_usd: remaining,
        event_tx: tx,
        extra_env: HashMap::new(),
    };
    let outcome = ctx.runner.run(req).await?;
    // Closing tx happens when `req` is dropped; the spawned drainer exits.
    let _ = drainer.await;
    Ok(outcome)
}

/// Charge the outcome's cost against the shared budget; on overflow return an
/// `Rfc` `StoryResult` for the caller to short-circuit on.
fn charge_or_rfc(
    budget: &BudgetTracker,
    outcome: slave_runner::RunOutcome,
) -> Result<Option<StoryResult>, OrchError> {
    match budget.charge(outcome.cost_usd) {
        Ok(_) => Ok(None),
        Err(slave_core::CoreError::BudgetExceeded { spent, cap }) => Ok(Some(StoryResult::Rfc {
            reason: format!("budget exceeded mid-story: spent {spent}, cap {cap}"),
        })),
        Err(other) => Err(other.into()),
    }
}

async fn run_verify(
    cwd: &Path,
    timeout: Duration,
) -> Result<Option<VerifyVerdict>, slave_verify::VerifyError> {
    let profile = detect(cwd);
    let preset = match presets::for_stack(&profile) {
        Some(p) => p,
        None => return Ok(None),
    };
    Ok(Some(preset.run(cwd, timeout).await?))
}

/// Return the subset of `changed` that doesn't match any glob in `allow`.
fn scope_violations(changed: &[PathBuf], allow: &[String]) -> Result<Vec<PathBuf>, OrchError> {
    let mut gb = GlobSetBuilder::new();
    for pat in allow {
        gb.add(Glob::new(pat)?);
    }
    let set = gb.build()?;
    Ok(changed.iter().filter(|p| !set.is_match(p)).cloned().collect())
}

/// Stage everything and commit. Always uses `--allow-empty` so a story that
/// effectively produced no diff (rare; usually a deliberate no-op) still
/// records a marker commit so the merge has something to FF over.
async fn commit_all(cwd: &Path, msg: &str) -> Result<(), OrchError> {
    // git add -A
    let out = tokio::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(cwd)
        .output()
        .await?;
    if !out.status.success() {
        return Err(OrchError::Vcs(slave_vcs::VcsError::GitCommandFailed {
            cmd: "git add -A".into(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            exit_code: out.status.code().unwrap_or(-1),
        }));
    }

    // git commit -m <msg> --allow-empty
    let out = tokio::process::Command::new("git")
        .args(["commit", "--allow-empty", "-m", msg])
        .current_dir(cwd)
        .output()
        .await?;
    if !out.status.success() {
        return Err(OrchError::Vcs(slave_vcs::VcsError::GitCommandFailed {
            cmd: format!("git commit -m {msg:?}"),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            exit_code: out.status.code().unwrap_or(-1),
        }));
    }
    Ok(())
}

/// Extract a single-line commit message from the @commit agent's output. If
/// the agent returns JSON like `{"message":"feat: …"}` we honour it; otherwise
/// we take the first non-empty line of the agent's final text. Fallback is a
/// generic message keyed off the story id.
fn extract_commit_message(text: &str, story: &Story) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        if let Some(m) = v.get("message").and_then(Value::as_str) {
            if !m.trim().is_empty() {
                return m.trim().to_string();
            }
        }
    }
    if let Some(line) = text.lines().map(str::trim).find(|l| !l.is_empty()) {
        return line.to_string();
    }
    format!("feat({}): {}", story.id, story.title)
}

fn truncate(s: &str, n: usize) -> String {
    if s.len() <= n {
        s.to_string()
    } else {
        format!("{}…", &s[..n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(id: &str, files: &[&str]) -> Story {
        Story {
            id: id.into(),
            epic: "E-1".into(),
            title: "test story".into(),
            acceptance: vec![],
            files_to_touch: files.iter().map(|s| s.to_string()).collect(),
            depends_on: vec![],
        }
    }

    #[test]
    fn scope_violations_finds_out_of_scope_files() {
        let changed = vec![PathBuf::from("src/lib.rs"), PathBuf::from("Cargo.toml")];
        let allow = vec!["src/**".to_string()];
        let bad = scope_violations(&changed, &allow).unwrap();
        assert_eq!(bad, vec![PathBuf::from("Cargo.toml")]);
    }

    #[test]
    fn scope_violations_empty_when_all_match() {
        let changed = vec![PathBuf::from("src/lib.rs"), PathBuf::from("src/foo.rs")];
        let allow = vec!["src/**".to_string()];
        assert!(scope_violations(&changed, &allow).unwrap().is_empty());
    }

    #[test]
    fn extract_commit_message_from_json() {
        let s = story("S-1", &[]);
        let msg = extract_commit_message(r#"{"message":"feat: add login"}"#, &s);
        assert_eq!(msg, "feat: add login");
    }

    #[test]
    fn extract_commit_message_first_line_fallback() {
        let s = story("S-1", &[]);
        let msg = extract_commit_message("feat: tweak\n\ndetails", &s);
        assert_eq!(msg, "feat: tweak");
    }

    #[test]
    fn extract_commit_message_generic_fallback() {
        let s = story("S-7", &[]);
        let msg = extract_commit_message("", &s);
        assert!(msg.contains("S-7"));
    }

    #[test]
    fn truncate_short_string_unchanged() {
        assert_eq!(truncate("hi", 5), "hi");
        assert_eq!(truncate("0123456789", 4), "0123…");
    }
}
