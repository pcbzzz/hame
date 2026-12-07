//! End-to-end tests for sessions and subscriptions through a real daemon.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{Home, next};
use hame_client::{Client, ConnectOptions, Connection, FeedItem, SessionFeed};
use hame_proto::control::DaemonStatus;
use hame_proto::control::config::ProjectAdd;
use hame_proto::control::session::{
    SessionArchive, SessionCreate, SessionList, SessionRename, SessionSetDir, SessionSubscribe,
    SessionUnarchive,
};
use hame_proto::control::session::{SessionEvent, SessionInfo, SubscriptionItem};
use hame_proto::rpc::client;
use hame_proto::rpc::message::ErrorCode;

/// Adds a project and creates a session in it.
async fn new_session(home: &Home, client: &Client, title: Option<&str>) -> SessionInfo {
    let project = home.folder("project");
    client
        .call(ProjectAdd {
            path: (project.display().to_string()),
        })
        .await
        .unwrap();
    client
        .call(SessionCreate {
            title: title.map(Into::into),
            working_dir: (project.display().to_string()),
        })
        .await
        .unwrap()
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
    let client = home.client().await;
    let session = new_session(&home, &client, Some("first")).await;
    assert_eq!(session.title.as_deref(), Some("first"));
    assert_eq!(
        session.working_dir,
        home.folder("project").display().to_string()
    );
    assert_eq!(session.last_seq, 1);

    let renamed = client
        .call(SessionRename {
            session: session.id,
            title: Some("second".into()),
        })
        .await
        .unwrap();
    assert_eq!(renamed.title.as_deref(), Some("second"));
    let archived = client
        .call(SessionArchive {
            session: session.id,
        })
        .await
        .unwrap();
    assert!(archived.archived);
    assert!(
        client
            .call(SessionList {
                include_archived: false
            })
            .await
            .unwrap()
            .sessions
            .is_empty()
    );
    let all = client
        .call(SessionList {
            include_archived: true,
        })
        .await
        .unwrap()
        .sessions;
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].last_seq, 3);
    assert!(
        !client
            .call(SessionUnarchive {
                session: session.id
            })
            .await
            .unwrap()
            .archived
    );

    let missing = client
        .call(SessionArchive {
            session: uuid::Uuid::now_v7(),
        })
        .await;
    assert!(matches!(missing, Err(client::Error::Remote(e)) if e.code == ErrorCode::NotFound));
}

#[tokio::test]
async fn history_survives_a_daemon_restart() {
    let home = Home::new();
    let id = {
        let client = home.client().await;
        let session = new_session(&home, &client, Some("kept")).await;
        client
            .call(SessionRename {
                session: session.id,
                title: Some("still kept".into()),
            })
            .await
            .unwrap();
        session.id
    };
    assert!(home.run(&["daemon", "stop"]).status.success());
    common::wait_until(Duration::from_secs(5), || !home.listening());

    let client = home.client().await; // auto-starts a fresh daemon
    let sessions = client
        .call(SessionList {
            include_archived: false,
        })
        .await
        .unwrap()
        .sessions;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].title.as_deref(), Some("still kept"));

    let mut sub = client
        .stream(SessionSubscribe {
            session: id,
            after_seq: 0,
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut sub).await,
        SubscriptionItem::Head {
            from_seq: 1,
            gap: false
        }
    );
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
    let writer = home.client().await;
    let session = new_session(&home, &writer, None).await;

    let a = home.client().await;
    let b = home.client().await;
    let mut sub_a = a
        .stream(SessionSubscribe {
            session: session.id,
            after_seq: 0,
        })
        .await
        .unwrap();
    let mut sub_b = b
        .stream(SessionSubscribe {
            session: session.id,
            after_seq: 1,
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut sub_a).await,
        SubscriptionItem::Head {
            from_seq: 1,
            gap: false
        }
    );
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
            .call(SessionRename {
                session: session.id,
                title: Some(i.to_string()),
            })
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
    let client = home.client().await;
    let mut sub = client
        .stream(SessionSubscribe {
            session: uuid::Uuid::now_v7(),
            after_seq: 0,
        })
        .await
        .unwrap();
    match sub.next().await {
        Some(Err(hame_proto::rpc::client::Error::Remote(e))) => {
            assert_eq!(e.code, ErrorCode::NotFound)
        }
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
    let client = home.client().await;
    let session = new_session(&home, &client, None).await;
    {
        let mut sub = client
            .stream(SessionSubscribe {
                session: session.id,
                after_seq: 0,
            })
            .await
            .unwrap();
        next(&mut sub).await;
    }
    // The cancelled stream's late messages must not confuse later calls.
    for _ in 0..10 {
        client.call(DaemonStatus {}).await.unwrap();
    }
    let mut again = client
        .stream(SessionSubscribe {
            session: session.id,
            after_seq: 0,
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut again).await,
        SubscriptionItem::Head {
            from_seq: 1,
            gap: false
        }
    );
    assert!(matches!(event(next(&mut again).await), (1, _)));
}

