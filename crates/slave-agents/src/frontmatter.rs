//! TOML frontmatter splitter.
//!
//! Agent prompts follow the convention:
//!
//! ```text
//! ---
//! name = "make"
//! description = "..."
//! ...
//! ---
//! <Jinja body...>
//! ```
//!
//! Both `---` delimiter lines must appear on their own line. Leading/trailing
//! whitespace around the document is tolerated. The first non-whitespace line
//! of `input` must be a fenced delimiter.

use crate::error::AgentsError;

const FENCE: &str = "---";

/// Split an agent file into its `(toml frontmatter, body)` pair.
///
/// Returns `FrontmatterParse` if either delimiter is missing or out of order,
/// and `TomlParse` if the frontmatter block is not valid TOML.
pub fn split(input: &str) -> Result<(toml::Value, String), AgentsError> {
    // Strip leading whitespace; body whitespace after the closing fence is
    // preserved verbatim.
    let trimmed = input.trim_start_matches(|c: char| c.is_whitespace());

    // First line must be the opening fence.
    let first_line_end = trimmed.find('\n').map(|i| i + 1).unwrap_or(trimmed.len());
    let first = &trimmed[..first_line_end];
    if first.trim_end() != FENCE {
        return Err(AgentsError::FrontmatterParse(format!(
            "expected opening `---` fence, got: {:?}",
            first.trim_end()
        )));
    }

    // Accumulate TOML lines until we hit the closing fence.
    let mut toml_buf = String::new();
    let mut closed = false;
    let mut remainder_start: Option<usize> = None;
    let mut cursor = first_line_end;

    while cursor < trimmed.len() {
        let rest = &trimmed[cursor..];
        let line_end = rest.find('\n').map(|i| i + 1).unwrap_or(rest.len());
        let line = &rest[..line_end];
        cursor += line_end;

        if line.trim_end() == FENCE {
            closed = true;
            remainder_start = Some(cursor);
            break;
        }
        toml_buf.push_str(line);
    }

    if !closed {
        return Err(AgentsError::FrontmatterParse(
            "missing closing `---` fence".to_string(),
        ));
    }

    let value: toml::Value = toml::from_str(&toml_buf)?;
    let body = remainder_start
        .map(|start| trimmed[start..].to_string())
        .unwrap_or_default();

    Ok((value, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_simple() {
        let input = "---\nname = \"test\"\nmax = 3\n---\nHello {{ x }}\n";
        let (fm, body) = split(input).expect("split");
        assert_eq!(fm.get("name").and_then(|v| v.as_str()), Some("test"));
        assert_eq!(fm.get("max").and_then(|v| v.as_integer()), Some(3));
        assert_eq!(body, "Hello {{ x }}\n");
    }

    #[test]
    fn tolerates_leading_and_trailing_whitespace() {
        let input = "\n\n---\nk = 1\n---\nbody\n   \n";
        let (fm, body) = split(input).expect("split");
        assert_eq!(fm.get("k").and_then(|v| v.as_integer()), Some(1));
        assert!(body.starts_with("body"));
    }

    #[test]
    fn missing_opening_fence_errors() {
        let input = "no fence here\nname = 1\n---\nbody\n";
        let err = split(input).unwrap_err();
        assert!(matches!(err, AgentsError::FrontmatterParse(_)), "got {err:?}");
    }

    #[test]
    fn missing_closing_fence_errors() {
        let input = "---\nname = \"x\"\nbody but no fence\n";
        let err = split(input).unwrap_err();
        assert!(matches!(err, AgentsError::FrontmatterParse(_)), "got {err:?}");
    }

    #[test]
    fn invalid_toml_errors() {
        let input = "---\nthis is not = = valid toml\n---\nbody\n";
        let err = split(input).unwrap_err();
        assert!(matches!(err, AgentsError::TomlParse(_)), "got {err:?}");
    }

    #[test]
    fn arrays_in_frontmatter() {
        let input = "---\ntools = [\"Read\", \"Write\"]\n---\nbody\n";
        let (fm, _body) = split(input).expect("split");
        let arr = fm.get("tools").and_then(|v| v.as_array()).expect("array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0].as_str(), Some("Read"));
    }
}
