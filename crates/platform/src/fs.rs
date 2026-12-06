//! Files and folders only the current user can read: mode `0600`/`0700` on Unix; on
//! Windows a DACL letting in only the user and SYSTEM, with inherited entries cut off.

use std::io::Write;
use std::path::Path;

/// Making and writing files and folders only the current user can read.
pub trait PrivatePath {
    /// Creates this folder (and parents) and makes it accessible only to the current user.
    fn create_private_dir(&self) -> std::io::Result<()>;

    /// Makes this existing file readable and writable only by the current user.
    fn make_private(&self) -> std::io::Result<()>;

    /// Writes this file, created readable only by the current user (never briefly readable
    /// by others).
    fn write_private(&self, bytes: &[u8]) -> std::io::Result<()>;

    /// Replaces this file atomically: writes a temporary file next to it, then renames it.
    fn write_private_atomic(&self, bytes: &[u8]) -> std::io::Result<()>;
}

impl PrivatePath for Path {
    fn create_private_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(self, std::fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(windows)]
        crate::security::make_private(self, true)?;

        Ok(())
    }

    fn make_private(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(self, std::fs::Permissions::from_mode(0o600))?;
        }
        #[cfg(windows)]
        crate::security::make_private(self, false)?;

        Ok(())
    }

    fn write_private(&self, bytes: &[u8]) -> std::io::Result<()> {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(self)?
        };
        // A file that exists keeps its own DACL when opened, so it's replaced.
        #[cfg(windows)]
        let mut file = {
            match std::fs::remove_file(self) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            crate::security::create_private_file(self)?
        };
        file.write_all(bytes)?;

        file.sync_all()
    }

    fn write_private_atomic(&self, bytes: &[u8]) -> std::io::Result<()> {
        let tmp = self.with_added_extension("tmp");
        tmp.write_private(bytes)?;

        std::fs::rename(&tmp, self)
    }
}
