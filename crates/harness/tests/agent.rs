//! End-to-end tests for the agent loop through a real daemon, with Anthropic replaced by
//! a local server replaying a recorded response.

mod common;

use std::io::Write;
use std::process::Stdio;
use std::time::Duration;

use common::{FakeHttp, Home};
use harness_client::{Client, ConnectOptions, Subscription};
use harness_proto::control::config::ProjectAdd;
use harness_proto::control::session::SendMode;
use harness_proto::control::session::{
    InputCancel, InputEdit, InputSend, InputSetMode, PermissionAnswer, SessionCreate,
    SessionInterrupt, SessionList, SessionSubscribe,
};
use harness_proto::control::session::{SessionEvent, SessionId, SubscriptionItem, TurnOutcome};
use harness_proto::conversation::{Block, StopReason};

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
    client
        .call(ProjectAdd {
            path: project.clone(),
        })
        .await
        .unwrap();
    let session = client
        .call(SessionCreate {
            title: None,
            working_dir: project,
        })
        .await
        .unwrap();
    (client, session.id)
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
    start_daemon(&home, &api);
    add_key(&home);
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
            text: "Say hello".into(),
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
            mode: SendMode::Queue,
        })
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
    let info = client
        .call(SessionList {
            include_archived: false,
        })
        .await
        .unwrap()
        .sessions;
    assert_eq!(
        info[0].state,
        harness_proto::control::session::SessionState::Error
    );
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
                mode: harness_proto::control::session::InputMode::Steer,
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
            answer: harness_proto::control::session::Answer::Allow { remember: None },
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer waiting"), "{error}");

    // Unknown sessions are reported as such.
    let error = client
        .call(InputSend {
            session: uuid::Uuid::now_v7(),
            text: "hi".into(),
            mode: SendMode::Queue,
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("not found"), "{error}");
}
