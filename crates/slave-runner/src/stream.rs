//! Permissive NDJSON / stream-json parser for `claude -p` (and later `opencode -p`).
//!
//! Claude Code's `--output-format stream-json` emits one JSON object per line. We treat
//! the schema as best-effort: every line that parses as JSON yields at minimum a
//! `ParsedStreamEvent::Other(raw)`, and we opportunistically type the well-known shapes
//! we depend on (`system.init`, `assistant.message.content[]`, `user.message`, `result`).
//!
//! Anything unknown is forwarded as `Other` so future protocol additions don't break
//! existing builds. Lines that aren't valid JSON return `Err(RunnerError::ParseStream)`
//! and the caller (claude_cli) decides whether to skip-and-continue (default) or fail.

use crate::cost::extract_cost_usd;
use crate::error::{Result, RunnerError};
use crate::{RunOutcome, RunnerEvent};
use rust_decimal::Decimal;
use serde_json::Value;
use std::time::Duration;

/// A single parsed stream-json frame, post-classification.
#[derive(Clone, Debug, PartialEq)]
pub enum ParsedStreamEvent {
    /// Initial `{"type":"system","subtype":"init",...}` — carries the session id.
    SystemInit { session_id: Option<String> },
    /// Streaming assistant text chunk (one element from `message.content[]`).
    AssistantText(String),
    /// Assistant invoked a tool. `input` is the raw tool-input object.
    ToolUse { name: String, input: Value },
    /// `{"type":"user", ...}` — typically tool results from the prior turn.
    ToolResult(Value),
    /// Terminal `{"type":"result", ...}` frame.
    Result {
        final_text: String,
        session_id: Option<String>,
        num_turns: u32,
        cost_usd: Decimal,
    },
    /// Anything else valid-JSON but unrecognised. Preserved so downstream consumers
    /// (TUI, log capture) can still observe it.
    Other(Value),
}

/// Parse a single line of stream-json output.
///
/// Returns:
/// - `Ok(Some(event))` for a successfully classified frame
/// - `Ok(None)` for blank lines (after trimming)
/// - `Err(RunnerError::ParseStream)` if the line is non-empty but not valid JSON
pub fn parse_line(line: &str) -> Result<Option<ParsedStreamEvent>> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let raw: Value = serde_json::from_str(trimmed)
        .map_err(|e| RunnerError::ParseStream(format!("{e}: {trimmed}")))?;
    Ok(Some(classify(raw)))
}

/// Convenience alias matching the function name suggested in the M2 brief.
pub fn parse_event(line: &str) -> Result<Option<ParsedStreamEvent>> {
    parse_line(line)
}

fn classify(raw: Value) -> ParsedStreamEvent {
    let ty = raw.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "system" => {
            let subtype = raw.get("subtype").and_then(|v| v.as_str()).unwrap_or("");
            if subtype == "init" {
                let sid = raw.get("session_id").and_then(|v| v.as_str()).map(String::from);
                return ParsedStreamEvent::SystemInit { session_id: sid };
            }
            ParsedStreamEvent::Other(raw)
        }
        "assistant" => extract_assistant(raw),
        "user" => ParsedStreamEvent::ToolResult(raw),
        "result" => extract_result(raw),
        _ => ParsedStreamEvent::Other(raw),
    }
}

fn extract_assistant(raw: Value) -> ParsedStreamEvent {
    // Pull `message.content[]` and look for the first text or tool_use block.
    let content = raw
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_array())
        .cloned()
        .unwrap_or_default();

    for block in &content {
        let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
        match btype {
            "text" => {
                if let Some(text) = block.get("text").and_then(|v| v.as_str()) {
                    return ParsedStreamEvent::AssistantText(text.to_string());
                }
            }
            "tool_use" => {
                let name = block
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let input = block.get("input").cloned().unwrap_or(Value::Null);
                return ParsedStreamEvent::ToolUse { name, input };
            }
            _ => {}
        }
    }
    ParsedStreamEvent::Other(raw)
}

fn extract_result(raw: Value) -> ParsedStreamEvent {
    let final_text = raw
        .get("result")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let session_id = raw
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(String::from);
    let num_turns = raw.get("num_turns").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
    let cost_usd = extract_cost_usd(&raw);
    ParsedStreamEvent::Result {
        final_text,
        session_id,
        num_turns,
        cost_usd,
    }
}

// ============================================================================
// StreamAccumulator — fold ParsedStreamEvents into a RunOutcome
// ============================================================================

/// Builds up a `RunOutcome` as stream events arrive.
///
/// The terminal `Result` event provides authoritative `final_text`, `num_turns`, and
/// `cost_usd`. If for some reason the result frame is absent (e.g. claude crashes
/// before emitting it), we fall back to the last seen assistant text and accumulated
/// counters.
#[derive(Clone, Debug, Default)]
pub struct StreamAccumulator {
    pub session_id: Option<String>,
    pub last_assistant_text: String,
    pub final_text: String,
    pub cost_usd: Decimal,
    pub turns: u32,
    /// Set to true once a `Result` frame has been observed.
    pub finalized: bool,
}

impl StreamAccumulator {
    pub fn new() -> Self { Self::default() }

