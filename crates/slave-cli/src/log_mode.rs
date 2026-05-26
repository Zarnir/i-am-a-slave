//! Non-TUI streaming output. Used when stdout is non-interactive (CI, ssh), when
//! `--no-tui` is passed (M10), or for M7 minimal (no TUI at all yet).
//!
//! The actual log subscriber lives in `slave_telemetry`; this module only owns
//! the human-facing banner + run summary.

use std::io::{self, Write};

const BIN_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Coloured "slave v0.0.1 · sprint X of Y" banner. Falls back to plain ASCII if
/// `NO_COLOR` is set or the stream isn't a TTY.
pub fn print_banner(project: &str, sprint_idx_one_based: u32, total_sprints: u32) {
    let mut out = io::stdout().lock();
    let use_color = supports_color();
    let _ = if use_color {
        writeln!(
            out,
            "\x1b[1;36mslave v{ver}\x1b[0m \x1b[2m·\x1b[0m \x1b[1m{proj}\x1b[0m \x1b[2m·\x1b[0m sprint \x1b[33m{cur}\x1b[0m of \x1b[33m{tot}\x1b[0m",
            ver = BIN_VERSION,
            proj = project,
            cur = sprint_idx_one_based,
            tot = total_sprints,
        )
    } else {
        writeln!(
            out,
            "slave v{} - {} - sprint {} of {}",
            BIN_VERSION, project, sprint_idx_one_based, total_sprints
        )
    };
}

/// One-shot summary at end of a run — printed after the orchestrator halts.
pub fn print_summary(state_kind: &str, spent_usd: &str, cap_usd: &str) {
    let mut out = io::stdout().lock();
    if supports_color() {
        let _ = writeln!(
            out,
            "\n\x1b[1mslave halted\x1b[0m \x1b[2m·\x1b[0m state=\x1b[36m{state}\x1b[0m \x1b[2m·\x1b[0m budget=\x1b[33m${spent}\x1b[0m/\x1b[2m${cap}\x1b[0m",
            state = state_kind,
            spent = spent_usd,
            cap = cap_usd,
        );
    } else {
        let _ = writeln!(out, "\nslave halted - state={state_kind} - budget=${spent_usd}/${cap_usd}");
    }
}

fn supports_color() -> bool {
    if std::env::var_os("NO_COLOR").is_some() {
        return false;
    }
    #[cfg(unix)]
    {
        unsafe { libc_isatty(1) }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(unix)]
unsafe fn libc_isatty(fd: i32) -> bool {
    // We deliberately avoid pulling the `libc` crate just for this; link the
    // single function we need from the platform's C library.
    extern "C" { fn isatty(fd: i32) -> i32; }
    isatty(fd) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_does_not_panic() {
        print_banner("demo", 1, 5);
    }

    #[test]
    fn summary_does_not_panic() {
        print_summary("done", "1.42", "25.00");
    }
}
