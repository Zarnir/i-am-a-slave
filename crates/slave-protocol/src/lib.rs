//! Stdio JSON-RPC wire types for `slave serve`.
//!
//! When the user types `/slave run` inside Claude Code or OpenCode, the markdown command
//! spawns `slave serve --protocol stdio-jsonrpc` as a subprocess and acts as a thin client.
//! The slave binary owns the state machine and persistence; the host session owns the LLM
//! call (and therefore inherits MCP servers, skills, sub-agents, hooks, and permission rules).
//!
//! Wire format is **newline-delimited JSON** (NDJSON) — one frame per line.
//! - `Directive` flows slave → host on stdout.
//! - `Event`     flows host → slave on stdin.

pub mod directive;
pub mod event;
pub mod error;

pub use directive::Directive;
pub use event::Event;
pub use error::ProtocolError;

/// Wire-protocol schema version. Bumped on any breaking change to `Directive` or `Event`.
/// On handshake the host MUST send `Event::Hello { protocol_version: PROTOCOL_VERSION }`.
/// A mismatch causes slave to emit `Directive::Error` and exit.
pub const PROTOCOL_VERSION: u32 = 1;

/// Encode a frame as a single NDJSON line (trailing `\n` included). Use this for both
/// directions to guarantee the same on-wire framing.
pub fn encode_line<T: serde::Serialize>(frame: &T) -> Result<String, ProtocolError> {
    let mut s = serde_json::to_string(frame)?;
    s.push('\n');
    Ok(s)
}

/// Decode one NDJSON line. Caller is responsible for line splitting (use `BufRead::read_line`
/// or `tokio::io::AsyncBufReadExt::lines`).
pub fn decode_line<T: serde::de::DeserializeOwned>(line: &str) -> Result<T, ProtocolError> {
    Ok(serde_json::from_str(line.trim_end_matches('\n'))?)
}
