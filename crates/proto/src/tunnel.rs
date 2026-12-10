//! The tunnel socket (docs/architecture/clients.md#across-machines): a client on a node
//! names another of your nodes, and its daemon pipes the connection there. The client then
//! runs the control service's handshake end to end with that node.
//!
//! Plain length-prefixed text, read without buffering ahead, so the stream is the pipe as
//! soon as the reply is in.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The longest request or reply: a key, or an error message.
const MAX_LEN: u32 = 4096;

/// Asks for a pipe to `node` (its device key); `Err` carries the daemon's reason.
pub async fn request<S>(stream: &mut S, node: &str) -> std::io::Result<Result<(), String>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    write(stream, node).await?;
    let reply = read(stream).await?;

    Ok(match reply.is_empty() {
        true => Ok(()),
        false => Err(reply),
    })
}

/// The node a client asked for.
pub async fn read_request<S: AsyncRead + Unpin>(stream: &mut S) -> std::io::Result<String> {
    read(stream).await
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
