//! Identity values in text protocols: postcard, then base64.

use base64::Engine;
use serde::Serialize;
use serde::de::DeserializeOwned;

#[derive(Debug, thiserror::Error)]
#[error("not an encoded {0}")]
pub struct TextError(&'static str);

pub fn to_text<T: Serialize>(value: &T) -> String {
    let bytes = postcard::to_stdvec(value).expect("identity values always encode");

    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Decodes a value `to_text` made; `what` names it in the error.
pub fn from_text<T: DeserializeOwned>(text: &str, what: &'static str) -> Result<T, TextError> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .map_err(|_| TextError(what))?;

    postcard::from_bytes(&bytes).map_err(|_| TextError(what))
}
