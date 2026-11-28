//! Trusted projects.

use harness_store::{Store, StoreError};

#[tokio::test]
async fn a_project_added_twice_keeps_its_first_record_until_removed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("harness.db")).unwrap();
    assert!(store.list_projects().await.unwrap().is_empty());

    let a = store.add_project("/h/P/a".into()).await.unwrap();
    store.add_project("/h/P/b".into()).await.unwrap();
    // Adding again keeps the original record.
    let again = store.add_project("/h/P/a".into()).await.unwrap();
    assert_eq!(again, a);

    let paths: Vec<_> = store
        .list_projects()
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.path)
        .collect();
    assert_eq!(paths, vec!["/h/P/a", "/h/P/b"]);

    store.remove_project("/h/P/a".into()).await.unwrap();
    assert_eq!(store.list_projects().await.unwrap().len(), 1);
    assert!(matches!(
        store.remove_project("/h/P/a".into()).await,
        Err(StoreError::ProjectNotFound(_))
    ));
}
