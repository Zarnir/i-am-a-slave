use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("serde_json: {0}")]
    Json(#[from] serde_json::Error),

    #[error("incompatible protocol version: host={host}, slave={slave}")]
    VersionMismatch { host: u32, slave: u32 },

    #[error("unexpected frame: expected {expected}, got {got}")]
    UnexpectedFrame { expected: &'static str, got: String },
}
