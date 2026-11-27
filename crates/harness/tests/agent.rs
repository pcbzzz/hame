//! End-to-end tests for the agent loop through a real daemon, with Anthropic replaced by
//! a local server replaying a recorded response.

mod common;

use std::io::Write;
use std::process::Stdio;
use std::time::Duration;

use common::{FakeHttp, Home};
use harness_client::{Client, ConnectOptions, Subscription};
use harness_proto::conversation::{Block, StopReason};
use harness_proto::message::SendMode;
use harness_proto::session::{SessionEvent, SessionId, SubscriptionItem, TurnOutcome};

/// A real Anthropic response, recorded by `crates/llm/examples/record.rs`.
const RECORDED_TEXT: &str = include_str!("../../llm/tests/fixtures/anthropic/text.sse");

/// Starts the daemon pointed at `api` instead of Anthropic.
fn start_daemon(home: &Home, api: &FakeHttp) {
    let out = home
        .cmd(&["status"])
        .env("HARNESS_ANTHROPIC_BASE_URL", &api.base_url)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn add_key(home: &Home) {
    let mut child = home
        .cmd(&["credential", "add", "anthropic", "--no-verify"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "sk-ant-test-key").unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

async fn session(home: &Home) -> (Client, SessionId) {
    let client = Client::connect(ConnectOptions::new(home.paths(), "test"))
        .await
        .unwrap();
    let project = home.folder("project").display().to_string();
    client.add_project(project.clone()).await.unwrap();
    let session = client.create_session(None, project).await.unwrap();
    (client, session.id)
}

/// Reads the subscription until a turn ends; returns everything seen.
async fn until_turn_ends(sub: &mut Subscription) -> Vec<SubscriptionItem> {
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
    start_daemon(&home, &api);
    add_key(&home);
    let (client, session) = session(&home).await;
    let mut sub = client.subscribe(session, 0).await.unwrap();

    client
        .send_input(session, "Say hello", SendMode::Queue)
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

    // The request went to the Messages API with the stored key.
    let requests = api.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].starts_with("POST /v1/messages "),
        "{}",
        requests[0]
    );
    assert!(
        requests[0]
            .to_ascii_lowercase()
            .contains("x-api-key: sk-ant-test-key")
    );
}

#[tokio::test]
async fn without_a_credential_the_turn_fails_with_how_to_fix_it() {
    let home = Home::new();
    let api = FakeHttp::start(200, RECORDED_TEXT);
    start_daemon(&home, &api);
    let (client, session) = session(&home).await;
    let mut sub = client.subscribe(session, 0).await.unwrap();

    client
        .send_input(session, "hi", SendMode::Queue)
        .await
        .unwrap();
    let events = events(&until_turn_ends(&mut sub).await);
    match events.last().unwrap() {
        SessionEvent::TurnEnded {
            outcome: TurnOutcome::Failed { message },
        } => assert!(
            message.contains("harness credential add anthropic"),
            "{message}"
        ),
        other => panic!("expected a failed turn, got {other:?}"),
    }
    assert!(api.requests.lock().unwrap().is_empty());
    let info = client.list_sessions(false).await.unwrap();
    assert_eq!(info[0].state, harness_proto::session::SessionState::Error);
}

/// The inbox calls through the daemon. (Changing messages that are really waiting is
/// covered by the store and agent loop tests, where a turn can be held open.)
#[tokio::test]
async fn interrupt_and_inbox_calls_reach_the_daemon() {
    let home = Home::new();
    let api = FakeHttp::start(200, RECORDED_TEXT);
    start_daemon(&home, &api);
    let (client, session) = session(&home).await;

    // Interrupting an idle session is harmless.
    client.interrupt(session).await.unwrap();

    // Messages that aren't waiting can't be changed.
    let missing = uuid::Uuid::now_v7();
    for error in [
        client.edit_input(session, missing, "x").await.unwrap_err(),
        client
            .set_input_mode(session, missing, harness_proto::session::InputMode::Steer)
            .await
            .unwrap_err(),
        client.cancel_input(session, missing).await.unwrap_err(),
    ] {
        assert!(error.to_string().contains("no longer waiting"), "{error}");
    }

    // So can't prompts that aren't waiting.
    let error = client
        .answer_permission(
            session,
            missing,
            harness_proto::session::PermissionAnswer::Allow { remember: None },
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer waiting"), "{error}");

    // Unknown sessions are reported as such.
    let error = client
        .send_input(uuid::Uuid::now_v7(), "hi", SendMode::Queue)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not found"), "{error}");
}
