use rust_decimal::Decimal;
use std::path::PathBuf;
use thiserror::Error;

use crate::RuntimeKind;

pub type Result<T> = std::result::Result<T, RunnerError>;

#[derive(Debug, Error)]
pub enum RunnerError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("subprocess `{cmd}` failed: {source}")]
    Subprocess { cmd: String, source: std::io::Error },

    #[error("timeout after {seconds}s waiting for runner output")]
    Timeout { seconds: u64 },

    #[error("budget exceeded: spent {spent}, cap {cap}")]
    BudgetExceeded { spent: Decimal, cap: Decimal },

    #[error("runtime adapter `{0:?}` not compiled in this build (missing cargo feature)")]
    AdapterDisabled(RuntimeKind),

    #[error("could not parse stream-json frame: {0}")]
    ParseStream(String),

    #[error("serde_json: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("Anthropic SDK adapter unavailable — ANTHROPIC_API_KEY not set or feature not enabled")]
    SdkUnavailable,

    #[error("required binary `{name}` not found on PATH (searched: {searched:?})")]
    BinaryNotFound { name: String, searched: Vec<PathBuf> },

    #[error("runner subprocess killed (signal {signal})")]
    Killed { signal: i32 },

    #[error("runner exited with non-zero status: {code}; stderr: {stderr}")]
    NonZeroExit { code: i32, stderr: String },

    #[error("protocol error: {0}")]
    Protocol(String),
}
