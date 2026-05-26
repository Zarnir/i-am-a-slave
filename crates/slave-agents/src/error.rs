//! Error type for `slave-agents`. All registry/frontmatter/schema/render failures
//! flow through `AgentsError`. Library convention: `thiserror` here, `anyhow` in
//! binary callers.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentsError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("agent prompt not found: {0}")]
    PromptNotFound(String),

    #[error("frontmatter parse error: {0}")]
    FrontmatterParse(String),

    #[error("template render error: {0}")]
    RenderError(String),

    #[error("schema compile error: {0}")]
    SchemaCompile(String),

    #[error("schema validation failed: {0}")]
    SchemaInvalid(String),

    #[error("toml parse error: {0}")]
    TomlParse(#[from] toml::de::Error),
}
