//! Admin keys: P-256, what the Secure Enclave offers, so every platform signs the same way.

use p256::ecdsa::signature::{Signer, Verifier};
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};

/// An admin's public key, as written into the device list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct AdminKey(#[serde(with = "crate::fixed")] [u8; 33]);

impl AdminKey {
    /// Whether `signature` is this key's over `message`.
    pub(crate) fn verifies(&self, message: &[u8], signature: &[u8; 64]) -> bool {
        let (Ok(key), Ok(signature)) = (
            VerifyingKey::from_sec1_bytes(&self.0),
            Signature::from_slice(signature),
        ) else {
            return false;
        };

        key.verify(message, &signature).is_ok()
    }

    pub(crate) fn as_bytes(&self) -> &[u8; 33] {
        &self.0
    }
}

/// Signs as an admin. Hardware keys implement it so the private key never leaves the device.
pub trait AdminSigner: std::fmt::Debug {
    fn key(&self) -> AdminKey;
    /// Signs `message`; hardware keys ask for the person's presence first.
    fn sign(&self, message: &[u8]) -> Result<[u8; 64], String>;
}

/// An admin key held in memory: Linux's passphrase-protected file, once decrypted.
#[derive(Debug)]
pub struct SoftwareKey(SigningKey);

impl SoftwareKey {
    pub fn generate() -> Self {
        Self(SigningKey::random(&mut rand_core::OsRng))
    }
}

impl AdminSigner for SoftwareKey {
    fn key(&self) -> AdminKey {
        let point = self.0.verifying_key().to_encoded_point(true);
        let bytes = point
            .as_bytes()
            .try_into()
            .expect("a compressed P-256 point is 33 bytes");

        AdminKey(bytes)
    }

    fn sign(&self, message: &[u8]) -> Result<[u8; 64], String> {
        let signature: Signature = self.0.sign(message);

        Ok(signature.to_bytes().into())
    }
}
