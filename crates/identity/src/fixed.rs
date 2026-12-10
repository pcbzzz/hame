//! Serde for byte arrays longer than 32, which serde doesn't derive.

use serde::{Deserialize, Deserializer, Serializer};

pub fn serialize<S: Serializer, const N: usize>(bytes: &[u8; N], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_bytes(bytes)
}

pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(d: D) -> Result<[u8; N], D::Error> {
    let bytes: Vec<u8> = Deserialize::deserialize(d)?;

    bytes
        .try_into()
        .map_err(|_| serde::de::Error::custom(format!("expected {N} bytes")))
}
