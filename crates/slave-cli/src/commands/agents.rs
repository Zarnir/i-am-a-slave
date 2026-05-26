//! `slave agents` — inspect / customise agent prompts.
//!
//! `list`  : enumerate every agent the registry would load (project ▸ user ▸ dev)
//! `show`  : print the agent's frontmatter and first lines of its body
//! `edit`  : open `$EDITOR` on `.slave/agents/<name>.md`, creating it from the
//!           upstream default the first time so the user has a real starting point.

use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::Subcommand;
use slave_agents::AgentRegistry;
use slave_persist::{write_atomic, GlobalPaths, ProjectPaths};

use crate::error::CliError;

const SHOW_BODY_LINES: usize = 20;

#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// List loaded agents and their descriptions.
    List,
    /// Print the frontmatter and first lines of the named agent.
    Show { name: String },
    /// Open `$EDITOR` on the project-local override for the named agent.
    Edit { name: String },
}

pub async fn execute(action: Action) -> Result<ExitCode, CliError> {
    let cwd = std::env::current_dir()?;
    // For `list` and `show` we tolerate a missing project (read-only ops).
    // For `edit` we require .slave/ so the override has a home.
    let paths = ProjectPaths::discover(&cwd).ok();

    match action {
        Action::List => list(paths.as_ref()),
        Action::Show { name } => show(paths.as_ref(), &name),
        Action::Edit { name } => {
            let paths = paths.ok_or_else(|| {
                CliError::from(anyhow::anyhow!(
                    "no `.slave/` directory found at or above {} (run `slave init` first)",
                    cwd.display()
                ))
            })?;
            edit(&paths, &name)
        }
    }
}

fn list(paths: Option<&ProjectPaths>) -> Result<ExitCode, CliError> {
    let registry = load_registry(paths)?;

    let mut agents: Vec<(&str, &str)> = registry
        .agents()
        .map(|a| (a.fm.name.as_str(), a.fm.description.as_str()))
        .collect();
    agents.sort_by_key(|(n, _)| *n);

    let use_color = std::env::var_os("NO_COLOR").is_none();
    let bold = if use_color { "\x1b[1m" } else { "" };
    let dim = if use_color { "\x1b[2m" } else { "" };
    let reset = if use_color { "\x1b[0m" } else { "" };
    let width = agents.iter().map(|(n, _)| n.len()).max().unwrap_or(8);

    println!("{bold}{:<width$}  description{reset}", "name", width = width);
    for (name, desc) in agents {
        println!("  {name:<width$}  {dim}{desc}{reset}");
    }
    Ok(ExitCode::SUCCESS)
}

