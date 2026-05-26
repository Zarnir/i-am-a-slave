//! `slave projects` — cross-project registry CRUD.
//!
//! The registry lives in the same SQLite DB as `slave history`: it lets the
//! user list every project `slave` has touched, manually pre-register a new
//! project (without ever running it), or evict a stale entry.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Subcommand;
use rusqlite::params;
use slave_persist::{history::History, GlobalPaths};

use crate::error::CliError;

#[derive(Debug, Clone, Subcommand)]
pub enum Action {
    /// Print all known projects (path · name · first_seen · last_seen).
    List,
    /// Add a project path to the registry. Re-add is a no-op (upsert touches `last_seen`).
    Add { path: PathBuf },
    /// Remove a project from the registry. Path must match exactly.
    Remove { path: PathBuf },
}

pub async fn execute(action: Action) -> Result<ExitCode, CliError> {
    let g = GlobalPaths::discover().map_err(|e| {
        CliError::from(anyhow::anyhow!(
            "could not resolve global data directory: {e}"
        ))
    })?;
    let db = g.history_db();
    let h = History::open(&db)
        .map_err(|e| CliError::from(anyhow::anyhow!("open {}: {e}", db.display())))?;

    match action {
        Action::List => list(h.conn()),
        Action::Add { path } => add(h.conn(), &path),
        Action::Remove { path } => remove(h.conn(), &path),
    }
}

fn list(conn: &rusqlite::Connection) -> Result<ExitCode, CliError> {
    let mut stmt = conn
        .prepare("SELECT path, name, first_seen, last_seen FROM projects ORDER BY last_seen DESC")
        .map_err(|e| CliError::from(anyhow::anyhow!("prepare: {e}")))?;
    let rows: Vec<(String, String, String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(|e| CliError::from(anyhow::anyhow!("query: {e}")))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| CliError::from(anyhow::anyhow!("collect: {e}")))?;

    if rows.is_empty() {
        println!("no projects registered yet");
        return Ok(ExitCode::SUCCESS);
    }

    let use_color = std::env::var_os("NO_COLOR").is_none();
    let bold = if use_color { "\x1b[1m" } else { "" };
    let dim = if use_color { "\x1b[2m" } else { "" };
    let reset = if use_color { "\x1b[0m" } else { "" };

    let path_w = rows.iter().map(|r| r.0.len()).max().unwrap_or(10).max(4);
    let name_w = rows.iter().map(|r| r.1.len()).max().unwrap_or(10).max(4);

    println!(
        "{bold}{:<pw$}  {:<nw$}  {:<25}  {:<25}{reset}",
        "path",
        "name",
        "first_seen",
        "last_seen",
        pw = path_w,
        nw = name_w
    );
    for (path, name, first_seen, last_seen) in rows {
        println!(
            "{path:<pw$}  {name:<nw$}  {dim}{first_seen:<25}{reset}  {dim}{last_seen:<25}{reset}",
            pw = path_w,
            nw = name_w
        );
    }
    Ok(ExitCode::SUCCESS)
}

fn add(conn: &rusqlite::Connection, path: &Path) -> Result<ExitCode, CliError> {
    let canonical = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string();
    let name = derive_name(&canonical);
    let now = jiff::Timestamp::now().to_string();

    let inserted = conn
        .execute(
            "INSERT INTO projects(path, name, first_seen, last_seen) \
             VALUES (?1, ?2, ?3, ?3) \
             ON CONFLICT(path) DO UPDATE SET last_seen = excluded.last_seen",
            params![canonical, name, now],
        )
        .map_err(|e| CliError::from(anyhow::anyhow!("insert: {e}")))?;

    let use_color = std::env::var_os("NO_COLOR").is_none();
    let ok = if use_color { "\x1b[1;32mok\x1b[0m" } else { "ok" };
    if inserted > 0 {
        println!("{ok} registered `{name}` at {canonical}");
    } else {
        println!("{ok} already registered: {canonical}");
    }
    Ok(ExitCode::SUCCESS)
}

fn remove(conn: &rusqlite::Connection, path: &Path) -> Result<ExitCode, CliError> {
    let canonical = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .to_string();

    let affected = conn
        .execute("DELETE FROM projects WHERE path = ?1", params![canonical])
        .map_err(|e| CliError::from(anyhow::anyhow!("delete: {e}")))?;

    let use_color = std::env::var_os("NO_COLOR").is_none();
    let ok = if use_color { "\x1b[1;32mok\x1b[0m" } else { "ok" };
    let warn = if use_color { "\x1b[1;33mwarn\x1b[0m" } else { "warn" };
    if affected > 0 {
        println!("{ok} removed {canonical}");
    } else {
        println!("{warn} no row matched {canonical}");
    }
    Ok(ExitCode::SUCCESS)
}

fn derive_name(canonical_path: &str) -> String {
    Path::new(canonical_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(canonical_path)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_in(tmp: &std::path::Path) -> History {
        History::open(&tmp.join("h.db")).unwrap()
    }

    #[test]
    fn list_handles_empty() {
        let td = tempfile::tempdir().unwrap();
        let h = open_in(td.path());
        let code = list(h.conn()).unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
    }

    #[test]
    fn add_then_list_and_remove() {
        let td = tempfile::tempdir().unwrap();
        let h = open_in(td.path());

        let demo = td.path().join("my-project");
        std::fs::create_dir_all(&demo).unwrap();

        add(h.conn(), &demo).unwrap();
        add(h.conn(), &demo).unwrap();

        let n: i64 = h
            .conn()
            .query_row("SELECT count(*) FROM projects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);

        let list_code = list(h.conn()).unwrap();
        assert_eq!(list_code, ExitCode::SUCCESS);

        remove(h.conn(), &demo).unwrap();
        let n_after: i64 = h
            .conn()
            .query_row("SELECT count(*) FROM projects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n_after, 0);
    }

    #[test]
    fn derive_name_uses_last_segment() {
        assert_eq!(derive_name("/x/y/proj"), "proj");
    }
}
