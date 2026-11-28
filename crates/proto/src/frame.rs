//! Length-prefixed frames: a 4-byte big-endian length, then the encoded message. Read and
//! written through [`FrameRead`] and [`FrameWrite`] on any async stream.

use std::future::Future;

use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest frame either side will send or accept.
pub const MAX_FRAME_LEN: u32 = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame of {0} bytes exceeds the {MAX_FRAME_LEN} byte limit")]
    TooLarge(u64),
    #[error("connection closed")]
    Closed,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not encode message: {0}")]
    Encode(serde_json::Error),
    #[error("could not decode message: {0}")]
    Decode(serde_json::Error),
}

/// Reading messages from a stream of frames.
pub trait FrameRead: AsyncRead + Unpin + Send {
    /// Reads and decodes one message. [`FrameError::Closed`] when the stream ends cleanly
    /// before a new frame starts.
    fn read_frame<T: DeserializeOwned>(
        &mut self,
    ) -> impl Future<Output = Result<T, FrameError>> + Send;
}

/// Writing messages as frames.
pub trait FrameWrite: AsyncWrite + Unpin + Send {
    /// Writes one message as a frame and flushes.
    fn write_frame<T: Serialize + Sync>(
        &mut self,
        message: &T,
    ) -> impl Future<Output = Result<(), FrameError>> + Send;
}

impl<R: AsyncRead + Unpin + Send + ?Sized> FrameRead for R {
    async fn read_frame<T: DeserializeOwned>(&mut self) -> Result<T, FrameError> {
        let mut len_bytes = [0u8; 4];
        match self.read_exact(&mut len_bytes).await {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(FrameError::Closed);
            }
            Err(e) => return Err(e.into()),
        }
        let len = u32::from_be_bytes(len_bytes);
        if len > MAX_FRAME_LEN {
            return Err(FrameError::TooLarge(u64::from(len)));
        }

        let mut body = vec![0u8; len as usize];
        self.read_exact(&mut body).await?;

        serde_json::from_slice(&body).map_err(FrameError::Decode)
    }
}

impl<W: AsyncWrite + Unpin + Send + ?Sized> FrameWrite for W {
    async fn write_frame<T: Serialize + Sync>(&mut self, message: &T) -> Result<(), FrameError> {
        let body = serde_json::to_vec(message).map_err(FrameError::Encode)?;
        let len = u32::try_from(body.len())
            .ok()
            .filter(|len| *len <= MAX_FRAME_LEN)
            .ok_or(FrameError::TooLarge(body.len() as u64))?;

        self.write_all(&len.to_be_bytes()).await?;
        self.write_all(&body).await?;
        self.flush().await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Msg {
        text: String,
    }

    #[tokio::test]
    async fn a_frame_split_across_reads_is_reassembled() {
        let mut frame = Vec::new();
        frame
            .write_frame(&Msg {
                text: "split across writes".into(),
            })
            .await
            .unwrap();
        let (mut a, mut b) = tokio::io::duplex(4);

        let writer = tokio::spawn(async move {
            for chunk in frame.chunks(3) {
                a.write_all(chunk).await.unwrap();
            }
        });
        let got: Msg = b.read_frame().await.unwrap();
        writer.await.unwrap();

        assert_eq!(got.text, "split across writes");
    }

    #[tokio::test]
    async fn an_oversized_length_is_refused_before_allocating() {
        let (mut a, mut b) = tokio::io::duplex(64);

        a.write_all(&(MAX_FRAME_LEN + 1).to_be_bytes())
            .await
            .unwrap();
        let err = b.read_frame::<Msg>().await.unwrap_err();

        assert!(matches!(err, FrameError::TooLarge(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_peer_closing_between_frames_reads_as_closed() {
        let mut b = {
            let (_a, b) = tokio::io::duplex(64);
            b
        };

        let err = b.read_frame::<Msg>().await.unwrap_err();

        assert!(matches!(err, FrameError::Closed), "{err:?}");
    }

    #[tokio::test]
    async fn a_peer_closing_mid_frame_is_an_error_not_a_clean_close() {
        let mut b = {
            let (mut a, b) = tokio::io::duplex(64);
            a.write_all(&10u32.to_be_bytes()).await.unwrap();
            a.write_all(b"abc").await.unwrap();
            b
        };

        let err = b.read_frame::<Msg>().await.unwrap_err();

        assert!(matches!(err, FrameError::Io(_)), "{err:?}");
    }
}
