//! Providers: names are unique, since a model names its provider.

use hame_proto::control::provider::ProviderType;
use hame_store::{Store, StoreError};

/// Two providers under one name would make `name/model` ambiguous.
#[tokio::test]
async fn a_provider_name_can_only_be_added_once() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    store
        .write(|tx| {
            tx.providers()
                .add("anthropic", ProviderType::Anthropic, None, Some("abcd"))
        })
        .await
        .unwrap();

    let again = store
        .write(|tx| {
            tx.providers()
                .add("anthropic", ProviderType::Anthropic, None, Some("wxyz"))
        })
        .await;

    assert!(matches!(again, Err(StoreError::ProviderExists(name)) if name == "anthropic"));
    let listed = store.read(|tx| tx.providers().list()).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].hint.as_deref(), Some("abcd"), "the first is kept");
}
