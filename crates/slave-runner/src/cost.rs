//! Cost extraction helpers for stream-json events.
//!
//! Claude Code's `--output-format stream-json` includes per-call cost on the terminal
//! `{"type":"result", ...}` frame as `total_cost_usd`. Mid-stream `assistant` frames may
//! also carry `usage` blocks without an explicit cost — we don't compute pricing from
//! tokens here (model-specific tables drift), we just opportunistically read the field
//! when it's present and otherwise return zero. The orchestrator enforces hard budget
//! caps **between** agent calls (Risk §1 in the design plan).

use rust_decimal::Decimal;
use std::str::FromStr;

/// Extract a cumulative cost figure from any JSON value.
///
/// Searches (in order) for:
/// - top-level `total_cost_usd`
/// - top-level `cost_usd`
/// - nested `usage.cost_usd`
/// - nested `message.usage.cost_usd`
///
/// Returns `Decimal::ZERO` if no recognizable cost field is found.
pub fn extract_cost_usd(value: &serde_json::Value) -> Decimal {
    if let Some(d) = value.get("total_cost_usd").and_then(try_decimal_from_value) {
        return d;
    }
    if let Some(d) = value.get("cost_usd").and_then(try_decimal_from_value) {
        return d;
    }
    if let Some(d) = value
        .get("usage")
        .and_then(|u| u.get("cost_usd"))
        .and_then(try_decimal_from_value)
    {
        return d;
    }
    if let Some(d) = value
        .get("message")
        .and_then(|m| m.get("usage"))
        .and_then(|u| u.get("cost_usd"))
        .and_then(try_decimal_from_value)
    {
        return d;
    }
    Decimal::ZERO
}

/// Best-effort `Decimal` coercion from a JSON scalar.
///
/// Accepts JSON numbers (via `as_f64` → string → `Decimal::from_str` for precision) and
/// JSON strings parseable as decimals. Returns `None` for anything else.
pub fn try_decimal_from_value(value: &serde_json::Value) -> Option<Decimal> {
    match value {
        serde_json::Value::Number(n) => {
            // Prefer the original textual representation if available — avoids the f64
            // → Decimal lossiness for values like 0.18568625 that don't round-trip cleanly.
            let s = n.to_string();
            Decimal::from_str(&s)
                .ok()
                .or_else(|| n.as_f64().and_then(|f| Decimal::from_str(&format!("{f}")).ok()))
        }
        serde_json::Value::String(s) => Decimal::from_str(s.trim()).ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_total_cost_usd_from_result_frame() {
        let v = json!({
            "type": "result",
            "subtype": "success",
            "total_cost_usd": 0.18568625,
            "num_turns": 1,
            "result": "OK",
            "session_id": "abc"
        });
        let c = extract_cost_usd(&v);
        assert_eq!(c, Decimal::from_str("0.18568625").unwrap());
    }

    #[test]
    fn extracts_cost_usd_alias() {
        let v = json!({"cost_usd": "0.05"});
        assert_eq!(extract_cost_usd(&v), Decimal::from_str("0.05").unwrap());
    }

    #[test]
    fn extracts_nested_usage_cost() {
        let v = json!({"usage": {"cost_usd": 0.01}});
        assert_eq!(extract_cost_usd(&v), Decimal::from_str("0.01").unwrap());
    }

    #[test]
    fn extracts_message_usage_cost() {
        let v = json!({"message": {"usage": {"cost_usd": "0.02"}}});
        assert_eq!(extract_cost_usd(&v), Decimal::from_str("0.02").unwrap());
    }

    #[test]
    fn returns_zero_when_absent() {
        let v = json!({"type": "assistant", "message": {}});
        assert_eq!(extract_cost_usd(&v), Decimal::ZERO);
    }

    #[test]
    fn decimal_coercion_handles_numbers_and_strings() {
        assert_eq!(try_decimal_from_value(&json!(0.5)), Some(Decimal::from_str("0.5").unwrap()));
        assert_eq!(try_decimal_from_value(&json!("1.25")), Some(Decimal::from_str("1.25").unwrap()));
        assert_eq!(try_decimal_from_value(&json!(true)), None);
        assert_eq!(try_decimal_from_value(&json!(null)), None);
    }
}
