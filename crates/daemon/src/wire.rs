//! Messages between your nodes on their own ALPNs: postcard, each after its length.

use iroh::endpoint::{RecvStream, SendStream};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The largest message: a device list of thousands of operations.
const MAX_MESSAGE: u32 = 4 << 20;

/// Reads one length-prefixed postcard message.
pub(crate) async fn read<T: DeserializeOwned>(recv: &mut RecvStream) -> std::io::Result<T> {
    let len = recv.read_u32().await?;
    if len > MAX_MESSAGE {
        return Err(std::io::Error::other("message too large"));
    }
    let mut bytes = vec![0; len as usize];
    AsyncReadExt::read_exact(recv, &mut bytes).await?;

    postcard::from_bytes(&bytes).map_err(std::io::Error::other)
}

pub(crate) async fn write<T: Serialize>(send: &mut SendStream, message: &T) -> std::io::Result<()> {
    let bytes = postcard::to_stdvec(message).map_err(std::io::Error::other)?;
    send.write_u32(bytes.len() as u32).await?;
    AsyncWriteExt::write_all(send, &bytes).await
}
