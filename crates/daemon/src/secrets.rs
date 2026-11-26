//! Where credential secrets live: the OS keychain when there is one, otherwise a file in
//! the data folder that only this user can read (what `gh`, the AWS CLI and Claude Code do
//! on Linux). Encrypting that file with a key stored next to it would add nothing.
//!
//! `HARNESS_SECRET_STORE` picks explicitly: `keychain`, `file`, or `auto` (the default:
//! keychain, falling back to the file when the keychain can't be used).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use harness_proto::credential::Secret;
use harness_proto::paths::Paths;
use tracing::warn;

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("keychain: {0}")]
    Keychain(String),
    #[error("secrets file {path}: {message}")]
    File { path: PathBuf, message: String },
    #[error("unknown HARNESS_SECRET_STORE value `{0}` (use keychain, file or auto)")]
    UnknownStore(String),
}

/// Storage for secrets, keyed by credential id.
pub trait SecretStore: Send + Sync + std::fmt::Debug {
    fn set(&self, id: &str, secret: &Secret) -> Result<(), SecretError>;
    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError>;
    /// Removes a secret; removing a missing one is fine.
    fn delete(&self, id: &str) -> Result<(), SecretError>;
}

/// Opens the store chosen by `HARNESS_SECRET_STORE` (default `auto`).
pub fn open(paths: &Paths) -> Result<Box<dyn SecretStore>, SecretError> {
    let file = FileStore::new(paths.data.join("credentials.json"));
    let choice = std::env::var("HARNESS_SECRET_STORE").unwrap_or_else(|_| "auto".into());
    Ok(match choice.as_str() {
        "file" => Box::new(file),
        "keychain" => Box::new(KeychainStore::new(paths)),
        "auto" => Box::new(AutoStore {
            keychain: KeychainStore::new(paths),
            file,
        }),
        other => return Err(SecretError::UnknownStore(other.to_string())),
    })
}

/// The OS keychain. Entries are named after the data folder, so separate installs
/// (different `HARNESS_HOME`s) don't share secrets.
#[derive(Debug)]
pub struct KeychainStore {
    service: String,
}

impl KeychainStore {
    pub fn new(paths: &Paths) -> Self {
        Self {
            service: format!("harness ({})", paths.data.display()),
        }
    }

    fn entry(&self, id: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(&self.service, id).map_err(|e| SecretError::Keychain(e.to_string()))
    }
}

impl SecretStore for KeychainStore {
    fn set(&self, id: &str, secret: &Secret) -> Result<(), SecretError> {
        self.entry(id)?
            .set_password(secret.expose())
            .map_err(|e| SecretError::Keychain(e.to_string()))
    }

    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError> {
        match self.entry(id)?.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        match self.entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }
}

/// A JSON file of `id -> secret`, readable only by this user, replaced atomically.
#[derive(Debug)]
pub struct FileStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl FileStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Mutex::new(()),
        }
    }

    fn err(&self, message: impl ToString) -> SecretError {
        SecretError::File {
            path: self.path.clone(),
            message: message.to_string(),
        }
    }

    fn read(&self) -> Result<BTreeMap<String, String>, SecretError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| self.err(e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(self.err(e)),
        }
    }

    fn write(&self, map: &BTreeMap<String, String>) -> Result<(), SecretError> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir).map_err(|e| self.err(e))?;
        let tmp = self.path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(map).map_err(|e| self.err(e))?;
        write_private(&tmp, &bytes).map_err(|e| self.err(e))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| self.err(e))
    }
}

/// Writes a file that only this user can read, created with those permissions (never
/// briefly world-readable).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

impl SecretStore for FileStore {
    fn set(&self, id: &str, secret: &Secret) -> Result<(), SecretError> {
        let _guard = self.lock.lock().expect("secrets file lock poisoned");
        let mut map = self.read()?;
        map.insert(id.to_string(), secret.expose().to_string());
        self.write(&map)
    }

    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError> {
        let _guard = self.lock.lock().expect("secrets file lock poisoned");
        Ok(self.read()?.get(id).map(Secret::new))
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        let _guard = self.lock.lock().expect("secrets file lock poisoned");
        let mut map = self.read()?;
        if map.remove(id).is_some() {
            self.write(&map)?;
        }
        Ok(())
    }
}

/// The keychain when it works, the file otherwise. Reads check both, so a secret is found
/// wherever it was stored.
#[derive(Debug)]
struct AutoStore {
    keychain: KeychainStore,
    file: FileStore,
}

impl SecretStore for AutoStore {
    fn set(&self, id: &str, secret: &Secret) -> Result<(), SecretError> {
        match self.keychain.set(id, secret) {
            Ok(()) => Ok(()),
            Err(e) => {
                warn!(error = %e, "keychain unavailable; storing the secret in a private file instead");
                self.file.set(id, secret)
            }
        }
    }

    fn get(&self, id: &str) -> Result<Option<Secret>, SecretError> {
        match self.keychain.get(id) {
            Ok(Some(secret)) => return Ok(Some(secret)),
            Ok(None) => {}
            Err(e) => warn!(error = %e, "keychain unavailable; checking the secrets file"),
        }
        self.file.get(id)
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        if let Err(e) = self.keychain.delete(id) {
            warn!(error = %e, "keychain unavailable while deleting a secret");
        }
        self.file.delete(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_store_round_trip_and_permissions() {
        let dir = std::env::temp_dir().join(format!("harness-secrets-{}", std::process::id()));
        let store = FileStore::new(dir.join("credentials.json"));
        assert_eq!(store.get("a").unwrap(), None);
        store.set("a", &Secret::new("one")).unwrap();
        store.set("b", &Secret::new("two")).unwrap();
        assert_eq!(store.get("a").unwrap(), Some(Secret::new("one")));
        store.delete("a").unwrap();
        store.delete("missing").unwrap();
        assert_eq!(store.get("a").unwrap(), None);
        assert_eq!(store.get("b").unwrap(), Some(Secret::new("two")));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("credentials.json"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(!dir.join("credentials.json.tmp").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Touches the real OS keychain, so it's skipped unless asked for:
    /// `cargo nextest run -p harness-daemon --run-ignored only -E 'test(keychain)'`
    #[test]
    #[ignore = "uses the real OS keychain"]
    fn keychain_round_trip() {
        let store = KeychainStore {
            service: format!("harness-keychain-test-{}", std::process::id()),
        };
        let id = "test-credential";
        assert_eq!(store.get(id).unwrap(), None, "starts empty");
        store.set(id, &Secret::new("not-a-real-key-1")).unwrap();
        assert_eq!(
            store.get(id).unwrap(),
            Some(Secret::new("not-a-real-key-1"))
        );
        store.set(id, &Secret::new("not-a-real-key-2")).unwrap();
        assert_eq!(
            store.get(id).unwrap(),
            Some(Secret::new("not-a-real-key-2")),
            "overwrites"
        );
        store.delete(id).unwrap();
        assert_eq!(store.get(id).unwrap(), None, "deleted");
        store.delete(id).unwrap();
    }
}
