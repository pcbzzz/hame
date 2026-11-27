//! End-to-end tests for sessions and subscriptions through a real daemon.

mod common;

use std::time::Duration;

use common::Home;
use harness_client::{Client, ClientError, ConnectOptions, Subscription};
use harness_proto::message::ErrorCode;
use harness_proto::session::{SessionEvent, SubscriptionItem};

async fn client(home: &Home) -> Client {
    home.status(); // starts the daemon
    Client::connect(ConnectOptions::new(home.paths(), "test"))
        .await
        .unwrap()
}

async fn next(sub: &mut Subscription) -> SubscriptionItem {
    tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("subscription stalled")
        .expect("stream ended")
        .expect("stream failed")
}

/// Returns (seq, event) for an event item; panics on anything else.
fn event(item: SubscriptionItem) -> (u64, SessionEvent) {
    match item {
        SubscriptionItem::Event { record } => (record.seq, record.event),
        other => panic!("expected an event, got {other:?}"),
    }
}

#[tokio::test]
async fn sessions_are_created_renamed_and_archived() {
    let home = Home::new();
    let client = client(&home).await;
    let session = client
        .create_session(Some("first".into()), Some("/work".into()))
        .await
        .unwrap();
    assert_eq!(session.title.as_deref(), Some("first"));
    assert_eq!(session.working_dir.as_deref(), Some("/work"));
    assert_eq!(session.last_seq, 1);

    let renamed = client
        .rename_session(session.id, Some("second".into()))
        .await
        .unwrap();
    assert_eq!(renamed.title.as_deref(), Some("second"));
    let archived = client.archive_session(session.id).await.unwrap();
    assert!(archived.archived);
    assert!(client.list_sessions(false).await.unwrap().is_empty());
    let all = client.list_sessions(true).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].last_seq, 3);
    assert!(!client.unarchive_session(session.id).await.unwrap().archived);

    let missing = client.archive_session(uuid::Uuid::now_v7()).await;
    assert!(matches!(missing, Err(ClientError::Daemon(e)) if e.code == ErrorCode::NotFound));
}

#[tokio::test]
async fn history_survives_a_daemon_restart() {
    let home = Home::new();
    let id = {
        let client = client(&home).await;
        let session = client
            .create_session(Some("kept".into()), None)
            .await
            .unwrap();
        client
            .rename_session(session.id, Some("still kept".into()))
            .await
            .unwrap();
        session.id
    };
    assert!(home.run(&["daemon", "stop"]).status.success());
    common::wait_until(Duration::from_secs(5), || !home.socket().exists());

    let client = client(&home).await; // auto-starts a fresh daemon
    let sessions = client.list_sessions(false).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].title.as_deref(), Some("still kept"));

    let mut sub = client.subscribe(id, 0).await.unwrap();
    assert!(matches!(
        event(next(&mut sub).await),
        (1, SessionEvent::Created { .. })
    ));
    assert!(matches!(
        event(next(&mut sub).await),
        (2, SessionEvent::Renamed { .. })
    ));
    assert_eq!(next(&mut sub).await, SubscriptionItem::CaughtUp { seq: 2 });
}

#[tokio::test]
async fn subscriptions_from_several_clients_see_the_same_live_events() {
    let home = Home::new();
    let writer = client(&home).await;
    let session = writer.create_session(None, None).await.unwrap();

    let a = client(&home).await;
    let b = client(&home).await;
    let mut sub_a = a.subscribe(session.id, 0).await.unwrap();
    let mut sub_b = b.subscribe(session.id, 1).await.unwrap();
    assert!(matches!(event(next(&mut sub_a).await), (1, _)));
    assert_eq!(
        next(&mut sub_a).await,
        SubscriptionItem::CaughtUp { seq: 1 }
    );
    assert_eq!(
        next(&mut sub_b).await,
        SubscriptionItem::CaughtUp { seq: 1 }
    );

    for i in 0..20 {
        writer
            .rename_session(session.id, Some(i.to_string()))
            .await
            .unwrap();
    }
    for expected in 2..=21 {
        assert_eq!(event(next(&mut sub_a).await).0, expected);
        assert_eq!(event(next(&mut sub_b).await).0, expected);
    }
}

