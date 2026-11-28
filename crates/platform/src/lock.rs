//! A singleton lock: an exclusive OS lock on a file, held for a process's lifetime. The OS
//! releases it when the process exits, including after a crash, so it can never go stale.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

use crate::fs::PrivatePath;

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another process holds the lock.
    #[error("already running")]
    Held,
    #[error("lock file {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Held while this process is the only one of its kind; released when dropped.
#[derive(Debug)]
pub struct SingletonLock {
    _file: File,
}

impl SingletonLock {
    /// Takes the lock, or reports that another process holds it.
    pub fn acquire(path: &Path) -> Result<Self, LockError> {
        let io = |source| LockError::Io {
            path: path.to_path_buf(),
            source,
        };
        let file = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(io)?;
        path.make_private().map_err(io)?;

        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(TryLockError::WouldBlock) => Err(LockError::Held),
            Err(TryLockError::Error(e)) => Err(io(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second daemon or supervisor must not start; once the first is gone the lock is
    /// free.
    #[test]
    fn a_second_process_is_refused_until_the_first_is_gone() {
        let dir = std::env::temp_dir().join(format!("harness-lock-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.lock");

        {
            let _first = SingletonLock::acquire(&path).unwrap();
            let second = SingletonLock::acquire(&path);

            assert!(matches!(second, Err(LockError::Held)), "{second:?}");
        }
        SingletonLock::acquire(&path).expect("free again once the holder is gone");

        let _ = std::fs::remove_dir_all(dir);
    }
}
