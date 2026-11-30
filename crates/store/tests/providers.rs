//! Providers: names are unique, since a model names its provider.

use hame_proto::control::provider::{ModelInfo, ProviderType};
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

/// A re-added provider of the same name may be a different account; it must not inherit the
/// old one's models.
#[tokio::test]
async fn removing_a_provider_removes_its_cached_models() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    let model = ModelInfo {
        id: "claude-opus-5-5".into(),
        display_name: "Claude Opus 5.5".into(),
        context_window: Some(1_000_000),
        max_output_tokens: Some(128_000),
        reasoning_levels: vec!["low".into(), "max".into()],
    };
    store
        .write(move |tx| {
            tx.providers()
                .add("anthropic", ProviderType::Anthropic, None, None)?;
            tx.models().replace("anthropic", &[model])
        })
        .await
        .unwrap();

    store
        .write(|tx| {
            tx.providers().remove("anthropic")?;
            tx.providers()
                .add("anthropic", ProviderType::Anthropic, None, None)
        })
        .await
        .unwrap();

    let (models, fetched_at) = store
        .read(|tx| {
            Ok((
                tx.models().list("anthropic")?,
                tx.models().fetched_at("anthropic")?,
            ))
        })
        .await
        .unwrap();
    assert!(models.is_empty());
    assert_eq!(fetched_at, None);
}
