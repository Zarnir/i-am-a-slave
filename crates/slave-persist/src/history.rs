//! SQLite-backed run history. v0 stub: schema bootstrap only — insert/query helpers land
//! in a follow-up turn (after `slave-cli::commands::projects` and `history` are defined).

use rusqlite::Connection;
use std::path::Path;

use crate::error::PersistError;

pub struct History {
    conn: Connection,
}

impl History {
    pub fn open(path: &Path) -> Result<Self, PersistError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(rusqlite_to_persist)?;
        conn.execute_batch(SCHEMA).map_err(rusqlite_to_persist)?;
        Ok(Self { conn })
    }

    pub fn conn(&self) -> &Connection { &self.conn }
}

fn rusqlite_to_persist(e: rusqlite::Error) -> PersistError {
    PersistError::Io(std::io::Error::other(e.to_string()))
}

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS projects (
    path        TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    first_seen  TEXT NOT NULL,
    last_seen   TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS runs (
    run_id        TEXT PRIMARY KEY,
    project_path  TEXT NOT NULL REFERENCES projects(path),
    started_at    TEXT NOT NULL,
    ended_at      TEXT,
    final_state   TEXT,
    spent_usd     TEXT NOT NULL DEFAULT '0',
    cap_usd       TEXT NOT NULL DEFAULT '0'
);

CREATE INDEX IF NOT EXISTS runs_project_idx ON runs(project_path);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_creates_schema() {
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("h.db");
        let h = History::open(&db).unwrap();
        let n: i64 = h.conn().query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('projects','runs')",
            [],
            |r| r.get(0),
        ).unwrap();
        assert_eq!(n, 2);
    }
}
