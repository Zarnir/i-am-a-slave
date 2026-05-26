//! Agent registry: loads agent definitions with project → user override precedence,
//! renders Jinja prompts via minijinja, and validates I/O against JSON Schema.
//!
//! Baked-in (`include_str!`) defaults will be added in M8 — for M3 the registry
//! requires at least one agent file on disk in either the project- or user-scoped
//! directory.

pub mod error;
pub mod frontmatter;
pub mod schema;
pub mod registry;

pub use error::AgentsError;
pub use registry::{AgentDef, AgentRegistry, RenderedPrompt};