/// Speaking the protocol directly: a cancel ends the stream on the daemon with a
/// `cancelled` response, and the connection keeps working.
#[cfg(unix)]
#[tokio::test]
async fn cancel_ends_the_stream_on_the_daemon() {
    use hame_proto::control::Control;
    use hame_proto::rpc::frame::{FrameReader, FrameWriter};
    use hame_proto::rpc::handshake::{Hello, HelloReply};
    use hame_proto::rpc::message::{ClientMessage, Outcome, Request, ServerMessage};
    use interprocess::local_socket::{GenericFilePath, tokio::Stream, tokio::prelude::*};

    let home = Home::new();
    let session = new_session(&home, &home.client().await, None).await;

    let name = home
        .socket()
        .to_fs_name::<GenericFilePath>()
        .unwrap()
        .into_owned();
    let (rd, wr) = tokio::io::split(Stream::connect(name).await.unwrap());
    let (mut rd, mut wr) = (FrameReader::new(rd), FrameWriter::new(wr));
    wr.write(&Hello::new::<Control>("raw-test")).await.unwrap();
    assert!(matches!(
        rd.read::<HelloReply>().await.unwrap(),
        HelloReply::Welcome(_)
    ));

    let subscribe = SessionSubscribe {
        session: session.id,
        after_seq: 0,
    };
    wr.write(&ClientMessage::Request(Request::new(1, &subscribe)))
        .await
        .unwrap();
    // Read until caught up.
    loop {
        match rd.read::<ServerMessage>().await.unwrap() {
            ServerMessage::StreamItem(item) => {
                assert_eq!(item.id, 1);
                if item.item["item"] == "caught_up" {
                    break;
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    wr.write(&ClientMessage::Cancel { id: 1 }).await.unwrap();
    let ServerMessage::Response(response) = rd.read().await.unwrap() else {
        panic!("expected the stream's final response");
    };
    assert_eq!(response.id, 1);
    assert!(matches!(response.outcome, Outcome::Error(e) if e.code == ErrorCode::Cancelled));

    // Same connection, new request.
    wr.write(&ClientMessage::Request(Request::new(2, &DaemonStatus {})))
        .await
        .unwrap();
    let ServerMessage::Response(response) = rd.read().await.unwrap() else {
        panic!("expected a response");
    };
    assert_eq!(response.id, 2);
    assert!(matches!(response.outcome, Outcome::Result(_)));
}

#[tokio::test]
async fn a_feed_resumes_after_a_daemon_restart_with_only_the_events_it_missed() {
    let home = Home::new();
    let session = new_session(&home, &home.client().await, None).await;
    let connection = Connection::open(ConnectOptions::new(home.paths(), "test"))
        .await
        .unwrap();
    let mut feed = SessionFeed::new(Arc::new(connection), session.id, 0);
    let mut item = async || match feed.next().await.unwrap() {
        FeedItem::Item(item) => item,
        FeedItem::Lost => panic!("lost the connection"),
    };
    assert!(matches!(item().await, SubscriptionItem::Head { .. }));
    assert!(matches!(
        event(item().await),
        (1, SessionEvent::Created { .. })
    ));
    assert_eq!(item().await, SubscriptionItem::CaughtUp { seq: 1 });

    assert!(home.run(&["daemon", "stop"]).status.success());
    assert_eq!(feed.next().await.unwrap(), FeedItem::Lost);
    home.client()
        .await
        .call(SessionRename {
            session: session.id,
            title: Some("renamed while away".into()),
        })
        .await
        .unwrap();
    let mut item = async || match feed.next().await.unwrap() {
        FeedItem::Item(item) => item,
        FeedItem::Lost => panic!("lost the connection again"),
    };

    assert_eq!(
        item().await,
        SubscriptionItem::Head {
            from_seq: 2,
            gap: false
        }
    );
    assert!(matches!(
        event(item().await),
        (2, SessionEvent::Renamed { .. })
    ));
    assert_eq!(item().await, SubscriptionItem::CaughtUp { seq: 2 });
}

#[tokio::test]
async fn a_sessions_folder_moves_only_inside_its_project() {
    let home = Home::new();
    let client = home.client().await;
    let session = new_session(&home, &client, None).await;
    std::fs::create_dir_all(home.folder("project").join("src")).unwrap();
    std::fs::create_dir_all(home.folder("elsewhere")).unwrap();
    let move_to = |dir: &str| SessionSetDir {
        session: session.id,
        dir: dir.into(),
    };

    let inside = client.call(move_to("src")).await.unwrap();
    let outside = client.call(move_to("../../elsewhere")).await;

    let src = dunce::canonicalize(home.folder("project").join("src")).unwrap();
    assert_eq!(inside.current_dir, src.display().to_string());
    assert!(matches!(outside, Err(client::Error::Remote(e)) if e.code == ErrorCode::InvalidParams));
}
