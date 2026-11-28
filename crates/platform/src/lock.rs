//! A singleton lock: an exclusive OS lock on a file, held for a process's lifetime. The OS
//! releases it when the process exits, including after a crash, so it can never go stale.

use std::fs::{File, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::fs::PrivatePath;

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another process holds the lock; `pid` is what it wrote into the file, if readable.
    #[error("already running{}", pid.map(|p| format!(" (pid {p})")).unwrap_or_default())]
    Held { pid: Option<u32> },
    #[error("lock file {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug)]
pub struct SingletonLock {
    file: File,
}

impl SingletonLock {
    /// Takes the lock and records this process's pid in it, or reports who holds it.
    pub fn acquire(path: &Path) -> Result<Self, LockError> {
        let io = |source| LockError::Io {
            path: path.to_path_buf(),
            source,
        };
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(io)?;
        path.make_private().map_err(io)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut contents = String::new();
                let _ = file.read_to_string(&mut contents);
                return Err(LockError::Held {
                    pid: contents.trim().parse().ok(),
                });
            }
            Err(TryLockError::Error(e)) => return Err(io(e)),
        }
        file.set_len(0).map_err(io)?;
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        write!(file, "{}", std::process::id()).map_err(io)?;
        file.flush().map_err(io)?;

        Ok(Self { file })
    }
}

impl Drop for SingletonLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = self.file.unlock();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A second daemon or supervisor must not start, and should say which process it lost
    /// to; once the first is gone the lock is free.
    #[test]
    fn a_second_process_is_told_who_holds_the_lock() {
        let dir = std::env::temp_dir().join(format!("harness-lock-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.lock");

        {
            let _first = SingletonLock::acquire(&path).unwrap();
            let second = SingletonLock::acquire(&path);

            let Err(LockError::Held { pid }) = second else {
                panic!("expected Held, got {second:?}");
            };
            assert_eq!(pid, Some(std::process::id()));
        }
        SingletonLock::acquire(&path).expect("free again once the holder is gone");

        let _ = std::fs::remove_dir_all(dir);
    }
}
