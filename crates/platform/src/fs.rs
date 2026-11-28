//! Files and folders only the current user can read.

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

    /// The uid that owns this folder. Used on a folder this process just created or
    /// secured, so it's this process's own user, found without any unsafe calls.
    fn owner_uid(&self) -> Option<u32>;
}

impl PrivatePath for Path {
    fn create_private_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(self)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(self, std::fs::Permissions::from_mode(0o700))?;
        }

        Ok(())
    }

    fn make_private(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(self, std::fs::Permissions::from_mode(0o600))?;
        }

        Ok(())
    }

    fn write_private(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(self)?;
        file.write_all(bytes)?;

        file.sync_all()
    }

    fn write_private_atomic(&self, bytes: &[u8]) -> std::io::Result<()> {
        let tmp = self.with_added_extension("tmp");
        tmp.write_private(bytes)?;

        std::fs::rename(&tmp, self)
    }

    fn owner_uid(&self) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(self).ok().map(|m| m.uid())
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}
