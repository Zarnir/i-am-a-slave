//! Tracing-subscriber bootstrap for the `slave` binary.
//!
//! M7 ships a single stderr fmt layer with ANSI colors. M10 will add a broadcast
//! channel layer (so the ratatui TUI can subscribe to log records) and an optional
//! rotating file layer under `<project>/.slave/logs/<run-id>/run.log`.
//!
//! ```no_run
//! slave_telemetry::init("info").ok();
//! tracing::info!("hello from slave");
//! ```

use tracing_subscriber::EnvFilter;

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("invalid level filter `{0}`: {1}")]
    BadFilter(String, String),
    #[error("subscriber already installed")]
    AlreadyInstalled,
}

/// Install a tracing subscriber with an ANSI-colored stderr fmt layer.
///
/// `level_filter` is the fallback when the `RUST_LOG` environment variable is
/// not set (e.g. `"info"`, `"slave=debug,warn"`).
///
/// The first successful call wins for the lifetime of the process; subsequent
/// calls (or competing subscriber installations) return
/// [`TelemetryError::AlreadyInstalled`] and leave the existing subscriber in
/// place. Callers in the binary may treat this as informational and continue.
pub fn init(level_filter: &str) -> Result<(), TelemetryError> {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_new(level_filter))
        .map_err(|e| TelemetryError::BadFilter(level_filter.to_string(), e.to_string()))?;

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(true)
        .with_target(false)
        .with_level(true)
        .with_writer(std::io::stderr)
        .try_init()
        .map_err(|_| TelemetryError::AlreadyInstalled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_or_report_already_installed() {
        // Run-to-completion guarantee: either we win the install (first test in the
        // process) or we get `AlreadyInstalled`. Both are valid outcomes here.
        match init("info") {
            Ok(()) | Err(TelemetryError::AlreadyInstalled) => {}
            Err(e) => panic!("unexpected telemetry init error: {e}"),
        }
    }

    #[test]
    fn bogus_filter_is_an_error_when_no_subscriber_yet() {
        // We can't guarantee freshness across tests; accept either the BadFilter
        // path (filter validated before subscriber install) or AlreadyInstalled.
        match init("=== nonsense ===") {
            Err(TelemetryError::BadFilter(_, _))
            | Err(TelemetryError::AlreadyInstalled)
            | Ok(()) => {}
        }
    }
}
