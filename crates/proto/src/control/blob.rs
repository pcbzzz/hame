//! Attachments: stored by a client before the message that carries them, and fetched by
//! hash when a client shows one (docs/architecture/event-log.md).

use serde::{Deserialize, Serialize};

use super::Control;
use crate::conversation::Attachment;
use crate::rpc::Method;

/// An attachment's content, by the hash an event's block refers to it with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobGet {
    pub hash: String,
}

impl Method for BlobGet {
    type Service = Control;
    const NAME: &'static str = "blob.get";
    type Output = Blob;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    /// The content, base64-encoded.
    pub data: String,
}

/// Stores a PNG, JPEG, GIF or WebP image for a message to carry, scaled down if it's bigger
/// than models take. Not kept unless a message refers to it before the daemon restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobPut {
    /// The content, base64-encoded.
    pub data: String,
}

impl Method for BlobPut {
    type Service = Control;
    const NAME: &'static str = "blob.put";
    type Output = Attachment;
}
