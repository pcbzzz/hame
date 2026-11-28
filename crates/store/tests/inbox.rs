//! The inbox projection and session state: items can be changed only while waiting, and
//! delivery takes an item's current text in the same transaction that removes it.

use harness_proto::control::session::{
    InboxItem, InputMode, SessionEvent, SessionId, SessionState, TurnOutcome,
};
use harness_store::{Store, StoreError};
use uuid::Uuid;

async fn setup() -> (tempfile::TempDir, Store, SessionId) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("harness.db")).unwrap();
    let session = store
        .create_session(None, "/work".into())
        .await
        .unwrap()
        .session
        .id;
    (dir, store, session)
}

async fn add(store: &Store, session: SessionId, text: &str, mode: InputMode) -> Uuid {
    let id = Uuid::now_v7();
    store
        .append(
            session,
            SessionEvent::InputAdded {
                item: InboxItem {
                    id,
                    text: text.into(),
                    mode,
                },
            },
        )
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn items_wait_in_order_and_can_be_changed() {
    let (_dir, store, session) = setup().await;
    let a = add(&store, session, "first", InputMode::Queue).await;
    let b = add(&store, session, "second", InputMode::Queue).await;
    store
        .append(
            session,
            SessionEvent::InputEdited {
                id: a,
                text: "first, edited".into(),
            },
        )
        .await
        .unwrap();
    store
        .append(
            session,
            SessionEvent::InputModeChanged {
                id: b,
                mode: InputMode::Steer,
            },
        )
        .await
        .unwrap();

    let inbox = store.inbox(session).await.unwrap();
    assert_eq!(
        inbox,
        vec![
            InboxItem {
                id: a,
                text: "first, edited".into(),
                mode: InputMode::Queue
            },
            InboxItem {
                id: b,
                text: "second".into(),
                mode: InputMode::Steer
            },
        ]
    );

    store
        .append(session, SessionEvent::InputCancelled { id: a })
        .await
        .unwrap();
    assert_eq!(store.inbox(session).await.unwrap().len(), 1);
}

#[tokio::test]
async fn delivery_takes_the_current_text_and_ends_waiting() {
    let (_dir, store, session) = setup().await;
    let id = add(&store, session, "draft", InputMode::Steer).await;
    store
        .append(
            session,
            SessionEvent::InputEdited {
                id,
                text: "final".into(),
            },
        )
        .await
        .unwrap();

    let written = store.deliver(session, id).await.unwrap();
    assert_eq!(
        written.record.unwrap().event,
        SessionEvent::InputDelivered {
            id,
            text: "final".into(),
            mode: InputMode::Steer
        }
    );
    assert!(store.inbox(session).await.unwrap().is_empty());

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
            store.append(session, event).await,
            Err(StoreError::InputNotWaiting(i)) if i == id
        ));
    }
    assert!(matches!(
        store.deliver(session, id).await,
        Err(StoreError::InputNotWaiting(_))
    ));
    // Deliveries only come from the inbox.
    assert!(matches!(
        store
            .append(
                session,
                SessionEvent::InputDelivered {
                    id,
                    text: "x".into(),
                    mode: InputMode::Queue
                }
            )
            .await,
        Err(StoreError::InvalidEvent(_))
    ));
}

#[tokio::test]
async fn items_belong_to_their_session() {
    let (_dir, store, session) = setup().await;
    let other = store
        .create_session(None, "/work".into())
        .await
        .unwrap()
        .session
        .id;
    let id = add(&store, session, "mine", InputMode::Queue).await;
    assert!(store.inbox(other).await.unwrap().is_empty());
    assert!(matches!(
        store.deliver(other, id).await,
        Err(StoreError::InputNotWaiting(_))
    ));
}

#[tokio::test]
async fn turns_set_the_session_state() {
    let (_dir, store, session) = setup().await;
    let state = |store: Store| async move { store.session(session).await.unwrap().unwrap().state };
    assert_eq!(state(store.clone()).await, SessionState::Idle);

    let started = SessionEvent::TurnStarted {
        model: "m".into(),
        reasoning: None,
    };
    store.append(session, started.clone()).await.unwrap();
    assert_eq!(state(store.clone()).await, SessionState::Running);
    store
        .append(
            session,
            SessionEvent::TurnEnded {
                outcome: TurnOutcome::Failed {
                    message: "no key".into(),
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(state(store.clone()).await, SessionState::Error);
    store.append(session, started).await.unwrap();
    store
        .append(
            session,
            SessionEvent::TurnEnded {
                outcome: TurnOutcome::Interrupted,
            },
        )
        .await
        .unwrap();
    assert_eq!(state(store.clone()).await, SessionState::Idle);
    // The list carries the state too.
    assert_eq!(
        store.list_sessions(false).await.unwrap()[0].state,
        SessionState::Idle
    );
}
