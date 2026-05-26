use thiserror::Error;

#[derive(Debug, Error)]
pub enum PersistError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),

    #[error("serde_json: {0}")]
    Json(#[from] serde_json::Error),

    #[error("atomic write: {0}")]
    Atomic(#[from] crate::atomic::AtomicWriteError),

    #[error("lock: {0}")]
    Lock(#[from] crate::lock::LockError),

    #[error("project root (containing .slave/) not found at {0}")]
    ProjectRootMissing(std::path::PathBuf),

    #[error("global paths could not be resolved (HOME unset?)")]
    GlobalPathsUnavailable,
}
