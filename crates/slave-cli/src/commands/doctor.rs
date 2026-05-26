//! `slave doctor` — health check the local environment.
//!
//! Returns exit 0 if all REQUIRED checks pass, 1 if any required check is red.
//! Warnings (yellows) do not fail the run.

use std::process::ExitCode;

use slave_agents::AgentRegistry;
use slave_persist::{GlobalPaths, ProjectPaths};
use slave_verify::{detect, Language};

use crate::error::CliError;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Severity {
    Ok,
    Warn,
    Fail,
}

struct Check {
    label: String,
    severity: Severity,
    detail: String,
}

pub async fn execute() -> Result<ExitCode, CliError> {
    let cwd = std::env::current_dir()?;
    let checks: Vec<Check> = vec![
        bin_check("claude", Severity::Warn),
        bin_check("opencode", Severity::Warn),
        bin_check("git", Severity::Fail),
        bin_check("gh", Severity::Warn),
        agents_check(),
        project_check(&cwd),
        stack_check(&cwd),
    ];

    print_table(&checks);

    let any_fail = checks.iter().any(|c| c.severity == Severity::Fail);
    if any_fail {
        Ok(ExitCode::from(1))
    } else {
        Ok(ExitCode::SUCCESS)
    }
}

fn bin_check(bin: &str, missing_severity: Severity) -> Check {
    match which::which(bin) {
        Ok(p) => Check {
            label: format!("bin `{bin}`"),
            severity: Severity::Ok,
            detail: p.display().to_string(),
        },
        Err(_) => Check {
            label: format!("bin `{bin}`"),
            severity: missing_severity,
            detail: "not on PATH".into(),
        },
    }
}

fn agents_check() -> Check {
    let cwd = std::env::current_dir().ok();
    let project_dir = cwd
        .as_ref()
        .map(|c| ProjectPaths::new(c).agents_dir())
        .filter(|p| p.is_dir());
    let global_dir = GlobalPaths::discover()
        .ok()
        .map(|g| g.agents_dir())
        .filter(|p| p.is_dir());
    let fallback_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.to_path_buf()))
        .and_then(|d| {
            let mut cur: Option<std::path::PathBuf> = Some(d);
            while let Some(p) = cur {
                let candidate = p.join("assets/agents");
                if candidate.is_dir() {
                    return Some(candidate);
                }
                cur = p.parent().map(|x| x.to_path_buf());
            }
            None
        });

    let user_choice = global_dir.clone().or(fallback_dir.clone());

    match AgentRegistry::load(project_dir.as_deref(), user_choice.as_deref()) {
        Ok(reg) => {
            let count = reg.agents().count();
            let source = if let Some(gd) = global_dir {
                format!("{} (global)", gd.display())
            } else if let Some(fb) = fallback_dir {
                format!("{} (dev fallback)", fb.display())
            } else if let Some(pd) = project_dir {
                format!("{} (project)", pd.display())
            } else {
                "(unknown source)".to_string()
            };
            Check {
                label: "agent registry".into(),
                severity: Severity::Ok,
                detail: format!("{count} agents loaded from {source}"),
            }
        }
        Err(e) => Check {
            label: "agent registry".into(),
            severity: Severity::Warn,
            detail: format!("could not load: {e}"),
        },
    }
}

fn project_check(cwd: &std::path::Path) -> Check {
    match ProjectPaths::discover(cwd) {
        Ok(p) => Check {
            label: "project (.slave/)".into(),
            severity: Severity::Ok,
            detail: p.root.display().to_string(),
        },
        Err(_) => Check {
            label: "project (.slave/)".into(),
            severity: Severity::Warn,
            detail: "no `.slave/` here or above (run `slave init`)".into(),
        },
    }
}

fn stack_check(cwd: &std::path::Path) -> Check {
    let profile = detect(cwd);
    let stack = match profile.primary_language {
        Language::Unknown => "no known stack markers".to_string(),
        other => format!("{other:?}"),
    };
    if profile.has_git {
        Check {
            label: "git repo".into(),
            severity: Severity::Ok,
            detail: format!("ok · stack: {stack}"),
        }
    } else {
        Check {
            label: "git repo".into(),
            severity: Severity::Warn,
            detail: format!("no .git in {} · stack: {stack}", cwd.display()),
        }
    }
}

fn print_table(checks: &[Check]) {
    let use_color = std::env::var_os("NO_COLOR").is_none();
    let label_w = checks.iter().map(|c| c.label.len()).max().unwrap_or(20);
    println!();
    println!("slave doctor");
    println!("{}", "-".repeat(label_w + 38));
    for c in checks {
        let (glyph, color_open) = match c.severity {
            Severity::Ok => ("ok  ", if use_color { "\x1b[1;32m" } else { "" }),
            Severity::Warn => ("warn", if use_color { "\x1b[1;33m" } else { "" }),
            Severity::Fail => ("fail", if use_color { "\x1b[1;31m" } else { "" }),
        };
        let reset = if use_color { "\x1b[0m" } else { "" };
        println!(
            "  {color_open}{glyph}{reset}  {label:<width$}  {detail}",
            label = c.label,
            width = label_w,
            detail = c.detail,
        );
    }
    println!();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_check_missing_returns_correct_severity() {
        let c = bin_check("definitely-not-a-real-binary-xyz123", Severity::Warn);
        assert_eq!(c.severity, Severity::Warn);
        let c = bin_check("definitely-not-a-real-binary-xyz123", Severity::Fail);
        assert_eq!(c.severity, Severity::Fail);
    }

    #[test]
    fn print_table_does_not_panic() {
        let checks = vec![
            Check { label: "x".into(), severity: Severity::Ok, detail: "yes".into() },
            Check { label: "y".into(), severity: Severity::Warn, detail: "kinda".into() },
            Check { label: "z".into(), severity: Severity::Fail, detail: "no".into() },
        ];
        print_table(&checks);
    }
}