#[tokio::test]
async fn subscribing_to_a_missing_session_fails() {
    let home = Home::new();
    let client = client(&home).await;
    let mut sub = client.subscribe(uuid::Uuid::now_v7(), 0).await.unwrap();
    match sub.next().await {
        Some(Err(ClientError::Daemon(e))) => assert_eq!(e.code, ErrorCode::NotFound),
        other => panic!("expected not found, got {other:?}"),
    }
    assert!(
        sub.next().await.is_none(),
        "the stream is over after its error"
    );
}

#[tokio::test]
async fn dropping_a_subscription_leaves_the_connection_usable() {
    let home = Home::new();
    let client = client(&home).await;
    let session = client.create_session(None, None).await.unwrap();
    {
        let mut sub = client.subscribe(session.id, 0).await.unwrap();
        next(&mut sub).await;
    }
    // The cancelled stream's late messages must not confuse later calls.
    for _ in 0..10 {
        client.status().await.unwrap();
    }
    let mut again = client.subscribe(session.id, 0).await.unwrap();
    assert!(matches!(event(next(&mut again).await), (1, _)));
}

/// Speaking the protocol directly: a cancel ends the stream on the daemon with a
/// `cancelled` response, and the connection keeps working.
#[cfg(unix)]
#[tokio::test]
async fn cancel_ends_the_stream_on_the_daemon() {
    use harness_proto::frame;
    use harness_proto::handshake::{Hello, HelloReply};
    use harness_proto::message::{
        Call, ClientMessage, Outcome, ServerMessage, SessionSubscribeParams,
    };
    use interprocess::local_socket::{GenericFilePath, tokio::Stream, tokio::prelude::*};

    let home = Home::new();
    let session = client(&home)
        .await
        .create_session(None, None)
        .await
        .unwrap();

    let name = home
        .socket()
        .to_fs_name::<GenericFilePath>()
        .unwrap()
        .into_owned();
    let (mut rd, mut wr) = tokio::io::split(Stream::connect(name).await.unwrap());
    frame::write(&mut wr, &Hello::new("raw-test"))
        .await
        .unwrap();
    assert!(matches!(
        frame::read::<_, HelloReply>(&mut rd).await.unwrap(),
        HelloReply::Welcome(_)
    ));

    let subscribe = Call::SessionSubscribe(SessionSubscribeParams {
        session: session.id,
        after_seq: 0,
    });
    frame::write(&mut wr, &ClientMessage::Request(subscribe.into_request(1)))
        .await
        .unwrap();
    // Read until caught up.
    loop {
        match frame::read::<_, ServerMessage>(&mut rd).await.unwrap() {
            ServerMessage::StreamItem(item) => {
                assert_eq!(item.id, 1);
                if item.item["item"] == "caught_up" {
                    break;
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    frame::write(&mut wr, &ClientMessage::Cancel { id: 1 })
        .await
        .unwrap();
    let ServerMessage::Response(response) = frame::read(&mut rd).await.unwrap() else {
        panic!("expected the stream's final response");
    };
    assert_eq!(response.id, 1);
    assert!(matches!(response.outcome, Outcome::Error(e) if e.code == ErrorCode::Cancelled));

    // Same connection, new request.
    frame::write(
        &mut wr,
        &ClientMessage::Request(Call::DaemonStatus.into_request(2)),
    )
    .await
    .unwrap();
    let ServerMessage::Response(response) = frame::read(&mut rd).await.unwrap() else {
        panic!("expected a response");
    };
    assert_eq!(response.id, 2);
    assert!(matches!(response.outcome, Outcome::Result(_)));
}
