//! Attachment files: what a client may name, and what a sweep may delete.

use std::collections::HashSet;

use hame_proto::control::session::SessionEvent;
use hame_proto::conversation::Block;
use hame_store::{Blobs, Store};

/// `blob.get` takes a hash from a client; it must never resolve to a file outside the store.
#[test]
fn a_hash_from_a_client_cannot_name_a_file_outside_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let blobs = Blobs::new(dir.path().join("blobs"));
    std::fs::write(dir.path().join("secret"), "private").unwrap();
    blobs.put(b"stored", "text/plain", None).unwrap();

    let attempts = ["../secret", "../../secret", "/etc/passwd", "", "ab"];

    for hash in attempts {
        assert_eq!(blobs.get(hash).unwrap(), None, "{hash:?}");
    }
}

/// A sweep that deleted a referenced attachment would lose it from history for good.
#[tokio::test]
async fn a_sweep_keeps_every_attachment_an_event_refers_to() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    let blobs = Blobs::new(dir.path().join("blobs"));
    let kept = blobs.put(b"kept", "image/png", Some((1, 1))).unwrap();
    let orphan = blobs.put(b"orphan", "image/png", Some((1, 1))).unwrap();
    let session = store
        .write(|tx| tx.sessions().create(None, "/work".into()))
        .await
        .unwrap()
        .session
        .id;
    let result = SessionEvent::ToolResult {
        tool_use_id: "t".into(),
        content: vec![Block::Image {
            attachment: kept.clone(),
        }],
        is_error: false,
    };
    store
        .write(move |tx| tx.sessions().append(session, result))
        .await
        .unwrap();

    let referenced: HashSet<String> = store.read(|tx| tx.sessions().attachments()).await.unwrap();
    let removed = blobs.sweep(&referenced).unwrap();

    assert_eq!(removed, 1);
    assert_eq!(
        blobs.get(&kept.hash).unwrap().as_deref(),
        Some(&b"kept"[..])
    );
    assert_eq!(blobs.get(&orphan.hash).unwrap(), None);
}