    /// Fold one parsed event into the accumulator. Also returns the `RunnerEvent` (if
    /// any) the caller should forward on `req.event_tx` for live progress display.
    pub fn observe(&mut self, ev: &ParsedStreamEvent) -> Option<RunnerEvent> {
        match ev {
            ParsedStreamEvent::SystemInit { session_id } => {
                if let Some(sid) = session_id.as_ref() {
                    self.session_id.get_or_insert_with(|| sid.clone());
                }
                None
            }
            ParsedStreamEvent::AssistantText(text) => {
                self.last_assistant_text = text.clone();
                Some(RunnerEvent::AssistantText(text.clone()))
            }
            ParsedStreamEvent::ToolUse { name, input } => Some(RunnerEvent::ToolUse {
                name: name.clone(),
                input: input.clone(),
            }),
            ParsedStreamEvent::ToolResult(_) => None,
            ParsedStreamEvent::Result {
                final_text,
                session_id,
                num_turns,
                cost_usd,
            } => {
                self.finalized = true;
                self.final_text = if final_text.is_empty() {
                    self.last_assistant_text.clone()
                } else {
                    final_text.clone()
                };
                if let Some(sid) = session_id.as_ref() {
                    self.session_id = Some(sid.clone());
                }
                if *num_turns > 0 {
                    self.turns = *num_turns;
                }
                self.cost_usd = *cost_usd;
                if *cost_usd > Decimal::ZERO {
                    Some(RunnerEvent::PartialCost(*cost_usd))
                } else {
                    None
                }
            }
            ParsedStreamEvent::Other(_) => None,
        }
    }

    /// Assemble the final `RunOutcome`. Uses the result frame's data if present,
    /// otherwise falls back to whatever was observed.
    pub fn finish(self, exit_code: i32, duration: Duration) -> RunOutcome {
        let final_text = if self.final_text.is_empty() {
            self.last_assistant_text
        } else {
            self.final_text
        };
        let final_json = serde_json::from_str::<Value>(final_text.trim()).ok();
        RunOutcome {
            final_text,
            final_json,
            turns: self.turns,
            cost_usd: self.cost_usd,
            duration,
            session_id: self.session_id,
            exit_code,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn parses_system_init() {
        let line = r#"{"type":"system","subtype":"init","session_id":"sess-1"}"#;
        let ev = parse_line(line).unwrap().unwrap();
        assert_eq!(ev, ParsedStreamEvent::SystemInit { session_id: Some("sess-1".into()) });
    }

    #[test]
    fn parses_assistant_text() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"hello"}]}}"#;
        let ev = parse_line(line).unwrap().unwrap();
        assert_eq!(ev, ParsedStreamEvent::AssistantText("hello".into()));
    }

    #[test]
    fn parses_assistant_tool_use() {
        let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"/x"}}]}}"#;
        let ev = parse_line(line).unwrap().unwrap();
        match ev {
            ParsedStreamEvent::ToolUse { name, input } => {
                assert_eq!(name, "Read");
                assert_eq!(input["file_path"], "/x");
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn parses_user_as_tool_result() {
        let line = r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"ok"}]}}"#;
        let ev = parse_line(line).unwrap().unwrap();
        assert!(matches!(ev, ParsedStreamEvent::ToolResult(_)));
    }

    #[test]
    fn parses_result_frame_full() {
        let line = r#"{"type":"result","subtype":"success","total_cost_usd":0.18568625,"num_turns":1,"result":"OK","session_id":"sess-1"}"#;
        let ev = parse_line(line).unwrap().unwrap();
        match ev {
            ParsedStreamEvent::Result { final_text, session_id, num_turns, cost_usd } => {
                assert_eq!(final_text, "OK");
                assert_eq!(session_id, Some("sess-1".into()));
                assert_eq!(num_turns, 1);
                assert_eq!(cost_usd, Decimal::from_str("0.18568625").unwrap());
            }
            other => panic!("expected Result, got {other:?}"),
        }
    }

    #[test]
    fn unknown_type_becomes_other() {
        let line = r#"{"type":"mystery","foo":1}"#;
        let ev = parse_line(line).unwrap().unwrap();
        assert!(matches!(ev, ParsedStreamEvent::Other(_)));
    }

    #[test]
    fn blank_line_is_none() {
        assert_eq!(parse_line("").unwrap(), None);
        assert_eq!(parse_line("   \n").unwrap(), None);
    }

    #[test]
    fn invalid_json_errors() {
        let err = parse_line("not json at all").unwrap_err();
        assert!(matches!(err, RunnerError::ParseStream(_)));
    }

    #[test]
    fn accumulator_full_session_assembles_outcome() {
        let mut acc = StreamAccumulator::new();
        for line in [
            r#"{"type":"system","subtype":"init","session_id":"sess-X"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"thinking..."}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{}}]}}"#,
            r#"{"type":"user","message":{}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"OK"}]}}"#,
            r#"{"type":"result","subtype":"success","total_cost_usd":0.05,"num_turns":3,"result":"OK","session_id":"sess-X"}"#,
        ] {
            let ev = parse_line(line).unwrap().unwrap();
            acc.observe(&ev);
        }
        assert!(acc.finalized);
        let outcome = acc.finish(0, Duration::from_millis(123));
        assert_eq!(outcome.final_text, "OK");
        assert_eq!(outcome.turns, 3);
        assert_eq!(outcome.cost_usd, Decimal::from_str("0.05").unwrap());
        assert_eq!(outcome.session_id, Some("sess-X".into()));
        assert_eq!(outcome.exit_code, 0);
    }

    #[test]
    fn accumulator_falls_back_to_last_assistant_text_if_no_result() {
        let mut acc = StreamAccumulator::new();
        let ev = parse_line(r#"{"type":"assistant","message":{"content":[{"type":"text","text":"fallback"}]}}"#)
            .unwrap()
            .unwrap();
        acc.observe(&ev);
        let outcome = acc.finish(0, Duration::from_millis(1));
        assert_eq!(outcome.final_text, "fallback");
    }

    #[test]
    fn parse_event_alias_works() {
        assert!(parse_event(r#"{"type":"system","subtype":"init"}"#).unwrap().is_some());
    }
}
