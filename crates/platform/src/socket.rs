//! Local sockets: Unix sockets on macOS/Linux, named pipes on Windows, behind one API.

use std::path::{Path, PathBuf};

use interprocess::local_socket::{
    ListenerOptions, Name,
    tokio::{Listener, Stream, prelude::*},
};

/// Longest socket path the OS accepts (`sun_path` minus the trailing NUL).
pub const MAX_PATH_LEN: usize = if cfg!(target_os = "linux") { 107 } else { 103 };

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error(
        "socket path {} is too long for this OS (max {MAX_PATH_LEN} bytes); set HAME_HOME to a shorter folder",
        .0.display()
    )]
    PathTooLong(PathBuf),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// Nothing is listening there (as opposed to, say, a permissions problem).
    #[error("nothing is listening")]
    Absent,
    #[error(transparent)]
    Io(std::io::Error),
}

/// Where a local socket lives: a Unix socket file, or on Windows a named pipe whose name is
/// derived from the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SocketPath(PathBuf);

impl SocketPath {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    /// Whether it fits in a Unix socket address. A Windows pipe name is derived from the
    /// path, so any path fits.
    pub fn fits(&self) -> bool {
        !cfg!(unix) || self.0.as_os_str().len() <= MAX_PATH_LEN
    }

    /// Its Windows named pipe name. Pipes live in their own namespace, so the name is derived
    /// with a fixed hash (FNV-1a) of the path as UTF-8: daemon and client must compute the
    /// same name even when built by different compiler versions.
    pub fn pipe_name(&self) -> String {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in self.0.to_string_lossy().as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }

        format!("hame-{hash:016x}")
    }

    /// Binds a listener here. The caller must hold the singleton lock for it: any socket
    /// file already there belongs to a process that died, and is removed. The socket is
    /// made private to the user, and removed again when the listener is dropped.
    pub fn bind(&self) -> Result<Listener, BindError> {
        if !self.fits() {
            return Err(BindError::PathTooLong(self.0.clone()));
        }
        let path = &self.0;
        let io = |context: String| move |source| BindError::Io { context, source };
        match std::fs::remove_file(path) {
            Ok(()) => tracing::info!(path = %path.display(), "removed stale socket"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io("removing stale socket".into())(e)),
        }

        let listener = ListenerOptions::new()
            .name(self.name().map_err(io("building socket name".into()))?)
            .reclaim_name(true)
            .create_tokio()
            .map_err(io(format!("binding {}", path.display())))?;
        #[cfg(unix)]
        {
            use crate::fs::PrivatePath;
            path.make_private()
                .map_err(io(format!("restricting {}", path.display())))?;
        }

        Ok(listener)
    }

    /// Connects to whatever is listening here.
    pub async fn connect(&self) -> Result<Stream, ConnectError> {
        let name = self.name().map_err(ConnectError::Io)?;

        Stream::connect(name).await.map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                ConnectError::Absent
            }
            _ => ConnectError::Io(e),
        })
    }

    /// The socket name: the file itself on Unix, the derived pipe name on Windows.
    fn name(&self) -> std::io::Result<Name<'static>> {
        #[cfg(unix)]
        {
            use interprocess::local_socket::GenericFilePath;
            self.0
                .as_path()
                .to_fs_name::<GenericFilePath>()
                .map(|n| n.into_owned())
        }
        #[cfg(windows)]
        {
            use interprocess::local_socket::GenericNamespaced;
            self.pipe_name()
                .to_ns_name::<GenericNamespaced>()
                .map(|n| n.into_owned())
        }
    }
}

/// Checking who's on the other end of a local connection.
pub trait PeerCheck {
    /// Whether the connecting process belongs to `owner`. The socket's folder and file
    /// permissions already enforce this; checking the peer's uid is a second layer.
    fn peer_is(&self, owner: Option<u32>) -> bool;
}

#[cfg(unix)]
impl PeerCheck for Stream {
    fn peer_is(&self, owner: Option<u32>) -> bool {
        use tracing::warn;

        let Some(owner) = owner else {
            return true;
        };

        match self.peer_creds() {
            Ok(creds) => match creds.euid() {
                Some(uid) if uid == owner => true,
                Some(uid) => {
                    warn!(uid, "refused connection from another user");
                    false
                }
                None => true,
            },
            Err(e) => {
                warn!(error = %e, "could not read peer credentials; refusing connection");
                false
            }
        }
    }
}

/// Elsewhere there's no owner uid to compare, so every peer is let through.
#[cfg(not(unix))]
impl PeerCheck for Stream {
    fn peer_is(&self, _owner: Option<u32>) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipe_name_never_changes_between_builds() {
        let socket = SocketPath::new("/h/run/daemon.sock".into());
        let other = SocketPath::new("/other/run/daemon.sock".into());

        assert_ne!(socket.pipe_name(), other.pipe_name());
        // Pinned value: changing the hash would break daemons and clients of other versions.
        assert_eq!(socket.pipe_name(), "hame-34864db335cdabb1");
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_path_too_long_for_the_os_is_caught() {
        let long = SocketPath::new(format!("/{}", "x".repeat(MAX_PATH_LEN)).into());

        assert!(SocketPath::new("/tmp/h/run/daemon.sock".into()).fits());
        assert!(!long.fits());
    }
}
