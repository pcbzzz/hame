//! End-to-end tests for the agent loop through a real daemon, with Anthropic replaced by
//! a local server replaying a recorded response.

mod common;

use std::time::Duration;

use common::{FakeHttp, Home, add_provider, session};
use hame_client::Subscription;
use hame_proto::control::blob::BlobPut;
use hame_proto::control::session::SendMode;
use hame_proto::control::session::{
    InputCancel, InputEdit, InputSend, InputSetMode, PermissionAnswer, SessionInterrupt,
    SessionList, SessionSubscribe,
};
use hame_proto::control::session::{SessionEvent, SubscriptionItem, TurnOutcome};
use hame_proto::conversation::{Block, StopReason};
use hame_proto::rpc::message::ErrorCode;

/// A real Anthropic response, recorded by `crates/llm/examples/record.rs`.
const RECORDED_TEXT: &str = include_str!("../../llm/tests/fixtures/anthropic/text.sse");

/// Reads the subscription until it has caught up with stored events, so what streams after
/// arrives as deltas rather than folded into a snapshot.
async fn until_caught_up(sub: &mut Subscription<SubscriptionItem>) {
    loop {
        let item = tokio::time::timeout(Duration::from_secs(10), sub.next())
            .await
            .expect("never caught up")
            .expect("stream ended")
            .expect("stream failed");
        if matches!(item, SubscriptionItem::CaughtUp { .. }) {
            return;
        }
    }
}

/// Reads the subscription until a turn ends; returns everything seen.
async fn until_turn_ends(sub: &mut Subscription<SubscriptionItem>) -> Vec<SubscriptionItem> {
    let mut items = Vec::new();
    loop {
        let item = tokio::time::timeout(Duration::from_secs(10), sub.next())
            .await
            .expect("no turn end")
            .expect("stream ended")
            .expect("stream failed");
        let ended = matches!(
            &item,
            SubscriptionItem::Event { record } if matches!(record.event, SessionEvent::TurnEnded { .. })
        );
        items.push(item);
        if ended {
            return items;
        }
    }
}

fn events(items: &[SubscriptionItem]) -> Vec<SessionEvent> {
    items
        .iter()
        .filter_map(|i| match i {
            SubscriptionItem::Event { record } => Some(record.event.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_message_streams_a_reply_from_the_provider() {
    let home = Home::new();
    let api = FakeHttp::start(200, RECORDED_TEXT);
    home.status();
    add_provider(&home, &api.base_url);
    let (client, session) = session(&home).await;
    let mut sub = client
        .stream(SessionSubscribe {
            session,
            after_seq: 0,
        })
        .await
        .unwrap();
    until_caught_up(&mut sub).await;

    client
        .call(InputSend {
            session,
            text: "Say hello".into(),
            attachments: Vec::new(),
            mode: SendMode::Queue,
        })
        .await
        .unwrap();
    let items = until_turn_ends(&mut sub).await;

    // Live deltas arrived as the reply streamed, then the stored block.
    let deltas: String = items
        .iter()
        .filter_map(|i| match i {
            SubscriptionItem::Delta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, "Hello there, how are you?");
    let events = events(&items);
    assert!(events.iter().any(|e| matches!(
        e,
        SessionEvent::BlockCompleted { block: Block::Text { text, .. }, .. } if text == "Hello there, how are you?"
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        SessionEvent::ResponseCompleted {
            stop: StopReason::EndTurn,
            ..
        }
    )));
    assert!(events.contains(&SessionEvent::TurnEnded {
        outcome: TurnOutcome::Done
    }));

    // One request went to the Messages API, with the stored key. (The others fetch the
    // model list.)
    let requests = api.requests.lock().unwrap().clone();
    let messages: Vec<_> = requests
        .iter()
        .filter(|r| r.starts_with("POST /v1/messages "))
        .collect();
    assert_eq!(messages.len(), 1, "{requests:?}");
    assert!(
        messages[0]
            .to_ascii_lowercase()
            .contains("x-api-key: sk-ant-test-key")
    );
}

#[tokio::test]
async fn without_a_provider_the_turn_fails_with_how_to_fix_it() {
    let home = Home::new();
    home.status();
    let (client, session) = session(&home).await;
    let mut sub = client
        .stream(SessionSubscribe {
            session,
            after_seq: 0,
        })
        .await
        .unwrap();

    client
        .call(InputSend {
            session,
            text: "hi".into(),
            attachments: Vec::new(),
            mode: SendMode::Queue,
        })
        .await
        .unwrap();
    let events = events(&until_turn_ends(&mut sub).await);
    match events.last().unwrap() {
        SessionEvent::TurnEnded {
            outcome: TurnOutcome::Failed { message },
        } => assert!(message.contains("hame provider add anthropic"), "{message}"),
        other => panic!("expected a failed turn, got {other:?}"),
    }
    let info = client
        .call(SessionList {
            include_archived: false,
        })
        .await
        .unwrap()
        .sessions;
    assert_eq!(
        info[0].state,
        hame_proto::control::session::SessionState::Error
    );
}

/// The inbox calls through the daemon. (Changing messages that are really waiting is
/// covered by the store and agent loop tests, where a turn can be held open.)
#[tokio::test]
async fn interrupt_and_inbox_calls_reach_the_daemon() {
    let home = Home::new();
    home.status();
    let (client, session) = session(&home).await;

    // Interrupting an idle session is harmless.
    client.call(SessionInterrupt { session }).await.unwrap();

    // Messages that aren't waiting can't be changed.
    let missing = uuid::Uuid::now_v7();
    for error in [
        client
            .call(InputEdit {
                session,
                id: missing,
                text: "x".into(),
            })
            .await
            .unwrap_err(),
        client
            .call(InputSetMode {
                session,
                id: missing,
                mode: hame_proto::control::session::InputMode::Steer,
            })
            .await
            .unwrap_err(),
        client
            .call(InputCancel {
                session,
                id: missing,
            })
            .await
            .unwrap_err(),
    ] {
        assert!(error.to_string().contains("no longer waiting"), "{error}");
    }

    // So can't prompts that aren't waiting.
    let error = client
        .call(PermissionAnswer {
            session,
            id: missing,
            answer: hame_proto::control::session::Answer::Allow { remember: None },
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer waiting"), "{error}");

    // Unknown sessions are reported as such.
    let error = client
        .call(InputSend {
            session: uuid::Uuid::now_v7(),
            text: "hi".into(),
            attachments: Vec::new(),
            mode: SendMode::Queue,
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not found"), "{error}");
}

#[tokio::test]
async fn an_image_cleaned_up_before_its_message_is_refused_rather_than_sent_missing() {
    // A 1×1 PNG.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
    let home = Home::new();
    home.status();
    let (client, session) = session(&home).await;
    let attachment = client.call(BlobPut { data: PNG.into() }).await.unwrap();

    // The restart sweeps attachments no event refers to.
    assert!(home.cmd(&["daemon", "restart"]).status().unwrap().success());
    let client =
        hame_client::Client::connect(hame_client::ConnectOptions::new(home.paths(), "test"))
            .await
            .unwrap();
    let sent = client
        .call(InputSend {
            session,
            text: "What is this?".into(),
            attachments: vec![attachment],
            mode: SendMode::Queue,
        })
        .await;

    assert!(
        matches!(&sent, Err(hame_proto::rpc::client::Error::Remote(e)) if e.code == ErrorCode::InvalidParams),
        "{sent:?}"
    );
}
