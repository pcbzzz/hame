//! The singleton lock and private file permissions.

use std::fs::{File, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

use crate::{RunError, io_err};

/// An exclusive OS lock on `daemon.lock`, held for the daemon's lifetime. The OS releases it
/// when the process exits, including after a crash, so it can never go stale.
#[derive(Debug)]
pub struct DaemonLock {
    file: File,
}

impl DaemonLock {
    /// Takes the lock, or reports the pid of the daemon holding it.
    pub fn acquire(path: &Path) -> Result<Self, RunError> {
        let mut file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(io_err(format!("opening {}", path.display())))?;
        make_private_file(path)?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut contents = String::new();
                let _ = file.read_to_string(&mut contents);
                return Err(RunError::AlreadyRunning {
                    pid: contents.trim().parse().ok(),
                });
            }
            Err(TryLockError::Error(e)) => return Err(io_err("locking daemon.lock")(e)),
        }
        // Record our pid for diagnostics ("already running (pid N)").
        file.set_len(0).map_err(io_err("writing daemon.lock"))?;
        file.seek(SeekFrom::Start(0))
            .map_err(io_err("writing daemon.lock"))?;
        write!(file, "{}", std::process::id()).map_err(io_err("writing daemon.lock"))?;
        file.flush().map_err(io_err("writing daemon.lock"))?;
        Ok(Self { file })
    }
}

impl Drop for DaemonLock {
    fn drop(&mut self) {
        let _ = self.file.set_len(0);
        let _ = self.file.unlock();
    }
}

/// Creates `dir` (and parents) and makes it accessible only to the current user.
pub(crate) fn create_private_dir(dir: &Path) -> Result<(), RunError> {
    std::fs::create_dir_all(dir).map_err(io_err(format!("creating {}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(io_err(format!("restricting {}", dir.display())))?;
    }
    Ok(())
}

/// Makes `path` readable and writable only by the current user.
pub(crate) fn make_private_file(path: &Path) -> Result<(), RunError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(io_err(format!("restricting {}", path.display())))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The uid that owns `dir`. The daemon just created or secured that folder, so this is the
/// daemon's own user, found without any unsafe calls.
pub(crate) fn owner_uid(dir: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(dir).ok().map(|m| m.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_acquire_reports_the_holder() {
        let dir = tempfile_dir();
        let path = dir.join("daemon.lock");
        let first = DaemonLock::acquire(&path).unwrap();
        match DaemonLock::acquire(&path) {
            Err(RunError::AlreadyRunning { pid }) => assert_eq!(pid, Some(std::process::id())),
            other => panic!("expected AlreadyRunning, got {other:?}"),
        }
        drop(first);
        DaemonLock::acquire(&path).expect("lock is free again after drop");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("harness-lock-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }
}
