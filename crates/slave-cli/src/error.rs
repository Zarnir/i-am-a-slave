//! Binary-boundary error type. Per project convention, libs use `thiserror` and the
//! CLI uses `anyhow` so we can erase typed error chains at the edge with rich
//! `with_context()` annotations.

use std::fmt;

/// Errors surfaced from the CLI dispatch surface.
#[derive(Debug)]
pub struct CliError(pub anyhow::Error);

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for CliError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(AnyhowSource::wrap(&self.0))
    }
}

/// Transparent newtype over `anyhow::Error` so `std::error::Error::source` can borrow
/// without lifetime gymnastics. The `chain()` API walks the underlying cause stack.
#[repr(transparent)]
struct AnyhowSource(anyhow::Error);

impl AnyhowSource {
    fn wrap(e: &anyhow::Error) -> &Self {
        // SAFETY: `AnyhowSource` is `#[repr(transparent)]` over `anyhow::Error`, so a
        // `&anyhow::Error` and a `&AnyhowSource` are layout-identical.
        unsafe { &*(e as *const anyhow::Error as *const AnyhowSource) }
    }
}

impl fmt::Display for AnyhowSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}", self.0) }
}
impl fmt::Debug for AnyhowSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{:?}", self.0) }
}
impl std::error::Error for AnyhowSource {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.chain().nth(1)
    }
}

impl From<anyhow::Error> for CliError {
    fn from(e: anyhow::Error) -> Self { Self(e) }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self { Self(anyhow::Error::from(e)) }
}

impl From<serde_json::Error> for CliError {
    fn from(e: serde_json::Error) -> Self { Self(anyhow::Error::from(e)) }
}

/// Convenience for command modules: `cli_bail!("...")` returns `CliError`.
#[macro_export]
macro_rules! cli_bail {
    ($($arg:tt)*) => {
        return Err($crate::error::CliError::from(::anyhow::anyhow!($($arg)*)));
    };
}
