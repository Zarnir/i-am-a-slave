use directories::ProjectDirs;
use std::path::{Path, PathBuf};

use crate::error::PersistError;

/// Filesystem layout for a single `slave`-managed project. All paths are derived from
/// the project root; no IO performed in constructors.
#[derive(Clone, Debug)]
pub struct ProjectPaths {
    pub root: PathBuf,
}

impl ProjectPaths {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn slave_dir(&self) -> PathBuf       { self.root.join(".slave") }
    pub fn spec_md(&self) -> PathBuf         { self.slave_dir().join("spec.md") }
    pub fn spec_lock(&self) -> PathBuf       { self.slave_dir().join("spec.lock.json") }
    pub fn progress(&self) -> PathBuf        { self.slave_dir().join("progress.json") }
    pub fn budget(&self) -> PathBuf          { self.slave_dir().join("budget.json") }
    pub fn lock_file(&self) -> PathBuf       { self.slave_dir().join(".lock") }
    pub fn gitignore(&self) -> PathBuf       { self.slave_dir().join(".gitignore") }
    pub fn verify_toml(&self) -> PathBuf     { self.slave_dir().join("verify.toml") }

    pub fn agents_dir(&self) -> PathBuf      { self.slave_dir().join("agents") }
    pub fn worktrees_dir(&self) -> PathBuf   { self.slave_dir().join("worktrees") }
    pub fn logs_dir(&self) -> PathBuf        { self.slave_dir().join("logs") }
    pub fn rfcs_dir(&self) -> PathBuf        { self.slave_dir().join("rfcs") }

    pub fn worktree_for(&self, sprint_idx: u32, story_id: &str) -> PathBuf {
        let safe_story = story_id.replace(['/', '\\'], "_");
        self.worktrees_dir().join(format!("{:02}-{}", sprint_idx, safe_story))
    }

    pub fn run_log_dir(&self, run_id: &str) -> PathBuf {
        self.logs_dir().join(run_id)
    }

    /// Walk upward from `start` until a directory containing `.slave/` is found, or `Err`.
    pub fn discover(start: &Path) -> Result<Self, PersistError> {
        let mut cur = Some(start.to_path_buf());
        while let Some(p) = cur {
            if p.join(".slave").is_dir() {
                return Ok(Self::new(p));
            }
            cur = p.parent().map(|x| x.to_path_buf());
        }
        Err(PersistError::ProjectRootMissing(start.to_path_buf()))
    }
}

/// Per-user paths for slave's global state: config, baked-in agent overrides, run history DB.
/// Resolved via XDG on Linux, `~/Library/Application Support` on macOS, `%APPDATA%` on Windows.
#[derive(Clone, Debug)]
pub struct GlobalPaths {
    dirs: ProjectDirs,
}

impl GlobalPaths {
    pub fn discover() -> Result<Self, PersistError> {
        let dirs = ProjectDirs::from("dev", "slave", "slave")
            .ok_or(PersistError::GlobalPathsUnavailable)?;
        Ok(Self { dirs })
    }

    pub fn config_dir(&self) -> &Path       { self.dirs.config_dir() }
    pub fn data_dir(&self) -> &Path         { self.dirs.data_dir() }
    pub fn cache_dir(&self) -> &Path        { self.dirs.cache_dir() }

    pub fn config_toml(&self) -> PathBuf    { self.config_dir().join("config.toml") }
    pub fn agents_dir(&self) -> PathBuf     { self.config_dir().join("agents") }
    pub fn history_db(&self) -> PathBuf     { self.data_dir().join("history.db") }
    pub fn sessions_dir(&self) -> PathBuf   { self.data_dir().join("sessions") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_paths_derive_correctly() {
        let p = ProjectPaths::new("/proj");
        assert_eq!(p.slave_dir(), PathBuf::from("/proj/.slave"));
        assert_eq!(p.progress(), PathBuf::from("/proj/.slave/progress.json"));
        assert_eq!(p.worktree_for(2, "S-003"), PathBuf::from("/proj/.slave/worktrees/02-S-003"));
    }

    #[test]
    fn worktree_path_sanitises_separators() {
        let p = ProjectPaths::new("/proj");
        assert_eq!(
            p.worktree_for(0, "foo/bar"),
            PathBuf::from("/proj/.slave/worktrees/00-foo_bar")
        );
    }

    #[test]
    fn discover_finds_root() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("a/b/c");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(tmp.path().join(".slave")).unwrap();
        let found = ProjectPaths::discover(&nested).unwrap();
        // canonicalise both sides to handle macOS /var -> /private/var symlink
        assert_eq!(
            std::fs::canonicalize(&found.root).unwrap(),
            std::fs::canonicalize(tmp.path()).unwrap()
        );
    }

    #[test]
    fn discover_returns_error_when_no_dotslave() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("nope");
        std::fs::create_dir_all(&nested).unwrap();
        // start in a fresh subdir that has no .slave anywhere on the way to /
        let err = ProjectPaths::discover(&nested);
        // either the walk hits a real .slave somewhere above (unlikely in a temp dir),
        // or it errors. We accept either, but we want the explicit error path:
        if let Ok(found) = err {
            // sanity: if the walk succeeded, it must have found a real .slave dir
            assert!(found.slave_dir().exists());
        } else {
            // expected on a normal system
            assert!(matches!(err.unwrap_err(), PersistError::ProjectRootMissing(_)));
        }
    }

    #[test]
    fn global_paths_resolve() {
        let g = GlobalPaths::discover().unwrap();
        assert!(g.config_dir().to_string_lossy().to_lowercase().contains("slave"));
        assert!(g.history_db().to_string_lossy().ends_with("history.db"));
    }
}
