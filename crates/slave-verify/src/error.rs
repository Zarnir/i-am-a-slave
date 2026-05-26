//! Error type for the verify crate.
//!
//! All public APIs in `slave-verify` return `Result<_, VerifyError>`. Variants are
//! deliberately structured (not opaque strings) so the orchestrator can branch on
//! `Timeout` vs `NonZeroExit` vs `ToolMissing` when deciding retry policy.

use thiserror::Error;

/// Failure modes for verification runs.
#[derive(Debug, Error)]
pub enum VerifyError {
    /// IO failure while spawning a child, reading its pipes, or scanning the project root.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// Stack detection could not produce a usable profile.
    #[error("detection failed: {0}")]
    DetectFailed(String),

    /// A required toolchain binary (e.g. `cargo`) was not found on PATH.
    #[error("required tool missing: {0}")]
    ToolMissing(String),

    /// Subprocess exceeded its wall-clock budget and was killed.
    #[error("verification timed out after {seconds}s")]
    Timeout { seconds: u64 },

    /// Subprocess exited with a non-zero status code.
    #[error("`{cmd}` exited with code {code}: {stderr_tail}")]
    NonZeroExit {
        cmd: String,
        code: i32,
        stderr_tail: String,
    },

    /// Failed to parse `.slave/verify.toml` override file.
    #[error("failed to parse verify.toml override: {0}")]
    OverrideParse(#[from] toml::de::Error),
}
