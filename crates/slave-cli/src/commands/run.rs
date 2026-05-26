//! `slave run` — load spec.lock.json, construct the Orchestrator, drive to halt.

use std::process::ExitCode;
use std::str::FromStr;

use rust_decimal::Decimal;

use slave_agents::AgentRegistry;
use slave_core::Spec;
use slave_orchestrator::{Orchestrator, OrchestratorConfig};
use slave_persist::{GlobalPaths, ProjectPaths};
use slave_runner::{build_runner, RuntimeConfig};

use crate::config::{resolve_runtime_kind, Config};
use crate::error::CliError;
use crate::log_mode;

#[derive(Debug, Clone)]
pub struct Args {
    pub max_cost: Option<String>,
    pub parallel: u32,
    pub runtime: Option<String>,
}

pub async fn execute(args: Args) -> Result<ExitCode, CliError> {
    let cwd = std::env::current_dir()?;
    let paths = ProjectPaths::discover(&cwd).map_err(|_| {
        CliError::from(anyhow::anyhow!(
            "no `.slave/` directory found at or above {} (run `slave init` first)",
            cwd.display()
        ))
    })?;

    let spec = load_spec(&paths)?;

    let cfg = Config::load_or_default()?;

    let runtime_kind = resolve_runtime_kind(args.runtime.as_deref(), &cfg)?;
    let mut rt_cfg = RuntimeConfig { kind: runtime_kind.clone(), ..Default::default() };
    if let Some(b) = cfg.claude.bin.as_ref() {
        if runtime_kind == slave_runner::RuntimeKind::ClaudeCli {
            rt_cfg.bin = Some(b.clone());
        }
    }
    if let Some(b) = cfg.opencode.bin.as_ref() {
        if runtime_kind == slave_runner::RuntimeKind::OpenCodeCli {
            rt_cfg.bin = Some(b.clone());
        }
    }

    let runner = build_runner(&rt_cfg)
        .map_err(|e| CliError::from(anyhow::anyhow!("runtime `{runtime_kind}`: {e}")))?;

    let registry = load_registry(&paths)?;

    let max_cost = resolve_max_cost(args.max_cost.as_deref(), &cfg)?;

    let mut orch_cfg = OrchestratorConfig::new(paths.root.clone());
    orch_cfg.parallel = args.parallel.max(1);
    orch_cfg.max_cost_usd = max_cost;
    if let Some(ma) = cfg.project_defaults.max_attempts {
        orch_cfg.max_attempts = ma;
    }

    let total_sprints = spec.sprints.len() as u32;
    let project_name = spec.project_name.clone();

    let mut orch = Orchestrator::load_or_init(orch_cfg, runner, registry, spec)
        .map_err(|e| CliError::from(anyhow::anyhow!("init orchestrator: {e}")))?;

    let current_sprint = match orch.current_state() {
        slave_core::State::SprintPlanning { sprint_idx } => *sprint_idx + 1,
        slave_core::State::SprintRunning { sprint_idx, .. } => *sprint_idx + 1,
        slave_core::State::SprintRetro { sprint_idx } => *sprint_idx + 1,
        slave_core::State::ReleaseNotes { sprint_idx } => *sprint_idx + 1,
        _ => 1,
    };
    log_mode::print_banner(&project_name, current_sprint, total_sprints.max(1));

    tracing::info!(runtime = %runtime_kind, parallel = args.parallel, "starting run");

    match orch.run_to_done().await {
        Ok(()) => {
            let pf = orch.progress();
            let spent = pf.budget.spent_usd.to_string();
            let cap = pf.budget.cap_usd.to_string();
            log_mode::print_summary(pf.state.kind(), &spent, &cap);
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => Err(friendly_orch_error(e)),
    }
}

fn load_spec(paths: &ProjectPaths) -> Result<Spec, CliError> {
    let lock = paths.spec_lock();
    if !lock.exists() {
        return Err(CliError::from(anyhow::anyhow!(
            "missing {} — run `slave init` first",
            lock.display()
        )));
    }
    let raw = std::fs::read_to_string(&lock)
        .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", lock.display())))?;
    let spec: Spec = serde_json::from_str(&raw)
        .map_err(|e| CliError::from(anyhow::anyhow!("parse {}: {e}", lock.display())))?;
    Ok(spec)
}

fn load_registry(paths: &ProjectPaths) -> Result<AgentRegistry, CliError> {
    let project_dir = paths.agents_dir();
    let global = GlobalPaths::discover().ok();
    let global_dir = global.as_ref().map(|g| g.agents_dir());

    let project_opt = if project_dir.is_dir() { Some(project_dir.as_path()) } else { None };
    let global_opt = global_dir.as_deref().filter(|p| p.is_dir());

    // Dev fallback: walk up from the binary looking for `assets/agents/`.
    let fallback = std::env::current_exe()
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
    let fallback_opt = fallback.as_deref().filter(|p| p.is_dir());

    let user_choice = global_opt.or(fallback_opt);

    AgentRegistry::load(project_opt, user_choice)
        .map_err(|e| CliError::from(anyhow::anyhow!("load agent registry: {e}")))
}

fn resolve_max_cost(cli: Option<&str>, cfg: &Config) -> Result<Decimal, CliError> {
    if let Some(s) = cli {
        return Decimal::from_str(s)
            .map_err(|e| CliError::from(anyhow::anyhow!("--max-cost `{s}`: {e}")));
    }
    if let Some(s) = cfg.budget.default_cap_usd.as_deref() {
        return Decimal::from_str(s)
            .map_err(|e| CliError::from(anyhow::anyhow!("config budget.default_cap_usd `{s}`: {e}")));
    }
    Ok(Decimal::from(25))
}

fn friendly_orch_error(e: slave_orchestrator::OrchError) -> CliError {
    use slave_orchestrator::OrchError as O;
    let msg = match &e {
        O::BudgetExceeded { spent, cap } => {
            format!("budget exceeded: spent ${spent}, cap ${cap}. Raise --max-cost or `slave resume` after topping up.")
        }
        O::RfcRaised(reason) => format!("RFC raised — needs human review: {reason}"),
        O::LockHeld(holder) => format!("another `slave` process holds the lock ({holder})"),
        O::MissingSpec(p) => format!("missing spec at {} — run `slave init`", p.display()),
        _ => format!("orchestrator: {e}"),
    };
    CliError::from(anyhow::Error::from(e).context(msg))
}
