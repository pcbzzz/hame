//! Messages as length-prefixed JSON frames: tokio-util's length-delimited codec (a 4-byte
//! big-endian length, then the body) with serde_json on top.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

/// Largest frame either side will send or accept.
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("connection closed")]
    Closed,
    /// Includes a frame over [`MAX_FRAME_LEN`] and a stream that ends mid-frame.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not encode message: {0}")]
    Encode(serde_json::Error),
    #[error("could not decode message: {0}")]
    Decode(serde_json::Error),
}

/// Reads messages from a stream of frames.
#[derive(Debug)]
pub struct FrameReader<R>(FramedRead<R, LengthDelimitedCodec>);

/// Writes messages as frames.
#[derive(Debug)]
pub struct FrameWriter<W>(FramedWrite<W, LengthDelimitedCodec>);

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub fn new(reader: R) -> Self {
        let codec = LengthDelimitedCodec::builder()
            .max_frame_length(MAX_FRAME_LEN)
            .new_codec();

        Self(FramedRead::new(reader, codec))
    }

    /// Reads and decodes one message. [`FrameError::Closed`] when the stream ends cleanly
    /// before a new frame starts.
    pub async fn read<T: DeserializeOwned>(&mut self) -> Result<T, FrameError> {
        let frame = self.0.next().await.ok_or(FrameError::Closed)??;

        serde_json::from_slice(&frame).map_err(FrameError::Decode)
    }
}

impl<W: AsyncWrite + Unpin> FrameWriter<W> {
    pub fn new(writer: W) -> Self {
        let codec = LengthDelimitedCodec::builder()
            .max_frame_length(MAX_FRAME_LEN)
            .new_codec();

        Self(FramedWrite::new(writer, codec))
    }

    /// Writes one message as a frame and flushes.
    pub async fn write<T: Serialize>(&mut self, message: &T) -> Result<(), FrameError> {
        let body = serde_json::to_vec(message).map_err(FrameError::Encode)?;
        self.0.send(Bytes::from(body)).await?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use tokio::io::AsyncWriteExt;

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Msg {
        text: String,
    }

    /// The wire format other clients implement: a 4-byte big-endian length, then JSON.
    #[tokio::test]
    async fn a_frame_is_a_big_endian_length_then_json() {
        let mut writer = FrameWriter::new(Vec::new());

        writer.write(&Msg { text: "hi".into() }).await.unwrap();

        let body = br#"{"text":"hi"}"#;
        let mut expected = (body.len() as u32).to_be_bytes().to_vec();
        expected.extend_from_slice(body);
        assert_eq!(writer.0.into_inner(), expected);
    }

    #[tokio::test]
    async fn an_oversized_length_is_refused_before_allocating() {
        let (mut a, b) = tokio::io::duplex(64);
        let mut reader = FrameReader::new(b);

        a.write_all(&(MAX_FRAME_LEN as u32 + 1).to_be_bytes())
            .await
            .unwrap();
        let err = reader.read::<Msg>().await.unwrap_err();

        assert!(matches!(err, FrameError::Io(_)), "{err:?}");
    }

    #[tokio::test]
    async fn a_peer_closing_between_frames_reads_as_closed() {
        let mut reader = {
            let (_a, b) = tokio::io::duplex(64);
            FrameReader::new(b)
        };

        let err = reader.read::<Msg>().await.unwrap_err();

        assert!(matches!(err, FrameError::Closed), "{err:?}");
    }

    #[tokio::test]
    async fn a_peer_closing_mid_frame_is_an_error_not_a_clean_close() {
        let mut reader = {
            let (mut a, b) = tokio::io::duplex(64);
            a.write_all(&10u32.to_be_bytes()).await.unwrap();
            a.write_all(b"abc").await.unwrap();
            FrameReader::new(b)
        };

        let err = reader.read::<Msg>().await.unwrap_err();

        assert!(matches!(err, FrameError::Io(_)), "{err:?}");
    }
}
