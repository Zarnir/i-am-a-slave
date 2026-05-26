use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LockError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("already locked by pid {0}")]
    AlreadyLocked(String),
}

/// flock-based single-writer guard. Holds an exclusive lock on the lockfile path for the
/// lifetime of this struct. Drop releases the lock. Writes the current pid into the file
/// for diagnostics — second processes show that pid in the `AlreadyLocked` error.
#[derive(Debug)]
pub struct ProjectLock {
    _file: File,
    path: PathBuf,
}

impl ProjectLock {
    pub fn acquire(lock_path: &Path) -> Result<Self, LockError> {
        if let Some(parent) = lock_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;

        match file.try_lock_exclusive() {
            Ok(()) => {
                use std::io::{Seek, SeekFrom, Write};
                let mut f = &file;
                f.set_len(0)?;
                f.seek(SeekFrom::Start(0))?;
                writeln!(f, "{}", std::process::id())?;
                Ok(Self { _file: file, path: lock_path.to_path_buf() })
            }
            Err(_) => {
                let holder = std::fs::read_to_string(lock_path).unwrap_or_else(|_| "unknown".into());
                Err(LockError::AlreadyLocked(holder.trim().to_string()))
            }
        }
    }

    pub fn path(&self) -> &Path { &self.path }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acquire_release_cycle() {
        let tmp = tempfile::tempdir().unwrap();
        let lp = tmp.path().join("a/.lock");
        {
            let lock = ProjectLock::acquire(&lp).unwrap();
            assert_eq!(lock.path(), lp.as_path());
        }
        // re-acquire after drop must succeed
        let _again = ProjectLock::acquire(&lp).unwrap();
    }

    #[test]
    fn second_holder_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let lp = tmp.path().join(".lock");
        let _first = ProjectLock::acquire(&lp).unwrap();
        let err = ProjectLock::acquire(&lp).unwrap_err();
        assert!(matches!(err, LockError::AlreadyLocked(_)));
    }
}
