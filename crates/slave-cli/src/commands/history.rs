//! `slave history` — list past runs across all projects.
//!
//! Reads the global SQLite store at `GlobalPaths::history_db()` (XDG-derived on
//! Linux, `~/Library/Application Support/dev.slave.slave/` on macOS). Schema is
//! owned by `slave-persist::history`; this command only reads.

use std::path::PathBuf;
use std::process::ExitCode;

use slave_persist::{history::History, GlobalPaths};

use crate::error::CliError;

#[derive(Debug, Clone)]
struct Row {
    run_id: String,
    project_path: String,
    started_at: String,
    ended_at: String,
    final_state: String,
    spent_usd: String,
}

pub async fn execute(project: Option<PathBuf>) -> Result<ExitCode, CliError> {
    let g = match GlobalPaths::discover() {
        Ok(g) => g,
        Err(_) => {
            println!("no runs recorded yet (global data directory unavailable on this platform)");
            return Ok(ExitCode::SUCCESS);
        }
    };
    let db_path = g.history_db();
    if !db_path.exists() {
        println!("no runs recorded yet (no history.db at {})", db_path.display());
        return Ok(ExitCode::SUCCESS);
    }

    // History::open is idempotent and safe to call even on an empty file —
    // it ensures the schema exists.
    let h = History::open(&db_path)
        .map_err(|e| CliError::from(anyhow::anyhow!("open {}: {e}", db_path.display())))?;

    let canonical = project
        .as_deref()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
        .map(|p| p.to_string_lossy().to_string());

    let rows = query_rows(h.conn(), canonical.as_deref())
        .map_err(|e| CliError::from(anyhow::anyhow!("query runs: {e}")))?;

    if rows.is_empty() {
        if let Some(p) = canonical.as_deref() {
            println!("no runs recorded yet for project `{p}`");
        } else {
            println!("no runs recorded yet");
        }
        return Ok(ExitCode::SUCCESS);
    }

    print_table(&rows);
    Ok(ExitCode::SUCCESS)
}

fn query_rows(
    conn: &rusqlite::Connection,
    project_filter: Option<&str>,
) -> rusqlite::Result<Vec<Row>> {
    fn map_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
        Ok(Row {
            run_id: r.get(0)?,
            project_path: r.get(1)?,
            started_at: r.get(2)?,
            ended_at: r.get(3)?,
            final_state: r.get(4)?,
            spent_usd: r.get(5)?,
        })
    }

    let mut out = Vec::new();
    match project_filter {
        Some(p) => {
            let mut stmt = conn.prepare(
                "SELECT run_id, project_path, started_at, COALESCE(ended_at,''), \
                    COALESCE(final_state,''), spent_usd \
                 FROM runs WHERE project_path = ?1 ORDER BY started_at DESC",
            )?;
            let iter = stmt.query_map([p], map_row)?;
            for r in iter {
                out.push(r?);
            }
        }
        None => {
            let mut stmt = conn.prepare(
                "SELECT run_id, project_path, started_at, COALESCE(ended_at,''), \
                    COALESCE(final_state,''), spent_usd \
                 FROM runs ORDER BY started_at DESC",
            )?;
            let iter = stmt.query_map([], map_row)?;
            for r in iter {
                out.push(r?);
            }
        }
    }
    Ok(out)
}

fn print_table(rows: &[Row]) {
    let use_color = std::env::var_os("NO_COLOR").is_none();
    let bold = if use_color { "\x1b[1m" } else { "" };
    let dim = if use_color { "\x1b[2m" } else { "" };
    let reset = if use_color { "\x1b[0m" } else { "" };

    let id_w = rows.iter().map(|r| r.run_id.len()).max().unwrap_or(8).max(6);
    let proj_w = rows
        .iter()
        .map(|r| r.project_path.len())
        .max()
        .unwrap_or(8)
        .max(7);
    let state_w = rows
        .iter()
        .map(|r| r.final_state.len())
        .max()
        .unwrap_or(8)
        .max(5);

    let header_id = "run_id";
    let header_proj = "project";
    let header_start = "started_at";
    let header_end = "ended_at";
    let header_state = "state";
    let header_spent = "spent_usd";
    println!(
        "{bold}{header_id:<id_w$}  {header_proj:<proj_w$}  {header_start:<25}  {header_end:<25}  {header_state:<state_w$}  {header_spent}{reset}",
    );
    for r in rows {
        println!(
            "{id:<id_w$}  {proj:<proj_w$}  {start:<25}  {dim}{end:<25}{reset}  {state:<state_w$}  ${spent}",
            id = r.run_id,
            proj = r.project_path,
            start = r.started_at,
            end = if r.ended_at.is_empty() {
                "(running)".to_string()
            } else {
                r.ended_at.clone()
            },
            state = if r.final_state.is_empty() {
                "-".to_string()
            } else {
                r.final_state.clone()
            },
            spent = r.spent_usd,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn insert_demo(h: &History, project: &str, run_id: &str) {
        let now = "2026-01-01T00:00:00Z";
        h.conn()
            .execute(
                "INSERT OR IGNORE INTO projects(path, name, first_seen, last_seen) VALUES (?1, ?2, ?3, ?3)",
                params![project, "demo", now],
            )
            .unwrap();
        h.conn()
            .execute(
                "INSERT INTO runs(run_id, project_path, started_at, ended_at, final_state, spent_usd, cap_usd) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![run_id, project, now, now, "done", "1.23", "10.00"],
            )
            .unwrap();
    }

    #[test]
    fn query_rows_returns_inserted_rows() {
        let td = tempfile::tempdir().unwrap();
        let db = td.path().join("h.db");
        let h = History::open(&db).unwrap();
        insert_demo(&h, "/tmp/project-a", "r1");
        insert_demo(&h, "/tmp/project-a", "r2");
        insert_demo(&h, "/tmp/project-b", "r3");

        let all = query_rows(h.conn(), None).unwrap();
        assert_eq!(all.len(), 3);

        let filtered = query_rows(h.conn(), Some("/tmp/project-b")).unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].run_id, "r3");
    }

    #[test]
    fn print_table_does_not_panic() {
        let rows = vec![Row {
            run_id: "r1".into(),
            project_path: "/x".into(),
            started_at: "2026-01-01T00:00:00Z".into(),
            ended_at: "".into(),
            final_state: "".into(),
            spent_usd: "0".into(),
        }];
        print_table(&rows);
    }
}
