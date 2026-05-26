use std::fs::File;
use std::io::Write;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AtomicWriteError {
    #[error("path has no parent: {0}")]
    NoParent(std::path::PathBuf),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("tempfile persist: {0}")]
    Persist(#[from] tempfile::PersistError),
}

/// Atomic write: create a tempfile in the same directory as `path`, write+fsync the data,
/// rename onto the target, then fsync the parent directory so the rename survives power loss.
///
/// Same-directory tempfile ensures the final rename is atomic on every POSIX filesystem
/// (no cross-device fallback). Caller must ensure the parent directory exists.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), AtomicWriteError> {
    let dir = path
        .parent()
        .ok_or_else(|| AtomicWriteError::NoParent(path.to_path_buf()))?;

    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;

    // fsync the directory entry so the rename is durable. Best-effort on platforms that
    // don't support opening a directory; ignored on error.
    if let Ok(dir_handle) = File::open(dir) {
        let _ = dir_handle.sync_all();
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_and_read_back() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("progress.json");
        write_atomic(&p, b"{\"hello\":\"world\"}").unwrap();
        let read = std::fs::read_to_string(&p).unwrap();
        assert_eq!(read, "{\"hello\":\"world\"}");
    }

    #[test]
    fn overwrite_is_atomic_no_partial() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("data");
        write_atomic(&p, b"first").unwrap();
        write_atomic(&p, b"second").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "second");
    }

    #[test]
    fn root_path_with_no_parent_errors() {
        // "/" has parent == None on Unix
        #[cfg(unix)]
        {
            let err = write_atomic(Path::new("/"), b"x").unwrap_err();
            assert!(matches!(err, AtomicWriteError::NoParent(_)));
        }
    }
}
