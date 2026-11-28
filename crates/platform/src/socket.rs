//! Local sockets: Unix sockets on macOS/Linux, named pipes on Windows, behind one API.

use std::path::{Path, PathBuf};

use interprocess::local_socket::{
    ListenerOptions, Name,
    tokio::{Listener, Stream, prelude::*},
};
use tracing::warn;

/// Longest socket path the OS accepts (`sun_path` minus the trailing NUL).
pub const MAX_PATH_LEN: usize = if cfg!(target_os = "linux") { 107 } else { 103 };

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error(
        "socket path {0} is too long for this OS (max {max} bytes); set HARNESS_HOME to a shorter folder",
        max = MAX_PATH_LEN
    )]
    PathTooLong(PathBuf),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

/// Whether `path` fits in a Unix socket address.
pub fn path_fits(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_PATH_LEN
}

/// The Windows named pipe name for a socket path. Pipes live in their own namespace, so the
/// name is derived with a fixed hash (FNV-1a): daemon and client must compute the same name
/// even when built by different compiler versions.
pub fn pipe_name(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }

    format!("harness-{hash:016x}")
}

/// The socket name for a socket path: the file itself on Unix, a derived pipe name on
/// Windows.
fn name(path: &Path) -> std::io::Result<Name<'static>> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::GenericFilePath;
        path.to_fs_name::<GenericFilePath>().map(|n| n.into_owned())
    }
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        pipe_name(path)
            .to_ns_name::<GenericNamespaced>()
            .map(|n| n.into_owned())
    }
}

/// Binds a listener at `path`. The caller must hold the singleton lock for it: any socket
/// file already there belongs to a process that died, and is removed. The socket is made
/// private to the user, and removed again when the listener is dropped.
pub fn bind(path: &Path) -> Result<Listener, BindError> {
    if !path_fits(path) {
        return Err(BindError::PathTooLong(path.to_path_buf()));
    }
    let io = |context: String| move |source| BindError::Io { context, source };
    match std::fs::remove_file(path) {
        Ok(()) => tracing::info!(path = %path.display(), "removed stale socket"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io("removing stale socket".into())(e)),
    }
    let listener = ListenerOptions::new()
        .name(name(path).map_err(io("building socket name".into()))?)
        .reclaim_name(true)
        .create_tokio()
        .map_err(io(format!("binding {}", path.display())))?;
    #[cfg(unix)]
    crate::fs::make_private_file(path).map_err(io(format!("restricting {}", path.display())))?;

    Ok(listener)
}

pub async fn connect(path: &Path) -> std::io::Result<Stream> {
    Stream::connect(name(path)?).await
}

/// Whether a connect error means nothing is listening (as opposed to, say, permissions).
pub fn is_absent(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

/// Whether a connecting process belongs to `owner`. The socket's folder and file
/// permissions already enforce this; checking the peer's uid is a second layer.
pub fn peer_allowed(stream: &Stream, owner: Option<u32>) -> bool {
    let Some(owner) = owner else {
        return true;
    };
    match stream.peer_creds() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipe_name_never_changes_between_builds() {
        let name = pipe_name(Path::new("/h/run/daemon.sock"));

        assert_ne!(name, pipe_name(Path::new("/other/run/daemon.sock")));
        // Pinned value: changing the hash would break daemons and clients of other versions.
        assert_eq!(name, "harness-34864db335cdabb1");
    }

    #[test]
    fn a_socket_path_too_long_for_the_os_is_caught() {
        let long = format!("/{}", "x".repeat(MAX_PATH_LEN));

        assert!(path_fits(Path::new("/tmp/h/run/daemon.sock")));
        assert!(!path_fits(Path::new(&long)));
    }
}
