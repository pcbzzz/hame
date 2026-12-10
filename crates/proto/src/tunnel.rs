//! The tunnel socket (docs/architecture/clients.md#across-machines): a client on a node
//! names another of your nodes and a service there, and its daemon pipes the connection.
//! For the control service the client then runs the handshake end to end with that node;
//! for git, the stream is git's own protocol (docs/architecture/projects.md#how-a-sync-works).
//!
//! Length-prefixed JSON, read without buffering ahead, so the stream is the pipe as soon as
//! the reply is in. The node's daemon answers a git request the same way on `hame/git/1`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The longest request or reply.
const MAX_LEN: u32 = 4096;

/// A pipe to `node` (its device key) and the service there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub node: String,
    pub to: Service,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Service {
    Control,
    Git(Git),
}

/// A git service for a project on the node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Git {
    /// As git names it, e.g. `git-upload-pack`.
    pub service: String,
    /// The project's id or name.
    pub project: String,
    /// git's `GIT_PROTOCOL`, which asks for protocol v2.
    pub protocol: Option<String>,
}

/// Sends a request; `Err` carries the other side's reason for refusing it.
pub async fn request<S, T>(stream: &mut S, request: &T) -> std::io::Result<Result<(), String>>
where
    S: AsyncRead + AsyncWrite + Unpin,
    T: Serialize,
{
    let text = serde_json::to_string(request).expect("requests serialize");
    write(stream, &text).await?;
    let reply = read(stream).await?;

    Ok(match reply.is_empty() {
        true => Ok(()),
        false => Err(reply),
    })
}

pub async fn read_request<S, T>(stream: &mut S) -> std::io::Result<T>
where
    S: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let text = read(stream).await?;

    serde_json::from_str(&text).map_err(std::io::Error::other)
}

/// Answers a request: `None` once the pipe is open, or why it couldn't be.
pub async fn reply<S: AsyncWrite + Unpin>(
    stream: &mut S,
    error: Option<&str>,
) -> std::io::Result<()> {
    write(stream, error.unwrap_or_default()).await
}

async fn write<S: AsyncWrite + Unpin>(stream: &mut S, text: &str) -> std::io::Result<()> {
    stream.write_u32(text.len() as u32).await?;
    stream.write_all(text.as_bytes()).await?;

    stream.flush().await
}

async fn read<S: AsyncRead + Unpin>(stream: &mut S) -> std::io::Result<String> {
    let len = stream.read_u32().await?;
    if len > MAX_LEN {
        return Err(std::io::Error::other("tunnel message too long"));
    }
    let mut bytes = vec![0; len as usize];
    stream.read_exact(&mut bytes).await?;

    String::from_utf8(bytes).map_err(std::io::Error::other)
}
