//! Images given to the model, from the Read tool or pasted into a message: decoded, scaled
//! down to fit the model's limits and stored as attachments.

use std::io::Cursor;

use hame_proto::conversation::Attachment;
use hame_store::Blobs;
use image::ImageFormat;

/// Images are scaled down to fit in this many pixels each way.
const MAX_SIDE: u32 = 2000;
/// And must encode to at most this many bytes of base64.
const MAX_BASE64: usize = 5 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ImageError {
    #[error("Couldn't decode the image: {0}")]
    Decode(image::ImageError),
    #[error("Couldn't scale the image: {0}")]
    Scale(image::ImageError),
    #[error("The image is too large to send ({0} MB encoded, the limit is 5 MB).")]
    TooLarge(usize),
    #[error("Couldn't store the image: {0}")]
    Store(std::io::Error),
}

/// Stores a PNG, JPEG, GIF or WebP image, scaled down to PNG first if it's bigger than the
/// model takes.
pub(crate) fn store(blobs: &Blobs, bytes: Vec<u8>) -> Result<Attachment, ImageError> {
    let format = image::guess_format(&bytes).map_err(ImageError::Decode)?;
    let decoded =
        image::load_from_memory_with_format(&bytes, format).map_err(ImageError::Decode)?;

    let (bytes, format, dimensions) = if decoded.width() <= MAX_SIDE && decoded.height() <= MAX_SIDE
    {
        (bytes, format, (decoded.width(), decoded.height()))
    } else {
        let scaled = decoded.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Lanczos3);
        let mut out = Cursor::new(Vec::new());
        scaled
            .write_to(&mut out, ImageFormat::Png)
            .map_err(ImageError::Scale)?;
        (
            out.into_inner(),
            ImageFormat::Png,
            (scaled.width(), scaled.height()),
        )
    };
    let encoded = encoded_len(&bytes);
    if encoded > MAX_BASE64 {
        return Err(ImageError::TooLarge(encoded / (1024 * 1024)));
    }

    blobs
        .put(&bytes, format.to_mime_type(), Some(dimensions))
        .map_err(ImageError::Store)
}

/// The size of `bytes` once base64-encoded, which is what the API's limits count.
pub(crate) fn encoded_len(bytes: &[u8]) -> usize {
    bytes.len().div_ceil(3) * 4
}
