//! RFC escalation: serialise a reason + context into a markdown file under
//! `.slave/rfcs/`. The orchestrator surfaces these to the human operator —
//! `slave` never auto-resolves an RFC.

use std::path::PathBuf;

use serde_json::Value;

use slave_persist::{write_atomic, ProjectPaths};

use crate::error::OrchError;

/// Write an RFC markdown file describing the reason a story or sprint stalled,
/// plus a JSON dump of the context that would be needed to resolve it.
///
/// Path: `<.slave/rfcs/<ts>-<slug>.md>` where `<ts>` is a filesystem-safe ISO-8601
/// timestamp and `<slug>` is a short kebab-case fragment derived from `reason`.
///
/// Atomicity is delegated to `slave_persist::write_atomic`.
pub async fn write_rfc(
    paths: &ProjectPaths,
    reason: &str,
    context: Value,
) -> Result<PathBuf, OrchError> {
    std::fs::create_dir_all(paths.rfcs_dir())?;

    let ts = jiff::Timestamp::now();
    let ts_safe = ts.to_string().replace([':', '.'], "-");
    let slug = slugify(reason, 40);
    let filename = if slug.is_empty() {
        format!("{ts_safe}.md")
    } else {
        format!("{ts_safe}-{slug}.md")
    };
    let path = paths.rfcs_dir().join(filename);

    let body = render_rfc(&ts.to_string(), reason, &context)?;
    write_atomic(&path, body.as_bytes()).map_err(slave_persist::PersistError::from)?;
    Ok(path)
}

fn render_rfc(ts: &str, reason: &str, context: &Value) -> Result<String, OrchError> {
    let ctx_pretty = serde_json::to_string_pretty(context)?;
    Ok(format!(
        "# RFC {ts}\n\n## Reason\n\n{reason}\n\n## Context\n\n```json\n{ctx_pretty}\n```\n"
    ))
}

/// Lower-case kebab-style slug; non-alphanumeric runs become a single dash;
/// truncated to `max_len` characters.
fn slugify(s: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max_len));
    let mut prev_dash = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            for c in ch.to_lowercase() {
                out.push(c);
            }
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    // Trim trailing dashes.
    while out.ends_with('-') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn slugify_basic() {
        assert_eq!(slugify("Test failed: cargo test", 40), "test-failed-cargo-test");
        assert_eq!(slugify("   ", 40), "");
        assert_eq!(slugify("Hello, World!!!", 40), "hello-world");
        let long = slugify(&"x".repeat(100), 10);
        assert!(long.len() <= 10);
    }

    #[tokio::test]
    async fn write_rfc_creates_file_with_reason_and_context() {
        let td = TempDir::new().unwrap();
        let paths = ProjectPaths::new(td.path());
        std::fs::create_dir_all(paths.slave_dir()).unwrap();

        let path = write_rfc(
            &paths,
            "verify failed after 3 attempts",
            json!({ "attempts": 3, "story_id": "S-001" }),
        )
        .await
        .expect("rfc write");

        assert!(path.exists());
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("verify failed after 3 attempts"));
        assert!(body.contains("\"story_id\""));
        assert!(body.contains("S-001"));
        assert!(path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap()
            .ends_with("verify-failed-after-3-attempts.md"));
    }

    #[tokio::test]
    async fn write_rfc_works_when_dir_missing() {
        let td = TempDir::new().unwrap();
        let paths = ProjectPaths::new(td.path());
        // do NOT pre-create .slave/rfcs — write_rfc must mkdir -p
        let path = write_rfc(&paths, "x", json!({})).await.expect("rfc write");
        assert!(path.exists());
        assert!(paths.rfcs_dir().is_dir());
    }
}