fn show(paths: Option<&ProjectPaths>, name: &str) -> Result<ExitCode, CliError> {
    let registry = load_registry(paths)?;
    let def = registry
        .get(name)
        .ok_or_else(|| CliError::from(anyhow::anyhow!("no agent named `{name}`")))?;

    println!("---");
    println!("name = {:?}", def.fm.name);
    println!("description = {:?}", def.fm.description);
    if !def.fm.allowed_tools.is_empty() {
        println!("allowed_tools = {:?}", def.fm.allowed_tools);
    }
    if !def.fm.edit_allowlist.is_empty() {
        println!("edit_allowlist = {:?}", def.fm.edit_allowlist);
    }
    println!("max_retries = {}", def.fm.max_retries);
    println!("timeout_seconds = {}", def.fm.timeout_seconds);
    if let Some(b) = def.fm.soft_budget_usd {
        println!("soft_budget_usd = \"{b}\"");
    }
    println!("---");

    let total_lines = def.body_template.lines().count();
    for (i, line) in def.body_template.lines().take(SHOW_BODY_LINES).enumerate() {
        println!("{line}");
        if i + 1 == SHOW_BODY_LINES {
            let remaining = total_lines.saturating_sub(SHOW_BODY_LINES);
            if remaining > 0 {
                println!("... ({remaining} more lines — open the source to see the full body)");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn edit(paths: &ProjectPaths, name: &str) -> Result<ExitCode, CliError> {
    let agents_dir = paths.agents_dir();
    std::fs::create_dir_all(&agents_dir).map_err(|e| {
        CliError::from(anyhow::anyhow!("create {}: {e}", agents_dir.display()))
    })?;
    let target = agents_dir.join(format!("{name}.md"));

    if !target.exists() {
        let source = locate_default(name)?;
        let body = std::fs::read(&source).map_err(|e| {
            CliError::from(anyhow::anyhow!("read default {}: {e}", source.display()))
        })?;
        write_atomic(&target, &body)
            .map_err(|e| CliError::from(anyhow::anyhow!("write {}: {e}", target.display())))?;
        eprintln!(
            "seeded override at {} from {}",
            target.display(),
            source.display()
        );
    }

    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| "vi".into());
    let status = Command::new(&editor)
        .arg(&target)
        .status()
        .map_err(|e| CliError::from(anyhow::anyhow!("spawn editor `{editor}`: {e}")))?;
    if !status.success() {
        return Err(CliError::from(anyhow::anyhow!(
            "editor `{editor}` exited with non-zero status: {status}"
        )));
    }
    Ok(ExitCode::SUCCESS)
}

/// Build a registry using the same project/global/dev-fallback discovery rules as
/// `slave run` (`commands/run.rs::load_registry`). Centralising here keeps the
/// override semantics consistent across commands.
fn load_registry(paths: Option<&ProjectPaths>) -> Result<AgentRegistry, CliError> {
    let project_dir = paths.map(|p| p.agents_dir()).filter(|p| p.is_dir());
    let global = GlobalPaths::discover().ok();
    let global_dir = global
        .as_ref()
        .map(|g| g.agents_dir())
        .filter(|p| p.is_dir());
    let fallback = dev_fallback_agents_dir();
    let fallback_dir = fallback.filter(|p| p.is_dir());

    let user_choice = global_dir.or(fallback_dir);

    AgentRegistry::load(project_dir.as_deref(), user_choice.as_deref())
        .map_err(|e| CliError::from(anyhow::anyhow!("load agent registry: {e}")))
}

/// Locate an agent default on disk so `edit` can seed the project override.
/// Precedence: global override dir, then the workspace dev fallback. If
/// nothing is found we write a minimal stub so the user has SOMETHING to edit.
fn locate_default(name: &str) -> Result<PathBuf, CliError> {
    let candidates = [
        GlobalPaths::discover()
            .ok()
            .map(|g| g.agents_dir().join(format!("{name}.md"))),
        dev_fallback_agents_dir().map(|d| d.join(format!("{name}.md"))),
    ];
    for c in candidates.into_iter().flatten() {
        if c.is_file() {
            return Ok(c);
        }
    }
    // Last-resort: synthesize a minimal stub the user can flesh out.
    let stub_path = std::env::temp_dir().join(format!("slave-stub-{name}.md"));
    let stub = format!(
        "---\nname = \"{name}\"\ndescription = \"TODO: describe `{name}`\"\nallowed_tools = []\nedit_allowlist = []\n---\n\n# {name}\n\nReplace this stub with the agent's instructions.\n"
    );
    std::fs::write(&stub_path, stub)
        .map_err(|e| CliError::from(anyhow::anyhow!("write stub: {e}")))?;
    Ok(stub_path)
}

/// Walk up from the current binary looking for `assets/agents/`. Mirrors the dev
/// fallback used by `commands/run.rs` so behaviour matches what `slave run` sees.
fn dev_fallback_agents_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut cur: Option<PathBuf> = exe.parent().map(|p| p.to_path_buf());
    while let Some(p) = cur {
        let candidate = p.join("assets/agents");
        if candidate.is_dir() {
            return Some(candidate);
        }
        cur = p.parent().map(|x| x.to_path_buf());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::Path;

    fn write_agent(dir: &Path, name: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let mut f = std::fs::File::create(dir.join(format!("{name}.md"))).unwrap();
        let doc = format!(
            "---\nname = \"{name}\"\ndescription = \"d-{name}\"\nallowed_tools = [\"Read\"]\nedit_allowlist = [\"**\"]\nmax_retries = 1\ntimeout_seconds = 60\n---\n{body}"
        );
        f.write_all(doc.as_bytes()).unwrap();
    }

    #[test]
    fn list_renders_loaded_agents() {
        let td = tempfile::tempdir().unwrap();
        let proj_root = td.path().join("proj");
        let agents = proj_root.join(".slave/agents");
        write_agent(&agents, "make", "body line 1\nbody line 2\n");
        let paths = ProjectPaths::new(proj_root);
        list(Some(&paths)).unwrap();
    }

    #[test]
    fn show_prints_known_agent_and_errors_on_unknown() {
        let td = tempfile::tempdir().unwrap();
        let proj_root = td.path().join("proj");
        let agents = proj_root.join(".slave/agents");
        write_agent(&agents, "make", "body line 1\nbody line 2\n");
        let paths = ProjectPaths::new(proj_root);
        show(Some(&paths), "make").unwrap();
        let err = show(Some(&paths), "nope").unwrap_err();
        assert!(err.to_string().contains("no agent named"));
    }

    #[test]
    fn locate_default_falls_back_to_stub() {
        // A dev build with `assets/agents/` would shadow this; we only assert
        // the function NEVER returns Err for a fresh name.
        let unique = format!("__test_agent_{}", std::process::id());
        let p = locate_default(&unique).unwrap();
        assert!(p.is_file());
    }
}
