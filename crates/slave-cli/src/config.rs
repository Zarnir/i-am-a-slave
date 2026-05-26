//! Global config (`~/.config/slave/config.toml`) loader + runtime resolver.
//!
//! All fields are optional. Missing config file = use built-in defaults.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use slave_persist::GlobalPaths;
use slave_runner::RuntimeKind;

use crate::error::CliError;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub claude: ClaudeCfg,
    #[serde(default)]
    pub opencode: OpenCodeCfg,
    #[serde(default)]
    pub runtime: RuntimeSection,
    #[serde(default)]
    pub budget: BudgetCfg,
    #[serde(default)]
    pub project_defaults: ProjectDefaults,
    #[serde(default)]
    pub ui: UiCfg,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ClaudeCfg {
    /// Override the discovered `claude` binary path.
    pub bin: Option<PathBuf>,
    /// Default model identifier (e.g. `claude-sonnet-4-6`).
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OpenCodeCfg {
    pub bin: Option<PathBuf>,
    pub model: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RuntimeSection {
    /// `"claude" | "opencode" | "sdk" | "mock"`. Lowest-precedence input to
    /// [`resolve_runtime_kind`].
    pub kind: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BudgetCfg {
    pub default_cap_usd: Option<String>,
    pub warn_pct: Option<u8>,
}

impl Default for BudgetCfg {
    fn default() -> Self {
        Self { default_cap_usd: Some("25.00".into()), warn_pct: Some(70) }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectDefaults {
    pub parallel: Option<u32>,
    pub max_attempts: Option<u8>,
}

impl Default for ProjectDefaults {
    fn default() -> Self {
        Self { parallel: Some(1), max_attempts: Some(3) }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UiCfg {
    /// Auto = honour terminal capability + NO_COLOR. Always/Never override.
    pub color: Option<String>,
}

impl Default for UiCfg {
    fn default() -> Self { Self { color: Some("auto".into()) } }
}

impl Config {
    /// Load `~/.config/slave/config.toml`. Missing file = defaults.
    pub fn load_or_default() -> Result<Self, CliError> {
        let g = match GlobalPaths::discover() {
            Ok(g) => g,
            Err(_) => return Ok(Self::default()),
        };
        let path = g.config_toml();
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(&path)
            .map_err(|e| CliError::from(anyhow::anyhow!("read {}: {e}", path.display())))?;
        let cfg: Config = toml::from_str(&raw)
            .map_err(|e| CliError::from(anyhow::anyhow!("parse {}: {e}", path.display())))?;
        Ok(cfg)
    }
}

/// Resolve runtime kind precedence: CLI flag > `SLAVE_RUNTIME` env > config > autodetect.
///
/// Autodetect prefers `claude`, then `opencode`. If neither is on PATH and no
/// override was supplied, returns an error.
pub fn resolve_runtime_kind(cli_flag: Option<&str>, cfg: &Config) -> Result<RuntimeKind, CliError> {
    let from_str = |s: &str| -> Result<RuntimeKind, CliError> {
        match s {
            "claude" | "claude_cli" => Ok(RuntimeKind::ClaudeCli),
            "opencode" | "opencode_cli" => Ok(RuntimeKind::OpenCodeCli),
            "sdk" | "anthropic_sdk" => Ok(RuntimeKind::AnthropicSdk),
            "mock" => Ok(RuntimeKind::Mock),
            "host-rpc" | "host_rpc" => Ok(RuntimeKind::HostRpc),
            other => Err(CliError::from(anyhow::anyhow!(
                "unknown runtime `{other}` (expected: claude|opencode|sdk|mock)"
            ))),
        }
    };

    if let Some(flag) = cli_flag {
        return from_str(flag);
    }
    if let Ok(env_val) = std::env::var("SLAVE_RUNTIME") {
        if !env_val.is_empty() {
            return from_str(&env_val);
        }
    }
    if let Some(kind) = cfg.runtime.kind.as_deref() {
        return from_str(kind);
    }
    if which::which("claude").is_ok() {
        return Ok(RuntimeKind::ClaudeCli);
    }
    if which::which("opencode").is_ok() {
        return Ok(RuntimeKind::OpenCodeCli);
    }
    Err(CliError::from(anyhow::anyhow!(
        "no runtime available: neither `claude` nor `opencode` is on PATH, and no config/env override was supplied"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_sane() {
        let c = Config::default();
        assert_eq!(c.budget.warn_pct, Some(70));
        assert_eq!(c.project_defaults.parallel, Some(1));
        assert_eq!(c.ui.color.as_deref(), Some("auto"));
    }

    #[test]
    fn resolve_prefers_cli_flag_over_everything() {
        let cfg = Config {
            runtime: RuntimeSection { kind: Some("opencode".into()) },
            ..Config::default()
        };
        let kind = resolve_runtime_kind(Some("mock"), &cfg).unwrap();
        assert_eq!(kind, RuntimeKind::Mock);
    }

    #[test]
    fn resolve_uses_config_when_no_cli_flag() {
        std::env::remove_var("SLAVE_RUNTIME");
        let cfg = Config {
            runtime: RuntimeSection { kind: Some("mock".into()) },
            ..Config::default()
        };
        let kind = resolve_runtime_kind(None, &cfg).unwrap();
        assert_eq!(kind, RuntimeKind::Mock);
    }

    #[test]
    fn resolve_rejects_unknown_kind() {
        let cfg = Config::default();
        let err = resolve_runtime_kind(Some("frobnicate"), &cfg).unwrap_err();
        assert!(err.to_string().contains("unknown runtime"));
    }
}
