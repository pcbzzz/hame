//! This machine's device key: its identity among your devices and its iroh key
//! (docs/architecture/identity.md). Made on first start and kept in the secret store.

use hame_identity::DeviceSecret;
use hame_proto::control::provider::Secret;

use crate::secrets::{SecretError, SecretStore};

/// Its id in the secret store; `:` can't appear in a provider's name, so they never meet.
const SECRET_ID: &str = "hame:device-key";

/// The device key, made and stored the first time.
pub(crate) fn device_key(secrets: &dyn SecretStore) -> Result<DeviceSecret, SecretError> {
    if let Some(secret) = secrets.get(SECRET_ID)? {
        let bytes = decode(secret.expose())
            .ok_or_else(|| SecretError::Keychain(format!("{SECRET_ID} isn't a 32-byte hex key")))?;
        return Ok(DeviceSecret::from_bytes(&bytes));
    }
    let key = DeviceSecret::generate();
    let hex: String = key.to_bytes().iter().map(|b| format!("{b:02x}")).collect();
    secrets.set(SECRET_ID, &Secret::new(hex))?;

    Ok(key)
}

fn decode(hex: &str) -> Option<[u8; 32]> {
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<_>>()?;

    bytes.try_into().ok()
}

#[cfg(test)]
mod tests {
    use hame_platform::paths::Paths;

    use super::*;
    use crate::secrets::SecretStoreKind;

    #[test]
    fn a_restart_keeps_the_same_device_key() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::in_folder(dir.path());
        std::fs::create_dir_all(&paths.data).unwrap();

        let first = device_key(&*SecretStoreKind::File.open(&paths)).unwrap();
        let again = device_key(&*SecretStoreKind::File.open(&paths)).unwrap();

        assert_eq!(first.public(), again.public());
    }
}
