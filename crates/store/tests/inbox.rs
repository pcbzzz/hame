//! The inbox projection and session state: items can be changed only while waiting, and
//! delivery takes an item's current text in the same transaction that removes it.

use std::sync::Arc;

use hame_proto::control::session::{
    InboxItem, InputKind, InputMode, SessionEvent, SessionId, SessionState, TurnOutcome,
};
use hame_store::{Store, StoreError};
use uuid::Uuid;

async fn setup() -> (tempfile::TempDir, Arc<Store>, SessionId) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("hame.db")).unwrap();
    let session = store
        .write(move |w| w.sessions().create(None, "/work".into()))
        .await
        .unwrap()
        .session
        .id;
    (dir, store, session)
}

async fn add(
    store: &Arc<Store>,
    session: SessionId,
    text: &str,
    mode: InputMode,
    kind: InputKind,
) -> Uuid {
    let id = Uuid::now_v7();
    let text = text.to_string();
    store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::InputAdded {
                    item: InboxItem {
                        id,
                        text,
                        attachments: Vec::new(),
                        mode,
                        kind,
                    },
                },
            )
        })
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn items_wait_in_order_and_can_be_changed() {
    let (_dir, store, session) = setup().await;
    let a = add(
        &store,
        session,
        "first",
        InputMode::Queue,
        InputKind::Message,
    )
    .await;
    let b = add(
        &store,
        session,
        "second",
        InputMode::Queue,
        InputKind::Message,
    )
    .await;
    store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::InputEdited {
                    id: a,
                    text: "first, edited".into(),
                },
            )
        })
        .await
        .unwrap();
    store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::InputModeChanged {
                    id: b,
                    mode: InputMode::Steer,
                },
            )
        })
        .await
        .unwrap();

    let inbox = store
        .read(move |r| r.inbox().waiting(session))
        .await
        .unwrap();
    assert_eq!(
        inbox,
        vec![
            InboxItem {
                id: a,
                text: "first, edited".into(),
                attachments: Vec::new(),
                mode: InputMode::Queue,
                kind: InputKind::Message,
            },
            InboxItem {
                id: b,
                text: "second".into(),
                attachments: Vec::new(),
                mode: InputMode::Steer,
                kind: InputKind::Message,
            },
        ]
    );

    store
        .write(move |w| {
            w.sessions()
                .append(session, SessionEvent::InputCancelled { id: a })
        })
        .await
        .unwrap();
    assert_eq!(
        store
            .read(move |r| r.inbox().waiting(session))
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_notice_can_be_cancelled_but_not_edited_or_switched() {
    let (_dir, store, session) = setup().await;
    let id = add(
        &store,
        session,
        "a command ended",
        InputMode::Steer,
        InputKind::Notice,
    )
    .await;

    let edited = store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::InputEdited {
                    id,
                    text: "something else".into(),
                },
            )
        })
        .await;
    let switched = store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::InputModeChanged {
                    id,
                    mode: InputMode::Queue,
                },
            )
        })
        .await;
    let cancelled = store
        .write(move |w| {
            w.sessions()
                .append(session, SessionEvent::InputCancelled { id })
        })
        .await;

    assert!(matches!(edited, Err(StoreError::NotChangeable(x)) if x == id));
    assert!(matches!(switched, Err(StoreError::NotChangeable(x)) if x == id));
    assert!(cancelled.is_ok());
}

#[tokio::test]
async fn delivery_takes_the_current_text_and_ends_waiting() {
    let (_dir, store, session) = setup().await;
    let id = add(
        &store,
        session,
        "draft",
        InputMode::Steer,
        InputKind::Message,
    )
    .await;
    store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::InputEdited {
                    id,
                    text: "final".into(),
                },
            )
        })
        .await
        .unwrap();

    let written = store
        .write(move |w| w.inbox().deliver(session, id))
        .await
        .unwrap();
    assert_eq!(
        written.record.unwrap().event,
        SessionEvent::InputDelivered {
            id,
            text: "final".into(),
            attachments: Vec::new(),
            mode: InputMode::Steer,
            kind: InputKind::Message,
        }
    );
    assert!(
        store
            .read(move |r| r.inbox().waiting(session))
            .await
            .unwrap()
            .is_empty()
    );

    // Once delivered, it can't be changed, cancelled or delivered again.
    for event in [
        SessionEvent::InputEdited {
            id,
            text: "late".into(),
        },
        SessionEvent::InputModeChanged {
            id,
            mode: InputMode::Queue,
        },
        SessionEvent::InputCancelled { id },
    ] {
        assert!(matches!(
            store.write(move |w| w.sessions().append(session, event)).await,
            Err(StoreError::InputNotWaiting(i)) if i == id
        ));
    }
    assert!(matches!(
        store.write(move |w| w.inbox().deliver(session, id)).await,
        Err(StoreError::InputNotWaiting(_))
    ));
    // Deliveries only come from the inbox.
    assert!(matches!(
        store
            .write(move |w| w.sessions().append(
                session,
                SessionEvent::InputDelivered {
                    id,
                    text: "x".into(),
                    attachments: Vec::new(),
                    mode: InputMode::Queue,
                    kind: InputKind::Message,
                }
            ))
            .await,
        Err(StoreError::InvalidEvent(_))
    ));
}

#[tokio::test]
async fn items_belong_to_their_session() {
    let (_dir, store, session) = setup().await;
    let other = store
        .write(move |w| w.sessions().create(None, "/work".into()))
        .await
        .unwrap()
        .session
        .id;
    let id = add(
        &store,
        session,
        "mine",
        InputMode::Queue,
        InputKind::Message,
    )
    .await;
    assert!(
        store
            .read(move |r| r.inbox().waiting(other))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        store.write(move |w| w.inbox().deliver(other, id)).await,
        Err(StoreError::InputNotWaiting(_))
    ));
}

#[tokio::test]
async fn turns_set_the_session_state() {
    let (_dir, store, session) = setup().await;
    let state = |store: Arc<Store>| async move {
        store
            .read(move |r| r.sessions().get(session))
            .await
            .unwrap()
            .unwrap()
            .state
    };
    assert_eq!(state(store.clone()).await, SessionState::Idle);

    let started = SessionEvent::TurnStarted {
        model: "m".into(),
        reasoning: None,
    };
    store
        .write({
            let started = started.clone();
            move |w| w.sessions().append(session, started)
        })
        .await
        .unwrap();
    assert_eq!(state(store.clone()).await, SessionState::Running);
    store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::TurnEnded {
                    outcome: TurnOutcome::Failed {
                        message: "no key".into(),
                    },
                },
            )
        })
        .await
        .unwrap();
    assert_eq!(state(store.clone()).await, SessionState::Error);
    store
        .write(move |w| w.sessions().append(session, started))
        .await
        .unwrap();
    store
        .write(move |w| {
            w.sessions().append(
                session,
                SessionEvent::TurnEnded {
                    outcome: TurnOutcome::Interrupted,
                },
            )
        })
        .await
        .unwrap();
    assert_eq!(state(store.clone()).await, SessionState::Idle);
    // The list carries the state too.
    assert_eq!(
        store.read(move |r| r.sessions().list(false)).await.unwrap()[0].state,
        SessionState::Idle
    );
}
