//! Atomic file writes, project + global path layout, single-writer locks, and SQLite-backed
//! run history for the `slave` orchestrator.

pub mod atomic;
pub mod paths;
pub mod lock;
pub mod history;
pub mod error;

pub use atomic::{write_atomic, AtomicWriteError};
pub use paths::{ProjectPaths, GlobalPaths};
pub use lock::{ProjectLock, LockError};
pub use error::PersistError;
