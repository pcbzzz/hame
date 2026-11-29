//! Attachments: fetched by hash when a client shows one (docs/architecture/event-log.md).

use serde::{Deserialize, Serialize};

use super::Control;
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
