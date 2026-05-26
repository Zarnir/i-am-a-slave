use thiserror::Error;

pub type Result<T> = std::result::Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid state transition: {from} -> {to}")]
    InvalidTransition { from: String, to: String },

    #[error("budget exceeded: spent {spent}, cap {cap}")]
    BudgetExceeded {
        spent: rust_decimal::Decimal,
        cap: rust_decimal::Decimal,
    },

    #[error("story not found: {0}")]
    StoryNotFound(String),

    #[error("sprint not found: {0}")]
    SprintNotFound(u32),

    #[error("cycle detected in story DAG involving: {0}")]
    DagCycle(String),

    #[error("invalid glob pattern: {0}")]
    InvalidGlob(#[from] globset::Error),

    #[error("serde error: {0}")]
    Serde(#[from] serde_json::Error),
}
