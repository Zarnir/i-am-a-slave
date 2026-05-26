//! SIGINT / SIGTERM handler. M7 minimal: print a message and exit.
//!
//! Future revisions (M10+) will signal the running Orchestrator to checkpoint
//! and transition to `Paused{UserPause}` so resume works cleanly. For M7 we
//! exit hard; the next `slave run` recovers via the project lockfile's Drop
//! cleanup and the persisted `progress.json`.

use std::sync::atomic::{AtomicBool, Ordering};

static INSTALLED: AtomicBool = AtomicBool::new(false);

/// Mark that the handler should be armed once a tokio runtime is available.
/// Called from `main()` before the runtime is built; the actual `tokio::spawn`
/// happens via [`arm_within_runtime`] from each command's async entry point.
pub fn install() {
    INSTALLED.store(true, Ordering::SeqCst);
}

/// Arm the SIGINT watcher inside an already-running tokio runtime. Idempotent
/// per-process: only the first call spawns the listener.
pub fn arm_within_runtime() {
    static ARMED: AtomicBool = AtomicBool::new(false);
    if !INSTALLED.load(Ordering::SeqCst) {
        return;
    }
    if ARMED.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(watcher());
}

async fn watcher() {
    if tokio::signal::ctrl_c().await.is_ok() {
        eprintln!("\n\x1b[33mpausing...\x1b[0m (state preserved; rerun with `slave resume`)");
        std::process::exit(130);
    }
}
