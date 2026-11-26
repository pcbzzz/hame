//! Local sockets: Unix sockets on macOS/Linux, named pipes on Windows, behind one API.

use std::path::{Path, PathBuf};

use harness_proto::paths;
use interprocess::local_socket::{
    ListenerOptions, Name,
    tokio::{Listener, Stream, prelude::*},
};
use tracing::warn;

#[derive(Debug, thiserror::Error)]
pub enum BindError {
    #[error(
        "socket path {0} is too long for this OS (max {max} bytes); set HARNESS_HOME to a shorter folder",
        max = paths::MAX_SOCKET_PATH_LEN
    )]
    PathTooLong(PathBuf),
    #[error("{context}: {source}")]
    Io {
        context: String,
        #[source]
        source: std::io::Error,
    },
}

/// The socket name for a socket path: the file itself on Unix, a derived pipe name on
/// Windows.
pub fn name(path: &Path) -> std::io::Result<Name<'static>> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::GenericFilePath;
        path.to_fs_name::<GenericFilePath>().map(|n| n.into_owned())
    }
    #[cfg(windows)]
    {
        use interprocess::local_socket::GenericNamespaced;
        paths::pipe_name_for(path)
            .to_ns_name::<GenericNamespaced>()
            .map(|n| n.into_owned())
    }
}

/// Binds a listener at `path`. The caller must hold the singleton lock for it: any socket
/// file already there belongs to a process that died, and is removed. The socket is made
/// private to the user, and removed again when the listener is dropped.
pub fn bind(path: &Path) -> Result<Listener, BindError> {
    if !paths::socket_path_fits(path) {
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
