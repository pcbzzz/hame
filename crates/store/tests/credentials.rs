//! Credential metadata: defaults per provider and ids that are never reused.

use harness_store::{Store, StoreError};

fn store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("harness.db")).unwrap();
    (dir, store)
}

async fn add(
    store: &Store,
    provider: &str,
    label: &str,
) -> harness_proto::control::credential::CredentialInfo {
    store
        .add_credential(provider.into(), Some(label.into()), "abcd".into())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_first_credential_per_provider_is_the_default() {
    let (_dir, store) = store();
    let a = add(&store, "anthropic", "a").await;
    let b = add(&store, "anthropic", "b").await;
    let other = add(&store, "openai", "o").await;
    assert!(a.is_default);
    assert!(!b.is_default);
    assert!(other.is_default, "defaults are per provider");
    assert!(a.id.starts_with("anthropic-") && a.id.len() == "anthropic-".len() + 6);
    assert_ne!(a.id, b.id);
}

#[tokio::test]
async fn set_default_moves_the_default_within_a_provider() {
    let (_dir, store) = store();
    let a = add(&store, "anthropic", "a").await;
    let b = add(&store, "anthropic", "b").await;
    let other = add(&store, "openai", "o").await;
    assert!(
        store
            .set_default_credential(b.id.clone())
            .await
            .unwrap()
            .is_default
    );
    let list = store.list_credentials().await.unwrap();
    let default_of = |id: &str| list.iter().find(|c| c.id == id).unwrap().is_default;
    assert!(!default_of(&a.id));
    assert!(default_of(&b.id));
    assert!(default_of(&other.id), "other providers are untouched");
}

#[tokio::test]
async fn removing_the_default_promotes_the_newest_remaining() {
    let (_dir, store) = store();
    let a = add(&store, "anthropic", "a").await;
    let _b = add(&store, "anthropic", "b").await;
    let c = add(&store, "anthropic", "c").await;
    let removed = store.remove_credential(a.id.clone()).await.unwrap();
    assert!(removed.is_default);
    let list = store.list_credentials().await.unwrap();
    let defaults: Vec<_> = list
        .iter()
        .filter(|x| x.is_default)
        .map(|x| x.id.clone())
        .collect();
    assert_eq!(defaults, vec![c.id]);
    assert!(store.credential(a.id).await.unwrap().is_none());
}

#[tokio::test]
async fn unknown_credential_ids_are_not_found() {
    let (_dir, store) = store();
    assert!(matches!(
        store.remove_credential("anthropic-000000".into()).await,
        Err(StoreError::CredentialNotFound(_))
    ));
    assert!(matches!(
        store
            .set_default_credential("anthropic-000000".into())
            .await,
        Err(StoreError::CredentialNotFound(_))
    ));
}

#[tokio::test]
async fn ids_are_never_reused() {
    let (_dir, store) = store();
    let mut seen = std::collections::HashSet::new();
    for i in 0..200 {
        let c = add(&store, "anthropic", &i.to_string()).await;
        assert!(seen.insert(c.id.clone()), "id {} issued twice", c.id);
        store.remove_credential(c.id).await.unwrap();
    }
}
