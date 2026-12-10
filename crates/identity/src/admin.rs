//! Admin keys: P-256, what the Secure Enclave offers, so every platform signs the same way.
//! Until hame ships signed for the Secure Enclave, an admin key is a file encrypted with a
//! passphrase, held by the client.

use std::path::Path;

use argon2::Argon2;
use chacha20poly1305::XChaCha20Poly1305;
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit};
use hame_platform::fs::PrivatePath;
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

/// An admin key held in memory, read from its passphrase-protected file.
#[derive(Debug)]
pub struct SoftwareKey(SigningKey);

#[derive(Debug, thiserror::Error)]
pub enum KeyFileError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("the passphrase is wrong")]
    WrongPassphrase,
    #[error("the admin key file is damaged")]
    Damaged,
}

/// The file: the key encrypted with XChaCha20-Poly1305 under a key Argon2id derives from the
/// passphrase (its default parameters, OWASP's recommended minimum).
#[derive(Serialize, Deserialize)]
struct KeyFile {
    salt: [u8; 16],
    nonce: [u8; 24],
    ciphertext: Vec<u8>,
}

impl SoftwareKey {
    pub fn generate() -> Self {
        Self(SigningKey::random(&mut rand_core::OsRng))
    }

    /// Writes the key to `path`, encrypted with `passphrase`, readable only by this user.
    pub fn save(&self, path: &Path, passphrase: &str) -> Result<(), KeyFileError> {
        let mut salt = [0; 16];
        rand_core::RngCore::fill_bytes(&mut rand_core::OsRng, &mut salt);
        let nonce = XChaCha20Poly1305::generate_nonce(&mut rand_core::OsRng);
        let secret = zeroize::Zeroizing::new(self.0.to_bytes());

        let ciphertext = cipher(passphrase, &salt)
            .encrypt(&nonce, secret.as_slice())
            .map_err(|_| KeyFileError::Damaged)?;
        let file = KeyFile {
            salt,
            nonce: nonce.into(),
            ciphertext,
        };
        let bytes = postcard::to_stdvec(&file).expect("a key file always encodes");
        path.write_private_atomic(&bytes)?;

        Ok(())
    }

    /// Reads the key at `path` with `passphrase`.
    pub fn open(path: &Path, passphrase: &str) -> Result<Self, KeyFileError> {
        let bytes = std::fs::read(path)?;
        let file: KeyFile = postcard::from_bytes(&bytes).map_err(|_| KeyFileError::Damaged)?;

        let secret = zeroize::Zeroizing::new(
            cipher(passphrase, &file.salt)
                .decrypt(&file.nonce.into(), file.ciphertext.as_slice())
                .map_err(|_| KeyFileError::WrongPassphrase)?,
        );
        let key = SigningKey::from_slice(&secret).map_err(|_| KeyFileError::Damaged)?;

        Ok(Self(key))
    }
}

fn cipher(passphrase: &str, salt: &[u8; 16]) -> XChaCha20Poly1305 {
    let mut key = zeroize::Zeroizing::new([0; 32]);
    Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut())
        .expect("a 32-byte key and 16-byte salt are within Argon2's limits");

    XChaCha20Poly1305::new(key.as_ref().into())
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
