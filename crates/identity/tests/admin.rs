//! Admin key files, through `SoftwareKey`.

use hame_identity::{AdminSigner, KeyFileError, SoftwareKey};

#[test]
fn an_admin_key_file_opens_only_with_its_passphrase() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("admin-key");
    let key = SoftwareKey::generate();
    key.save(&path, "correct horse").unwrap();

    let wrong = SoftwareKey::open(&path, "battery staple");
    let right = SoftwareKey::open(&path, "correct horse").unwrap();

    assert!(matches!(wrong, Err(KeyFileError::WrongPassphrase)));
    assert_eq!(right.key(), key.key());
}
