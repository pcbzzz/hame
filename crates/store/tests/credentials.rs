//! Credential metadata: defaults per provider and ids that are never reused.

use std::sync::Arc;

use hame_store::{Store, StoreError, View};

fn store() -> (tempfile::TempDir, Arc<Store>) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    (dir, store)
}

async fn add(
    store: &Arc<Store>,
    provider: &str,
    label: &str,
) -> hame_proto::control::credential::CredentialInfo {
    let (provider, label) = (provider.to_string(), label.to_string());
    store
        .write(move |w| w.credentials().add(&provider, Some(label), "abcd"))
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
    let id = b.id.clone();
    assert!(
        store
            .write(move |w| w.credentials().set_default(&id))
            .await
            .unwrap()
            .is_default
    );
    let list = store.read(move |r| r.credentials().list()).await.unwrap();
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
    let id = a.id.clone();
    let removed = store
        .write(move |w| w.credentials().remove(&id))
        .await
        .unwrap();
    assert!(removed.is_default);
    let list = store.read(move |r| r.credentials().list()).await.unwrap();
    let defaults: Vec<_> = list
        .iter()
        .filter(|x| x.is_default)
        .map(|x| x.id.clone())
        .collect();
    assert_eq!(defaults, vec![c.id]);
    assert!(
        store
            .read(move |r| r.credentials().get(&a.id))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn unknown_credential_ids_are_not_found() {
    let (_dir, store) = store();
    assert!(matches!(
        store
            .write(move |w| w.credentials().remove("anthropic-000000"))
            .await,
        Err(StoreError::CredentialNotFound(_))
    ));
    assert!(matches!(
        store
            .write(move |w| w.credentials().set_default("anthropic-000000"))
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
        store
            .write(move |w| w.credentials().remove(&c.id))
            .await
            .unwrap();
    }
}
