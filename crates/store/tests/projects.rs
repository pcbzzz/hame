//! Trusted projects.

use hame_store::{Store, StoreError, View};

#[tokio::test]
async fn a_project_added_twice_keeps_its_first_record_until_removed() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    assert!(
        store
            .read(move |r| r.projects().list())
            .await
            .unwrap()
            .is_empty()
    );

    let a = store
        .write(move |w| w.projects().add("/h/P/a"))
        .await
        .unwrap();
    store
        .write(move |w| w.projects().add("/h/P/b"))
        .await
        .unwrap();
    // Adding again keeps the original record.
    let again = store
        .write(move |w| w.projects().add("/h/P/a"))
        .await
        .unwrap();
    assert_eq!(again, a);

    let paths: Vec<_> = store
        .read(move |r| r.projects().list())
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.path)
        .collect();
    assert_eq!(paths, vec!["/h/P/a", "/h/P/b"]);

    store
        .write(move |w| w.projects().remove("/h/P/a"))
        .await
        .unwrap();
    assert_eq!(
        store
            .read(move |r| r.projects().list())
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(matches!(
        store.write(move |w| w.projects().remove("/h/P/a")).await,
        Err(StoreError::ProjectNotFound(_))
    ));
}
